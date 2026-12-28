use super::*;

#[test]
fn checkbox_contrast() {
    use windows::Win32::UI::Controls::SetWindowTheme;

    // Use the real menu without initializing a driver or loading user preferences.
    unsafe extern "system" fn themed(
        dialog_window: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> isize {
        menu_theme(dialog_window, msg, wp, lp).unwrap_or(0)
    }

    unsafe {
        let previous = STATE.replace(Some(App::new()));
        let data = layout::template();
        STATE.set(previous);
        let menu =
            CreateDialogIndirectParamW(None, data.as_ptr().cast(), None, Some(themed), LPARAM(0))
                .unwrap();
        theme::assert_static_colors(menu, 90, theme::PANEL, MINT);
        for id in 100..=106 {
            theme::assert_static_colors(menu, id, 0x35485d, TEXT);
        }
        let warning = WARNING.replace(true);
        theme::assert_static_colors(menu, control::STATUS, theme::PANEL, 0xffce56);
        WARNING.set(false);
        theme::assert_static_colors(menu, control::STATUS, theme::PANEL, TEXT);
        WARNING.set(warning);
        let child = GetDlgItem(Some(menu), control::EMBEDDED).unwrap();
        let mut bounds = RECT::default();
        GetClientRect(child, &mut bounds).unwrap();
        let screen = GetDC(Some(child));
        let surface = Surface::new(screen, bounds.right, bounds.bottom).unwrap();
        ReleaseDC(Some(child), screen);
        let dc = surface.dc;
        // A light Windows button theme can override WM_CTLCOLORSTATIC.
        let _ = SetWindowTheme(child, w!("Explorer"), PCWSTR::null());
        for (enabled, on) in [(true, false), (true, true), (false, true), (false, false)] {
            let _ = EnableWindow(child, enabled);
            set_checked(menu, control::EMBEDDED, on);
            let _ = PatBlt(dc, 0, 0, bounds.right, bounds.bottom, BLACKNESS);
            SendMessageW(
                child,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(PRF_CLIENT as isize)),
            );
            let green = |x, y| (GetPixel(dc, x, y).0 >> 8) & 255;
            let background = green(bounds.right - 1, 0);
            let mut peak = 0;
            // Sample only the label, excluding the box and any focus outline.
            for y in 2..bounds.bottom - 2 {
                for x in bounds.bottom + 2..bounds.right.min(bounds.bottom * 6) {
                    peak = peak.max(green(x, y));
                }
            }
            assert!(
                peak >= background + if enabled { 170 } else { 95 },
                "low contrast: enabled={enabled} checked={on} background={background} peak={peak}"
            );
        }
        let _ = EnableWindow(child, true);
        send_control_message(menu, control::EMBEDDED, BM_CLICK, 0, 0);
        assert!(is_checked(menu, control::EMBEDDED));
        send_control_message(menu, control::EMBEDDED, BM_CLICK, 0, 0);
        assert!(!is_checked(menu, control::EMBEDDED));
        DestroyWindow(menu).unwrap();
    }
}

pub unsafe fn choose_test_driver(main: HWND, index: usize) {
    let dialog_window = create(main).unwrap();
    assert!(IsWindowEnabled(GetDlgItem(Some(dialog_window), control::DRIVER).unwrap()).as_bool());
    send_control_message(dialog_window, control::DRIVER, CB_SETCURSEL, index + 1, 0);
    refresh(dialog_window);
    assert!(WARNING.get());
    command(dialog_window, main, 1).unwrap();
    refresh(dialog_window);
    for id in [control::APPLY, control::DRIVER, control::INITIALIZE] {
        assert!(!IsWindowEnabled(GetDlgItem(Some(dialog_window), id).unwrap()).as_bool());
    }
    close();
}

pub unsafe fn managed_dialog_test(main: HWND) {
    let dialog_window = create(main).unwrap();
    let enabled = |id| IsWindowEnabled(GetDlgItem(Some(dialog_window), id).unwrap()).as_bool();
    assert!(enabled(control::DRIVER));
    for id in [
        control::SAMPLE_RATE,
        control::BUFFER_SIZE,
        control::INPUTS,
        control::OUTPUTS,
        control::WDM,
        control::AUTO_START,
        control::ASIO_TONE,
        control::MONITOR_INPUT,
        control::WDM_TONE,
        control::INITIALIZE,
        control::RESET,
    ] {
        assert!(!enabled(id), "control {id}");
    }
    for id in [
        control::APPLY,
        control::LANGUAGE,
        control::LOGIN,
        control::MINIMIZED,
        control::FOCUS,
        control::LOOPER,
        control::NETWORK2,
        control::STRICT_CLOCK,
        control::MATCH_FORMAT,
        control::DEFAULT_DEVICE,
        control::PCM32,
        control::CHECK_UPDATES,
        control::NETWORK,
        control::EMBEDDED,
        control::ASIO_PANEL,
        control::WINDOWS_SOUND,
        control::ABOUT,
        control::UPDATE,
        control::EXIT,
        control::WINDOWS_DEVICES,
    ] {
        assert!(enabled(id), "control {id}");
    }
    let original = app(|model| {
        let timing = &mut model.live.as_mut().unwrap().activity.timing;
        let old = *timing;
        timing.graph_wait = 201;
        timing.wdm_read = 302;
        timing.wdm_write = 403;
        timing.output = 54;
        timing.overruns = 75;
        timing.missed = 86;
        timing.overloads = 97;
        timing.processing = 1234;
        timing.max_processing = 5678;
        timing.clients = 234;
        timing.max_clients = 456;
        old
    });
    // This fixture owns the engine in the same process as its fake DAW.
    set_checked(dialog_window, control::EMBEDDED, false);
    refresh(dialog_window);
    assert!(WARNING.get());
    set_checked(dialog_window, control::EMBEDDED, true);
    refresh(dialog_window);
    assert!(!WARNING.get());
    set_checked(dialog_window, control::STRICT_CLOCK, true);
    refresh(dialog_window);
    check_idle_refresh(dialog_window);
    let mut buffer = [0u16; 128];
    let len = GetDlgItemTextW(dialog_window, control::TIMING, &mut buffer);
    let text = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(["1234", "5678", "234", "456"]
        .iter()
        .all(|v| text.contains(v)));
    let len = GetDlgItemTextW(dialog_window, control::STAGES, &mut buffer);
    let stages = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(["201", "302", "403", "54"]
        .iter()
        .all(|v| stages.contains(v)));
    let len = GetDlgItemTextW(dialog_window, control::COUNTERS, &mut buffer);
    let diagnostics = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(diagnostics.contains("75") && diagnostics.contains("86") && diagnostics.contains("97"));
    app(|model| model.live.as_mut().unwrap().activity.timing = original);
    assert!(WARNING.get());
    if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
        crate::tests::preview(
            dialog_window,
            PathBuf::from(path).with_file_name("managed.bmp"),
        );
    }
    set_checked(dialog_window, control::STRICT_CLOCK, false);
    refresh(dialog_window);
    assert!(!WARNING.get());
    for id in [
        control::ASIO_TONE,
        control::MONITOR_INPUT,
        control::WDM_TONE,
        control::INITIALIZE,
        control::RESET,
    ] {
        command(dialog_window, main, id).unwrap();
    }
    assert!(app(|model| live::daw_running(model)));
    close();
}

unsafe fn check_idle_refresh(dialog_window: HWND) {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    unsafe extern "system" fn observe(
        dialog_window: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        _: usize,
        data: usize,
    ) -> LRESULT {
        if matches!(
            msg,
            WM_SETTEXT | BM_SETCHECK | WM_ENABLE | CB_RESETCONTENT | CB_SETCURSEL
        ) {
            *(data as *mut usize) += 1;
        }
        DefSubclassProc(dialog_window, msg, wp, lp)
    }
    let mut writes = 0usize;
    let controls = [
        control::DRIVER,
        control::SAMPLE_RATE,
        control::BUFFER_SIZE,
        control::INPUTS,
        control::OUTPUTS,
        control::LANGUAGE,
        control::ASIO_TONE,
        control::MONITOR_INPUT,
        control::WDM_TONE,
        control::INITIALIZE,
        control::STATUS,
        control::TIMING,
        control::COUNTERS,
        control::STAGES,
    ]
    .map(|id| GetDlgItem(Some(dialog_window), id).unwrap());
    for control in controls {
        assert!(
            SetWindowSubclass(control, Some(observe), 99, (&raw mut writes) as usize).as_bool()
        );
    }
    SendMessageW(dialog_window, WM_TIMER, Some(WPARAM(STATUS_TIMER)), None);
    for control in controls {
        assert!(RemoveWindowSubclass(control, Some(observe), 99).as_bool());
    }
    assert_eq!(writes, 0, "timer rewrote unchanged settings");
}

pub fn dialog_roundtrip() {
    unsafe {
        let dialog_window = create(HWND::default()).unwrap();
        assert!(!IsWindowVisible(dialog_window).as_bool());
        for id in [51, 52] {
            assert!(GetDlgItem(Some(dialog_window), id).is_err());
        }
        assert_eq!(read_settings(dialog_window).unwrap(), Prefs::default());
        check_idle_refresh(dialog_window);
        let tabs = [control::NETWORK, control::LOOPER, control::NETWORK2].map(|id| {
            let mut rect = RECT::default();
            GetWindowRect(GetDlgItem(Some(dialog_window), id).unwrap(), &mut rect).unwrap();
            rect
        });
        assert!(
            tabs.windows(2).all(|pair| pair[0].right < pair[1].left),
            "overlapping NETWORK / LOOPER / NETWORK 2 controls"
        );
        let mut audio = RECT::default();
        GetWindowRect(
            GetDlgItem(Some(dialog_window), control::WINDOWS_DEVICES).unwrap(),
            &mut audio,
        )
        .unwrap();
        assert!(tabs.iter().all(|tab| tab.top > audio.bottom));
        let shown = |id| {
            let mut buffer = [0u16; 128];
            let length = GetDlgItemTextW(dialog_window, id, &mut buffer) as usize;
            String::from_utf16_lossy(&buffer[..length])
        };
        assert_eq!(shown(control::DRIVER), "Выберите ASIO x64");
        assert_eq!(
            shown(control::WINDOWS_DEVICES),
            asio_link_host::tr!(WINDOWS_AUDIO_DEVICES)
        );
        assert_eq!(shown(control::STATUS), "Выберите ASIO-драйвер.");
        assert_eq!(shown(control::UPDATE), "Проверить обновления");
        assert_eq!(shown(control::EXIT), "Выход");
        assert_eq!(
            shown(control::VERSION),
            concat!("v", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(shown(control::SAMPLE_RATE), "По выбору драйвера");
        assert_eq!(shown(control::BUFFER_SIZE), "По выбору драйвера");
        assert_eq!(
            (shown(control::INPUTS), shown(control::OUTPUTS)),
            ("32".into(), "32".into())
        );
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            crate::tests::preview(dialog_window, path.with_file_name("tool.bmp"));
            asio_link_host::i18n::set_language(Language::from_code("en").unwrap());
            translate(dialog_window);
            refresh(dialog_window);
            crate::tests::preview(dialog_window, path.with_file_name("tool-en.bmp"));
            asio_link_host::i18n::set_language(Language::default());
            translate(dialog_window);
            refresh(dialog_window);
        }
        let prefs = Prefs {
            inputs: 0,
            outputs: 64,
            frames: 2032,
            hz: 384000,
            strict: true,
            allow32: true,
            network: false,
            net2: true,
            looper: true,
            auto: true,
            ..Default::default()
        };
        fill_settings(dialog_window, prefs.clone());
        assert_eq!(read_settings(dialog_window).unwrap(), prefs);
        assert_eq!(shown(control::SAMPLE_RATE), "384000");
        assert_eq!(shown(control::BUFFER_SIZE), "2032");
        assert_eq!(shown(control::INPUTS), "0");
        assert_eq!(shown(control::OUTPUTS), "64");
        let id = GUID::new().unwrap();
        let expected = app(|model| model.encode(false).unwrap());
        let encoded = prefs.bytes(Some(id), &expected);
        let snapshot = Prefs::decode(&encoded).unwrap();
        assert_eq!(snapshot.prefs, prefs);
        assert_eq!(snapshot.driver, Some(id));
        assert_eq!(snapshot.profile, expected);
        assert!(Prefs::decode(&encoded[..encoded.len() - 1]).is_none());
        send_control_message(dialog_window, control::OUTPUTS, CB_SETCURSEL, 0, 0);
        assert!(read_settings(dialog_window).is_err());
        close();
    }
}

#[test]
fn automatic_snapshot_keeps_legacy_bytes_unless_windows_devices_are_selected() {
    let id = Some(GUID::new().unwrap());
    let mut prefs = Prefs {
        auto: true,
        ..Default::default()
    };
    let profile = empty_profile();
    let routes = profile.bytes();
    let mut ports = asio_link_host::wasapi::Config::default();
    let legacy = prefs.bytes(id, routes);
    assert_eq!(prefs.session_bytes(id, routes, &ports).unwrap(), legacy);
    let original = Prefs::decode(&legacy).unwrap();
    assert!(original.windows.matches(&ports));
    ports.inputs[2] = Some(asio_link_host::wasapi::Endpoint {
        id: "capture".into(),
        name: "USB".into(),
        rate: 48000,
        channels: 1,
    });
    assert!(!original.windows.matches(&ports));
    let mut extended = prefs.session_bytes(id, routes, &ports).unwrap();
    assert!(extended.starts_with(&legacy));
    let shared = common_bytes(Some(&extended), &Prefs::default());
    let snapshot = Prefs::decode(&shared).unwrap();
    assert_eq!(snapshot.profile, routes);
    assert_eq!(snapshot.driver, id);
    assert!(snapshot.windows.matches(&ports));
    let mic = ports.inputs[2].as_mut().unwrap();
    mic.name = "Renamed".into();
    mic.rate = 44100;
    assert!(snapshot.windows.matches(&ports));
    assert!(Prefs::decode(&extended[..extended.len() - 1]).is_none());
    extended[legacy.len()] ^= 1;
    assert!(Prefs::decode(&extended).is_none());
    prefs.auto = false;
    assert_eq!(
        prefs.session_bytes(id, routes, &ports).unwrap(),
        prefs.bytes(id, routes)
    );
}

#[test]
fn shared_settings_keep_host_and_standalone_audio_separate() {
    let guid = GUID::new().unwrap();
    let standalone = Prefs {
        auto: true,
        hz: 44100,
        frames: 128,
        inputs: 2,
        outputs: 8,
        ..Default::default()
    };
    let raw = standalone.bytes(Some(guid), empty_profile().bytes());
    let mut daw = Prefs {
        hz: 48000,
        frames: 256,
        wdm: false,
        net2: true,
        strict: true,
        ..Default::default()
    };
    let saved = common_bytes(Some(&raw), &daw);
    let Snapshot {
        mut prefs,
        driver: id,
        profile,
        windows: _,
    } = Prefs::decode(&saved).unwrap();
    assert_eq!(profile, empty_profile().bytes());
    assert_eq!(id, Some(guid));
    // The standalone driver GUID starts at byte 29, followed by its auto-start routes.
    assert_eq!(&saved[29..], &raw[29..]);
    assert!(prefs.auto && prefs.net2 && prefs.strict && prefs.wdm);
    assert_eq!(
        (prefs.hz, prefs.frames, prefs.inputs, prefs.outputs),
        (44100, 128, 2, 8)
    );
    prefs.looper = true;
    daw.use_shared(&prefs);
    assert!(daw.looper && !daw.wdm);
    assert_eq!(
        (daw.hz, daw.frames, daw.inputs, daw.outputs),
        (48000, 256, 32, 32)
    );
}

#[test]
fn concurrent_edits_preserve_local_changes_and_session_audio() {
    let old = Prefs::default();
    let mut local = Prefs {
        frames: 128,
        looper: !old.looper,
        ..old.clone()
    };
    let other = Prefs {
        wdm: !old.wdm,
        frames: 512,
        network: !old.network,
        strict: !old.strict,
        ..old.clone()
    };
    local.merge_unchanged(&old, &other);
    assert_eq!(
        local,
        Prefs {
            frames: 128,
            looper: !old.looper,
            network: other.network,
            strict: other.strict,
            ..old
        }
    );
}
