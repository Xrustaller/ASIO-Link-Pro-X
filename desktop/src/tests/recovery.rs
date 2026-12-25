use super::*;
#[path = "secondary.rs"]
mod secondary;

#[inline(never)]
fn live_network_delay_undo() {
    use crate::model::SIZE;
    use live::Network::Input;
    let mut a = App::new();
    a.prefs.net2 = true;
    a.show_pair(8).unwrap();
    a.network(4, "127.0.0.2", 0, 0, 35.);
    a.show_pair(4).unwrap();
    let addr = "127.0.0.1:0".parse().unwrap();
    a.network(4, "127.0.0.1:0", 0, 0, 10.);
    let mut original = a.encode(false).unwrap();
    // A legacy profile can store NETWORK IN before DRIVER IN.
    original.as_chunks_mut::<{ SIZE }>().0.swap(0, 3);
    a.restore_tool(&original);
    a.undo.clear();
    let mut l = live::Live::simulated(a.profile.clone());
    l.start_network(false, Input(addr, 10., false)).unwrap();
    a.live = Some(l);
    let input = |a: &App| a.live.as_ref().unwrap().network_settings()[0];

    // Hide the current tab from another instance while dragging. Neither
    // a pending NETWORK delay nor a live WDM preview may leak into the file.
    for group in [4, 2] {
        a.knob = Some(Knob {
            group,
            pair: Some(0),
            initial: a.delay(group, 0),
            y: 0,
        });
        assert!(a.turn(24));
        if group == 4 {
            assert_eq!(a.delay(4, 0), 18.);
            a.prefs.network = false;
        } else {
            a.prefs.net2 = false;
        }
        a.sync_tabs();
        assert!(a.knob.is_none());
        a.finish_turn(false);
        assert_eq!(a.tab(), if group == 4 { 8 } else { 4 });
        assert_eq!(input(&a), Some(Input(addr, 10., false)));
        assert!(a.undo.is_empty() && a.encode(false).unwrap() == original);
    }
    a.prefs.network = true;
    a.prefs.net2 = true;
    a.parameter(3, Some(0), 12.);
    let before_turn = a.encode(false).unwrap();
    a.knob = Some(Knob {
        group: 4,
        pair: Some(0),
        initial: a.delay(4, 0),
        y: 0,
    });
    assert!(a.turn(24));
    a.finish_turn(false);
    assert_eq!(input(&a), Some(Input(addr, 18., false)));
    a.show_pair(8).unwrap();
    let turned = a.encode(false).unwrap();
    let base = a.block(4);
    // The delay exception must not admit changes to a route, the active
    // stream's settings, the second network rack or the hardware outputs.
    for field in [
        base + 16,
        base + 0x8010,
        base + 0x8011,
        base + 0x8012,
        base + 0x80a8,
        base + SIZE - 1,
        PROFILE_SIZE + 0x80a0,
        original.len() - 1,
    ] {
        a.undo.back_mut().unwrap().1[field] ^= 1;
        a.undo();
        assert_eq!(a.undo.len(), 2);
        assert_eq!(input(&a), Some(Input(addr, 18., false)));
        assert!(!a.note.is_empty() && a.encode(false).unwrap() == turned);
        a.undo.back_mut().unwrap().1[field] ^= 1;
    }
    // The receiver rejects invalid delays. Keep the current patch and history.
    let ms = base + 0x80a0..base + 0x80a8;
    a.undo.back_mut().unwrap().1[ms.clone()].copy_from_slice(&251f64.to_le_bytes());
    a.undo();
    assert_eq!(a.undo.len(), 2);
    assert_eq!(input(&a), Some(Input(addr, 18., false)));
    assert!(!a.note.is_empty() && a.encode(false).unwrap() == turned);
    a.undo.back_mut().unwrap().1[ms].copy_from_slice(&10f64.to_le_bytes());

    a.undo();
    assert_eq!(a.delay(4, 0), 10., "{}", a.note);
    assert_eq!(input(&a), Some(Input(addr, 10., false)));
    assert_eq!(a.tab(), 8);
    assert!(a.note.is_empty() && a.encode(false).unwrap() == before_turn);
    a.undo();
    assert!(a.undo.is_empty() && a.encode(false).unwrap() == original);
    assert_eq!(a.tab(), 8);
    assert_eq!(input(&a), Some(Input(addr, 10., false)));
    devices::finish(a.live.as_mut().unwrap(), 1).unwrap();
}

#[inline(never)]
pub(super) unsafe fn reset_notifications(win: HWND) {
    use asio_link_host::Standalone;
    live_network_delay_undo();
    let take = || {
        let id = Standalone::RESET_MESSAGE;
        let mut msg = MSG::default();
        PeekMessageW(&mut msg, Some(win), id, id, PM_REMOVE)
            .as_bool()
            .then_some(msg)
    };
    let format = || {
        app(|a| {
            let stream = a.live.as_ref().unwrap().stream();
            (stream.rate() as u32, stream.frames())
        })
    };
    app(|a| {
        let mut l = live::Live::simulated(a.profile.clone());
        l.stream().watch_resets(win);
        l.mock().silence().unwrap();
        assert_eq!(l.mock().notify(5), 1);
        assert_eq!(l.mock().change_latency([23, 41]), 1);
        a.live = Some(l);
    });
    assert!(take().is_none());
    app(|a| {
        let p = a.live.as_mut().unwrap().mock();
        assert!(p.request_buffer_change());
        assert!(p.request_reset());
        assert!(p.request_buffer_size(128));
    });
    let first = take().unwrap();
    assert!(take().is_none(), "multiple wakeups for one burst");
    assert_eq!(format(), (48000, 256));
    DispatchMessageW(&first);
    assert_eq!(format(), (48000, 128));

    // The timer may have handled the previous request before its message
    // arrived. Even with a new request pending the old wake must be inert.
    app(|a| {
        let l = a.live.as_mut().unwrap();
        l.stream().watch_resets(win);
        l.mock().request_rate(44100);
    });
    let second = take().unwrap();
    DispatchMessageW(&first);
    assert_eq!(format(), (48000, 128));
    DispatchMessageW(&second);
    assert_eq!(format(), (44100, 128));

    // A nested message pump must not re-enter a borrowed model. Losing
    // that wake must leave the normal timer able to recover the session.
    app(|a| {
        let l = a.live.as_mut().unwrap();
        l.stream().watch_resets(win);
        assert!(l.mock().request_reset());
        assert!(l.mock().request_buffer_change());
    });
    let nested = take().unwrap();
    STATE.with(|state| {
        let _borrow = state.borrow();
        DispatchMessageW(&nested);
    });
    assert_eq!(format(), (44100, 128));
    assert!(take().is_none());
    proc(win, WM_TIMER, WPARAM(71), LPARAM(0));
    assert_eq!(format(), (44100, 512));

    // The ASIO panel temporarily owns Live and can run a modal message loop.
    devices::control(|l| {
        l.stream().watch_resets(win);
        l.mock().request_rate(96000);
        DispatchMessageW(&take().unwrap());
        assert!(take().is_none());
        Ok(())
    })
    .unwrap();
    assert_eq!(format(), (44100, 512));
    proc(win, WM_TIMER, WPARAM(71), LPARAM(0));
    assert_eq!(format(), (96000, 512));

    app(|a| {
        let l = a.live.as_mut().unwrap();
        l.stream().watch_resets(win);
        Standalone::unwatch_resets(win);
        assert!(l.mock().request_reset());
        a.live = None;
    });
    assert!(take().is_none());
    DispatchMessageW(&nested);
}

#[inline(never)]
pub(super) unsafe fn first_block_timeout(win: HWND) {
    app(|a| {
        let mut l = live::Live::simulated(a.profile.clone());
        l.started = false;
        l.simulate_missing_blocks();
        assert!(l.tick(&a.profile));
        a.live = Some(l);
    });
    live::start_ready(win);
    live::tick(win, 71);
    app(|a| {
        let l = a.live.as_ref().unwrap();
        assert!(l.started && l.waiting().is_none());
    });
    std::thread::sleep(std::time::Duration::from_millis(3050));
    live::tick(win, 71);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert!(
            l.started && l.waiting().is_none(),
            "no restart after missing first block"
        );
        assert_eq!(l.activity.blocks, 0);
        // A first callback racing the poll cancels the pending timeout.
        l.simulate_missing_blocks();
        assert_eq!(l.pulse(32)[32], 1.);
        assert!(l.tick(&a.profile));
        assert_eq!(l.activity.blocks, 1);
        assert!(l.waiting().is_none());
        a.live = None;
        a.live = Some(live::Live::simulated(daw::direct(32).main));
    });
    for i in 0..6 {
        app(|a| a.live.as_mut().unwrap().simulate_missing_blocks());
        live::tick(win, 71);
        assert_eq!(app(|a| a.live.is_some()), i < 5);
    }
    app(|a| {
        assert!(a.note.contains("нет блоков ASIO"), "{}", a.note);
        a.probe = None;
    });
}

#[inline(never)]
pub(super) unsafe fn unstable_restarts(win: HWND) {
    app(|a| a.live = Some(live::Live::simulated(daw::direct(32).main)));
    for _ in 0..5 {
        app(|a| assert!(a.live.as_mut().unwrap().mock().request_reset()));
        live::tick(win, 71);
    }
    assert!(!app(|a| a.live.as_ref().unwrap().can_recover()));
    std::thread::sleep(std::time::Duration::from_millis(1200));
    app(|a| {
        a.live.as_mut().unwrap().pulse(0);
    });
    live::tick(win, 71);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert_eq!(l.activity.blocks, 1);
        assert!(!l.can_recover(), "one late block cleared the restart limit");
        assert!(l.mock().request_reset());
    });
    live::tick(win, 71);
    app(|a| {
        assert!(a.live.is_none());
        a.probe = None;
    });
}

#[test]
fn resume_after_cancel() {
    let Some(exe) = std::env::var_os("ASIO_TEST_CLIENT_EXE") else {
        return;
    };
    if std::env::var_os("ASIO_TEST_RESUME_EXE").is_none() {
        // Run both the mock DAW and the modal desktop UI on a private desktop.
        let status = std::process::Command::new(exe)
            .current_dir(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap(),
            )
            .args(["-B", "tests/daw_window.py"])
            .env("ASIO_TEST_RESUME_EXE", std::env::current_exe().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    STATE.with(|s| *s.borrow_mut() = Some(App::new()));
    unsafe {
        // These scenarios share one isolated host directory. Resume saves its
        // own GUID, which would turn a clean first run into a discovery retry.
        for mode in ["first", "again", "late", "retry", "resume"] {
            let mut quit = MSG::default();
            let _ = PeekMessageW(&mut quit, None, WM_QUIT, WM_QUIT, PM_REMOVE);
            hardware_reset(HWND::default(), std::path::Path::new(&exe), mode);
        }
    }
}

fn start_test_daw(
    exe: &std::path::Path,
    mode: &str,
) -> (std::process::Child, PathBuf, std::time::Instant) {
    use std::time::{Duration, Instant};
    let marker =
        std::env::temp_dir().join(format!("{:?}.ready", windows::core::GUID::new().unwrap()));
    let mut child = std::process::Command::new(exe)
        .args(["-B", "tests/client_com.py", mode])
        .arg(&marker)
        .current_dir(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap(),
        )
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(16);
    while !marker.exists() {
        assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    (child, marker, deadline)
}

#[test]
#[ignore = "requires the isolated ASIO probe and the x64 COM test client"]
fn idle_driver_reinit() {
    use asio_link_host::{invite::Invite, probe::Probe, DawReset};
    use std::time::{Duration, Instant};
    let exe = PathBuf::from(std::env::var_os("ASIO_TEST_CLIENT_EXE").unwrap());
    secondary::first_init(&exe);
    let (mut child, marker, deadline) = start_test_daw(&exe, "idle");
    let wait_marker = |child: &mut std::process::Child| {
        while !marker.exists() {
            assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let mut probe = Probe::new(daw::direct(32).main).unwrap();
    let mut previous: Option<DawReset> = None;
    for step in 0..4 {
        let stream = probe.stream();
        let key = stream.add_daw_configured(500, step == 2, false).unwrap();
        let invite = Invite {
            key,
            rate: stream.rate(),
            frames: stream.frames() as u32,
            channels: 32,
            profile: daw::direct(32),
        };
        // Simulate a gap after the old stream closes, before the next
        // invitation is published. init must not report a usable stale stream.
        if step == 2 {
            drop(previous.take());
            std::fs::remove_file(&marker).unwrap();
            wait_marker(&mut child);
        }
        let ticket = invite.publish_daw(&exe, child.id()).unwrap();
        if let Some(old) = previous.as_mut() {
            old.replacement(invite.rate as u32, invite.frames);
        }
        std::fs::remove_file(&marker).unwrap();
        while stream.peer_status(key) != Some(1) {
            assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(2));
        }
        let block = probe.measure(2).unwrap();
        assert_eq!(block[32 + 7], 0.5, "first DAW return at step {step}");
        // A redundant init during playback must keep the same stream alive.
        wait_marker(&mut child);
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(probe.silence().unwrap()[32 + 7], 0.);
        if step == 2 {
            // Accept a DAW request, then miss its reopen deadline. The
            // revised ticket arrives only after the client observes failure.
            loop {
                assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
                if let Some(format) = probe.stream().change_request(key, true) {
                    assert_eq!(format, (48000, 512));
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            drop(ticket);
            probe.request_rate(48000);
            probe = probe.reopen(daw::direct(32).main).unwrap();
            wait_marker(&mut child);
            continue;
        }
        if step == 3 {
            // The host can also disappear between stop and disposeBuffers.
            wait_marker(&mut child);
            drop(ticket);
            drop(probe);
            std::fs::remove_file(&marker).unwrap();
            break;
        }
        // CLAIM=3 alone cannot distinguish stop() from disposeBuffers().
        wait_marker(&mut child);
        assert_eq!(probe.stream().peer_status(key), Some(3));
        if step == 0 {
            assert!(probe.request_buffer_change());
        } else {
            probe.request_rate(44100);
        }
        let (activity, deferred) = probe.stream().poll_for_restart(None).unwrap();
        assert!(activity.reset);
        previous = Some(deferred.unwrap());
        drop(ticket);
        probe = probe.reopen(daw::direct(32).main).unwrap();
    }
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("test DAW did not release its ASIO object");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(child.wait().unwrap().success());
}

#[inline(never)]
pub(super) unsafe fn hardware_reset(win: HWND, exe: &std::path::Path, mode: &str) {
    use std::time::{Duration, Instant};
    let (mut child, marker, deadline) = start_test_daw(exe, mode);
    if matches!(mode, "first" | "again" | "late" | "retry") {
        // Use the enumerated ID only. The test host must never activate hardware.
        let catalog = |id| {
            vec![asio_link_host::catalog::Entry {
                id,
                name: "ASIO resume probe".into(),
            }]
        };
        let auto = matches!(mode, "again" | "retry");
        let (id, has_catalog) = app(|a| {
            *a = App::new();
            if std::env::var_os("ASIO_TEST_EMPTY_CATALOG").is_some() {
                a.drivers.clear();
            }
            let has_catalog = !a.drivers.is_empty();
            let id = a.drivers.first().map(|d| d.id).unwrap_or_else(|| {
                windows::core::GUID::from_u128(0x87654321_1234_5678_aabb_0123456789ab)
            });
            a.drivers = if mode == "late" {
                Vec::new()
            } else {
                catalog(id)
            };
            assert_eq!(daw::load(a, child.id()).unwrap(), auto);
            if mode == "first" {
                assert!(a.driver.is_none());
                assert_eq!(daw::saved_driver(a), None);
                a.prefs.wdm = true;
            }
            (id, has_catalog)
        });
        SETUP_DRIVERS.set(catalog(id));
        let win = create_window().unwrap();
        if mode == "again" {
            // A saved interface can still be starting when Windows launches the DAW.
            OPEN_FAILURES.set(2);
        }
        if mode == "retry" {
            app(|a| a.drivers[0].name = "ASIO offline probe".into());
        }
        if mode == "late" {
            // Discovery and a failed open must share the same retry schedule.
            OPEN_FAILURES.set(1);
        }
        daw::startup(win, auto, Instant::now()).unwrap();
        if matches!(mode, "again" | "late") {
            assert_eq!(OPEN_FAILURES.get(), 1);
            assert!(app(|a| a.switching
                && daw::waiting(a)
                && a.live.is_none()
                && !live::can_toggle(a)));
            use asio_link_host::invite::SetupState;
            assert_eq!(SetupState::read(win), SetupState::Opening);
        }
        if mode == "retry" {
            assert!(app(|a| a.live.is_none()));
            app(|a| a.drivers[0].name = "ASIO resume probe".into());
            tool::show(win);
            SendDlgItemMessageW(tool::window(), 25, BM_SETCHECK, WPARAM(1), LPARAM(0));
        }
        if !has_catalog && matches!(mode, "first" | "retry") {
            // CI images without ASIO devices exercise the same handoff directly.
            use asio_link_host::invite::{SetupState, PICKING_ASIO, START_DAW_WDM};
            let guid = id.to_u128();
            let submit = || {
                daw::first_choice(
                    win,
                    START_DAW_WDM,
                    WPARAM((guid >> 64) as usize),
                    LPARAM(guid as isize),
                )
            };
            if mode == "first" {
                assert_ne!(
                    daw::begin_setup(win, child.id() as usize, PICKING_ASIO).0,
                    0
                );
                assert_eq!(SetupState::read(win), SetupState::Picking);
                SETUP_DRIVERS.set(Vec::new());
                submit();
                assert!(matches!(SetupState::read(win), SetupState::Choose { .. }));
                assert!(IsWindowEnabled(win).as_bool() && app(|a| a.live.is_none()));
                SETUP_DRIVERS.set(catalog(id));
                tool::close();
            }
            assert_ne!(daw::begin_setup(win, child.id() as usize, 0).0, 0);
            assert!(matches!(SetupState::read(win), SetupState::Choose { .. }));
            submit();
        }
        let mut vanished = mode == "first" && has_catalog;
        std::fs::remove_file(&marker).unwrap();
        while !marker.exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "DAW exited during {mode}"
            );
            assert!(Instant::now() < deadline, "first init did not complete");
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                assert_ne!(msg.message, WM_QUIT, "DAW setup closed during {mode}");
                if vanished
                    && matches!(
                        msg.message,
                        asio_link_host::invite::START_DAW | asio_link_host::invite::START_DAW_WDM
                    )
                {
                    // The ID is still cached in both windows but no longer registered.
                    SETUP_DRIVERS.set(Vec::new());
                    DispatchMessageW(&msg);
                    assert!(app(|a| a.drivers.is_empty() && a.live.is_none()));
                    assert!(IsWindowEnabled(win).as_bool());
                    SETUP_DRIVERS.set(catalog(id));
                    vanished = false;
                    continue;
                }
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::remove_file(marker).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(!vanished);
        if mode == "first" && has_catalog {
            tool::close();
        }
        if mode == "retry" {
            let menu = tool::window();
            assert!(IsWindowEnabled(menu).as_bool());
            assert_eq!(
                SendDlgItemMessageW(menu, 25, BM_GETCHECK, WPARAM(0), LPARAM(0)).0,
                1
            );
            tool::close();
        }
        app(|a| {
            assert_eq!(OPEN_FAILURES.get(), 0);
            assert!(!a.switching);
            assert_eq!(a.driver, Some(id));
            assert!(live::daw_running(a));
            assert_eq!(daw::saved_driver(a), Some(id));
            a.live = None;
            a.driver = None;
            assert_eq!(daw::restore(a, id), daw::Restoration::Ready);
        });
        DestroyWindow(win).unwrap();
        return;
    }
    app(|a| {
        *a = App::new();
        let _ = daw::load(a, child.id()).unwrap();
        a.driver = Some(windows::core::GUID::new().unwrap());
        a.profile = daw::direct(32).main;
        a.profile
            .set(asio_link_core::oas::Route {
                group: 2,
                bank: 0,
                row: 2,
                column: 2,
                level: 256,
            })
            .unwrap();
        a.profile
            .set(asio_link_core::oas::Route {
                group: 3,
                bank: 1,
                row: 2,
                column: 7,
                level: 256,
            })
            .unwrap();
        if mode == "switch" {
            a.prefs.net2 = true;
            a.show_pair(8).unwrap();
            a.show_pair(4).unwrap();
        }
        let mut l = live::Live::simulated(a.profile.clone());
        daw::publish(a, &mut l, false).unwrap();
        a.live = Some(l);
    });
    if mode == "resume" {
        let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("resume.oas");
        let (original, expected) = app(|a| {
            a.drivers = vec![asio_link_host::catalog::Entry {
                id: a.driver.unwrap(),
                name: "ASIO resume probe".into(),
            }];
            a.save_copy(&path).unwrap();
            let original = a.encode(false).unwrap();
            a.selected = a
                .profile
                .routes()
                .find(|r| r.group == 3 && r.bank == 1 && r.row == 2 && r.column == 7);
            a.edit(128);
            assert!(a.dirty());
            (original, a.encode(false).unwrap())
        });
        let win = create_window().unwrap();
        assert_ne!(SetTimer(Some(win), daw::TIMER, 250, None), 0);
        std::fs::remove_file(marker).unwrap();
        let mut keys = Vec::new();
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                assert_ne!(msg.message, WM_QUIT);
                DispatchMessageW(&msg);
            }
            app(|a| {
                let Some(l) = a.live.as_mut() else { return };
                let key = l.primary.as_ref().unwrap().key;
                if l.stream().peer_status(key) == Some(1) && !keys.contains(&key) {
                    let result = l.pulse(2);
                    assert_eq!(result[32 + 7], 0.5);
                    assert!((result[64 + 2] - 0.25).abs() < 0.0001);
                    keys.push(key);
                }
            });
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(child.wait().unwrap().success());
        assert_eq!(keys.len(), 2);
        app(|a| {
            assert_eq!(a.encode(false).unwrap(), expected);
            assert!(a.dirty() && !a.undo.is_empty());
            assert_eq!(a.daw.as_ref().unwrap().pid, child.id());
            assert_eq!(std::fs::read(&path).unwrap(), original);
            a.undo();
            assert_eq!(a.encode(false).unwrap(), original);
            assert!(!a.dirty());
            a.live = None;
        });
        DestroyWindow(win).unwrap();
        return;
    }
    std::fs::remove_file(marker).unwrap();
    if mode == "switch" {
        check_driver_switch(win, &mut child, deadline);
        return;
    }
    for i in 0..5 {
        while !app(|a| {
            let l = a.live.as_ref().unwrap();
            l.stream().peer_status(l.primary.as_ref().unwrap().key) == Some(1)
        }) {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("DAW exited before step {i}: {status:?}")
            }
            assert!(Instant::now() < deadline, "DAW timeout at step {i}");
            std::thread::sleep(Duration::from_millis(3));
        }
        app(|a| {
            if i == 0 {
                a.parameter(2, Some(16), 25.);
            }
            assert_eq!(a.delay(2, 1), 25.);
            assert_eq!(a.profile.group_level(2), Some(256));
            let l = a.live.as_mut().unwrap();
            let input = if i % 2 == 0 { 2 } else { 34 };
            let result = l.pulse(input);
            assert_eq!(result[2], 1.);
            assert_eq!(result[32 + 7], 0.5, "DAW output at {i}");
            assert!((result[64 + 2] - 0.5).abs() < 0.0001, "MIX 02 at {i}");
        });
        live::tick(win, 71);
        if i == 4 {
            break;
        }
        app(|a| {
            let p = a.live.as_mut().unwrap().mock();
            match i {
                0 => assert!(p.request_buffer_change()),
                1 => p.request_rate(44100),
                2 => assert!(p.request_reset()),
                _ => {
                    p.request_rate(48000);
                    assert!(p.request_buffer_size(128));
                    assert!(p.request_reset());
                }
            }
        });
        live::tick(win, 71);
        app(|a| assert!(a.live.is_some() && live::daw_running(a), "{}", a.note));
    }
    assert!(child.wait().unwrap().success());
    app(|a| {
        a.live = None;
        a.daw = None;
    });
    eprintln!("DAW hardware buffer, rate and reset recovery passed");
}

#[test]
fn asymmetric_channel_layout() {
    let mut a = App::new();
    let l = Layout { w: 1000, h: 628 };
    assert_eq!(a.count(1), 2);
    for (inputs, outputs) in [(0, 64), (64, 0), (2, 8), (63, 4), (1, 1)] {
        a.prefs.inputs = inputs;
        a.prefs.outputs = outputs;
        a.channels = inputs.max(outputs);
        assert_eq!((a.count(6), a.count(7)), (inputs as u8, outputs as u8));
        for g in ROWS {
            for i in 0..a.count(g) {
                let p = Pin(g, i);
                let (x, y, r, b) = l.cell(p, &a);
                assert!(x >= 0 && r <= l.w && b > y && r > x);
                assert_eq!(l.pin(((x + r) / 2, (y + b) / 2), &a), Some(p));
            }
        }
        a.map(2, 0, false);
        assert_eq!(a.routes.len(), inputs.min(32));
        a.map(2, 0, true);
    }
}

#[inline(never)]
pub(super) fn negotiation(exe: &std::path::Path) {
    use asio_link_host::{invite::Invite, probe::Probe};
    use std::time::{Duration, Instant};
    let marker =
        std::env::temp_dir().join(format!("{:?}.ready", windows::core::GUID::new().unwrap()));
    let mut child = std::process::Command::new(exe)
        .args(["-B", "tests/client_com.py", "negotiate"])
        .arg(&marker)
        .current_dir(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap(),
        )
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !marker.exists() {
        assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut probe = Probe::new(daw::direct(32).main).unwrap();
    for expected in [
        Some((44100, 256)),
        Some((44100, 512)),
        Some((44100, 32)),
        None,
    ] {
        let s = probe.stream();
        let key = s.add_daw_configured(500, true, true).unwrap();
        let mut profile = daw::direct(32);
        // Exercise an extended invitation across a real DLL buffer reset.
        if expected == Some((44100, 512)) {
            profile
                .main
                .set(asio_link_core::oas::Route {
                    group: DRIVER_OUT,
                    bank: 1,
                    row: 0,
                    column: 0,
                    level: -1,
                })
                .unwrap();
        }
        let ticket = Invite {
            key,
            rate: s.rate(),
            frames: s.frames() as u32,
            channels: 32,
            profile,
        }
        .publish_daw(exe, child.id())
        .unwrap();
        if marker.exists() {
            std::fs::remove_file(&marker).unwrap()
        }
        if let Some(want) = expected {
            loop {
                assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
                if let Some(req) = s.change_request(key, true) {
                    assert_eq!(req, want);
                    break;
                }
                std::thread::sleep(Duration::from_millis(3));
            }
            drop(ticket);
            if want.0 as f64 != s.rate() {
                probe.request_rate(want.0)
            } else {
                assert!(probe.request_buffer_size(want.1 as usize))
            }
            probe = probe.reopen(daw::direct(32).main).unwrap();
        } else {
            assert!(child.wait().unwrap().success());
        }
    }
}

#[inline(never)]
pub(super) unsafe fn recovery_edges(win: HWND) {
    use asio_link_host::{invite::Invite, multi::Remote};
    let check_clients = |l: &live::Live| {
        assert_eq!(l.clients.len(), 2);
        assert_eq!(Invite::current().unwrap().key, l.clients[0].key);
        assert_eq!(l.stream().peer_input(l.clients[0].key, None), Ok(true));
        assert_eq!(l.stream().peer_input(l.clients[1].key, None), Ok(false));
    };
    let client = || {
        let i = Invite::daw().unwrap();
        Remote::open(
            i.key,
            i.channels as usize,
            i.frames as usize,
            i.rate,
            &i.profile.main,
        )
        .unwrap()
    };
    app(|a| {
        *a = App::new();
        let _ = daw::load(a, std::process::id()).unwrap();
        a.driver = Some(windows::core::GUID::new().unwrap());
        a.profile = daw::direct(32).main;
        let input = std::env::current_exe().unwrap();
        {
            // Hardware opened, but another invitation still occupies the
            // DAW path. The provisional session must not be committed.
            let _occupied = Invite {
                key: [1; 16],
                rate: 48000.,
                frames: 256,
                channels: 32,
                profile: daw::direct(32),
            }
            .publish_daw(&input, std::process::id())
            .unwrap();
            let previous = daw::saved_driver(a);
            assert_ne!(previous, a.driver);
            let mut probe = live::Live::prepared_probe(a.profile.clone());
            assert!(probe.confirm_start(a, true).is_err());
            assert!(!probe.started && probe.primary.is_none());
            assert_eq!(Invite::daw().unwrap().key, [1; 16]);
            assert_eq!(
                daw::saved_driver(a),
                previous,
                "failed launch replaced the saved driver"
            );
        }
        let mut l = live::Live::prepared_probe(a.profile.clone());
        l.confirm_start(a, false).unwrap();
        assert!(l.started && l.primary.is_some());
        let output = PathBuf::from(std::env::var_os("ASIO_TEST_CLIENT_EXE").unwrap());
        l.invite_client(&input, daw::direct(32), true).unwrap();
        l.invite_client(&output, daw::direct(32), false).unwrap();
        // A duplicate must leave the existing invitation and route intact.
        assert!(l.invite_client(&input, daw::direct(32), false).is_err());
        check_clients(&l);
        a.live = Some(l);
    });
    // No reset while the DAW is unclaimed, paused, or just resuming.
    app(|a| {
        let l = a.live.as_mut().unwrap();
        l.simulate_missing_blocks();
        assert!(l.tick(&a.profile));
        assert_eq!(l.activity.daw_progress, Some((0, 0)));
    });
    click_reset(win, Action::ResetAsio, false);
    let selected = app(|a| a.live.as_ref().unwrap().clients[0].key);
    let mut old = client();
    app(|a| {
        let l = a.live.as_mut().unwrap();
        l.simulate_missing_blocks();
        assert!(l.tick(&a.profile));
        assert_eq!(l.activity.daw_progress, Some((1, 0)));
        l.check_daw_timeout();
        old.pause();
        l.simulate_missing_blocks();
        assert!(l.tick(&a.profile));
        assert_eq!(l.activity.daw_progress, Some((3, 0)));
        old.enable().unwrap();
        l.simulate_missing_blocks();
        assert!(l.tick(&a.profile));
        assert!(l.tick(&a.profile));
        assert_eq!(old.take_notices(), 0);
        use asio_link_host::multi::{DriverReply, DRIVER_NOTICE};
        let key = l.primary.as_ref().unwrap().key;
        let s = l.stream();
        s.ask_driver(key).unwrap();
        assert_eq!(old.take_notices(), DRIVER_NOTICE);
        // An answer arriving after cancellation must not accept a later request.
        old.answer_driver(|| {
            assert_eq!(s.driver_reply(key, true).unwrap().0, DriverReply::Timeout);
            s.ask_driver(key).unwrap();
            true
        });
        assert_eq!(old.take_notices(), DRIVER_NOTICE);
        assert_eq!(s.driver_reply(key, false).unwrap().0, DriverReply::Waiting);
        old.answer_driver(|| true);
        // A positive callback alone does not release the DAW's buffers.
        assert_eq!(s.driver_reply(key, false).unwrap().0, DriverReply::Waiting);
        assert_eq!(s.driver_reply(key, true).unwrap().0, DriverReply::Timeout);
        old.release_driver();
        assert_eq!(s.peer_status(key), Some(1));
    });
    click_reset(win, Action::ResetAsio, true);
    assert_eq!(old.take_notices(), 8); // No audio callback was needed.
    app(|a| {
        assert!(a.live.as_mut().unwrap().mock().request_buffer_change());
    });
    live::tick(win, 71);
    assert_eq!(Invite::current().unwrap().frames, 512);
    // The device changes again before the DAW reads the first notification.
    // Only the latest format is valid, including the new secondary invitations.
    app(|a| {
        let l = a.live.as_mut().unwrap();
        check_clients(l);
        l.mock().request_rate(44100);
        assert!(l.mock().request_buffer_size(128));
    });
    live::tick(win, 71);
    assert_eq!(old.take_events(), (8, 44100, 128));
    assert!(!old.is_closed());
    let updated = Invite::current().unwrap();
    assert_eq!((updated.rate, updated.frames), (44100., 128));
    let next = client();
    app(|a| {
        let l = a.live.as_mut().unwrap();
        check_clients(l);
        assert!(l.mock().request_reset()); // second reset before the first block
    });
    live::tick(win, 71);
    assert_eq!(next.take_notices(), 8);
    assert!(old.is_closed());
    assert_eq!(old.take_notices(), 0);
    // The confirmation dialog can stay open across driver resets.
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert_ne!(selected, l.clients[0].key);
        assert!(l.disconnect_client(selected).is_err());
        check_clients(l);
    });
    let starved = client();
    live::tick(win, 71);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        check_clients(l);
        assert_eq!(l.activity.daw_progress, Some((1, 0)));
        l.simulate_missing_blocks();
        assert!(l.lost_row(1, std::time::Instant::now()));
    });
    live::tick(win, 71);
    assert_eq!(starved.take_notices(), 8);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        check_clients(l);
        assert!(l.waiting().is_some());
        let (first, second) = (l.clients[0].key, l.clients[1].key);
        l.disconnect_client(first).unwrap();
        assert_eq!(l.stream().peer_status(first), None);
        assert_eq!(l.clients.len(), 1);
        assert_eq!(l.clients[0].key, second);
        assert_eq!(l.stream().peer_input(second, None), Ok(false));
        a.live = None;
        a.daw = None;
    });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    drop(listener);
    app(|a| {
        let mut l = live::Live::simulated(daw::direct(32).main);
        let mut aux = empty_profile();
        for (group, column) in [(5, 0), (4, 9)] {
            aux.set(asio_link_core::oas::Route {
                group,
                bank: 0,
                row: 0,
                column,
                level: 256,
            })
            .unwrap();
        }
        l.stream().secondary(Some(&aux)).unwrap();
        l.secondary_profile = Some(aux);
        l.start_network(true, live::Network::Input(addr, 0., false))
            .unwrap();
        l.start_network(true, live::Network::Output(addr, 48000, 24))
            .unwrap();
        assert!(l.mock().request_buffer_change());
        a.live = Some(l);
    });
    live::tick(win, 71);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert_eq!(l.stream().frames(), 512);
        assert!(l.jobs[3].is_some() && l.jobs[4].is_some(), "{}", a.note);
        l.pulse(0);
        let received = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            l.mock().silence().unwrap()[9] > 0.99
        });
        assert!(received, "NETWORK 2 after buffer change: {}", a.note);
        devices::finish(l, 3).unwrap();
        devices::finish(l, 4).unwrap();
        a.live = None;
    });
    eprintln!("Control-only reset, repeated reset, client invitations and network recovery passed");
}

#[inline(never)]
pub(super) unsafe fn check_driver_switch(
    win: HWND,
    child: &mut std::process::Child,
    deadline: std::time::Instant,
) {
    use windows::core::GUID;
    let original = app(|a| {
        a.path = None;
        daw::saved(a);
        a.driver.unwrap()
    });
    let replacement = GUID::new().unwrap();
    app(|a| {
        a.drivers = [original, GUID::zeroed(), replacement]
            .into_iter()
            .enumerate()
            .map(|(i, id)| asio_link_host::catalog::Entry {
                id,
                name: format!("Mock {i}"),
            })
            .collect();
    });
    let wait = || {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    for (i, pick) in [2, 1, 2, 0].into_iter().enumerate() {
        while !app(|a| {
            let l = a.live.as_ref().unwrap();
            l.stream().peer_status(l.primary.as_ref().unwrap().key) == Some(1)
        }) {
            wait();
        }
        app(|a| {
            let l = a.live.as_mut().unwrap();
            if i == 2 {
                l.mock_open = Some(|probe| {
                    std::thread::sleep(std::time::Duration::from_millis(3350));
                    probe.request_rate(44100);
                    probe.request_buffer_change()
                });
            } else if i == 3 {
                l.mock_open = Some(|_| false);
            }
        });
        if i == 3 {
            app(|a| a.show_pair(8).unwrap());
            tray::set_running(win, true);
        }
        tool::choose_test_driver(win, pick);
        while app(|a| a.live.as_ref().and_then(|l| l.requested_driver()).is_some()) {
            live::tick(win, 71);
            wait();
        }
        if i == 3 {
            app(|a| {
                assert!(a.live.is_none() && !a.switching && a.failed_stream.is_some());
                assert_eq!(daw::saved_driver(a), Some(replacement));
                assert_eq!((tray::running(), a.preview), (false, None));
                assert!(a.has_pair(8));
            });
            break;
        }
        while !app(|a| {
            let l = a.live.as_ref().unwrap();
            l.stream().peer_status(l.primary.as_ref().unwrap().key) == Some(1)
        }) {
            wait();
        }
        app(|a| {
            assert_eq!(
                a.driver,
                Some(if i == 2 { replacement } else { original }),
                "{}",
                a.note
            );
            if i != 2 {
                assert!(!a.note.is_empty());
            }
            daw::saved(a);
            assert_eq!(daw::saved_driver(a), Some(original));
            let l = a.live.as_mut().unwrap();
            let block = l.pulse(2);
            assert_eq!(block[32 + 7], 0.5);
            assert!((block[64 + 2] - 0.5).abs() <= 1. / 32767.);
        });
        live::tick(win, 71);
        app(|a| assert_eq!(daw::saved_driver(a), a.driver));
    }
    assert!(child.wait().unwrap().success());
    app(|a| {
        a.live = None;
        a.daw = None;
    });
    eprintln!("DAW refusal, rollback, slow format change, MIX return and dual failure passed");
}
