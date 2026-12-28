mod clients;
mod tools;
mod windows_audio;
use clients::clients;
#[cfg(test)]
pub(crate) use tools::check_tools;
pub(crate) use windows_audio::choose_devices;
mod network;
use network::network;
pub(crate) use network::NetworkRecord;
mod auxiliary;
use auxiliary::{extra, read_profile};

use super::*;
use asio_link_core::oas::Document;
use asio_link_host::{invite::Invite, media::net};
use live::{Live, Network};
use theme::popup as menu;
mod finalize;
pub(crate) use finalize::{
    finish, poll_finalizers, poll_warm, stop_outputs, stop_record, Finalizing, WdmWarnings,
    FINISH_TIMER,
};

// asio_link_host::media::Job reports a compact status code for both FLAC and TCP workers.
pub(crate) const JOB_ACTIVE: u8 = 1;
pub(crate) const JOB_FAILED: u8 = 3;

unsafe fn choose(win: HWND, title: &str, filter: &str, save: bool) -> Option<PathBuf> {
    let mut path_buffer = [0u16; PATH_BUFFER_UNITS];
    let caption = HSTRING::from(title);
    let filter = HSTRING::from(filter);
    let folder = save
        .then(profiles::recording_dir)
        .flatten()
        .map(|path| HSTRING::from(path.as_os_str()));
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: win,
        lpstrTitle: PCWSTR(caption.as_ptr()),
        lpstrInitialDir: folder
            .as_ref()
            .map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr())),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(path_buffer.as_mut_ptr()),
        nMaxFile: path_buffer.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if save {
                OFN_NOTESTFILECREATE
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    if !(if save {
        GetSaveFileNameW(&mut dialog)
    } else {
        GetOpenFileNameW(&mut dialog)
    })
    .as_bool()
    {
        return None;
    }
    let mut path = PathBuf::from(OsString::from_wide(
        &path_buffer[..path_buffer.iter().position(|&x| x == 0)?],
    ));
    if save && path.extension().is_none() {
        path.set_extension("flac");
    }
    Some(path)
}

// Driver control panels may dispatch window messages while open. Temporarily
// move the session out of App so a reentrant callback cannot borrow it twice.
pub(crate) fn control(op: impl FnOnce(&mut Live) -> Result<(), String>) -> Result<(), String> {
    let Some(mut session) = app(|model| {
        let session = model.live.take();
        model.switching = session.is_some();
        session
    }) else {
        return Err(asio_link_host::tr!(START_ASIO_FIRST).into());
    };
    let result = op(&mut session);
    app(|model| {
        model.live = Some(session);
        model.finish_switch();
    });
    result
}

pub(crate) fn record_enabled(model: &App) -> bool {
    !model.saving_flac()
        && model.live.as_ref().is_some_and(|session| {
            session.jobs[crate::live::RECORDING_JOB].is_some() || model.count(HOST_OUT) > 0
        })
}

unsafe fn record(win: HWND) -> Result<(), String> {
    if !app(|model| record_enabled(model)) {
        return Ok(());
    }
    if app(|model| {
        model
            .live
            .as_ref()
            .is_some_and(|running| running.jobs[crate::live::RECORDING_JOB].is_some())
    }) {
        return control(|session| stop_record(win, session));
    }
    let Some(path) = choose(
        win,
        asio_link_host::tr!(RECORD_HOST_OUT_24_BIT_FLAC),
        asio_link_host::tr!(FILTER_FLAC_AUDIO),
        true,
    ) else {
        return Ok(());
    };
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("flac"))
    {
        return Err(asio_link_host::tr!(USE_THE_FLAC_EXTENSION).into());
    }
    control(|session| {
        session.jobs[crate::live::RECORDING_JOB] =
            Some(session.stream().record(&path).map_err(|e| e.to_string())?);
        Ok(())
    })?;
    profiles::remember_recording(&path);
    Ok(())
}

// Retain the numbers only. Opening diagnostics after a recovery or language
// change must never depend on the old driver's lifetime or locale.
pub(crate) struct WdmSummary {
    rate: f64,
    frames: i32,
    max_read_us: u64,
    max_write_us: u64,
    waits: Option<asio_link_host::vad::TransferWaits>,
    recovery: Option<asio_link_host::vad::RecoveryStatus>,
    failed_reads: u64,
    failed_writes: u64,
    invalid_formats: u64,
}

impl WdmSummary {
    fn read(session: &Live) -> Option<Self> {
        let stats = session.activity.wdm.as_ref().filter(|_| session.wdm)?;
        let timing = session.activity.timing;
        Some(Self {
            rate: session.stream().rate(),
            frames: session.stream().frames(),
            max_read_us: timing.max_wdm_read,
            max_write_us: timing.max_wdm_write,
            waits: session.activity.wdm_waits,
            recovery: session.activity.wdm_recovery.filter(|status| {
                status.reconnecting || status.attempts > 0 || status.last_error.is_some()
            }),
            failed_reads: stats.failed_reads,
            failed_writes: stats.failed_writes,
            invalid_formats: stats.invalid_formats,
        })
    }

    pub(crate) fn failure(session: &Live) -> Option<Self> {
        // Pending I/O alone is normal for an overlapped device.
        Self::read(session).filter(|summary| {
            summary.failed_reads != 0
                || summary.failed_writes != 0
                || summary.invalid_formats != 0
                || summary.recovery.is_some()
                || summary.waits.is_some_and(|waits| {
                    waits.timeouts != 0
                        || waits.cancel_requests != 0
                        || waits.retired != 0
                        || waits.slow_transfers != 0
                        || waits.guarded
                })
                || session.activity.reset_reason == Some(asio_link_host::ResetReason::Wdm)
        })
    }

    fn report(&self) -> String {
        use asio_link_host::local_format;
        let mut text = local_format!(FMT_WDM_MAXIMUM, self.max_read_us, self.max_write_us);
        if let Some(waits) = self.waits {
            text.push_str(&local_format!(
                FMT_WDM_SUBMIT,
                waits.max_submit_us,
                waits.slow_transfers
            ));
            text.push_str(&local_format!(
                FMT_WDM_WAITS,
                waits.pending,
                waits.timeouts,
                waits.cancel_requests,
                waits.retired
            ));
        }
        text.push_str(&local_format!(
            FMT_WDM_ERRORS,
            self.failed_reads,
            self.failed_writes,
            self.invalid_formats
        ));
        if let Some(recovery) = self.recovery {
            text.push_str(&local_format!(
                FMT_WDM_RECOVERY,
                recovery.attempts,
                recovery.recovered
            ));
            if let Some(error) = recovery.last_error {
                use asio_link_host::{tr, vad::Fault};
                let reason = match error {
                    Fault::System(code) => format!("0x{code:08X}"),
                    Fault::Layout => tr!(WDM_LAYOUT_MISMATCH).into(),
                    Fault::Version => tr!(WDM_VERSION_MISMATCH).into(),
                    Fault::Busy => tr!(WDM_DRIVER_BUSY).into(),
                    Fault::Packet => tr!(WDM_PACKET_ERROR).into(),
                };
                text.push_str(&local_format!(FMT_WDM_RECONNECT_ERROR, reason));
            }
        }
        text
    }
}

fn current_wdm(session: &Live) -> Option<String> {
    use asio_link_host::tr;
    let summary = WdmSummary::read(session)?;
    let stats = session.activity.wdm.as_ref()?;
    let mut text = summary.report();
    // Isolation is a live state. Only the counters belong in a saved report.
    if let Some(waits) = summary.waits.filter(|_| session.started) {
        let state = if waits.guarded { tr!(ON) } else { tr!(OFF) };
        text.push_str(&format!("\n{} · {state}", tr!(WDM_ISOLATION)));
    }
    text.push_str(&format!("\n{}\n", tr!(WDM_FIRST_SIGNAL)));
    // Row one carries MIX OUT. Driver errors set the high bit of the status word.
    const MIX_STREAMS: usize = 1;
    const WDM_ERROR: u32 = 1 << 31;
    for (i, run_stats) in stats.runs[..stats.devices].iter().enumerate() {
        if let Some(hz) = stats.mix_mismatched_hz[i] {
            text.push_str(&format!(
                "\nMIX OUT {:02}   {hz} Hz · ASIO {} Hz",
                i + 1,
                summary.rate
            ));
        } else if stats.streams[MIX_STREAMS][i].code >= WDM_ERROR {
            text.push_str(&format!(
                "\nMIX OUT {:02}   0x{:08X}",
                i + 1,
                stats.streams[MIX_STREAMS][i].code
            ));
        }
        if let Some(hz) = stats.mismatched_hz[i] {
            text.push_str(&asio_link_host::local_format!(
                FMT_AUDIO_SKIPPED_WDM_HZ_ASIO_HZ,
                i + 1,
                summary.rate,
                hz = hz
            ));
            continue;
        }
        if run_stats.starts == 0 {
            continue;
        }
        let first_signal = run_stats
            .first
            .map(|frame| asio_link_host::local_format!(FMT_MS, frame as f64 * 1000. / summary.rate))
            .unwrap_or(asio_link_host::tr!(SILENCE).into());
        text.push_str(&asio_link_host::local_format!(
            FMT_STARTS_SILENT,
            i + 1,
            if run_stats.running {
                asio_link_host::tr!(ACTIVE)
            } else {
                asio_link_host::tr!(PAUSED)
            },
            first_signal,
            run_stats.starts,
            run_stats.silent_runs
        ));
    }
    Some(text)
}

fn wdm_diagnostics(model: &App) -> String {
    use asio_link_host::{local_format, tr};
    let previous = model.last_wdm_failure.as_ref().map(|summary| {
        let title = local_format!(FMT_WDM_LAST_FAILURE, summary.rate, summary.frames);
        format!("{title}\n{}", summary.report())
    });
    let Some(session) = model.live.as_ref().filter(|session| session.wdm) else {
        return previous.unwrap_or_default();
    };
    let warnings: Vec<_> = session.warnings.iter().cloned().collect();
    let current = wdm_report(&warnings, current_wdm(session));
    match previous {
        Some(old) => format!("{old}\n\n{}\n{current}", tr!(WDM_CURRENT_SESSION)),
        None => current,
    }
}

fn wdm_report(warnings: &[String], stats: Option<String>) -> String {
    let stats =
        stats.unwrap_or_else(|| asio_link_host::tr!(WAITING_FOR_THE_FIRST_WDM_BLOCK).into());
    if warnings.is_empty() {
        return stats;
    }
    format!("{}\n\n{stats}", warnings.join("\n"))
}

#[test]
fn wdm_report_shows_failures_before_and_after_first_block() {
    let warnings = [
        "SOUND++ 15 · WDM · 0x80070005".into(),
        "Mix 01 · WDM · 0x80004005".into(),
    ];
    for stats in [None, Some("stats".into())] {
        let report = wdm_report(&warnings, stats.clone());
        assert!(report.starts_with(&warnings.join("\n")));
        if let Some(stats) = stats {
            assert!(report.ends_with(&stats));
        }
    }
    assert_eq!(wdm_report(&[], Some("stats".into())), "stats");
}

fn module_status(model: &App) -> String {
    use asio_link_host::tr;
    let Some(session) = &model.live else {
        return tr!(ASIO_STOPPED).into();
    };
    let state = |on| {
        if on {
            tr!(ON)
        } else {
            tr!(OFF)
        }
    };
    let job = |slot: usize| match &session.jobs[slot] {
        Some(worker) if worker.status() == JOB_FAILED => tr!(ERROR_STATUS),
        Some(worker) if worker.lost() != 0 => tr!(DROPS),
        Some(_) => state(true),
        None => state(false),
    };
    let mut report = format!(
        "ASIO     {}\nWDM     {}\n{}     {}\nLOOPER     {}\n\
         NETWORK IN / OUT     {} / {}\nNETWORK 2 IN / OUT     {} / {}\nFLAC     {}",
        state(session.started),
        if session.wdm_reconnecting() {
            tr!(RECONNECTING)
        } else {
            state(session.wdm)
        },
        tr!(ASIO_CLIENTS),
        session.clients.len(),
        state(session.looping),
        job(live::NETWORK_IN_JOB),
        job(live::NETWORK_OUT_JOB),
        job(live::NETWORK2_IN_JOB),
        job(live::NETWORK2_OUT_JOB),
        job(live::RECORDING_JOB)
    );
    for (input, ports, title) in [
        (true, &model.windows.inputs, tr!(WINDOWS_MIC)),
        (false, &model.windows.outputs, tr!(WINDOWS_SPEAKER)),
    ] {
        for (i, endpoint) in ports.iter().enumerate() {
            let Some(endpoint) = endpoint else { continue };
            if let Some(reason) = session.stream().windows_failure(input, i) {
                report.push_str(&format!(
                    "\n{title} {} · {} · {reason}",
                    i + 1,
                    endpoint.name
                ));
            }
        }
    }
    report
}

pub unsafe fn handle(win: HWND, act: Action) {
    let result = match act {
        Action::ResetNetwork => {
            let ms = app(|model| model.delay(AUX_IN, 0));
            control(|session| session.network_delay(ms).map_err(|e| e.to_string()))
        }
        Action::ResetAsio => control(|session| {
            let key = session
                .primary
                .as_ref()
                .ok_or(asio_link_host::tr!(NO_HOST))?
                .key;
            session
                .stream()
                .request_daw_reset(key)
                .map_err(|_| asio_link_host::tr!(HOST_NOT_READY).into())
        }),
        Action::Net(group) => network(win, group),
        Action::Record => record(win),
        Action::Devices => {
            use tools::Command::*;
            match tools::select(win) {
                Some(Status) => {
                    let report = app(|model| module_status(model));
                    parameter::notice(win, asio_link_host::tr!(MODULE_STATUS), &report, false);
                    Ok(())
                }
                Some(Test) if app(|model| model.live.is_none()) => {
                    action(win, Action::Source);
                    Ok(())
                }
                Some(Rack(id)) if app(|model| model.live.is_none()) => {
                    app(|model| model.show_pair(id))
                }
                Some(WindowsSound) => sound_panel(),
                Some(AsioPanel) => {
                    control(|session| session.stream().panel().map_err(|e| format!("{e:?}")))
                }
                Some(Clients) => clients(win),
                Some(Looper) => extra(win, false),
                Some(Network2) => extra(win, true),
                Some(Recovery) if !app(|model| live::daw_running(model)) => {
                    let enabled =
                        app(|model| model.live.as_ref().is_some_and(|session| session.recover));
                    if enabled
                        || confirm(
                            win,
                            asio_link_host::tr!(AUTOMATICALLY_RESTART_ASIO_ON_RESET),
                        )
                    {
                        control(|session| {
                            session.recover = !enabled;
                            Ok(())
                        })
                    } else {
                        Ok(())
                    }
                }
                Some(KeepOpen) => keep_open(win),
                Some(Diagnostics) => {
                    let report = app(|model| wdm_diagnostics(model));
                    parameter::notice(win, asio_link_host::tr!(WDM_DIAGNOSTICS), &report, false);
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        _ => return,
    };
    if let Err(e) = result {
        alert(win, &e)
    }
}

unsafe fn keep_open(win: HWND) -> Result<(), String> {
    use asio_link_host::warm;
    let (mut items, ids): (Vec<String>, Vec<String>) = app(|model| {
        model
            .live
            .as_ref()
            .map(|session| {
                session
                    .warm
                    .iter()
                    .map(|output| {
                        let state = if output.failed() {
                            asio_link_host::tr!(ERROR)
                        } else if output.stopping() {
                            asio_link_host::tr!(WASAPI_STOPPING)
                        } else if output.starting() {
                            asio_link_host::tr!(WASAPI_STARTING)
                        } else {
                            asio_link_host::tr!(ACTIVE)
                        };
                        let label = asio_link_host::local_format!(
                            FMT_STOP_EMPTY_BUFFERS,
                            output.name,
                            output.empty(),
                            state = state
                        );
                        (label, output.id().to_owned())
                    })
                    .unzip()
            })
            .unwrap_or_default()
    });
    let count = items.len();
    if count != 0 {
        items.push(asio_link_host::tr!(STOP_ALL_WASAPI_OUTPUTS).into());
        items.push(asio_link_host::tr!(ADD_ASIOVADPRO_OUTPUT).into());
        let Some(choice) = menu(win, items) else {
            return Ok(());
        };
        if choice <= count {
            // Modal menus pump timers. A failed worker may have disappeared
            // since the menu opened, so never stop the next output by index.
            return app(|model| {
                let session = model
                    .live
                    .as_ref()
                    .ok_or_else(|| asio_link_host::tr!(OUTPUT_LIST_CHANGED).to_owned())?;
                if choice == count {
                    for output in &session.warm {
                        output.request_stop();
                    }
                    Ok(())
                } else if let Some(output) = session
                    .warm
                    .iter()
                    .find(|output| output.id() == ids[choice])
                {
                    output.request_stop();
                    Ok(())
                } else {
                    Err(asio_link_host::tr!(OUTPUT_LIST_CHANGED).into())
                }
            });
        }
    }
    let mut devices = warm::list().map_err(|e| e.to_string())?;
    devices.retain(|device| app(|model| !model.output_busy(device)));
    if devices.is_empty() {
        return Err(asio_link_host::tr!(NO_OTHER_ACTIVE_ASIOVADPRO_OUTPUTS).into());
    }
    let Some(i) = menu(
        win,
        devices.iter().map(|device| device.name.clone()).collect(),
    ) else {
        return Ok(());
    };
    let device = devices.swap_remove(i);
    if !confirm(
        win,
        &asio_link_host::local_format!(FMT_KEEP_OPEN_IN_WASAPI_SHARED_MODE, device.name),
    ) {
        return Ok(());
    }
    app(|model| {
        if !model.live.as_ref().is_some_and(|session| session.wdm) {
            return Err(asio_link_host::tr!(AN_ASIO_WDM_SESSION_IS_REQUIRED).into());
        }
        if !model.output_busy(&device) {
            let output = warm::KeepOpen::start_async(device)?;
            model.live.as_mut().unwrap().warm.push(output);
        }
        Ok(())
    })
}

pub unsafe fn sound_panel() -> Result<(), String> {
    let mut dir = [0u16; 512];
    let length =
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut dir)) as usize;
    if length == 0 || length >= dir.len() {
        return Err(asio_link_host::tr!(SYSTEM_DIRECTORY_NOT_FOUND).into());
    }
    let root = PathBuf::from(OsString::from_wide(&dir[..length]));
    std::process::Command::new(root.join("control.exe"))
        .arg(root.join("mmsys.cpl"))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
