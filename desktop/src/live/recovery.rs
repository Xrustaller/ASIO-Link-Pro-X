use super::*;
// Recreate buffers on the controlling thread only. Hold the old DAW callback
// until the next invitation is published, even when hardware callbacks stop.
// Keep the warm-up streams alive while the device and its routes are rebuilt.
pub(super) unsafe fn reopen(window: HWND, why: &str, target: Option<DriverId>) {
    meters::stop(window);
    let _ = KillTimer(Some(window), TIMER);
    let (mut old, profile, id, channels) = app(|mixer| {
        mixer.switching = true;
        (
            detach(mixer).unwrap(),
            mixer.profile.clone(),
            mixer.driver,
            mixer.channels,
        )
    });
    let mut warnings = Vec::new();
    let recording = old.jobs[RECORDING_JOB].is_some();
    let wdm_start = startup::WdmStart::for_restart(&old);
    let network = MediaRecovery::stop(window, &mut old, target.is_some(), &mut warnings);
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
        mut deferred_reset,
        mut previous_reset,
        ..
    } = old;
    let daw_restart = primary.is_some();
    drop(primary); // release the per-process invitation path before republishing
    let previous_format = match &owner {
        StreamOwner::Device(device) => Some((device.rate() as u32, device.frames())),
        #[cfg(test)]
        StreamOwner::Mock(_) => None,
    };
    let mut owner: Option<StreamOwner> = match owner {
        StreamOwner::Device(device) => {
            drop(device);
            None
        }
        #[cfg(test)]
        mock @ StreamOwner::Mock(_) => Some(mock),
    };
    drop(policy);
    let mut open_driver = |driver: Option<DriverId>, rollback: bool| -> Result<Live, String> {
        let profile_copy = profile.clone();
        let mut next = match owner.take() {
            #[cfg(test)]
            Some(StreamOwner::Mock(mut probe)) => {
                if mock_open.is_some_and(|open| !open(&mut probe))
                    || (target.is_some() && driver == Some(DriverId::zeroed()))
                {
                    owner = Some(StreamOwner::Mock(probe));
                    return Err("Mock driver unavailable".into());
                }
                Live::new(
                    StreamOwner::Mock(Box::new(
                        probe
                            .reopen(profile_copy)
                            .map_err(|error| format!("{error:?}"))?,
                    )),
                    wdm,
                )
            }
            device => {
                drop(device);
                let driver =
                    driver.ok_or_else(|| asio_link_host::tr!(NO_DRIVER_SELECTED).to_owned())?;
                let (name, mut prefs) = app(|mixer| {
                    (
                        mixer
                            .drivers
                            .iter()
                            .find(|driver_entry| driver_entry.id == driver)
                            .map_or_else(
                                || "ASIO".into(),
                                |driver_entry| driver_entry.name.clone(),
                            ),
                        mixer.prefs.clone(),
                    )
                });
                if let Some((hz, frames)) = previous_format.filter(|_| rollback) {
                    prefs.hz = hz;
                    prefs.frames = frames;
                }
                open(
                    window,
                    Preset {
                        id: driver,
                        channels,
                        profile: profile_copy,
                    },
                    &name,
                    wdm_start.clone(),
                    prefs,
                )?
            }
        };
        if let Some(looper_profile) = loop_profile.as_ref() {
            next.stream()
                .looper(Some(looper_profile))
                .map_err(|error| format!("{error:?}"))?;
            next.looping = true;
        }
        if tone || through {
            next.stream()
                .test_signal(tone, through)
                .map_err(|error| format!("{error:?}"))?;
            next.tone = tone;
            next.through = through;
        }
        app(|mixer| next.confirm_start(mixer, false))?;
        Ok(next)
    };
    let mut switched = false;
    let result = match (target, id) {
        (Some(requested), Some(previous)) => match open_driver(Some(requested), false) {
            Ok(next) => {
                switched = true;
                Ok(next)
            }
            Err(error) => {
                warnings.push(error.clone());
                open_driver(Some(previous), true).map_err(|err| format!("{error} · {err}"))
            }
        },
        (None, previous) => open_driver(previous, false),
        _ => Err(asio_link_host::tr!(NO_DRIVER_SELECTED).into()),
    };
    match result {
        Ok(mut next) => {
            next.loop_profile = loop_profile;
            next.wave = wave;
            network.resume(&mut next, secondary_profile, &mut warnings);
            next.restore_clients(clients, deferred_reset.as_ref(), &mut warnings);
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
            if let Some(reset) = deferred_reset.as_mut() {
                if target.is_some() {
                    reset.release_primary();
                } else if let Some(prior_reset) = previous_reset.as_mut() {
                    reset.retain_active_primary(prior_reset);
                }
                reset.replacement(next.stream().rate() as u32, next.stream().frames() as u32);
            }
            if daw_restart && target.is_none() {
                next.previous_reset = deferred_reset.take();
            }
            app(|mixer| {
                mixer.failed_stream = None;
                mixer.live = Some(next);
                mixer.finish_switch();
                mixer.note = warnings.join(" · ");
                if switched {
                    mixer.driver = target;
                }
            });
        }
        Err(error) => {
            let _ = KillTimer(Some(window), TIMER);
            if daw_restart {
                daw::needs_setup(window);
            }
            devices::stop_outputs(window, warm, None);
            app(|mixer| {
                mixer.switching = false;
                poll::failed_reopen(mixer, wdm);
                mixer.note = format!("{}. {error}", stopped_message(why, recording));
                if recording && !warnings.is_empty() {
                    mixer.note.push_str(" · ");
                    mixer.note.push_str(&warnings.join(" · "));
                }
            });
        }
    }
    drop(deferred_reset);
}

// A failed endpoint may be retried only if its disconnect coincided with
// this hardware reset. Retain the approved address, never a new profile value.
struct MediaRecovery {
    endpoints: [Option<Network>; 4],
}

impl MediaRecovery {
    unsafe fn stop(
        window: HWND,
        live: &mut Live,
        manual: bool,
        warnings: &mut Vec<String>,
    ) -> Self {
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
        for (endpoint_index, configuration) in network.iter_mut().enumerate() {
            let slot = NETWORK_IN_JOB + endpoint_index;
            match &live.jobs[slot] {
                Some(job) if job.status() != MEDIA_JOB_FAILED => {}
                Some(job)
                    if configuration.is_some()
                        && interrupted_since.is_some_and(|since| job.disconnected_since(since)) =>
                {
                    interrupted[endpoint_index] = true;
                }
                _ => *configuration = None,
            }
        }
        if let Err(error) = devices::stop_record(window, live) {
            warnings.push(error);
        }
        for (endpoint_index, retry) in interrupted.into_iter().enumerate() {
            if let Err(error) = devices::finish(live, NETWORK_IN_JOB + endpoint_index) {
                if !retry {
                    warnings.push(error);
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
        if let Some(profile) = secondary_profile.filter(|_| {
            self.endpoints[NETWORK_DIRECTIONS..]
                .iter()
                .any(Option::is_some)
        }) {
            match next.stream().secondary(Some(&profile)) {
                Ok(()) => next.secondary_profile = Some(profile),
                Err(error) => warnings.push(format!("NETWORK 2 · {error:?}")),
            }
        }
        // Bind both listeners before connecting local senders.
        // Reopen both receivers before their senders to avoid dropping the first packets.
        for endpoint_index in [0, 2, 1, 3] {
            if let Some(configuration) = self.endpoints[endpoint_index] {
                if let Err(error) =
                    next.start_network(endpoint_index >= NETWORK_DIRECTIONS, configuration)
                {
                    warnings.push(format!(
                        "NETWORK {} · {error}",
                        endpoint_index / NETWORK_DIRECTIONS + 1
                    ));
                }
            }
        }
    }
}

impl Live {
    fn restore_clients(
        &mut self,
        clients: Vec<asio_link_host::invite::Ticket>,
        deferred_reset: Option<&asio_link_host::DawReset>,
        warnings: &mut Vec<String>,
    ) {
        for ticket in clients {
            let route_to_input = deferred_reset.is_some_and(|reset| reset.to_input(ticket.key));
            if let Some((exe, profile_bytes)) = ticket.into_client() {
                let result = asio_link_core::oas::Document::parse(profile_bytes)
                    .map_err(str::to_owned)
                    .and_then(|profile| self.invite_client(&exe, profile, route_to_input));
                if let Err(error) = result {
                    warnings.push(error);
                }
            }
        }
    }
}
