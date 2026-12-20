use super::*;
// Recreate buffers on the controlling thread only. Hold the old DAW callback
// until the next invitation is published, even when hardware callbacks stop.
// Keep WASAPI streams alive. Only resume already enabled network endpoints,
// using the approved address rather than re-reading potentially edited profiles.
pub(super) unsafe fn reopen(win: HWND, why: &str, target: Option<DriverId>) {
    meters::stop(win);
    let _ = KillTimer(Some(win), TIMER);
    let (mut old, profile, id, channels) = app(|a| {
        a.switching = true;
        (
            a.live.take().unwrap(),
            a.profile.clone(),
            a.driver,
            a.channels,
        )
    });
    let mut warnings = Vec::new();
    let recording = old.jobs[0].is_some();
    let mut network = old.network;
    // TCP reads can time out before the ASIO watchdog fires. Resume only
    // endpoints that were still connected when the audio blocks stopped.
    let stalled = old.activity.reset_reason == Some(ResetReason::Stalled);
    // Snapshot both directions before closing either end of a local pair.
    let mut interrupted = [false; 5];
    for (i, spec) in network.iter_mut().enumerate() {
        let slot = i + 1;
        match &old.jobs[slot] {
            Some(job) if job.status() != 3 => {}
            Some(job) if stalled && spec.is_some() && job.disconnected_since(old.last_hardware) => {
                interrupted[slot] = true;
            }
            _ => *spec = None,
        }
    }
    if let Err(e) = devices::stop_record(win, &mut old) {
        warnings.push(e);
    }
    for (i, retry) in interrupted.into_iter().enumerate().skip(1) {
        if let Err(e) = devices::finish(&mut old, i) {
            if !retry {
                warnings.push(e);
            }
        }
    }
    let Live {
        clients,
        secondary_profile,
        loop_profile,
        tone,
        through,
        wave,
        restarts,
        warm,
        owner,
        wdm,
        policy,
        primary,
        #[cfg(test)]
        mock_open,
        awaiting_return,
        mut deferred,
        ..
    } = old;
    let daw_restart = primary.is_some();
    drop(primary); // release the per-process invitation path before republishing
    let prior = match &owner {
        Owner::Device(device) => Some((device.rate() as u32, device.frames())),
        #[cfg(test)]
        Owner::Mock(_) => None,
    };
    let mut owner: Option<Owner> = match owner {
        Owner::Device(device) => {
            drop(device);
            None
        }
        #[cfg(test)]
        mock @ Owner::Mock(_) => Some(mock),
    };
    drop(policy);
    let mut build = |driver: Option<DriverId>, rollback: bool| -> Result<Live, String> {
        let copy = profile.clone();
        let mut next = match owner.take() {
            #[cfg(test)]
            Some(Owner::Mock(mut probe)) => {
                if mock_open.is_some_and(|open| !open(&mut probe))
                    || (target.is_some() && driver == Some(DriverId::zeroed()))
                {
                    owner = Some(Owner::Mock(probe));
                    return Err("Mock driver unavailable".into());
                }
                Live::new(
                    Owner::Mock(Box::new(probe.reopen(copy).map_err(|e| format!("{e:?}"))?)),
                    wdm,
                )
            }
            device => {
                drop(device);
                let driver = driver.ok_or_else(|| {
                    asio_link_host::tr!("Не выбран драйвер", "No driver selected").to_owned()
                })?;
                let (name, mut prefs) = app(|a| {
                    (
                        a.drivers
                            .iter()
                            .find(|d| d.id == driver)
                            .map_or_else(|| "ASIO".into(), |d| d.name.clone()),
                        a.prefs.clone(),
                    )
                });
                if let Some((hz, frames)) = prior.filter(|_| rollback) {
                    prefs.hz = hz;
                    prefs.frames = frames;
                }
                open(
                    win,
                    Preset {
                        id: driver,
                        channels,
                        profile: copy,
                    },
                    &name,
                    wdm,
                    true,
                    prefs,
                )?
            }
        };
        if let Some(p) = loop_profile.as_ref() {
            next.stream()
                .looper(Some(p))
                .map_err(|e| format!("{e:?}"))?;
            next.looping = true;
        }
        if tone || through {
            next.stream()
                .test_signal(tone, through)
                .map_err(|e| format!("{e:?}"))?;
            next.tone = tone;
            next.through = through;
        }
        if daw_restart {
            app(|a| daw::publish(a, &mut next, false))?;
        }
        Ok(next)
    };
    let mut switched = false;
    let result = match (target, id) {
        (Some(requested), Some(previous)) => match build(Some(requested), false) {
            Ok(next) => {
                switched = true;
                Ok(next)
            }
            Err(e) => {
                warnings.push(e.clone());
                build(Some(previous), true).map_err(|err| format!("{e} · {err}"))
            }
        },
        (None, previous) => build(previous, false),
        _ => Err(asio_link_host::tr!("Не выбран драйвер", "No driver selected").into()),
    };
    let result = result.map(|mut next| {
        next.loop_profile = loop_profile;
        next.wave = wave;
        if let Some(p) = secondary_profile.filter(|_| network[2..].iter().any(Option::is_some)) {
            match next.stream().secondary(Some(&p)) {
                Ok(()) => next.secondary_profile = Some(p),
                Err(e) => warnings.push(format!("NETWORK 2 · {e:?}")),
            }
        }
        // Bind both listeners before connecting local senders.
        for i in [0, 2, 1, 3] {
            if let Some(spec) = network[i] {
                if let Err(e) = next.start_network(i >= 2, spec) {
                    warnings.push(format!("NETWORK {} · {e}", i / 2 + 1));
                }
            }
        }
        for ticket in clients {
            let input = deferred
                .as_ref()
                .is_some_and(|old| old.to_input(ticket.key));
            if let Some((exe, data)) = ticket.into_client() {
                if let Err(e) = reinvite(&mut next, &exe, data, input) {
                    warnings.push(e);
                }
            }
        }
        next
    });
    match result {
        Ok(mut next) => {
            if recording {
                warnings.insert(
                    0,
                    asio_link_host::local_format!(
                        "Запись остановлена · {why}",
                        "Recording stopped · {why}"
                    ),
                );
            }
            let now = Instant::now();
            next.restarted_at = Some(now);
            // Manual driver selection is not an automatic recovery attempt.
            next.restarts.attempts = if target.is_none() {
                restarts.attempts.saturating_add(1)
            } else {
                restarts.attempts
            };
            if target.is_some() && !switched {
                next.driver_error = Some(
                    asio_link_host::tr!(
                        "Не удалось сменить драйвер. Восстановлен предыдущий.",
                        "Driver change failed. Previous driver restored."
                    )
                    .into(),
                );
            }
            next.warm = warm;
            next.recovered = !daw_restart;
            next.awaiting_return = switched || awaiting_return;
            if let Some(old) = deferred.as_mut() {
                if target.is_some() {
                    old.release_primary();
                }
                old.replacement(next.stream().rate() as u32, next.stream().frames() as u32);
            }
            if daw_restart && target.is_none() {
                next.previous = deferred.take();
            }
            app(|a| {
                a.failed_stream = None;
                a.live = Some(next);
                a.switching = false;
                a.note = warnings.join(" · ");
                if switched {
                    a.driver = target;
                }
            });
        }
        Err(e) => {
            let _ = KillTimer(Some(win), TIMER);
            if daw_restart {
                daw::needs_setup(win);
            }
            drop(warm);
            app(|a| {
                a.switching = false;
                a.failed_stream = Some(wdm);
                a.measure();
                a.note = format!("{}. {e}", stopped_message(why, recording));
                if recording && !warnings.is_empty() {
                    a.note.push_str(" · ");
                    a.note.push_str(&warnings.join(" · "));
                }
            });
        }
    }
    drop(deferred);
}

fn reinvite(
    next: &mut Live,
    exe: &std::path::Path,
    data: Vec<u8>,
    input: bool,
) -> Result<(), String> {
    let s = next.stream();
    let profile = asio_link_core::oas::Document::parse(data).map_err(str::to_owned)?;
    let key = s.add_realtime_peer().map_err(|e| format!("{e:?}"))?;
    let result = (|| {
        if input {
            s.peer_input(key, Some(true))
                .map_err(|e| format!("{e:?}"))?;
        }
        asio_link_host::invite::Invite {
            key,
            rate: s.rate(),
            frames: s.frames() as u32,
            channels: s.width() as u32,
            profile,
        }
        .publish(exe)
        .map_err(|e| e.to_string())
    })();
    match result {
        Ok(t) => {
            next.clients.push(t);
            Ok(())
        }
        Err(e) => {
            let _ = s.remove_peer(key);
            Err(e)
        }
    }
}
