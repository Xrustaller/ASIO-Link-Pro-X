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
        self.set_windows(&a.windows)?;
        daw::publish(a, self, persist)?;
        if let Some(policy) = &mut self.policy {
            policy.commit();
        }
        self.started = true;
        Ok(())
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
        a.show_pair(4).unwrap();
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
