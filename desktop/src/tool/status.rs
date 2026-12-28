use super::*;
// Even an identical WM_SETTEXT can repaint a native control synchronously.
unsafe fn refresh_text(dialog_window: HWND, id: i32, text: &str) {
    let mut current = [0u16; 512];
    let len = GetDlgItemTextW(dialog_window, id, &mut current) as usize;
    if len == current.len() - 1 || !current[..len].iter().copied().eq(text.encode_utf16()) {
        let _ = SetDlgItemTextW(dialog_window, id, &HSTRING::from(text));
    }
}

unsafe fn status(dialog_window: HWND, label: String) {
    let (initial, saved, daw, unavailable) = app(|model| {
        (
            model
                .live
                .as_ref()
                .filter(|session| session.wdm)
                .map(|session| session.initial_flags),
            model.prefs.flags(),
            model.daw.is_some(),
            [LOOPER_TAB, NETWORK2_TAB].map(|rack| model.live.is_some() && !model.has_pair(rack)),
        )
    });
    let pick = selected_index(dialog_window, control::DRIVER);
    let (pending, changing, missing) = app(|model| {
        let id = pick
            .checked_sub(1)
            .and_then(|i| model.drivers.get(i))
            .map(|driver| driver.id);
        (
            model
                .live
                .as_ref()
                .is_some_and(|session| session.requested_driver().is_some()),
            live::daw_running(model) && id.is_some() && id != model.driver,
            model.live.is_none() && id.is_none(),
        )
    });
    let error = app(|model| {
        model
            .live
            .as_ref()
            .and_then(|session| session.driver_error.clone())
    });
    let text = if pending {
        Some(asio_link_host::tr!(WAITING_FOR_DAW_TO_RESTART_ASIO))
    } else if changing {
        Some(asio_link_host::tr!(THE_DRIVER_WILL_CHANGE_AFTER_THE_DAW))
    } else if error.is_some() {
        error.as_deref()
    } else if missing {
        Some(asio_link_host::tr!(SELECT_ASIO_DRIVER_PROMPT))
    } else if app(|model| {
        model.daw.as_ref().is_some_and(|driver| {
            (driver.pid == std::process::id()) != is_checked(dialog_window, control::EMBEDDED)
        })
    }) {
        Some(asio_link_host::tr!(RESTART_YOUR_DAW_TO_SWITCH_ENGINE_MODES))
    } else if initial.is_some_and(|flags| {
        preferences::WDM_START_FLAGS
            .into_iter()
            .any(|i| is_checked(dialog_window, flag_id(i)) != flags[i])
    }) {
        Some(if daw {
            asio_link_host::tr!(RESTART_ASIO_IN_YOUR_DAW_TO_APPLY)
        } else {
            asio_link_host::tr!(RESTART_ASIO_TO_APPLY_CHANGES)
        })
    } else if unavailable
        .into_iter()
        .zip(preferences::EXTRA_TAB_FLAGS)
        .any(|(missing, flag)| missing && !saved[flag] && is_checked(dialog_window, flag_id(flag)))
    {
        Some(asio_link_host::tr!(STOP_ASIO_BEFORE_ADDING_A_NEW_TAB))
    } else if preferences::STARTUP_FLAGS
        .into_iter()
        .any(|i| is_checked(dialog_window, flag_id(i)) != saved[i])
    {
        Some(asio_link_host::tr!(CHANGES_TAKE_EFFECT_ON_THE_NEXT_LAUNCH))
    } else {
        None
    };
    WARNING.set(text.is_some());
    refresh_text(dialog_window, control::STATUS, text.unwrap_or(&label));
}

pub(super) unsafe fn refresh(dialog_window: HWND) {
    let (active, running, tone, through, wave, label) = app(|model| match &model.live {
        Some(session) => (
            true,
            session.started,
            session.tone,
            session.through,
            session.wave.is_some(),
            session.status(),
        ),
        None => (
            false,
            false,
            false,
            false,
            false,
            if model.restoring_audio() {
                asio_link_host::tr!(WASAPI_STOPPING)
            } else {
                asio_link_host::tr!(ASIO_STOPPED)
            }
            .into(),
        ),
    });
    let managed = app(|model| live::daw_running(model));
    let pending = app(|model| {
        model
            .live
            .as_ref()
            .is_some_and(|session| session.requested_driver().is_some())
    });
    let init = if managed {
        asio_link_host::tr!(CONTROLLED_BY_DAW)
    } else if active && !running {
        asio_link_host::tr!(RELEASE_ASIO)
    } else {
        asio_link_host::tr!(INITIALIZE_ASIO)
    };
    refresh_text(dialog_window, control::INITIALIZE, init);
    for (id, value) in [
        (control::ASIO_TONE, tone),
        (control::MONITOR_INPUT, through),
        (control::WDM_TONE, wave),
    ] {
        set_checked(dialog_window, id, value)
    }
    for id in (control::DRIVER..=control::OUTPUTS)
        .chain(control::WDM..=control::PCM32)
        .chain([control::NETWORK])
        .chain(control::ASIO_TONE..=control::WDM_TONE)
        .chain(control::INITIALIZE..=control::RESET)
        .chain([control::APPLY])
    {
        let enable = match id {
            control::DRIVER => !active || (managed && !pending),
            control::APPLY => !pending,
            control::LOGIN..=control::PCM32 | control::NETWORK => true,
            control::AUTO_START => !active && app(|model| model.daw.is_none()),
            control::ASIO_TONE..=control::WDM_TONE => running && !managed,
            control::INITIALIZE => !running && !app(|model| model.restoring_audio()),
            control::ASIO_PANEL => active,
            control::WINDOWS_SOUND => true,
            _ => !active,
        };
        if let Ok(control) = GetDlgItem(Some(dialog_window), id) {
            if IsWindowEnabled(control).as_bool() != enable {
                let _ = EnableWindow(control, enable);
            }
        }
    }
    status(dialog_window, label);
    let (monitor, stages, errors) = app(|model| {
        let Some(session) = model.live.as_ref().filter(|session| session.started) else {
            return ("—".to_string(), String::new(), String::new());
        };
        let timing = session.activity.timing;
        let monitor = asio_link_host::local_format!(
            FMT_PROCESSING_TIMES,
            timing.processing,
            timing.max_processing,
            timing.clients,
            timing.max_clients
        );
        let stages = asio_link_host::local_format!(
            FMT_STAGE_TIMES,
            timing.graph_wait,
            timing.wdm_read,
            timing.wdm_write,
            timing.output
        );
        let errors = asio_link_host::local_format!(
            FMT_AUDIO_COUNTERS,
            timing.overruns,
            timing.missed,
            timing.overloads
        );
        (monitor, stages, errors)
    });
    refresh_text(dialog_window, control::STAGES, &stages);
    refresh_text(dialog_window, control::COUNTERS, &errors);
    refresh_text(dialog_window, control::TIMING, &monitor);
}
