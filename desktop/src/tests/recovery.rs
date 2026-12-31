use super::*;
#[path = "secondary.rs"]
mod secondary;
#[path = "test_daw.rs"]
mod test_daw;
use test_daw::TestDaw;

#[inline(never)]
fn live_network_delay_undo() {
    use crate::model::SIZE;
    use live::Network::Input;
    let mut mixer = App::new();
    mixer.prefs.net2 = true;
    mixer.show_pair(NETWORK2_TAB).unwrap();
    mixer.network(AUX_IN, "127.0.0.2", 0, 0, 35.);
    mixer.show_pair(NETWORK_TAB).unwrap();
    let addr = "127.0.0.1:0".parse().unwrap();
    mixer.network(AUX_IN, "127.0.0.1:0", 0, 0, 10.);
    let mut original = mixer.encode(false).unwrap();
    // A legacy profile can store NETWORK IN before DRIVER IN.
    original.as_chunks_mut::<{ SIZE }>().0.swap(0, 3);
    mixer.restore_tool(&original);
    mixer.undo.clear();
    let mut live = live::Live::simulated(mixer.profile.clone());
    live.start_network(false, Input(addr, 10., false)).unwrap();
    mixer.live = Some(live);
    let input = |mixer: &App| mixer.live.as_ref().unwrap().network_settings()[0];

    // Hide the current tab from another instance while dragging. Neither
    // a pending NETWORK delay nor a live WDM preview may leak into the file.
    for group in [4, 2] {
        mixer.knob = Some(Knob {
            group,
            pair: Some(0),
            initial: mixer.delay(group, 0),
            y: 0,
        });
        assert!(mixer.turn(24));
        if group == 4 {
            assert_eq!(mixer.delay(AUX_IN, 0), 18.);
            mixer.prefs.network = false;
        } else {
            mixer.prefs.net2 = false;
        }
        mixer.sync_tabs();
        assert!(mixer.knob.is_none());
        mixer.finish_turn(false);
        assert_eq!(mixer.tab(), if group == 4 { 8 } else { 4 });
        assert_eq!(input(&mixer), Some(Input(addr, 10., false)));
        assert!(mixer.undo.is_empty() && mixer.encode(false).unwrap() == original);
    }
    mixer.prefs.network = true;
    mixer.prefs.net2 = true;
    mixer.parameter(MIX_OUT, Some(0), 12.);
    let before_turn = mixer.encode(false).unwrap();
    mixer.knob = Some(Knob {
        group: AUX_IN,
        pair: Some(0),
        initial: mixer.delay(AUX_IN, 0),
        y: 0,
    });
    assert!(mixer.turn(24));
    mixer.finish_turn(false);
    assert_eq!(input(&mixer), Some(Input(addr, 18., false)));
    mixer.show_pair(NETWORK2_TAB).unwrap();
    let turned = mixer.encode(false).unwrap();
    let base = mixer.block(AUX_IN);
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
        mixer.undo.back_mut().unwrap().1[field] ^= 1;
        mixer.undo();
        assert_eq!(mixer.undo.len(), 2);
        assert_eq!(input(&mixer), Some(Input(addr, 18., false)));
        assert!(!mixer.note.is_empty() && mixer.encode(false).unwrap() == turned);
        mixer.undo.back_mut().unwrap().1[field] ^= 1;
    }
    // The receiver rejects invalid delays. Keep the current patch and history.
    let delay_range = base + NETWORK_DELAY..base + asio_link_core::oas::WDM_DELAYS;
    mixer.undo.back_mut().unwrap().1[delay_range.clone()].copy_from_slice(&251f64.to_le_bytes());
    mixer.undo();
    assert_eq!(mixer.undo.len(), 2);
    assert_eq!(input(&mixer), Some(Input(addr, 18., false)));
    assert!(!mixer.note.is_empty() && mixer.encode(false).unwrap() == turned);
    mixer.undo.back_mut().unwrap().1[delay_range].copy_from_slice(&10f64.to_le_bytes());

    mixer.undo();
    assert_eq!(mixer.delay(AUX_IN, 0), 10., "{}", mixer.note);
    assert_eq!(input(&mixer), Some(Input(addr, 10., false)));
    assert_eq!(mixer.tab(), 8);
    assert!(mixer.note.is_empty() && mixer.encode(false).unwrap() == before_turn);
    mixer.undo();
    assert!(mixer.undo.is_empty() && mixer.encode(false).unwrap() == original);
    assert_eq!(mixer.tab(), 8);
    assert_eq!(input(&mixer), Some(Input(addr, 10., false)));
    devices::finish(mixer.live.as_mut().unwrap(), 1).unwrap();
}

#[inline(never)]
pub(super) unsafe fn reset_notifications(window: HWND) {
    use asio_link_host::Standalone;
    const RESYNC_REQUEST: i32 = 5;
    live_network_delay_undo();
    let take_message = |id| {
        let mut message = MSG::default();
        PeekMessageW(&mut message, Some(window), id, id, PM_REMOVE)
            .as_bool()
            .then_some(message)
    };
    let take_reset = || take_message(Standalone::RESET_MESSAGE);
    let take_latency = || take_message(Standalone::LATENCY_MESSAGE);
    let latency = || app(|mixer| mixer.live.as_ref().unwrap().stream().latency().unwrap());
    let format = || {
        app(|mixer| {
            let stream = mixer.live.as_ref().unwrap().stream();
            (stream.rate() as u32, stream.frames())
        })
    };
    app(|mixer| {
        let mut live = live::Live::simulated(mixer.profile.clone());
        live.stream().watch_resets(window);
        live.mock().silence().unwrap();
        assert_eq!(live.mock().notify(RESYNC_REQUEST), 1);
        mixer.live = Some(live);
    });
    assert!(take_latency().is_none());
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert_eq!(live.mock().change_latency([23, 41]), 1);
        assert_eq!(live.mock().change_latency([12, 0]), 1);
    });
    assert!(take_reset().is_none());
    let change = take_latency().unwrap();
    assert!(take_latency().is_none(), "multiple wakeups for one burst");
    assert_eq!(latency(), [0, 0]);
    DispatchMessageW(&change);
    assert_eq!(latency(), [12, 0]);
    assert_eq!(format(), (48000, 256));

    // A previous subscription cannot drain a newer change. If a modal
    // window eats the real wake while the model is borrowed, the timer wins.
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.stream().watch_resets(window);
        assert_eq!(live.mock().change_latency([0, 67]), 1);
    });
    DispatchMessageW(&change);
    assert_eq!(latency(), [12, 0]);
    let nested_latency = take_latency().unwrap();
    STATE.with(|state| {
        let _borrow = state.borrow();
        DispatchMessageW(&nested_latency);
    });
    assert_eq!(latency(), [12, 0]);
    proc(window, WM_TIMER, WPARAM(live::TIMER), LPARAM(0));
    assert_eq!(latency(), [0, 67]);

    app(|mixer| {
        let probe = mixer.live.as_mut().unwrap().mock();
        assert_eq!(probe.change_latency([45, 50]), 1);
        assert!(probe.request_buffer_change());
        assert!(probe.request_reset());
        assert!(probe.request_buffer_size(128));
    });
    DispatchMessageW(&take_latency().unwrap());
    assert_eq!(latency(), [0, 67], "the pending reset takes priority");
    let first = take_reset().unwrap();
    assert!(take_reset().is_none(), "multiple wakeups for one burst");
    assert_eq!(format(), (48000, 256));
    DispatchMessageW(&first);
    assert_eq!(format(), (48000, 128));

    // The timer may have handled the previous request before its message
    // arrived. Even with a new request pending the old wake must be inert.
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.stream().watch_resets(window);
        live.mock().request_rate(44100);
    });
    let second = take_reset().unwrap();
    DispatchMessageW(&first);
    assert_eq!(format(), (48000, 128));
    DispatchMessageW(&second);
    assert_eq!(format(), (44100, 128));

    // A nested message pump must not re-enter a borrowed model. Losing
    // that wake must leave the normal timer able to recover the session.
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.stream().watch_resets(window);
        assert!(live.mock().request_reset());
        assert!(live.mock().request_buffer_change());
    });
    let nested = take_reset().unwrap();
    STATE.with(|state| {
        let _borrow = state.borrow();
        DispatchMessageW(&nested);
    });
    assert_eq!(format(), (44100, 128));
    assert!(take_reset().is_none());
    proc(window, WM_TIMER, WPARAM(live::TIMER), LPARAM(0));
    assert_eq!(format(), (44100, 512));

    // The ASIO panel temporarily owns Live and can run a modal message loop.
    devices::control(|live| {
        live.stream().watch_resets(window);
        live.mock().request_rate(96000);
        DispatchMessageW(&take_reset().unwrap());
        assert!(take_reset().is_none());
        Ok(())
    })
    .unwrap();
    assert_eq!(format(), (44100, 512));
    proc(window, WM_TIMER, WPARAM(live::TIMER), LPARAM(0));
    assert_eq!(format(), (96000, 512));

    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.stream().watch_resets(window);
        Standalone::unwatch_resets(window);
        assert_eq!(live.mock().change_latency([14, 22]), 1);
        assert!(live.mock().request_reset());
        mixer.live = None;
    });
    assert!(take_reset().is_none());
    assert!(take_latency().is_none());
    DispatchMessageW(&nested);
}

#[inline(never)]
pub(super) unsafe fn first_block_timeout(window: HWND) {
    app(|mixer| {
        let mut live = live::Live::simulated(mixer.profile.clone());
        live.started = false;
        live.simulate_missing_blocks();
        assert!(live.tick(&mixer.profile));
        mixer.live = Some(live);
    });
    live::start_ready(window);
    live::tick(window, live::TIMER);
    app(|mixer| {
        let live = mixer.live.as_ref().unwrap();
        assert!(live.started && live.waiting().is_none());
    });
    std::thread::sleep(std::time::Duration::from_millis(3050));
    live::tick(window, live::TIMER);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert!(
            live.started && live.waiting().is_none(),
            "no restart after missing first block"
        );
        assert_eq!(live.activity.blocks, 0);
        // A first callback racing the poll cancels the pending timeout.
        live.simulate_missing_blocks();
        assert_eq!(live.pulse(32)[32], 1.);
        assert!(live.tick(&mixer.profile));
        assert_eq!(live.activity.blocks, 1);
        assert!(live.waiting().is_none());
        mixer.live = None;
        mixer.live = Some(live::Live::simulated(daw::direct(32).main));
    });
    for attempt in 0..6 {
        app(|mixer| mixer.live.as_mut().unwrap().simulate_missing_blocks());
        live::tick(window, live::TIMER);
        assert_eq!(app(|mixer| mixer.live.is_some()), attempt < 5);
    }
    app(|mixer| {
        assert!(mixer.note.contains("нет блоков ASIO"), "{}", mixer.note);
        mixer.probe = None;
    });
}

#[inline(never)]
pub(super) unsafe fn unstable_restarts(window: HWND) {
    app(|mixer| mixer.live = Some(live::Live::simulated(daw::direct(32).main)));
    for _ in 0..5 {
        app(|mixer| assert!(mixer.live.as_mut().unwrap().mock().request_reset()));
        live::tick(window, live::TIMER);
    }
    assert!(!app(|mixer| mixer.live.as_ref().unwrap().can_recover()));
    std::thread::sleep(std::time::Duration::from_millis(1200));
    app(|mixer| {
        mixer.live.as_mut().unwrap().pulse(0);
    });
    live::tick(window, live::TIMER);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert_eq!(live.activity.blocks, 1);
        assert!(
            !live.can_recover(),
            "one late block cleared the restart limit"
        );
        assert!(live.mock().request_reset());
    });
    live::tick(window, live::TIMER);
    app(|mixer| {
        assert!(mixer.live.is_none());
        mixer.probe = None;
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
    STATE.with(|state| *state.borrow_mut() = Some(App::new()));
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

fn expect_format_request(
    child: &mut TestDaw,
    stream: &asio_link_host::Standalone,
    key: asio_link_host::multi::Key,
    expected: (u32, i32),
    poll_ms: u64,
) {
    loop {
        child.check_running("format request");
        if let Some(format) = stream.change_request(key, true) {
            assert_eq!(format, expected);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(poll_ms));
    }
}

fn wait_for_primary(child: &mut TestDaw, step: usize, poll_ms: u64) {
    child.wait_until(&format!("DAW start at step {step}"), poll_ms, || {
        app(|mixer| {
            let live = mixer.live.as_ref().unwrap();
            live.stream()
                .peer_status(live.primary.as_ref().unwrap().key)
                == Some(1)
        })
    });
}

#[test]
#[ignore = "requires the isolated ASIO probe and the x64 COM test client"]
fn idle_driver_reinit() {
    use asio_link_host::{invite::Invite, probe::Probe, DawReset};
    let exe = PathBuf::from(std::env::var_os("ASIO_TEST_CLIENT_EXE").unwrap());
    secondary::first_init(&exe);
    let mut child = TestDaw::start(&exe, "idle");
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
            child.next_marker();
        }
        let ticket = invite.publish_daw(&exe, child.id()).unwrap();
        if let Some(old) = previous.as_mut() {
            old.replacement(invite.rate as u32, invite.frames);
        }
        child.acknowledge();
        child.wait_until("idle client start", 2, || {
            stream.peer_status(key) == Some(1)
        });
        let block = probe.measure(2).unwrap();
        assert_eq!(block[32 + 7], 0.5, "first DAW return at step {step}");
        // A redundant init during playback must keep the same stream alive.
        child.wait_marker(2);
        child.acknowledge();
        assert_eq!(probe.silence().unwrap()[32 + 7], 0.);
        if step == 2 {
            // Accept a DAW request, then miss its reopen deadline. The
            // revised ticket arrives only after the client observes failure.
            expect_format_request(&mut child, probe.stream(), key, (48000, 512), 2);
            drop(ticket);
            probe.request_rate(48000);
            probe = probe.reopen(daw::direct(32).main).unwrap();
            child.wait_marker(2);
            continue;
        }
        if step == 3 {
            // The host can also disappear between stop and disposeBuffers.
            child.wait_marker(2);
            drop(ticket);
            drop(probe);
            child.acknowledge();
            break;
        }
        // CLAIM=3 alone cannot distinguish stop() from disposeBuffers().
        child.wait_marker(2);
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
    child.finish();
}

#[inline(never)]
pub(super) unsafe fn hardware_reset(window: HWND, exe: &std::path::Path, mode: &str) {
    use std::time::{Duration, Instant};
    let mut child = TestDaw::start(exe, mode);
    if matches!(mode, "first" | "again" | "late" | "retry") {
        // Use the enumerated ID only. The test host must never activate hardware.
        let catalog = |id| {
            vec![asio_link_host::catalog::Entry {
                id,
                name: "ASIO resume probe".into(),
            }]
        };
        let auto = matches!(mode, "again" | "retry");
        let (id, has_catalog) = app(|mixer| {
            *mixer = App::new();
            if std::env::var_os("ASIO_TEST_EMPTY_CATALOG").is_some() {
                mixer.drivers.clear();
            }
            let has_catalog = !mixer.drivers.is_empty();
            let id = mixer
                .drivers
                .first()
                .map(|driver| driver.id)
                .unwrap_or_else(|| {
                    windows::core::GUID::from_u128(0x87654321_1234_5678_aabb_0123456789ab)
                });
            mixer.drivers = if mode == "late" {
                Vec::new()
            } else {
                catalog(id)
            };
            assert_eq!(daw::load(mixer, child.id()).unwrap(), auto);
            if mode == "first" {
                assert!(mixer.driver.is_none());
                assert_eq!(daw::saved_driver(mixer), None);
                mixer.prefs.wdm = true;
            }
            (id, has_catalog)
        });
        SETUP_DRIVERS.set(catalog(id));
        let window = create_window().unwrap();
        if mode == "again" {
            // A saved interface can still be starting when Windows launches the DAW.
            OPEN_FAILURES.set(2);
        }
        if mode == "retry" {
            app(|mixer| mixer.drivers[0].name = "ASIO offline probe".into());
        }
        if mode == "late" {
            // Discovery and a failed open must share the same retry schedule.
            OPEN_FAILURES.set(1);
        }
        daw::startup(window, auto, Instant::now()).unwrap();
        if matches!(mode, "again" | "late") {
            assert_eq!(OPEN_FAILURES.get(), 1);
            assert!(app(|mixer| mixer.switching
                && daw::waiting(mixer)
                && mixer.live.is_none()
                && !live::can_toggle(mixer)));
            use asio_link_host::invite::SetupState;
            assert_eq!(SetupState::read(window), SetupState::Opening);
        }
        if mode == "retry" {
            assert!(app(|mixer| mixer.live.is_none()));
            app(|mixer| mixer.drivers[0].name = "ASIO resume probe".into());
            tool::show(window);
            SendDlgItemMessageW(tool::window(), 25, BM_SETCHECK, WPARAM(1), LPARAM(0));
        }
        if !has_catalog && matches!(mode, "first" | "retry") {
            // CI images without ASIO devices exercise the same handoff directly.
            use asio_link_host::invite::{SetupState, PICKING_ASIO, START_DAW_WDM};
            let guid = id.to_u128();
            let submit = || {
                daw::first_choice(
                    window,
                    START_DAW_WDM,
                    WPARAM((guid >> u64::BITS) as usize),
                    LPARAM(guid as isize),
                )
            };
            if mode == "first" {
                assert_ne!(
                    daw::begin_setup(window, child.id() as usize, PICKING_ASIO).0,
                    0
                );
                assert_eq!(SetupState::read(window), SetupState::Picking);
                SETUP_DRIVERS.set(Vec::new());
                submit();
                assert!(matches!(
                    SetupState::read(window),
                    SetupState::Choose { .. }
                ));
                assert!(IsWindowEnabled(window).as_bool() && app(|mixer| mixer.live.is_none()));
                SETUP_DRIVERS.set(catalog(id));
                tool::close();
            }
            assert_ne!(daw::begin_setup(window, child.id() as usize, 0).0, 0);
            assert!(matches!(
                SetupState::read(window),
                SetupState::Choose { .. }
            ));
            submit();
        }
        let mut vanished = mode == "first" && has_catalog;
        child.acknowledge();
        while !child.ready() {
            child.check_running("first init");
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                assert_ne!(message.message, WM_QUIT, "DAW setup closed during {mode}");
                if vanished
                    && matches!(
                        message.message,
                        asio_link_host::invite::START_DAW | asio_link_host::invite::START_DAW_WDM
                    )
                {
                    // The ID is still cached in both windows but no longer registered.
                    SETUP_DRIVERS.set(Vec::new());
                    DispatchMessageW(&message);
                    assert!(app(|mixer| mixer.drivers.is_empty() && mixer.live.is_none()));
                    assert!(IsWindowEnabled(window).as_bool());
                    SETUP_DRIVERS.set(catalog(id));
                    vanished = false;
                    continue;
                }
                DispatchMessageW(&message);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        child.acknowledge();
        child.finish();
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
        app(|mixer| {
            assert_eq!(OPEN_FAILURES.get(), 0);
            assert!(!mixer.switching);
            assert_eq!(mixer.driver, Some(id));
            assert!(live::daw_running(mixer));
            assert_eq!(daw::saved_driver(mixer), Some(id));
            mixer.live = None;
            mixer.driver = None;
            assert_eq!(daw::restore(mixer, id), daw::Restoration::Ready);
        });
        DestroyWindow(window).unwrap();
        return;
    }
    app(|mixer| {
        *mixer = App::new();
        let _ = daw::load(mixer, child.id()).unwrap();
        mixer.driver = Some(windows::core::GUID::new().unwrap());
        mixer.profile = daw::direct(32).main;
        mixer
            .profile
            .set(asio_link_core::oas::Route {
                group: SPEAKERS_IN,
                bank: 0,
                row: 2,
                column: 2,
                level: 256,
            })
            .unwrap();
        mixer
            .profile
            .set(asio_link_core::oas::Route {
                group: MIX_OUT,
                bank: 1,
                row: 2,
                column: 7,
                level: 256,
            })
            .unwrap();
        if mode == "switch" {
            mixer.prefs.net2 = true;
            mixer.show_pair(NETWORK2_TAB).unwrap();
            mixer.show_pair(NETWORK_TAB).unwrap();
        }
        let mut live = live::Live::simulated(mixer.profile.clone());
        daw::publish(mixer, &mut live, false).unwrap();
        mixer.live = Some(live);
    });
    if mode == "resume" {
        let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("resume.oas");
        let (original, expected) = app(|mixer| {
            mixer.drivers = vec![asio_link_host::catalog::Entry {
                id: mixer.driver.unwrap(),
                name: "ASIO resume probe".into(),
            }];
            mixer.save_copy(&path).unwrap();
            let original = mixer.encode(false).unwrap();
            mixer.selected = mixer.profile.routes().find(|route| {
                route.group == 3 && route.bank == 1 && route.row == 2 && route.column == 7
            });
            mixer.edit(128);
            assert!(mixer.dirty());
            (original, mixer.encode(false).unwrap())
        });
        let window = create_window().unwrap();
        assert_ne!(SetTimer(Some(window), daw::TIMER, 250, None), 0);
        child.acknowledge();
        let mut keys = Vec::new();
        child.finish_with(5, || {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                assert_ne!(message.message, WM_QUIT);
                DispatchMessageW(&message);
            }
            app(|mixer| {
                let Some(live) = mixer.live.as_mut() else {
                    return;
                };
                let key = live.primary.as_ref().unwrap().key;
                if live.stream().peer_status(key) == Some(1) && !keys.contains(&key) {
                    let result = live.pulse(2);
                    assert_eq!(result[32 + 7], 0.5);
                    assert!((result[64 + 2] - 0.25).abs() < 0.0001);
                    keys.push(key);
                }
            });
        });
        assert_eq!(keys.len(), 2);
        app(|mixer| {
            assert_eq!(mixer.encode(false).unwrap(), expected);
            assert!(mixer.dirty() && !mixer.undo.is_empty());
            assert_eq!(mixer.daw.as_ref().unwrap().pid, child.id());
            assert_eq!(std::fs::read(&path).unwrap(), original);
            mixer.undo();
            assert_eq!(mixer.encode(false).unwrap(), original);
            assert!(!mixer.dirty());
            mixer.live = None;
        });
        DestroyWindow(window).unwrap();
        return;
    }
    child.acknowledge();
    if mode == "switch" {
        check_driver_switch(window, &mut child);
        return;
    }
    for step in 0..5 {
        wait_for_primary(&mut child, step, 3);
        app(|mixer| {
            if step == 0 {
                mixer.parameter(SPEAKERS_IN, Some(16), 25.);
            }
            assert_eq!(mixer.delay(SPEAKERS_IN, 1), 25.);
            assert_eq!(mixer.profile.group_level(2), Some(256));
            let live = mixer.live.as_mut().unwrap();
            let input = if step % 2 == 0 { 2 } else { 34 };
            let result = live.pulse(input);
            assert_eq!(result[2], 1.);
            assert_eq!(result[32 + 7], 0.5, "DAW output at {step}");
            assert!((result[64 + 2] - 0.5).abs() < 0.0001, "MIX 02 at {step}");
        });
        live::tick(window, live::TIMER);
        if step == 4 {
            break;
        }
        app(|mixer| {
            let probe = mixer.live.as_mut().unwrap().mock();
            match step {
                0 => assert!(probe.request_buffer_change()),
                1 => probe.request_rate(44100),
                2 => assert!(probe.request_reset()),
                _ => {
                    probe.request_rate(48000);
                    assert!(probe.request_buffer_size(128));
                    assert!(probe.request_reset());
                }
            }
        });
        live::tick(window, live::TIMER);
        app(|mixer| {
            assert!(
                mixer.live.is_some() && live::daw_running(mixer),
                "{}",
                mixer.note
            )
        });
    }
    child.finish();
    app(|mixer| {
        mixer.live = None;
        mixer.daw = None;
    });
    eprintln!("DAW hardware buffer, rate and reset recovery passed");
}

#[test]
fn asymmetric_channel_layout() {
    let mut mixer = App::new();
    let live = Layout { w: 1000, h: 628 };
    assert_eq!(mixer.count(1), 2);
    for (inputs, outputs) in [(0, 64), (64, 0), (2, 8), (63, 4), (1, 1)] {
        mixer.prefs.inputs = inputs;
        mixer.prefs.outputs = outputs;
        mixer.channels = inputs.max(outputs);
        assert_eq!(
            (mixer.count(6), mixer.count(7)),
            (inputs as u8, outputs as u8)
        );
        for group in ROWS {
            for channel in 0..mixer.count(group) {
                let pin = Pin(group, channel);
                let (left, top, right, bottom) = live.cell(pin, &mixer);
                assert!(left >= 0 && right <= live.w && bottom > top && right > left);
                assert_eq!(
                    live.pin(((left + right) / 2, (top + bottom) / 2), &mixer),
                    Some(pin)
                );
            }
        }
        mixer.map(2, 0, false);
        assert_eq!(mixer.routes.len(), inputs.min(32));
        mixer.map(2, 0, true);
    }
}

#[inline(never)]
pub(super) fn negotiation(exe: &std::path::Path) {
    use asio_link_host::{invite::Invite, probe::Probe};
    let mut child = TestDaw::start(exe, "negotiate");
    let mut probe = Probe::new(daw::direct(32).main).unwrap();
    for expected in [
        Some((44100, 256)),
        Some((44100, 512)),
        Some((44100, 32)),
        None,
    ] {
        let stream = probe.stream();
        let key = stream.add_daw_configured(500, true, true).unwrap();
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
            rate: stream.rate(),
            frames: stream.frames() as u32,
            channels: 32,
            profile,
        }
        .publish_daw(exe, child.id())
        .unwrap();
        if child.ready() {
            child.acknowledge();
        }
        if let Some(want) = expected {
            expect_format_request(&mut child, stream, key, want, 3);
            drop(ticket);
            if want.0 as f64 != stream.rate() {
                probe.request_rate(want.0)
            } else {
                assert!(probe.request_buffer_size(want.1 as usize))
            }
            probe = probe.reopen(daw::direct(32).main).unwrap();
        } else {
            child.finish();
        }
    }
}

#[inline(never)]
pub(super) unsafe fn recovery_edges(window: HWND) {
    use asio_link_host::{invite::Invite, multi::Remote};
    let check_clients = |live: &live::Live| {
        assert_eq!(live.clients.len(), 2);
        assert_eq!(Invite::current().unwrap().key, live.clients[0].key);
        assert_eq!(
            live.stream().peer_input(live.clients[0].key, None),
            Ok(true)
        );
        assert_eq!(
            live.stream().peer_input(live.clients[1].key, None),
            Ok(false)
        );
    };
    let client = || {
        let invitation = Invite::daw().unwrap();
        Remote::open(
            invitation.key,
            invitation.channels as usize,
            invitation.frames as usize,
            invitation.rate,
            &invitation.profile.main,
        )
        .unwrap()
    };
    app(|mixer| {
        *mixer = App::new();
        let _ = daw::load(mixer, std::process::id()).unwrap();
        mixer.driver = Some(windows::core::GUID::new().unwrap());
        mixer.profile = daw::direct(32).main;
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
            let previous = daw::saved_driver(mixer);
            assert_ne!(previous, mixer.driver);
            let mut probe = live::Live::prepared_probe(mixer.profile.clone());
            assert!(probe.confirm_start(mixer, true).is_err());
            assert!(!probe.started && probe.primary.is_none());
            assert_eq!(Invite::daw().unwrap().key, [1; 16]);
            assert_eq!(
                daw::saved_driver(mixer),
                previous,
                "failed launch replaced the saved driver"
            );
        }
        let mut live = live::Live::prepared_probe(mixer.profile.clone());
        live.confirm_start(mixer, false).unwrap();
        assert!(live.started && live.primary.is_some());
        let output = PathBuf::from(std::env::var_os("ASIO_TEST_CLIENT_EXE").unwrap());
        live.invite_client(&input, daw::direct(32), true).unwrap();
        live.invite_client(&output, daw::direct(32), false).unwrap();
        // A duplicate must leave the existing invitation and route intact.
        assert!(live.invite_client(&input, daw::direct(32), false).is_err());
        check_clients(&live);
        mixer.live = Some(live);
    });
    // No reset while the DAW is unclaimed, paused, or just resuming.
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.simulate_missing_blocks();
        assert!(live.tick(&mixer.profile));
        assert_eq!(live.activity.daw_progress, Some((0, 0)));
    });
    click_reset(window, Action::ResetAsio, false);
    let selected = app(|mixer| mixer.live.as_ref().unwrap().clients[0].key);
    let mut original_client = client();
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.simulate_missing_blocks();
        assert!(live.tick(&mixer.profile));
        assert_eq!(live.activity.daw_progress, Some((1, 0)));
        live.check_daw_timeout();
        original_client.pause();
        live.simulate_missing_blocks();
        assert!(live.tick(&mixer.profile));
        assert_eq!(live.activity.daw_progress, Some((3, 0)));
        original_client.enable().unwrap();
        live.simulate_missing_blocks();
        assert!(live.tick(&mixer.profile));
        assert!(live.tick(&mixer.profile));
        assert_eq!(original_client.take_notices(), 0);
        use asio_link_host::multi::{DriverReply, DRIVER_NOTICE};
        let key = live.primary.as_ref().unwrap().key;
        let stream = live.stream();
        stream.ask_driver(key).unwrap();
        assert_eq!(original_client.take_notices(), DRIVER_NOTICE);
        // An answer arriving after cancellation must not accept a later request.
        original_client.answer_driver(|| {
            assert_eq!(
                stream.driver_reply(key, true).unwrap().0,
                DriverReply::Timeout
            );
            stream.ask_driver(key).unwrap();
            true
        });
        assert_eq!(original_client.take_notices(), DRIVER_NOTICE);
        assert_eq!(
            stream.driver_reply(key, false).unwrap().0,
            DriverReply::Waiting
        );
        original_client.answer_driver(|| true);
        // A positive callback alone does not release the DAW's buffers.
        assert_eq!(
            stream.driver_reply(key, false).unwrap().0,
            DriverReply::Waiting
        );
        assert_eq!(
            stream.driver_reply(key, true).unwrap().0,
            DriverReply::Timeout
        );
        original_client.release_driver();
        assert_eq!(stream.peer_status(key), Some(1));
    });
    click_reset(window, Action::ResetAsio, true);
    assert_eq!(original_client.take_notices(), 8); // No audio callback was needed.
    app(|mixer| {
        assert!(mixer.live.as_mut().unwrap().mock().request_buffer_change());
    });
    live::tick(window, live::TIMER);
    assert_eq!(Invite::current().unwrap().frames, 512);
    // The device changes again before the DAW reads the first notification.
    // Only the latest format is valid, including the new secondary invitations.
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        check_clients(live);
        live.mock().request_rate(44100);
        assert!(live.mock().request_buffer_size(128));
    });
    live::tick(window, live::TIMER);
    assert_eq!(original_client.take_events(), (8, 44100, 128));
    assert!(!original_client.is_closed());
    let updated = Invite::current().unwrap();
    assert_eq!((updated.rate, updated.frames), (44100., 128));
    let replacement_client = client();
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        check_clients(live);
        assert!(live.mock().request_reset()); // second reset before the first block
    });
    live::tick(window, live::TIMER);
    assert_eq!(replacement_client.take_notices(), 8);
    assert!(original_client.is_closed());
    assert_eq!(original_client.take_notices(), 0);
    // The confirmation dialog can stay open across driver resets.
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert_ne!(selected, live.clients[0].key);
        assert!(live.disconnect_client(selected).is_err());
        check_clients(live);
    });
    let starved = client();
    live::tick(window, live::TIMER);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        check_clients(live);
        assert_eq!(live.activity.daw_progress, Some((1, 0)));
        live.simulate_missing_blocks();
        assert!(live.lost_row(1, std::time::Instant::now()));
    });
    live::tick(window, live::TIMER);
    assert_eq!(starved.take_notices(), 8);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        check_clients(live);
        assert!(live.waiting().is_some());
        let (first, second) = (live.clients[0].key, live.clients[1].key);
        live.disconnect_client(first).unwrap();
        assert_eq!(live.stream().peer_status(first), None);
        assert_eq!(live.clients.len(), 1);
        assert_eq!(live.clients[0].key, second);
        assert_eq!(live.stream().peer_input(second, None), Ok(false));
        mixer.live = None;
        mixer.daw = None;
    });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let std::net::SocketAddr::V4(address) = listener.local_addr().unwrap() else {
        unreachable!()
    };
    drop(listener);
    app(|mixer| {
        let mut live = live::Live::simulated(daw::direct(32).main);
        let mut network_profile = empty_profile();
        for (group, column) in [(AUX_OUT, 0), (AUX_IN, 9)] {
            network_profile
                .set(asio_link_core::oas::Route {
                    group,
                    bank: 0,
                    row: 0,
                    column,
                    level: 256,
                })
                .unwrap();
        }
        live.stream().secondary(Some(&network_profile)).unwrap();
        live.secondary_profile = Some(network_profile);
        live.start_network(true, live::Network::Input(address, 0., false))
            .unwrap();
        live.start_network(true, live::Network::Output(address, 48000, 24))
            .unwrap();
        assert!(live.mock().request_buffer_change());
        mixer.live = Some(live);
    });
    live::tick(window, live::TIMER);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert_eq!(live.stream().frames(), 512);
        assert!(
            live.jobs[crate::live::NETWORK2_IN_JOB].is_some()
                && live.jobs[crate::live::NETWORK2_OUT_JOB].is_some(),
            "{}",
            mixer.note
        );
        live.pulse(0);
        let received = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            live.mock().silence().unwrap()[9] > 0.99
        });
        assert!(received, "NETWORK 2 after buffer change: {}", mixer.note);
        devices::finish(live, live::NETWORK2_IN_JOB).unwrap();
        devices::finish(live, live::NETWORK2_OUT_JOB).unwrap();
        mixer.live = None;
    });
    eprintln!("Control-only reset, repeated reset, client invitations and network recovery passed");
}

#[inline(never)]
unsafe fn check_driver_switch(window: HWND, child: &mut TestDaw) {
    use windows::core::GUID;
    let original = app(|mixer| {
        mixer.path = None;
        daw::saved(mixer);
        mixer.driver.unwrap()
    });
    let replacement = GUID::new().unwrap();
    app(|mixer| {
        mixer.drivers = [original, GUID::zeroed(), replacement]
            .into_iter()
            .enumerate()
            .map(|(index, id)| asio_link_host::catalog::Entry {
                id,
                name: format!("Mock {index}"),
            })
            .collect();
    });
    for (step, pick) in [2, 1, 2, 0].into_iter().enumerate() {
        wait_for_primary(child, step, 5);
        app(|mixer| {
            let live = mixer.live.as_mut().unwrap();
            if step == 2 {
                live.mock_open = Some(|probe| {
                    std::thread::sleep(std::time::Duration::from_millis(3350));
                    probe.request_rate(44100);
                    probe.request_buffer_change()
                });
            } else if step == 3 {
                live.mock_open = Some(|_| false);
            }
        });
        if step == 3 {
            app(|mixer| mixer.show_pair(NETWORK2_TAB).unwrap());
            tray::set_running(window, true);
        }
        tool::choose_test_driver(window, pick);
        while app(|mixer| {
            mixer
                .live
                .as_ref()
                .and_then(|live| live.requested_driver())
                .is_some()
        }) {
            live::tick(window, live::TIMER);
            // The final failed replacement may already have released the DAW.
            child.check_deadline("driver change");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if step == 3 {
            app(|mixer| {
                assert!(mixer.live.is_none() && !mixer.switching && mixer.failed_stream.is_some());
                assert_eq!(daw::saved_driver(mixer), Some(replacement));
                assert_eq!((tray::running(), mixer.preview), (false, None));
                assert!(mixer.has_pair(NETWORK2_TAB));
            });
            break;
        }
        wait_for_primary(child, step, 5);
        app(|mixer| {
            assert_eq!(
                mixer.driver,
                Some(if step == 2 { replacement } else { original }),
                "{}",
                mixer.note
            );
            if step != 2 {
                assert!(!mixer.note.is_empty());
            }
            daw::saved(mixer);
            assert_eq!(daw::saved_driver(mixer), Some(original));
            let live = mixer.live.as_mut().unwrap();
            let block = live.pulse(2);
            assert_eq!(block[32 + 7], 0.5);
            assert!((block[64 + 2] - 0.5).abs() <= 1. / 32767.);
        });
        live::tick(window, live::TIMER);
        app(|mixer| assert_eq!(daw::saved_driver(mixer), mixer.driver));
    }
    child.finish();
    app(|mixer| {
        mixer.live = None;
        mixer.daw = None;
    });
    eprintln!("DAW refusal, rollback, slow format change, MIX return and dual failure passed");
}
