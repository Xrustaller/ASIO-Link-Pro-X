use super::*;
#[inline(never)]
unsafe fn negotiate(
    win: HWND,
    mut prepare: impl FnMut(Preset, bool, tool::Prefs) -> Result<Live, String>,
) -> bool {
    let request = app(|a| {
        if a.switching || a.daw.is_none() {
            return None;
        }
        let l = a.live.as_ref()?;
        let key = l.primary.as_ref()?.key;
        // A pending device selection belongs to this Live. Accepting a
        // concurrent format change would drop it before the DAW was notified.
        let allowed = l.started
            && l.requested_driver().is_none()
            && !l.looping
            && l.jobs.iter().all(Option::is_none)
            && !l.tone
            && !l.through
            && l.wave.is_none()
            && l.clients.is_empty()
            && !l.rejected
            && !l.pending
            && a.driver.is_some();
        let change = l.stream().change_request(key, allowed)?;
        let prior = (l.stream().rate() as u32, l.stream().frames());
        let wdm = l.wdm;
        let id = a.driver?;
        a.switching = true;
        Some((
            Box::new(detach(a).unwrap()),
            change,
            prior,
            wdm,
            id,
            a.channels,
            a.prefs.clone(),
        ))
    });
    let Some((mut old, wanted, prior, wdm, id, channels, prefs)) = request else {
        return false;
    };
    let awaiting_return = old.awaiting_return;
    let mut warm = std::mem::take(&mut old.warm);
    drop(old);
    let mut build = |(hz, frames)| -> Result<Box<Live>, String> {
        let mut settings = prefs.clone();
        settings.hz = hz;
        settings.frames = frames;
        let profile = app(|a| a.profile.clone());
        let mut l = prepare(
            Preset {
                id,
                channels,
                profile,
            },
            wdm,
            settings,
        )?;
        if l.stream().rate() != hz as f64 || l.stream().frames() != frames {
            return Err(asio_link_host::tr!(ASIO_FORMAT_UNAVAILABLE).into());
        }
        // The reopened device has applied the current WDM flags, including
        // when only the old rate and buffer size could be restored.
        l.awaiting_return = awaiting_return;
        app(|a| l.confirm_start(a, true))?;
        Ok(Box::new(l))
    };
    let next = build(wanted).or_else(|_| build(prior));
    let running = next.is_ok();
    app(|a| match next {
        Ok(mut l) => {
            l.warm = std::mem::take(&mut warm);
            a.live = Some(*l);
            a.finish_switch();
        }
        Err(e) => {
            a.switching = false;
            failed_reopen(a, wdm);
            a.note = e;
        }
    });
    if !running {
        devices::stop_outputs(win, warm, None);
        let _ = KillTimer(Some(win), TIMER);
        daw::needs_setup(win);
    }
    true
}
pub(super) fn failed_reopen(a: &mut App, wdm: bool) {
    // Auxiliary racks are read-only previews only while audio is live.
    // A failed rollback must leave the same editable state as Stop.
    a.preview = None;
    a.sync_tabs();
    a.failed_stream = Some(wdm);
    a.measure();
}
pub(super) fn stopped_message(why: &str, recording: bool) -> String {
    if recording {
        asio_link_host::local_format!(FMT_ASIO_AND_RECORDING_STOPPED, why = why)
    } else {
        asio_link_host::local_format!(FMT_ASIO_STOPPED, why = why)
    }
}

pub unsafe fn driver_reset(win: HWND, generation: usize) {
    // A modal driver panel may pump messages while the model is borrowed or
    // the stream is changing. Leave RESET pending for the normal timer then.
    let ready = STATE.with(|state| {
        let Ok(state) = state.try_borrow_mut() else {
            return false;
        };
        state
            .as_ref()
            .filter(|a| !a.switching)
            .and_then(|a| a.live.as_ref())
            .is_some_and(|l| l.started && l.stream().reset_pending(win, generation))
    });
    if ready {
        tick(win, TIMER);
    }
}

pub unsafe fn tick(win: HWND, id: usize) {
    if id == meters::TIMER {
        meters::frame(win);
        return;
    }
    if id != TIMER {
        return;
    }
    app(devices::poll_warm);
    if app(|a| {
        a.live
            .as_ref()
            .and_then(|l| l.jobs[0].as_ref())
            .is_some_and(|job| job.status() == 3)
    }) {
        if let Err(e) = devices::control(|l| devices::stop_record(win, l)) {
            app(|a| a.note = format!("FLAC · {e}"));
        }
    }
    if let Some(result) = app(|a| a.live.as_mut()?.poll_driver()) {
        match result {
            Ok(id) => reopen(win, asio_link_host::tr!(DRIVER_CHANGE), Some(id)),
            Err(msg) => app(|a| {
                a.note = msg.into();
                if let Some(l) = a.live.as_mut() {
                    l.driver_error = Some(msg.into());
                }
            }),
        }
        tool::driver_finished();
        refresh_state(win);
        return;
    }
    if negotiate(win, |preset, wdm, settings| {
        open(win, preset, "ASIO", wdm, true, settings)
    }) {
        refresh_state(win);
        return;
    }
    let event = app(|a| {
        let live = a.live.as_mut()?;
        if live.tick(&a.profile) {
            if !a.switching {
                live.retry_windows(&a.windows, Instant::now());
            }
            // Opening hardware and publishing an invitation do not prove
            // that the DAW accepted the new format and returned audio.
            if live.awaiting_return && live.activity.daw_progress.is_some_and(|(_, done)| done > 0)
            {
                live.awaiting_return = false;
                daw::saved(a);
            }
            return None;
        }
        let reason = live.activity.reset_reason;
        Some((
            reason,
            reason.is_some() && live.can_recover(),
            live.wdm,
            live.jobs[0].is_some(),
        ))
    });
    if let Some((reason, retry, wdm, recording)) = event {
        let why = match reason {
            Some(ResetReason::Stalled) => asio_link_host::tr!(NO_ASIO_BLOCKS_REASON),
            Some(ResetReason::Wdm) => {
                asio_link_host::tr!(ASIOVADPRO_DISCONNECTED)
            }
            Some(ResetReason::Clock) => {
                asio_link_host::tr!(CLOCK_DISCONTINUITY)
            }
            Some(ResetReason::Rate) => {
                asio_link_host::tr!(SAMPLE_RATE_CHANGED)
            }
            Some(ResetReason::Buffer) => {
                asio_link_host::tr!(BUFFER_SIZE_CHANGED)
            }
            Some(ResetReason::Driver) => {
                asio_link_host::tr!(DRIVER_REQUESTED_A_RESET)
            }
            None => asio_link_host::tr!(ASIO_POLLING_FAILED),
        };
        if retry {
            let interrupted = app(|a| {
                a.live
                    .as_ref()
                    .is_some_and(|l| l.requested_driver().is_some())
            });
            reopen(win, why, None);
            if interrupted {
                tool::driver_finished();
            }
        } else {
            stop(win);
            app(|a| {
                a.failed_stream = Some(wdm);
                a.note = stopped_message(why, recording);
            });
        }
    }
    refresh_state(win);
}

unsafe fn refresh_state(win: HWND) {
    // Rollback can fail and cancel the service timer. No later tick is
    // guaranteed to update the tray icon or clear the previous meters.
    tray::set_running(
        win,
        app(|a| {
            a.live
                .as_ref()
                .is_some_and(|l| l.started && l.waiting().is_none())
        }),
    );
    if sync_timer(win) {
        refresh::service(win);
    }
}

#[cfg(test)]
#[test]
#[ignore = "uses the isolated ASIO owner and a mock DAW"]
fn format_change_tracks_the_settings_used_to_open_the_driver() {
    use asio_link_host::{invite::Invite, multi::Remote};
    use std::thread;
    let mut a = App::new();
    unsafe { daw::load(&mut a, std::process::id()).unwrap() };
    a.prefs = tool::Prefs::default();
    a.driver = Some(DriverId::new().unwrap());
    a.channels = 32;
    a.profile = daw::direct(32).main;
    a.windows = startup::invalid_windows_selection();
    let mut l = Live::prepared_probe(a.profile.clone());
    l.awaiting_return = true; // do not persist a test session
    l.confirm_start(&a, false).unwrap();
    assert!(l.primary.is_some() && l.warnings.windows.is_some());
    a.live = Some(l);
    a.prefs.strict = true;
    a.prefs.allow32 = true;
    STATE.with(|state| *state.borrow_mut() = Some(a));
    let win = unsafe { create_window().unwrap() };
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
    let mut prepare = |preset: Preset, wdm: bool, settings: tool::Prefs| {
        attempted.push((settings.hz, settings.frames));
        assert!(wdm && settings.strict && settings.allow32);
        // The new rate is unavailable, so the same device must reopen at 48 kHz.
        if settings.hz == 44100 {
            return Err("unsupported rate".to_string());
        }
        let mut l = Live::prepared_probe(preset.profile);
        l.initial_flags = settings.flags();
        Ok(l)
    };
    while !unsafe { negotiate(win, &mut prepare) } {
        assert!(start.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(1));
    }
    assert!(request.join().unwrap());
    assert_eq!(attempted, [(44100, 256), (48000, 256)]);
    app(|a| {
        let l = a.live.as_ref().unwrap();
        assert!(l.started && l.awaiting_return);
        assert!(l.primary.is_some() && l.warnings.windows.is_some());
        assert_eq!(l.initial_flags, a.prefs.flags());
    });
    // The DAW can ask for a different format between selecting another
    // device in the menu and the next service timer that sends the choice.
    let remote = paused_daw();
    let target = DriverId::new().unwrap();
    app(|a| a.live.as_mut().unwrap().select_driver(target).unwrap());
    let request = thread::spawn(move || (remote.request_change(44100, 256), remote));
    while !request.is_finished() {
        assert!(!unsafe { negotiate(win, |_, _, _| panic!("pending driver choice lost")) });
        thread::sleep(Duration::from_millis(1));
    }
    let (accepted, remote) = request.join().unwrap();
    assert!(!accepted);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert_eq!(l.requested_driver(), Some(target));
        assert!(l.poll_driver().is_none());
    });
    assert_eq!(remote.take_notices(), asio_link_host::multi::DRIVER_NOTICE);
    drop(remote);
    unsafe {
        stop(win);
        DestroyWindow(win).unwrap();
    }
    STATE.with(|state| *state.borrow_mut() = None);
}
