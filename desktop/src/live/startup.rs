use super::*;
pub fn daw_running(a: &App) -> bool {
    a.daw.is_some() && a.live.as_ref().is_some_and(|l| l.started)
}
pub fn can_toggle(a: &App) -> bool {
    !a.switching && !a.restoring_audio() && !daw_running(a)
}
impl Live {
    fn begin_device(&mut self) -> Result<(), Error> {
        match &mut self.owner {
            Owner::Device(device) => device.begin()?,
            #[cfg(test)]
            Owner::Mock(_) => (),
        }
        self.last_hardware = Instant::now();
        self.last_progress = self.last_hardware;
        Ok(())
    }

    // A successful driver start alone does not mean the session is usable.
    // Until the host accepts the format and the invitation is published,
    // dropping the policy must still restore the original Windows formats.
    pub(crate) fn confirm_start(&mut self, a: &App, persist: bool) -> Result<(), String> {
        daw::publish(a, self, persist)?;
        if let Some(policy) = &mut self.policy {
            policy.commit();
        }
        self.started = true;
        // WASAPI is optional. Its setup must not delay the DAW invitation or
        // unwind an already running ASIO session during a format change.
        self.start_windows(&a.windows, Instant::now());
        Ok(())
    }

    fn start_windows(&mut self, cfg: &asio_link_host::wasapi::Config, now: Instant) {
        if let Err(e) = self.set_windows(cfg) {
            self.warnings.windows = Some(format!("{} · {e}", asio_link_host::tr!(WASAPI_ERROR)));
            self.windows_retry_at = Some(now + Duration::from_secs(1));
        }
    }

    pub(super) fn retry_windows(&mut self, cfg: &asio_link_host::wasapi::Config, now: Instant) {
        // Only retry a failed initial rack install. The individual endpoint
        // workers handle their own reconnects. Never cache an old selection.
        if self.windows_retry_at.is_some_and(|at| now >= at)
            && self.started
            && !self.pending
            && !self.rejected
            && self.requested_driver().is_none()
        {
            self.start_windows(cfg, now);
        }
    }
}
pub unsafe fn toggle(win: HWND) {
    if !app(|a| can_toggle(a)) {
        return;
    }
    if app(|a| a.live.as_ref().is_some_and(|l| l.started)) {
        stop(win);
        return;
    }
    if app(|a| a.live.is_some()) {
        start_ready(win);
        return;
    }
    if tool::prepare_start(win) {
        launch(win, app(|a| a.prefs.wdm), true, false)
    }
}
pub unsafe fn start_ready(win: HWND) {
    let result = devices::control(|l| {
        l.begin_device().map_err(|e| format!("{e:?}"))?;
        app(|a| l.confirm_start(a, true))
    });
    if let Err(e) = result {
        stop(win);
        alert(win, &e)
    } else {
        tray::set_running(win, true);
        sync_timer(win);
    }
}
pub unsafe fn launch(win: HWND, wdm: bool, start: bool, automatic: bool) {
    if app(|a| a.live.is_some() || a.switching || a.restoring_audio()) {
        return;
    }
    let Some((id, name)) = app(selected_driver) else {
        alert(win, asio_link_host::tr!(SELECT_AN_X64_ASIO_DRIVER));
        return;
    };
    let settings = app(|a| a.prefs.clone());
    let warning = format!(
        "{} {} · {name}?{}{}",
        if start {
            asio_link_host::tr!(START)
        } else {
            asio_link_host::tr!(INITIALIZE)
        },
        if wdm { "ASIO + WDM" } else { "ASIO" },
        if wdm && settings.format {
            asio_link_host::tr!(THE_ASIOVADPRO_FORMAT_WILL_CHANGE)
        } else {
            ""
        },
        if wdm && settings.default_audio {
            asio_link_host::tr!(IF_BOTH_ASIOVADPRO_01_DEVICES_ARE_AVAILABLE)
        } else {
            ""
        }
    );
    if !automatic && wdm && (settings.format || settings.default_audio) && !confirm(win, &warning) {
        return;
    }
    let result = try_launch(win, id, &name, wdm, start, settings);
    finish_launch(win, start, result.map_err(|e| e.message));
}

pub(crate) fn selected_driver(a: &mut App) -> Option<(DriverId, String)> {
    a.drivers
        .iter()
        .find(|d| Some(d.id) == a.driver)
        .map(|d| (d.id, d.name.clone()))
}

pub(crate) struct LaunchError {
    pub message: String,
    pub retryable: bool,
}

impl LaunchError {
    fn permanent(message: String) -> Self {
        Self {
            message,
            retryable: false,
        }
    }

    fn asio(message: String, error: Error) -> Self {
        Self {
            message,
            retryable: matches!(error, Error::Init | Error::Busy | Error::Driver(_, _)),
        }
    }
}

pub(crate) unsafe fn try_launch(
    win: HWND,
    id: DriverId,
    name: &str,
    wdm: bool,
    start: bool,
    settings: tool::Prefs,
) -> Result<Live, LaunchError> {
    let preset = app(|a| {
        a.prepare_main_pair();
        a.switching = true;
        a.probe = None;
        a.levels = None;
        Preset {
            id,
            channels: a.channels,
            profile: a.profile.clone(),
        }
    });
    let mut live = open_device(win, preset, name, wdm, start, settings)?;
    if start {
        // A failed ticket or profile write cannot be fixed by reopening hardware.
        app(|a| live.confirm_start(a, true)).map_err(LaunchError::permanent)?;
    }
    Ok(live)
}

pub(crate) unsafe fn finish_launch(win: HWND, start: bool, result: Result<Live, String>) {
    app(|a| a.switching = false);
    match result {
        Ok(live) => {
            app(|a| {
                a.note.clear();
                a.failed_stream = None;
                a.live = Some(live);
                a.sync_tabs()
            });
            tray::set_running(win, start);
            sync_timer(win);
        }
        Err(e) => {
            let _ = KillTimer(Some(win), TIMER);
            app(|a| {
                a.sync_tabs();
                a.measure();
            });
            if app(|a| a.daw.is_some()) {
                daw::needs_setup(win);
                let _ = ShowWindow(win, SW_SHOWNOACTIVATE);
            }
            alert(win, &e)
        }
    }
}

#[inline(never)]
pub(super) unsafe fn open(
    win: HWND,
    preset: Preset,
    name: &str,
    wdm: bool,
    start: bool,
    settings: tool::Prefs,
) -> Result<Live, String> {
    open_device(win, preset, name, wdm, start, settings).map_err(|e| e.message)
}

#[inline(never)]
unsafe fn open_device(
    win: HWND,
    preset: Preset,
    name: &str,
    wdm: bool,
    start: bool,
    settings: tool::Prefs,
) -> Result<Live, LaunchError> {
    #[cfg(test)]
    if name == "ASIO offline probe" {
        return Err(LaunchError::permanent("Simulated driver offline".into()));
    }
    #[cfg(test)]
    if name == "ASIO resume probe" {
        let failures = crate::tests::OPEN_FAILURES.get();
        if failures > 0 {
            crate::tests::OPEN_FAILURES.set(failures - 1);
            return Err(LaunchError::asio("Device not ready".into(), Error::Init));
        }
        return Ok(Live::prepared_probe(preset.profile));
    }
    let config = settings.config(preset.channels);
    let mut bridge = preset.activate().map_err(|e| LaunchError {
        message: asio_link_host::local_format!(FMT_COULD_NOT_OPEN_0X, name = name, e = e),
        retryable: e != E_INVALIDARG.0 && e != E_ACCESSDENIED.0,
    })?;
    if wdm {
        bridge.attach_vad().map_err(|e| LaunchError {
            message: asio_link_host::local_format!(FMT_COULD_NOT_CONNECT_TO_ASIOVADPRO, e = e),
            retryable: matches!(
                e,
                asio_link_host::vad::Fault::Busy | asio_link_host::vad::Fault::System(_)
            ),
        })?;
    }
    let stream = Standalone::prepare(bridge, win.0, config).map_err(|e| {
        LaunchError::asio(
            asio_link_host::local_format!(FMT_COULD_NOT_INITIALIZE, name = name, e = e),
            e,
        )
    })?;
    stream.watch_resets(win);
    let mut policy_warnings = Vec::new();
    let policy = if wdm {
        asio_link_host::warm::PolicySession::apply(
            stream.rate() as u32,
            stream.pcm_bits,
            settings.format,
            settings.default_audio,
            &mut policy_warnings,
        )
        .unwrap_or_else(|e| {
            policy_warnings.push(format!("Windows Audio · {e}"));
            None
        })
    } else {
        None
    };
    // Live drops the device before restoring any provisional Windows format,
    // including on failure of begin_device or the monitoring timer.
    let mut l = Live::new(Owner::Device(Box::new(stream)), wdm);
    l.initial_flags = settings.flags();
    l.warnings.policy = policy_warnings;
    l.policy = policy;
    if start {
        l.begin_device().map_err(|e| {
            LaunchError::asio(
                asio_link_host::local_format!(FMT_COULD_NOT_START, name = name, e = e),
                e,
            )
        })?;
    }

    if SetTimer(Some(win), TIMER, SERVICE_INTERVAL_MS, None) == 0 {
        return Err(LaunchError::permanent(
            asio_link_host::tr!(ASIO_MONITORING_FAILED).into(),
        ));
    }
    Ok(l)
}

#[cfg(test)]
pub(super) fn invalid_windows_selection() -> asio_link_host::wasapi::Config {
    // Rejected by the host's config validator, before creating any workers.
    let mut cfg = asio_link_host::wasapi::Config::default();
    cfg.inputs[0] = Some(asio_link_host::wasapi::Endpoint {
        id: String::new(),
        name: "Offline probe".into(),
        channels: 1,
        rate: 44_100,
    });
    cfg
}

#[test]
#[ignore = "isolated ASIO owner with an invalid Windows routing config"]
fn failed_windows_setup_keeps_asio_running_and_retries_current_selection() {
    let mut a = App::new();
    a.profile = daw::direct(32).main;
    a.windows = invalid_windows_selection();
    let mut live = Live::prepared_probe(a.profile.clone());
    live.warnings.policy.push("WDM".into());
    live.confirm_start(&a, false).unwrap();
    assert!(live.started && !live.rejected && !live.windows_active);
    assert!(live.warnings.windows.is_some());
    assert_eq!(live.pulse(0)[0], 1.);
    assert!(live.tick(&a.profile));

    let due = live.windows_retry_at.unwrap();
    live.retry_windows(&a.windows, due - Duration::from_millis(1));
    assert_eq!(live.windows_retry_at, Some(due));
    live.retry_windows(&a.windows, due);
    let next = live.windows_retry_at.unwrap();
    assert!(next > due);
    assert_eq!(live.pulse(1)[1], 1.);
    assert!(live.tick(&a.profile));
    assert_eq!(live.activity.blocks, 2);

    // Changes made while the rack was unavailable replace the failed config.
    live.retry_windows(&Default::default(), next);
    assert!(live.windows_retry_at.is_none());
    assert!(live.warnings.windows.is_none());
    assert_eq!(live.warnings.iter().next().unwrap(), "WDM");

    // A user clearing the last device must cancel even an overdue retry.
    live.start_windows(&a.windows, next);
    let stale = live.windows_retry_at.unwrap();
    live.set_windows(&Default::default()).unwrap();
    live.retry_windows(&a.windows, stale);
    assert!(live.windows_retry_at.is_none() && live.warnings.windows.is_none());
    assert_eq!(live.pulse(0)[0], 1.);
}
