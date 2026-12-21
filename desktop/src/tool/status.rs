use super::*;
// Even an identical WM_SETTEXT can repaint a native control synchronously.
unsafe fn refresh_text(w: HWND, id: i32, text: &str) {
    let mut current = [0u16; 512];
    let len = GetDlgItemTextW(w, id, &mut current) as usize;
    if len == current.len() - 1 || !current[..len].iter().copied().eq(text.encode_utf16()) {
        let _ = SetDlgItemTextW(w, id, &HSTRING::from(text));
    }
}
unsafe fn status(w: HWND, label: String) {
    let (initial, saved, daw, unavailable) = app(|a| {
        (
            a.live.as_ref().filter(|l| l.wdm).map(|l| l.initial_flags),
            a.prefs.flags(),
            a.daw.is_some(),
            [6, 8].map(|rack| a.live.is_some() && !a.has_pair(rack)),
        )
    });
    let pick = selected(w, 10);
    let (pending, changing, missing) = app(|a| {
        let id = pick
            .checked_sub(1)
            .and_then(|i| a.drivers.get(i))
            .map(|d| d.id);
        (
            a.live
                .as_ref()
                .is_some_and(|l| l.requested_driver().is_some()),
            live::daw_running(a) && id.is_some() && id != a.driver,
            a.live.is_none() && id.is_none(),
        )
    });
    let error = app(|a| a.live.as_ref().and_then(|l| l.driver_error.clone()));
    let text = if pending {
        Some(asio_link_host::tr!(
            "Ожидание перезапуска ASIO в DAW…",
            "Waiting for DAW to restart ASIO…"
        ))
    } else if changing {
        Some(asio_link_host::tr!(
            "Драйвер изменится после перезапуска ASIO в DAW.",
            "The driver will change after the DAW restarts ASIO."
        ))
    } else if error.is_some() {
        error.as_deref()
    } else if missing {
        Some(asio_link_host::tr!(
            "Выберите ASIO-драйвер.",
            "Select an ASIO driver."
        ))
    } else if app(|a| {
        a.daw
            .as_ref()
            .is_some_and(|d| (d.pid == std::process::id()) != checked(w, 33))
    }) {
        Some(asio_link_host::tr!(
            "Режим движка изменится после перезапуска DAW.",
            "Restart your DAW to switch engine modes."
        ))
    } else if initial.is_some_and(|flags| (7..=10).any(|i| checked(w, flag_id(i)) != flags[i])) {
        Some(if daw {
            asio_link_host::tr!(
                "Изменения вступят в силу после перезапуска ASIO в DAW.",
                "Restart ASIO in your DAW to apply changes."
            )
        } else {
            asio_link_host::tr!(
                "Изменения вступят в силу после перезапуска ASIO.",
                "Restart ASIO to apply changes."
            )
        })
    } else if unavailable
        .into_iter()
        .enumerate()
        .any(|(i, missing)| missing && !saved[5 + i] && checked(w, 25 + i as i32))
    {
        Some(asio_link_host::tr!(
            "Новую вкладку можно добавить после остановки ASIO.",
            "Stop ASIO before adding a new tab."
        ))
    } else if [1, 3, 4]
        .into_iter()
        .any(|i| checked(w, flag_id(i)) != saved[i])
    {
        Some(asio_link_host::tr!(
            "Изменения вступят в силу при следующем запуске.",
            "Changes take effect on the next launch."
        ))
    } else {
        None
    };
    WARNING.set(text.is_some());
    refresh_text(w, 70, text.unwrap_or(&label));
}
pub(super) unsafe fn refresh(w: HWND) {
    let (active, running, tone, through, wave, label) = app(|a| match &a.live {
        Some(l) => (
            true,
            l.started,
            l.tone,
            l.through,
            l.wave.is_some(),
            l.status(),
        ),
        None => (
            false,
            false,
            false,
            false,
            false,
            asio_link_host::tr!("ASIO остановлен", "ASIO stopped").into(),
        ),
    });
    let managed = app(|a| live::daw_running(a));
    let pending = app(|a| {
        a.live
            .as_ref()
            .is_some_and(|l| l.requested_driver().is_some())
    });
    let init = if managed {
        asio_link_host::tr!("Управляется DAW", "Controlled by DAW")
    } else if active && !running {
        asio_link_host::tr!("Освободить ASIO", "Release ASIO")
    } else {
        asio_link_host::tr!("Инициализировать ASIO", "Initialize ASIO")
    };
    refresh_text(w, 50, init);
    for (id, value) in [(40, tone), (41, through), (42, wave)] {
        check(w, id, value)
    }
    for id in (10..=14)
        .chain(20..=30)
        .chain([32])
        .chain(40..=42)
        .chain(50..=55)
        .chain([1])
    {
        let enable = match id {
            10 => !active || (managed && !pending),
            1 => !pending,
            22..=30 | 32 => true,
            21 => !active && app(|a| a.daw.is_none()),
            40..=42 => running && !managed,
            50 => !running,
            53 => active,
            54 => true,
            _ => !active,
        };
        if let Ok(c) = GetDlgItem(Some(w), id) {
            if IsWindowEnabled(c).as_bool() != enable {
                let _ = EnableWindow(c, enable);
            }
        }
    }
    status(w, label);
    let (monitor, stages, errors) = app(|a| {
        let Some(l) = a.live.as_ref().filter(|l| l.started) else {
            return ("—".to_string(), String::new(), String::new());
        };
        let t = l.activity.timing;
        let monitor = asio_link_host::local_format!(
            "ASIO {} · макс. {} мкс      Клиенты {} · макс. {} мкс",
            "ASIO {} · peak {} µs      Clients {} · peak {} µs",
            t.processing,
            t.max_processing,
            t.clients,
            t.max_clients
        );
        let stages = asio_link_host::local_format!(
            "Блокировка {} мкс · Чтение WDM {} мкс · Запись WDM {} мкс · Выход {} мкс",
            "Lock wait {} µs · WDM read {} µs · WDM write {} µs · Output {} µs",
            t.graph_wait,
            t.wdm_read,
            t.wdm_write,
            t.output
        );
        let errors = asio_link_host::local_format!(
            "Превышения периода {} · Пропуски клиентов {} · Пики выхода > 0 дБ {}",
            "Period overruns {} · Missed client blocks {} · Output peaks > 0 dB {}",
            t.overruns,
            t.missed,
            t.overloads
        );
        (monitor, stages, errors)
    });
    refresh_text(w, 74, &stages);
    refresh_text(w, 73, &errors);
    refresh_text(w, 71, &monitor);
}
