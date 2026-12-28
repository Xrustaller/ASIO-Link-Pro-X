use super::*;
pub fn daw_running(mixer: &App) -> bool {
    mixer.daw.is_some() && mixer.live.as_ref().is_some_and(|live| live.started)
}

pub fn can_toggle(mixer: &App) -> bool {
    !mixer.switching && !mixer.restoring_audio() && !daw_running(mixer)
}

impl Live {
    fn begin_device(&mut self) -> Result<(), Error> {
        match &mut self.owner {
            StreamOwner::Device(device) => device.begin()?,
            #[cfg(test)]
            StreamOwner::Mock(_) => (),
        }
        self.last_hardware = Instant::now();
        self.last_progress = self.last_hardware;
        Ok(())
    }

    // A successful driver start alone does not mean the session is usable.
    // Until the host accepts the format and the invitation is published,
    // dropping the policy must still restore the original Windows formats.
    pub(crate) fn confirm_start(&mut self, mixer: &App, persist: bool) -> Result<(), String> {
        daw::publish(mixer, self, persist)?;
        if let Some(policy) = &mut self.policy {
            policy.commit();
        }
        self.started = true;
        // WASAPI is optional. Its setup must not delay the DAW invitation or
        // unwind an already running ASIO session during a format change.
        self.start_windows(&mixer.windows, Instant::now());
        Ok(())
    }

    fn start_windows(&mut self, selection: &asio_link_host::wasapi::Config, now: Instant) {
        if let Err(error) = self.set_windows(selection) {
            self.warnings.windows =
                Some(format!("{} · {error}", asio_link_host::tr!(WASAPI_ERROR)));
            const WINDOWS_RETRY_INTERVAL: Duration = Duration::from_secs(1);
            self.windows_retry_at = Some(now + WINDOWS_RETRY_INTERVAL);
        }
    }

    pub(super) fn retry_windows(
        &mut self,
        selection: &asio_link_host::wasapi::Config,
        now: Instant,
    ) {
        // Only retry a failed initial rack install. The individual endpoint
        // workers handle their own reconnects. Never cache an old selection.
        if self.windows_retry_at.is_some_and(|at| now >= at)
            && self.started
            && !self.routes_pending
            && !self.rejected
            && self.requested_driver().is_none()
        {
            self.start_windows(selection, now);
        }
    }
}

pub unsafe fn toggle(window: HWND) {
    if !app(|mixer| can_toggle(mixer)) {
        return;
    }
    if app(|mixer| mixer.live.as_ref().is_some_and(|live| live.started)) {
        stop(window);
        return;
    }
    if app(|mixer| mixer.live.is_some()) {
        start_ready(window);
        return;
    }
    if tool::prepare_start(window) {
        launch(window, app(|mixer| mixer.prefs.wdm), true, false)
    }
}

pub unsafe fn start_ready(window: HWND) {
    let result = devices::control(|live| {
        live.begin_device().map_err(|error| format!("{error:?}"))?;
        app(|mixer| live.confirm_start(mixer, true))
    });
    if let Err(error) = result {
        stop(window);
        alert(window, &error)
    } else {
        tray::set_running(window, true);
        sync_timer(window);
    }
}

pub unsafe fn launch(window: HWND, wdm: bool, start: bool, automatic: bool) {
    if app(|mixer| mixer.live.is_some() || mixer.switching || mixer.restoring_audio()) {
        return;
    }
    let Some((id, name)) = app(selected_driver) else {
        alert(window, asio_link_host::tr!(SELECT_AN_X64_ASIO_DRIVER));
        return;
    };
    let settings = app(|mixer| mixer.prefs.clone());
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
    if !automatic
        && wdm
        && (settings.format || settings.default_audio)
        && !confirm(window, &warning)
    {
        return;
    }
    let result = try_launch(window, id, &name, wdm, start, settings);
    finish_launch(window, start, result.map_err(|error| error.message));
}

pub(crate) fn selected_driver(mixer: &mut App) -> Option<(DriverId, String)> {
    mixer
        .drivers
        .iter()
        .find(|driver_entry| Some(driver_entry.id) == mixer.driver)
        .map(|driver_entry| (driver_entry.id, driver_entry.name.clone()))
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

#[derive(Clone)]
pub(super) enum WdmStart {
    Disabled,
    Attach,
    Resume(asio_link_host::vad::WdmRestart),
}

impl WdmStart {
    pub(super) fn for_restart(live: &Live) -> Self {
        if !live.wdm {
            Self::Disabled
        } else if let Some(restart) = live.stream().wdm_restart() {
            Self::Resume(restart)
        } else {
            Self::Attach
        }
    }

    pub(super) fn enabled(&self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

pub(crate) unsafe fn try_launch(
    window: HWND,
    id: DriverId,
    name: &str,
    wdm: bool,
    start: bool,
    settings: tool::Prefs,
) -> Result<Live, LaunchError> {
    let preset = app(|mixer| {
        mixer.prepare_main_pair();
        mixer.switching = true;
        mixer.probe = None;
        mixer.levels = None;
        Preset {
            id,
            channels: mixer.channels,
            profile: mixer.profile.clone(),
        }
    });
    let mode = if wdm {
        WdmStart::Attach
    } else {
        WdmStart::Disabled
    };
    let mut live = open_device(window, preset, name, mode, start, settings)?;
    if start {
        // A failed ticket or profile write cannot be fixed by reopening hardware.
        app(|mixer| live.confirm_start(mixer, true)).map_err(LaunchError::permanent)?;
    }
    Ok(live)
}

pub(crate) unsafe fn finish_launch(window: HWND, start: bool, result: Result<Live, String>) {
    app(|mixer| mixer.switching = false);
    match result {
        Ok(live) => {
            app(|mixer| {
                mixer.note.clear();
                mixer.failed_stream = None;
                mixer.live = Some(live);
                mixer.sync_tabs()
            });
            tray::set_running(window, start);
            sync_timer(window);
        }
        Err(error) => {
            let _ = KillTimer(Some(window), TIMER);
            app(|mixer| {
                mixer.sync_tabs();
                mixer.measure();
            });
            if app(|mixer| mixer.daw.is_some()) {
                daw::needs_setup(window);
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            }
            alert(window, &error)
        }
    }
}

#[inline(never)]
pub(super) unsafe fn open(
    window: HWND,
    preset: Preset,
    name: &str,
    mode: WdmStart,
    settings: tool::Prefs,
) -> Result<Live, String> {
    open_device(window, preset, name, mode, true, settings).map_err(|error| error.message)
}

#[inline(never)]
unsafe fn open_device(
    window: HWND,
    preset: Preset,
    name: &str,
    mode: WdmStart,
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
    let mut bridge = preset.activate().map_err(|error| LaunchError {
        message: asio_link_host::local_format!(FMT_COULD_NOT_OPEN_0X, name = name, e = error),
        retryable: error != E_INVALIDARG.0 && error != E_ACCESSDENIED.0,
    })?;
    let wdm = mode.enabled();
    let restarting = matches!(mode, WdmStart::Resume(_));
    if matches!(mode, WdmStart::Attach) {
        bridge.attach_vad().map_err(|error| LaunchError {
            message: asio_link_host::local_format!(FMT_COULD_NOT_CONNECT_TO_ASIOVADPRO, e = error),
            retryable: matches!(
                error,
                asio_link_host::vad::Fault::Busy | asio_link_host::vad::Fault::System(_)
            ),
        })?;
    }
    let stream = match mode {
        WdmStart::Resume(restart) => Standalone::prepare_restart(bridge, window.0, config, restart),
        _ => Standalone::prepare(bridge, window.0, config),
    }
    .map_err(|error| {
        LaunchError::asio(
            asio_link_host::local_format!(FMT_COULD_NOT_INITIALIZE, name = name, e = error),
            error,
        )
    })?;
    stream.watch_resets(window);
    let mut policy_warnings = Vec::new();
    let policy = if wdm {
        asio_link_host::warm::PolicySession::apply(
            stream.rate() as u32,
            stream.pcm_bits,
            settings.format,
            settings.default_audio,
            &mut policy_warnings,
        )
        .unwrap_or_else(|error| {
            policy_warnings.push(format!("Windows Audio · {error}"));
            None
        })
    } else {
        None
    };
    // Live drops the device before restoring any provisional Windows format,
    // including on failure of begin_device or the monitoring timer.
    let mut live = Live::new(StreamOwner::Device(Box::new(stream)), wdm);
    if wdm && settings.format {
        live.wdm_format = Some(wdm_format::FormatSync::new(
            restarting,
            policy.is_none() || !policy_warnings.is_empty(),
        ));
    }
    live.initial_flags = settings.flags();
    live.warnings.policy = policy_warnings;
    live.policy = policy;
    if start {
        live.begin_device().map_err(|error| {
            LaunchError::asio(
                asio_link_host::local_format!(FMT_COULD_NOT_START, name = name, e = error),
                error,
            )
        })?;
    }

    if SetTimer(Some(window), TIMER, SERVICE_INTERVAL_MS, None) == 0 {
        return Err(LaunchError::permanent(
            asio_link_host::tr!(ASIO_MONITORING_FAILED).into(),
        ));
    }
    Ok(live)
}

#[cfg(test)]
pub(super) fn invalid_windows_selection() -> asio_link_host::wasapi::Config {
    // Rejected by the host's config validator, before creating any workers.
    let mut selection = asio_link_host::wasapi::Config::default();
    selection.inputs[0] = Some(asio_link_host::wasapi::Endpoint {
        id: String::new(),
        name: "Offline probe".into(),
        channels: 1,
        rate: 44_100,
    });
    selection
}

#[test]
#[ignore = "isolated ASIO owner with an invalid Windows routing config"]
fn failed_windows_setup_keeps_asio_running_and_retries_current_selection() {
    let mut mixer = App::new();
    mixer.profile = daw::direct(32).main;
    mixer.windows = invalid_windows_selection();
    let mut live = Live::prepared_probe(mixer.profile.clone());
    live.warnings.policy.push("WDM".into());
    live.confirm_start(&mixer, false).unwrap();
    assert!(live.started && !live.rejected && !live.windows_active);
    assert!(live.warnings.windows.is_some());
    assert_eq!(live.pulse(0)[0], 1.);
    assert!(live.tick(&mixer.profile));

    let due = live.windows_retry_at.unwrap();
    live.retry_windows(&mixer.windows, due - Duration::from_millis(1));
    assert_eq!(live.windows_retry_at, Some(due));
    live.retry_windows(&mixer.windows, due);
    let next = live.windows_retry_at.unwrap();
    assert!(next > due);
    assert_eq!(live.pulse(1)[1], 1.);
    assert!(live.tick(&mixer.profile));
    assert_eq!(live.activity.blocks, 2);

    // Changes made while the rack was unavailable replace the failed config.
    live.retry_windows(&Default::default(), next);
    assert!(live.windows_retry_at.is_none());
    assert!(live.warnings.windows.is_none());
    assert_eq!(live.warnings.iter().next().unwrap(), "WDM");

    // A user clearing the last device must cancel even an overdue retry.
    live.start_windows(&mixer.windows, next);
    let stale = live.windows_retry_at.unwrap();
    live.set_windows(&Default::default()).unwrap();
    live.retry_windows(&mixer.windows, stale);
    assert!(live.windows_retry_at.is_none() && live.warnings.windows.is_none());
    assert_eq!(live.pulse(0)[0], 1.);
}
