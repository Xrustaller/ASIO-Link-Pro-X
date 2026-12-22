mod clients;
mod tools;
use clients::clients;
#[cfg(test)]
pub(crate) use tools::check_tools;
mod network;
use network::network;
mod auxiliary;
use auxiliary::{extra, read_profile};

use super::*;
use asio_link_core::oas::Document;
use asio_link_host::{invite::Invite, media::net};
use live::{Live, Network};
use theme::popup as menu;
pub const FLAC_TIMER: usize = 78;
pub struct Finalizing {
    job: asio_link_host::media::Job,
    pub closing: bool,
}

// The worker owns the file and queued blocks. Keep it outside Live so a
// device restart can proceed while the old file is still being flushed.
pub unsafe fn stop_record(win: HWND, l: &mut Live) -> Result<(), String> {
    let Some(mut job) = l.jobs[0].take() else {
        return Ok(());
    };
    l.stream().stop_record();
    job.request_stop();
    if SetTimer(Some(win), FLAC_TIMER, 40, None) == 0 {
        // Never abandon a recording if Windows cannot allocate a timer.
        return complete(&mut job);
    }
    app(|a| {
        a.finalizing = Some(Finalizing {
            job,
            closing: false,
        })
    });
    let _ = InvalidateRect(Some(win), None, false);
    Ok(())
}

pub unsafe fn poll_record(win: HWND) {
    let done = app(|a| {
        if a.finalizing.as_ref()?.job.is_finished() {
            a.finalizing.take()
        } else {
            None
        }
    });
    let Some(mut done) = done else { return };
    let _ = KillTimer(Some(win), FLAC_TIMER);
    if let Err(e) = complete(&mut done.job) {
        let message = format!("FLAC · {e}");
        app(|a| a.note = message.clone());
        if done.closing {
            alert(win, &message);
        }
    }
    if done.closing {
        let _ = DestroyWindow(win);
    } else {
        let _ = InvalidateRect(Some(win), None, false);
    }
}

pub fn finish(l: &mut Live, i: usize) -> Result<(), String> {
    debug_assert_ne!(i, 0);
    let Some(mut job) = l.jobs[i].take() else {
        return Ok(());
    };
    job.request_stop();
    if i >= 3 {
        for other in l.jobs[3..].iter().flatten() {
            other.request_stop()
        }
        l.stream().secondary(None).map_err(|e| format!("{e:?}"))?
    } else {
        l.stream().stop_net(i == 1)
    }
    complete(&mut job)
}
fn complete(job: &mut asio_link_host::media::Job) -> Result<(), String> {
    job.finish().map_err(|e| e.to_string())?;
    if job.lost() > 0 {
        return Err(asio_link_host::local_format!(
            FMT_DROPPED_BLOCKS,
            job.lost()
        ));
    }
    Ok(())
}
unsafe fn choose(win: HWND, title: &str, filter: &str, save: bool) -> Option<PathBuf> {
    let mut buf = [0u16; 32768];
    let caption = HSTRING::from(title);
    let filter = HSTRING::from(filter);
    let folder = save
        .then(profiles::recording_dir)
        .flatten()
        .map(|p| HSTRING::from(p.as_os_str()));
    let mut d = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: win,
        lpstrTitle: PCWSTR(caption.as_ptr()),
        lpstrInitialDir: folder
            .as_ref()
            .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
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
        GetSaveFileNameW(&mut d)
    } else {
        GetOpenFileNameW(&mut d)
    })
    .as_bool()
    {
        return None;
    }
    let mut path = PathBuf::from(OsString::from_wide(
        &buf[..buf.iter().position(|&x| x == 0)?],
    ));
    if save && path.extension().is_none() {
        path.set_extension("flac");
    }
    Some(path)
}
pub(crate) fn control(op: impl FnOnce(&mut Live) -> Result<(), String>) -> Result<(), String> {
    let Some(mut l) = app(|a| {
        let l = a.live.take();
        a.switching = l.is_some();
        l
    }) else {
        return Err(asio_link_host::tr!(START_ASIO_FIRST).into());
    };
    let result = op(&mut l);
    app(|a| {
        a.live = Some(l);
        a.switching = false;
    });
    result
}
unsafe fn record(win: HWND) -> Result<(), String> {
    if app(|a| a.finalizing.is_some()) {
        return Ok(());
    }
    if app(|a| a.live.as_ref().is_some_and(|s| s.jobs[0].is_some())) {
        return control(|l| stop_record(win, l));
    }
    let Some(path) = choose(
        win,
        asio_link_host::tr!(RECORD_DRIVER_OUT_MIX_24_BIT_FLAC),
        asio_link_host::tr!(FILTER_FLAC_AUDIO),
        true,
    ) else {
        return Ok(());
    };
    if !path
        .extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("flac"))
    {
        return Err(asio_link_host::tr!(USE_THE_FLAC_EXTENSION).into());
    }
    control(|l| {
        l.jobs[0] = Some(l.stream().record(&path).map_err(|e| e.to_string())?);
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
    max_read: u64,
    max_write: u64,
    waits: Option<asio_link_host::vad::TransferWaits>,
    reads: u64,
    writes: u64,
    formats: u64,
}

impl WdmSummary {
    fn read(l: &Live) -> Option<Self> {
        let stats = l.activity.wdm.as_ref().filter(|_| l.wdm)?;
        let timing = l.activity.timing;
        Some(Self {
            rate: l.stream().rate(),
            frames: l.stream().frames(),
            max_read: timing.max_wdm_read,
            max_write: timing.max_wdm_write,
            waits: l.activity.wdm_waits,
            reads: stats.failed_reads,
            writes: stats.failed_writes,
            formats: stats.invalid_formats,
        })
    }

    pub(crate) fn failure(l: &Live) -> Option<Self> {
        // Pending I/O alone is normal for an overlapped device.
        Self::read(l).filter(|s| {
            s.reads != 0
                || s.writes != 0
                || s.formats != 0
                || s.waits
                    .is_some_and(|w| w.timeouts != 0 || w.cancel_requests != 0 || w.retired != 0)
                || l.activity.reset_reason == Some(asio_link_host::ResetReason::Wdm)
        })
    }

    fn report(&self) -> String {
        use asio_link_host::local_format;
        let mut text = local_format!(FMT_WDM_MAXIMUM, self.max_read, self.max_write);
        if let Some(w) = self.waits {
            text.push_str(&local_format!(
                FMT_WDM_WAITS,
                w.pending,
                w.timeouts,
                w.cancel_requests,
                w.retired
            ));
        }
        text.push_str(&local_format!(
            FMT_WDM_ERRORS,
            self.reads,
            self.writes,
            self.formats
        ));
        text
    }
}

fn current_wdm(l: &Live) -> Option<String> {
    let summary = WdmSummary::read(l)?;
    let stats = l.activity.wdm.as_ref()?;
    let mut text = format!(
        "{}\n{}\n",
        summary.report(),
        asio_link_host::tr!(WDM_FIRST_SIGNAL)
    );
    for (i, r) in stats.runs[..stats.devices].iter().enumerate() {
        if let Some(hz) = stats.mix_mismatched_hz[i] {
            text.push_str(&format!(
                "\nMIX {:02}   {hz} Hz · ASIO {} Hz",
                i + 1,
                summary.rate
            ));
        } else if stats.streams[1][i].code >= 0x80000000 {
            text.push_str(&format!(
                "\nMIX {:02}   0x{:08X}",
                i + 1,
                stats.streams[1][i].code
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
        if r.starts == 0 {
            continue;
        }
        let t = r
            .first
            .map(|v| asio_link_host::local_format!(FMT_MS, v as f64 * 1000. / summary.rate))
            .unwrap_or(asio_link_host::tr!(SILENCE).into());
        text.push_str(&asio_link_host::local_format!(
            FMT_STARTS_SILENT,
            i + 1,
            if r.running {
                asio_link_host::tr!(ACTIVE)
            } else {
                asio_link_host::tr!(PAUSED)
            },
            t,
            r.starts,
            r.silent_runs
        ));
    }
    Some(text)
}

fn wdm_diagnostics(a: &App) -> String {
    use asio_link_host::{local_format, tr};
    let previous = a.last_wdm_failure.as_ref().map(|s| {
        let title = local_format!(FMT_WDM_LAST_FAILURE, s.rate, s.frames);
        format!("{title}\n{}", s.report())
    });
    let Some(l) = a.live.as_ref().filter(|l| l.wdm) else {
        return previous.unwrap_or_default();
    };
    let current = wdm_report(&l.policy_warnings, current_wdm(l));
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

fn module_status(a: &App) -> String {
    use asio_link_host::tr;
    let Some(l) = &a.live else {
        return tr!(ASIO_STOPPED).into();
    };
    let state = |on| {
        if on {
            tr!(ON)
        } else {
            tr!(OFF)
        }
    };
    let job = |i: usize| match &l.jobs[i] {
        Some(j) if j.status() == 3 => tr!(ERROR_STATUS),
        Some(j) if j.lost() != 0 => tr!(DROPS),
        Some(_) => state(true),
        None => state(false),
    };
    format!(
        "ASIO     {}\nWDM     {}\n{}     {}\nLOOPER     {}\n\
         NETWORK IN / OUT     {} / {}\nNETWORK 2 IN / OUT     {} / {}\nFLAC     {}",
        state(l.started),
        state(l.wdm),
        tr!(ASIO_CLIENTS),
        l.clients.len(),
        state(l.looping),
        job(1),
        job(2),
        job(3),
        job(4),
        job(0)
    )
}

pub unsafe fn handle(win: HWND, act: Action) {
    let result = match act {
        Action::ResetNetwork => {
            let ms = app(|a| a.delay(4, 0));
            control(|l| l.network_delay(ms).map_err(|e| e.to_string()))
        }
        Action::ResetAsio => control(|l| {
            let key = l.primary.as_ref().ok_or(asio_link_host::tr!(NO_HOST))?.key;
            l.stream()
                .request_daw_reset(key)
                .map_err(|_| asio_link_host::tr!(HOST_NOT_READY).into())
        }),
        Action::Net(g) => network(win, g),
        Action::Record => record(win),
        Action::Devices => {
            use tools::Command::*;
            match tools::select(win) {
                Some(Status) => {
                    let report = app(|a| module_status(a));
                    parameter::notice(win, asio_link_host::tr!(MODULE_STATUS), &report, false);
                    Ok(())
                }
                Some(Test) if app(|a| a.live.is_none()) => {
                    action(win, Action::Source);
                    Ok(())
                }
                Some(Rack(id)) if app(|a| a.live.is_none()) => app(|a| a.show_pair(id)),
                Some(WindowsSound) => sound_panel(),
                Some(AsioPanel) => control(|l| l.stream().panel().map_err(|e| format!("{e:?}"))),
                Some(Clients) => clients(win),
                Some(Looper) => extra(win, false),
                Some(Network2) => extra(win, true),
                Some(Recovery) if !app(|a| live::daw_running(a)) => {
                    let enabled = app(|a| a.live.as_ref().is_some_and(|l| l.recover));
                    if enabled
                        || confirm(
                            win,
                            asio_link_host::tr!(AUTOMATICALLY_RESTART_ASIO_ON_RESET),
                        )
                    {
                        control(|l| {
                            l.recover = !enabled;
                            Ok(())
                        })
                    } else {
                        Ok(())
                    }
                }
                Some(KeepOpen) => keep_open(win),
                Some(Diagnostics) => {
                    let report = app(|a| wdm_diagnostics(a));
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
    let mut items = app(|a| {
        a.live
            .as_ref()
            .map(|l| {
                l.warm
                    .iter()
                    .map(|w| {
                        let state = if w.failed() {
                            asio_link_host::tr!(ERROR)
                        } else {
                            asio_link_host::tr!(ACTIVE)
                        };
                        asio_link_host::local_format!(
                            FMT_STOP_EMPTY_BUFFERS,
                            w.name,
                            w.empty(),
                            state = state
                        )
                    })
                    .collect::<Vec<_>>()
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
            return control(|l| {
                if choice == count {
                    let mut errors = vec![];
                    for mut w in l.warm.drain(..) {
                        if let Err(e) = w.close() {
                            errors.push(e)
                        }
                    }
                    if !errors.is_empty() {
                        return Err(errors.join("\n"));
                    }
                    Ok(())
                } else if choice < l.warm.len() {
                    l.warm.remove(choice).close()
                } else {
                    Err(asio_link_host::tr!(OUTPUT_LIST_CHANGED).into())
                }
            });
        }
    }
    let mut devices = warm::list().map_err(|e| e.to_string())?;
    devices.retain(|d| {
        app(|a| {
            a.live
                .as_ref()
                .is_some_and(|l| !l.warm.iter().any(|w| w.matches(d)))
        })
    });
    if devices.is_empty() {
        return Err(asio_link_host::tr!(NO_OTHER_ACTIVE_ASIOVADPRO_OUTPUTS).into());
    }
    let Some(i) = menu(win, devices.iter().map(|d| d.name.clone()).collect()) else {
        return Ok(());
    };
    let d = devices.swap_remove(i);
    if !confirm(
        win,
        &asio_link_host::local_format!(FMT_KEEP_OPEN_IN_WASAPI_SHARED_MODE, d.name),
    ) {
        return Ok(());
    }
    control(|l| {
        if !l.wdm {
            return Err(asio_link_host::tr!(AN_ASIO_WDM_SESSION_IS_REQUIRED).into());
        }
        if !l.warm.iter().any(|w| w.matches(&d)) {
            l.warm.push(warm::KeepOpen::start(d)?);
        }
        Ok(())
    })
}

pub unsafe fn sound_panel() -> Result<(), String> {
    let mut dir = [0u16; 512];
    let n = windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut dir)) as usize;
    if n == 0 || n >= dir.len() {
        return Err(asio_link_host::tr!(SYSTEM_DIRECTORY_NOT_FOUND).into());
    }
    let root = PathBuf::from(OsString::from_wide(&dir[..n]));
    std::process::Command::new(root.join("control.exe"))
        .arg(root.join("mmsys.cpl"))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
