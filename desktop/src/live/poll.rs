use super::*;

// Keep the current session while a device selection or a route update is
// pending. Reopening for the DAW's format request would discard that work.
fn can_change_format(live: &Live) -> bool {
    live.started
        && live.requested_driver().is_none()
        && !live.looping
        && live.jobs.iter().all(Option::is_none)
        && !live.tone
        && !live.through
        && live.wave.is_none()
        && live.clients.is_empty()
        && !live.rejected
        && !live.routes_pending
}

#[inline(never)]
unsafe fn negotiate(
    window: HWND,
    mut prepare: impl FnMut(Preset, startup::WdmStart, tool::Prefs) -> Result<Live, String>,
) -> bool {
    let request = app(|mixer| {
        if mixer.switching || mixer.daw.is_none() {
            return None;
        }
        let live = mixer.live.as_ref()?;
        let key = live.primary.as_ref()?.key;
        // Even a refused request needs an explicit reply to the DAW.
        let allowed = can_change_format(live) && mixer.driver.is_some();
        let change = live.stream().change_request(key, allowed)?;
        let previous_format = (live.stream().rate() as u32, live.stream().frames());
        let wdm = startup::WdmStart::for_restart(live);
        let id = mixer.driver?;
        mixer.switching = true;
        Some((
            Box::new(detach(mixer).unwrap()),
            change,
            previous_format,
            wdm,
            id,
            mixer.channels,
            mixer.prefs.clone(),
        ))
    });
    let Some((mut previous_session, requested_format, previous_format, wdm, id, channels, prefs)) =
        request
    else {
        return false;
    };
    let awaiting_return = previous_session.awaiting_return;
    let mut warm = std::mem::take(&mut previous_session.warm);
    drop(previous_session);
    // Keep the original preferences intact if the requested format fails.
    let mut open_format = |(hz, frames)| -> Result<Box<Live>, String> {
        let mut settings = prefs.clone();
        settings.hz = hz;
        settings.frames = frames;
        let profile = app(|mixer| mixer.profile.clone());
        let mut live = prepare(
            Preset {
                id,
                channels,
                profile,
            },
            wdm.clone(),
            settings,
        )?;
        if live.stream().rate() != hz as f64 || live.stream().frames() != frames {
            return Err(asio_link_host::tr!(ASIO_FORMAT_UNAVAILABLE).into());
        }
        // The reopened device has applied the current WDM flags, including
        // when only the old rate and buffer size could be restored.
        live.awaiting_return = awaiting_return;
        app(|mixer| live.confirm_start(mixer, true))?;
        Ok(Box::new(live))
    };
    let replacement = open_format(requested_format).or_else(|_| open_format(previous_format));
    let running = replacement.is_ok();
    app(|mixer| match replacement {
        Ok(mut live) => {
            live.warm = std::mem::take(&mut warm);
            mixer.live = Some(*live);
            mixer.finish_switch();
        }
        Err(error) => {
            mixer.switching = false;
            failed_reopen(mixer, wdm.enabled());
            mixer.note = error;
        }
    });
    if !running {
        devices::stop_outputs(window, warm, None);
        let _ = KillTimer(Some(window), TIMER);
        daw::needs_setup(window);
    }
    true
}

pub(super) fn failed_reopen(mixer: &mut App, wdm: bool) {
    // Auxiliary racks are read-only previews only while audio is live.
    // A failed rollback must leave the same editable state as Stop.
    mixer.preview = None;
    mixer.sync_tabs();
    mixer.failed_stream = Some(wdm);
    mixer.measure();
}

pub(super) fn stopped_message(why: &str, recording: bool) -> String {
    if recording {
        asio_link_host::local_format!(FMT_ASIO_AND_RECORDING_STOPPED, why = why)
    } else {
        asio_link_host::local_format!(FMT_ASIO_STOPPED, why = why)
    }
}

pub unsafe fn driver_notification(window: HWND, message: u32, generation: usize) {
    // A modal driver panel may pump messages while the model is borrowed or
    // the stream is changing. Leave the flags pending for the normal timer then.
    let needs_reset = STATE.with(|state| {
        let Ok(state) = state.try_borrow_mut() else {
            return false;
        };
        let Some(mixer) = state.as_ref() else {
            return false;
        };
        let Some(live) = &mixer.live else {
            return false;
        };
        if mixer.switching || !live.started {
            return false;
        }
        let stream = live.stream();
        match message {
            Standalone::RESET_MESSAGE => stream.reset_pending(window, generation),
            Standalone::LATENCY_MESSAGE => {
                stream.handle_latency_message(window, generation);
                false
            }
            _ => false,
        }
    });
    if needs_reset {
        tick(window, TIMER);
    }
}

// Drop the App borrow before reopening or stopping a driver. Both operations
// can pump messages and call back into the window.
enum StreamFailure {
    Restart {
        reason: ResetReason,
        driver_change_pending: bool,
    },
    Stop {
        reason: Option<ResetReason>,
        wdm: bool,
        recording: bool,
    },
}

fn poll_stream(mixer: &mut App) -> Option<StreamFailure> {
    let live = mixer.live.as_mut()?;
    if !live.tick(&mixer.profile) {
        let reason = live.activity.reset_reason;
        if let Some(reason) = reason.filter(|_| live.can_recover()) {
            return Some(StreamFailure::Restart {
                reason,
                driver_change_pending: live.requested_driver().is_some(),
            });
        }
        return Some(StreamFailure::Stop {
            reason,
            wdm: live.wdm,
            recording: live.jobs[RECORDING_JOB].is_some(),
        });
    }
    if !mixer.switching {
        live.retry_windows(&mixer.windows, Instant::now());
    }
    // Persist the replacement only once the DAW has returned an audio block.
    if live.awaiting_return && live.activity.daw_progress.is_some_and(|(_, done)| done > 0) {
        live.awaiting_return = false;
        daw::saved(mixer);
    }
    None
}

fn reset_message(reason: Option<ResetReason>) -> &'static str {
    match reason {
        Some(ResetReason::Stalled) => asio_link_host::tr!(NO_ASIO_BLOCKS_REASON),
        Some(ResetReason::Wdm) => asio_link_host::tr!(ASIOVADPRO_DISCONNECTED),
        Some(ResetReason::Clock) => asio_link_host::tr!(CLOCK_DISCONTINUITY),
        Some(ResetReason::Rate) => asio_link_host::tr!(SAMPLE_RATE_CHANGED),
        Some(ResetReason::Buffer) => asio_link_host::tr!(BUFFER_SIZE_CHANGED),
        Some(ResetReason::Driver) => asio_link_host::tr!(DRIVER_REQUESTED_A_RESET),
        None => asio_link_host::tr!(ASIO_POLLING_FAILED),
    }
}

pub unsafe fn tick(window: HWND, id: usize) {
    if id == meters::TIMER {
        meters::frame(window);
        return;
    }
    if id != TIMER {
        return;
    }
    app(devices::poll_warm);
    if app(|mixer| {
        mixer
            .live
            .as_ref()
            .and_then(|live| live.jobs[RECORDING_JOB].as_ref())
            .is_some_and(|job| job.status() == MEDIA_JOB_FAILED)
    }) {
        if let Err(error) = devices::control(|live| devices::stop_record(window, live)) {
            app(|mixer| mixer.note = format!("FLAC · {error}"));
        }
    }
    if let Some(result) = app(|mixer| mixer.live.as_mut()?.poll_driver()) {
        match result {
            Ok(id) => reopen(window, asio_link_host::tr!(DRIVER_CHANGE), Some(id)),
            Err(message) => app(|mixer| {
                mixer.note = message.into();
                if let Some(live) = mixer.live.as_mut() {
                    live.driver_error = Some(message.into());
                }
            }),
        }
        tool::driver_finished();
        refresh_state(window);
        return;
    }
    if negotiate(window, |preset, wdm, settings| {
        open(window, preset, "ASIO", wdm, settings)
    }) {
        refresh_state(window);
        return;
    }
    match app(poll_stream) {
        Some(StreamFailure::Restart {
            reason,
            driver_change_pending,
        }) => {
            reopen(window, reset_message(Some(reason)), None);
            if driver_change_pending {
                tool::driver_finished();
            }
        }
        Some(StreamFailure::Stop {
            reason,
            wdm,
            recording,
        }) => {
            let why = reset_message(reason);
            stop(window);
            app(|mixer| {
                mixer.failed_stream = Some(wdm);
                mixer.note = stopped_message(why, recording);
            });
        }
        None => wdm_format::service(),
    }
    refresh_state(window);
}

unsafe fn refresh_state(window: HWND) {
    // Rollback can fail and cancel the service timer. No later tick is
    // guaranteed to update the tray icon or clear the previous meters.
    tray::set_running(
        window,
        app(|mixer| {
            mixer
                .live
                .as_ref()
                .is_some_and(|live| live.started && live.waiting().is_none())
        }),
    );
    if sync_timer(window) {
        refresh::service(window);
    }
}

#[cfg(test)]
#[test]
#[ignore = "uses the isolated ASIO owner and a mock DAW"]
fn format_change_tracks_the_settings_used_to_open_the_driver() {
    use asio_link_host::{invite::Invite, multi::Remote};
    use std::thread;
    let mut mixer = App::new();
    unsafe { daw::load(&mut mixer, std::process::id()).unwrap() };
    mixer.prefs = tool::Prefs::default();
    mixer.driver = Some(DriverId::new().unwrap());
    mixer.channels = 32;
    mixer.profile = daw::direct(32).main;
    mixer.windows = startup::invalid_windows_selection();
    let mut live = Live::prepared_probe(mixer.profile.clone());
    live.awaiting_return = true; // do not persist a test session
    live.confirm_start(&mixer, false).unwrap();
    assert!(live.primary.is_some() && live.warnings.windows.is_some());
    mixer.live = Some(live);
    mixer.prefs.strict = true;
    mixer.prefs.allow32 = true;
    STATE.with(|state| *state.borrow_mut() = Some(mixer));
    let window = unsafe { create_window().unwrap() };
    let paused_daw = || {
        let invite = Invite::daw().unwrap();
        let mut remote = Remote::reserve(
            invite.key,
            invite.channels as usize,
            invite.frames as usize,
            invite.rate,
            &invite.profile.main,
        )
        .unwrap();
        remote.pause();
        remote
    };
    let remote = paused_daw();
    let request = thread::spawn(move || remote.request_change(44100, 256));
    let start = Instant::now();
    let mut attempted = vec![];
    let mut prepare = |preset: Preset, wdm: startup::WdmStart, settings: tool::Prefs| {
        attempted.push((settings.hz, settings.frames));
        assert!(matches!(wdm, startup::WdmStart::Resume(_)) && settings.strict && settings.allow32);
        // The new rate is unavailable, so the same device must reopen at 48 kHz.
        if settings.hz == 44100 {
            return Err("unsupported rate".to_string());
        }
        let mut live = Live::prepared_probe(preset.profile);
        live.initial_flags = settings.flags();
        Ok(live)
    };
    while !unsafe { negotiate(window, &mut prepare) } {
        assert!(start.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(1));
    }
    assert!(request.join().unwrap());
    assert_eq!(attempted, [(44100, 256), (48000, 256)]);
    app(|mixer| {
        let live = mixer.live.as_ref().unwrap();
        assert!(live.started && live.awaiting_return);
        assert!(live.primary.is_some() && live.warnings.windows.is_some());
        assert_eq!(live.initial_flags, mixer.prefs.flags());
    });
    // The DAW can ask for a different format between selecting another
    // device in the menu and the next service timer that sends the choice.
    let remote = paused_daw();
    let target = DriverId::new().unwrap();
    app(|mixer| mixer.live.as_mut().unwrap().select_driver(target).unwrap());
    let request = thread::spawn(move || (remote.request_change(44100, 256), remote));
    while !request.is_finished() {
        assert!(!unsafe { negotiate(window, |_, _, _| panic!("pending driver choice lost")) });
        thread::sleep(Duration::from_millis(1));
    }
    let (accepted, remote) = request.join().unwrap();
    assert!(!accepted);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert_eq!(live.requested_driver(), Some(target));
        assert!(live.poll_driver().is_none());
    });
    assert_eq!(remote.take_notices(), asio_link_host::multi::DRIVER_NOTICE);
    drop(remote);
    unsafe {
        stop(window);
        DestroyWindow(window).unwrap();
    }
    STATE.with(|state| *state.borrow_mut() = None);
}
