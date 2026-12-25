use super::*;
// Recreate buffers on the controlling thread only. Hold the old DAW callback
// until the next invitation is published, even when hardware callbacks stop.
// Keep WASAPI streams alive across the restart.
pub(super) unsafe fn reopen(win: HWND, why: &str, target: Option<DriverId>) {
    meters::stop(win);
    let _ = KillTimer(Some(win), TIMER);
    let (mut old, profile, id, channels) = app(|a| {
        a.switching = true;
        (detach(a).unwrap(), a.profile.clone(), a.driver, a.channels)
    });
    let mut warnings = Vec::new();
    let recording = old.jobs[0].is_some();
    let network = MediaRecovery::stop(win, &mut old, target.is_some(), &mut warnings);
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
        mut previous,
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
                let driver =
                    driver.ok_or_else(|| asio_link_host::tr!(NO_DRIVER_SELECTED).to_owned())?;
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
        app(|a| next.confirm_start(a, false))?;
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
        _ => Err(asio_link_host::tr!(NO_DRIVER_SELECTED).into()),
    };
    match result {
        Ok(mut next) => {
            next.loop_profile = loop_profile;
            next.wave = wave;
            network.resume(&mut next, secondary_profile, &mut warnings);
            next.restore_clients(clients, deferred.as_ref(), &mut warnings);
            if recording {
                warnings.insert(
                    0,
                    asio_link_host::local_format!(FMT_RECORDING_STOPPED, why = why),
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
                next.driver_error =
                    Some(asio_link_host::tr!(DRIVER_CHANGE_FAILED_PREVIOUS_DRIVER_RESTORED).into());
            }
            next.warm = warm;
            next.recovered = !daw_restart;
            next.awaiting_return = switched || awaiting_return;
            if let Some(old) = deferred.as_mut() {
                if target.is_some() {
                    old.release_primary();
                } else if let Some(prior) = previous.as_mut() {
                    old.retain_active_primary(prior);
                }
                old.replacement(next.stream().rate() as u32, next.stream().frames() as u32);
            }
            if daw_restart && target.is_none() {
                next.previous = deferred.take();
            }
            app(|a| {
                a.failed_stream = None;
                a.live = Some(next);
                a.finish_switch();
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
            devices::stop_outputs(win, warm, None);
            app(|a| {
                a.switching = false;
                poll::failed_reopen(a, wdm);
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

// A failed endpoint may be retried only if its disconnect coincided with
// this hardware reset. Retain the approved address, never a new profile value.
struct MediaRecovery {
    endpoints: [Option<Network>; 4],
}

impl MediaRecovery {
    unsafe fn stop(win: HWND, live: &mut Live, manual: bool, warnings: &mut Vec<String>) -> Self {
        let mut network = live.network;
        // A format reset takes precedence over a stall in the host report.
        // TCP can already have timed out before the watchdog fires. Require at
        // least one missed service interval to distinguish a running device
        // from a pause, and never retry failed jobs on a manual driver switch.
        let interrupted_since = match (manual, live.activity.reset_reason) {
            (false, Some(ResetReason::Stalled)) => Some(live.last_hardware),
            (false, Some(ResetReason::Buffer | ResetReason::Rate | ResetReason::Driver))
                if live.expecting_blocks() =>
            {
                Some(live.last_hardware + Duration::from_millis(SERVICE_INTERVAL_MS.into()))
            }
            _ => None,
        };
        // Snapshot both directions before closing either end of a local pair.
        let mut interrupted = [false; 4];
        for (i, spec) in network.iter_mut().enumerate() {
            let slot = i + 1;
            match &live.jobs[slot] {
                Some(job) if job.status() != 3 => {}
                Some(job)
                    if spec.is_some()
                        && interrupted_since.is_some_and(|since| job.disconnected_since(since)) =>
                {
                    interrupted[i] = true;
                }
                _ => *spec = None,
            }
        }
        if let Err(e) = devices::stop_record(win, live) {
            warnings.push(e);
        }
        for (i, retry) in interrupted.into_iter().enumerate() {
            if let Err(e) = devices::finish(live, i + 1) {
                if !retry {
                    warnings.push(e);
                }
            }
        }
        Self { endpoints: network }
    }

    fn resume(
        self,
        next: &mut Live,
        secondary_profile: Option<Profile>,
        warnings: &mut Vec<String>,
    ) {
        if let Some(p) =
            secondary_profile.filter(|_| self.endpoints[2..].iter().any(Option::is_some))
        {
            match next.stream().secondary(Some(&p)) {
                Ok(()) => next.secondary_profile = Some(p),
                Err(e) => warnings.push(format!("NETWORK 2 · {e:?}")),
            }
        }
        // Bind both listeners before connecting local senders.
        for i in [0, 2, 1, 3] {
            if let Some(spec) = self.endpoints[i] {
                if let Err(e) = next.start_network(i >= 2, spec) {
                    warnings.push(format!("NETWORK {} · {e}", i / 2 + 1));
                }
            }
        }
    }
}

impl Live {
    fn restore_clients(
        &mut self,
        clients: Vec<asio_link_host::invite::Ticket>,
        deferred: Option<&asio_link_host::DawReset>,
        warnings: &mut Vec<String>,
    ) {
        for ticket in clients {
            let input = deferred.is_some_and(|old| old.to_input(ticket.key));
            if let Some((exe, data)) = ticket.into_client() {
                let result = asio_link_core::oas::Document::parse(data)
                    .map_err(str::to_owned)
                    .and_then(|profile| self.invite_client(&exe, profile, input));
                if let Err(e) = result {
                    warnings.push(e);
                }
            }
        }
    }
}
