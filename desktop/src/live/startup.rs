use super::*;
pub fn daw_running(a: &App) -> bool {
    a.daw.is_some() && a.live.as_ref().is_some_and(|l| l.started)
}
pub fn can_toggle(a: &App) -> bool {
    !a.switching && !a.restoring_audio() && !daw_running(a)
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
        match &mut l.owner {
            Owner::Device(s) => s.begin().map_err(|e| format!("{e:?}"))?,
            #[cfg(test)]
            Owner::Mock(_) => (),
        }
        l.started = true;
        l.last_hardware = Instant::now();
        l.last_progress = l.last_hardware;
        if let Err(e) = app(|a| daw::attach(a, l)) {
            l.started = false;
            return Err(e);
        }
        if let Some(p) = l.policy.as_mut() {
            p.commit()
        }
        Ok(())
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
    let Some((id, name)) = app(|a| {
        a.drivers
            .iter()
            .find(|d| Some(d.id) == a.driver)
            .map(|d| (d.id, d.name.clone()))
    }) else {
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
    let result = open(win, preset, &name, wdm, start, settings).and_then(|mut live| {
        if start {
            app(|a| daw::attach(a, &mut live))?;
        }
        Ok(live)
    });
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
            app(|a| a.measure());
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
    #[cfg(test)]
    if name == "ASIO offline probe" {
        return Err("Simulated driver offline".into());
    }
    #[cfg(test)]
    if name == "ASIO resume probe" {
        return Ok(Live::simulated(preset.profile));
    }
    let config = settings.config(preset.channels);
    let mut bridge = preset
        .activate()
        .map_err(|e| asio_link_host::local_format!(FMT_COULD_NOT_OPEN_0X, name = name, e = e))?;
    if wdm {
        bridge.attach_vad().map_err(|e| {
            asio_link_host::local_format!(FMT_COULD_NOT_CONNECT_TO_ASIOVADPRO, e = e)
        })?;
    }
    let mut stream = Standalone::prepare(bridge, win.0, config)
        .map_err(|e| asio_link_host::local_format!(FMT_COULD_NOT_INITIALIZE, name = name, e = e))?;
    stream.watch_resets(win);
    let mut policy_warnings = Vec::new();
    let mut policy = if wdm {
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
    if start {
        stream
            .begin()
            .map_err(|e| asio_link_host::local_format!(FMT_COULD_NOT_START, name = name, e = e))?;
    }

    if SetTimer(Some(win), TIMER, 80, None) == 0 {
        return Err(asio_link_host::tr!(ASIO_MONITORING_FAILED).into());
    }
    if start {
        if let Some(p) = policy.as_mut() {
            p.commit()
        }
    }
    let mut l = Live::new(Owner::Device(Box::new(stream)), wdm);
    l.started = start;
    l.initial_flags = settings.flags();
    l.policy_warnings = policy_warnings;
    l.policy = policy;
    Ok(l)
}
