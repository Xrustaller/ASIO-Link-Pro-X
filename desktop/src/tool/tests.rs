use super::*;

#[test]
fn checkbox_contrast() {
    use windows::Win32::UI::Controls::SetWindowTheme;

    // Use the real menu without initializing a driver or loading user preferences.
    unsafe extern "system" fn themed(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
        menu_theme(w, msg, wp, lp).unwrap_or(0)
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
        theme::assert_static_colors(menu, 70, theme::PANEL, 0xffce56);
        WARNING.set(false);
        theme::assert_static_colors(menu, 70, theme::PANEL, TEXT);
        WARNING.set(warning);
        let child = GetDlgItem(Some(menu), 33).unwrap();
        let mut r = RECT::default();
        GetClientRect(child, &mut r).unwrap();
        let screen = GetDC(Some(child));
        let surface = Surface::new(screen, r.right, r.bottom).unwrap();
        ReleaseDC(Some(child), screen);
        let dc = surface.dc;
        // A light Windows button theme can override WM_CTLCOLORSTATIC.
        let _ = SetWindowTheme(child, w!("Explorer"), PCWSTR::null());
        for (enabled, on) in [(true, false), (true, true), (false, true), (false, false)] {
            let _ = EnableWindow(child, enabled);
            check(menu, 33, on);
            let _ = PatBlt(dc, 0, 0, r.right, r.bottom, BLACKNESS);
            SendMessageW(
                child,
                WM_PRINTCLIENT,
                Some(WPARAM(dc.0 as usize)),
                Some(LPARAM(PRF_CLIENT as isize)),
            );
            let green = |x, y| (GetPixel(dc, x, y).0 >> 8) & 255;
            let background = green(r.right - 1, 0);
            let mut peak = 0;
            // Sample only the label, excluding the box and any focus outline.
            for y in 2..r.bottom - 2 {
                for x in r.bottom + 2..r.right.min(r.bottom * 6) {
                    peak = peak.max(green(x, y));
                }
            }
            assert!(
                peak >= background + if enabled { 170 } else { 95 },
                "low contrast: enabled={enabled} checked={on} background={background} peak={peak}"
            );
        }
        let _ = EnableWindow(child, true);
        send(menu, 33, BM_CLICK, 0, 0);
        assert!(checked(menu, 33));
        send(menu, 33, BM_CLICK, 0, 0);
        assert!(!checked(menu, 33));
        DestroyWindow(menu).unwrap();
    }
}

pub unsafe fn choose_test_driver(main: HWND, index: usize) {
    let w = create(main).unwrap();
    assert!(IsWindowEnabled(GetDlgItem(Some(w), 10).unwrap()).as_bool());
    send(w, 10, CB_SETCURSEL, index + 1, 0);
    refresh(w);
    assert!(WARNING.get());
    command(w, main, 1).unwrap();
    refresh(w);
    for id in [1, 10, 50] {
        assert!(!IsWindowEnabled(GetDlgItem(Some(w), id).unwrap()).as_bool());
    }
    close();
}
pub unsafe fn managed_dialog_test(main: HWND) {
    let w = create(main).unwrap();
    let enabled = |id| IsWindowEnabled(GetDlgItem(Some(w), id).unwrap()).as_bool();
    assert!(enabled(10));
    for id in [11, 12, 13, 14, 20, 21, 40, 41, 42, 50, 55] {
        assert!(!enabled(id), "control {id}");
    }
    for id in [
        1, 15, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 53, 54, 56, 57, 59, 60,
    ] {
        assert!(enabled(id), "control {id}");
    }
    let original = app(|a| {
        let t = &mut a.live.as_mut().unwrap().activity.timing;
        let old = *t;
        t.graph_wait = 201;
        t.wdm_read = 302;
        t.wdm_write = 403;
        t.output = 54;
        t.overruns = 75;
        t.missed = 86;
        t.overloads = 97;
        t.processing = 1234;
        t.max_processing = 5678;
        t.clients = 234;
        t.max_clients = 456;
        old
    });
    // This fixture owns the engine in the same process as its fake DAW.
    check(w, 33, false);
    refresh(w);
    assert!(WARNING.get());
    check(w, 33, true);
    refresh(w);
    assert!(!WARNING.get());
    check(w, 27, true);
    refresh(w);
    check_idle_refresh(w);
    let mut buffer = [0u16; 128];
    let len = GetDlgItemTextW(w, 71, &mut buffer);
    let text = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(["1234", "5678", "234", "456"]
        .iter()
        .all(|v| text.contains(v)));
    let len = GetDlgItemTextW(w, 74, &mut buffer);
    let stages = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(["201", "302", "403", "54"]
        .iter()
        .all(|v| stages.contains(v)));
    let len = GetDlgItemTextW(w, 73, &mut buffer);
    let diagnostics = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(diagnostics.contains("75") && diagnostics.contains("86") && diagnostics.contains("97"));
    app(|a| a.live.as_mut().unwrap().activity.timing = original);
    assert!(WARNING.get());
    if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
        crate::tests::preview(w, PathBuf::from(path).with_file_name("managed.bmp"));
    }
    check(w, 27, false);
    refresh(w);
    assert!(!WARNING.get());
    for id in [40, 41, 42, 50, 55] {
        command(w, main, id).unwrap();
    }
    assert!(app(|a| live::daw_running(a)));
    close();
}
unsafe fn check_idle_refresh(w: HWND) {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    unsafe extern "system" fn observe(
        w: HWND,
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
        DefSubclassProc(w, msg, wp, lp)
    }
    let mut writes = 0usize;
    let controls = [10, 11, 12, 13, 14, 15, 40, 41, 42, 50, 70, 71, 73, 74]
        .map(|id| GetDlgItem(Some(w), id).unwrap());
    for c in controls {
        assert!(SetWindowSubclass(c, Some(observe), 99, (&raw mut writes) as usize).as_bool());
    }
    SendMessageW(w, WM_TIMER, Some(WPARAM(72)), None);
    for c in controls {
        assert!(RemoveWindowSubclass(c, Some(observe), 99).as_bool());
    }
    assert_eq!(writes, 0, "timer rewrote unchanged settings");
}

pub fn dialog_roundtrip() {
    unsafe {
        let w = create(HWND::default()).unwrap();
        assert!(!IsWindowVisible(w).as_bool());
        for id in [51, 52] {
            assert!(GetDlgItem(Some(w), id).is_err());
        }
        assert_eq!(read(w).unwrap(), Prefs::default());
        check_idle_refresh(w);
        let tabs = [32, 25, 26].map(|id| {
            let mut rect = RECT::default();
            GetWindowRect(GetDlgItem(Some(w), id).unwrap(), &mut rect).unwrap();
            rect
        });
        assert!(
            tabs.windows(2).all(|pair| pair[0].right < pair[1].left),
            "overlapping NETWORK / LOOPER / NETWORK 2 controls"
        );
        let mut audio = RECT::default();
        GetWindowRect(GetDlgItem(Some(w), 60).unwrap(), &mut audio).unwrap();
        assert!(tabs.iter().all(|tab| tab.top > audio.bottom));
        let shown = |id| {
            let mut s = [0u16; 128];
            let n = GetDlgItemTextW(w, id, &mut s) as usize;
            String::from_utf16_lossy(&s[..n])
        };
        assert_eq!(shown(10), "Выберите ASIO x64");
        assert_eq!(shown(60), asio_link_host::tr!(WINDOWS_AUDIO_DEVICES));
        assert_eq!(shown(70), "Выберите ASIO-драйвер.");
        assert_eq!(shown(57), "Проверить обновления");
        assert_eq!(shown(59), "Выход");
        assert_eq!(shown(72), concat!("v", env!("CARGO_PKG_VERSION")));
        assert_eq!(shown(11), "По выбору драйвера");
        assert_eq!(shown(12), "По выбору драйвера");
        assert_eq!((shown(13), shown(14)), ("32".into(), "32".into()));
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            crate::tests::preview(w, path.with_file_name("tool.bmp"));
            asio_link_host::i18n::set_language(Language::from_code("en").unwrap());
            translate(w);
            refresh(w);
            crate::tests::preview(w, path.with_file_name("tool-en.bmp"));
            asio_link_host::i18n::set_language(Language::default());
            translate(w);
            refresh(w);
        }
        let p = Prefs {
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
        fill(w, p.clone());
        assert_eq!(read(w).unwrap(), p);
        assert_eq!(shown(11), "384000");
        assert_eq!(shown(12), "2032");
        assert_eq!(shown(13), "0");
        assert_eq!(shown(14), "64");
        let id = GUID::new().unwrap();
        let expected = app(|a| a.encode(false).unwrap());
        let b = p.bytes(Some(id), &expected);
        let snapshot = Prefs::decode(&b).unwrap();
        assert_eq!(snapshot.prefs, p);
        assert_eq!(snapshot.driver, Some(id));
        assert_eq!(snapshot.profile, expected);
        assert!(Prefs::decode(&b[..b.len() - 1]).is_none());
        send(w, 14, CB_SETCURSEL, 0, 0);
        assert!(read(w).is_err());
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
