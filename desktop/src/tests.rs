mod render;
mod session;
mod tabs;
mod windows_audio;
use render::*;
pub(crate) use render::{capture, preview};
mod recording_tests;
use recording_tests::*;
mod network;
use network::network_stall;
mod recovery;
use recovery::*;

use super::*;
thread_local! {
    pub(super) static OPEN_FAILURES: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    pub(super) static SETUP_DRIVERS: std::cell::Cell<Vec<asio_link_host::catalog::Entry>> =
        const { std::cell::Cell::new(Vec::new()) };
}
#[test]
fn desktop_roundtrip() {
    unsafe {
        if let Some(exe) = std::env::var_os("ASIO_TEST_CLIENT_EXE") {
            negotiation(std::path::Path::new(&exe));
        }
        profiles::roundtrip();
        STATE.with(|state| *state.borrow_mut() = Some(App::new()));
        tool::dialog_roundtrip();
        let window = create_window().unwrap();
        assert!(!IsWindowVisible(window).as_bool());
        tray::check_caption_close(window);
        assert!(!theme::icon(16).0.is_null());
        assert!(!theme::icon(32).0.is_null());
        for size_px in [16, 32] {
            let green = theme::tray_icon(size_px, true);
            assert!(!green.0.is_null());
            assert_ne!(green, theme::icon(size_px));
        }
        let mut title = [0u16; 64];
        let title_len = GetWindowTextW(window, &mut title);
        assert_eq!(
            String::from_utf16_lossy(&title[..title_len as usize]),
            concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION"))
        );
        check_surface(window);
        theme::test_menu(window);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            preview(window, path.with_file_name("empty.bmp"));
            mix_preview(window, path.with_file_name("mix03.bmp"));
        }
        app(|mixer| *mixer = App::example());
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            app(|mixer| {
                mixer.selected = mixer.routes.iter().copied().find(|route| {
                    route.group == 3 && route.bank == 1 && route.row == 5 && route.column == 7
                });
            });
            localized_preview(window, PathBuf::from(path).with_file_name("mix-route.bmp"));
            app(|mixer| mixer.selected = None);
        }
        let (grid, width, height) = layout(window);
        app(|mixer| {
            let controls = grid.controls(mixer);
            assert!(!controls
                .iter()
                .any(|control| matches!(control.1, Action::List | Action::Source)));
            let visibility_button = controls
                .iter()
                .find(|control| control.1 == Action::Flow)
                .unwrap();
            assert!(
                visibility_button.2.is_empty()
                    && visibility_button.3
                    && visibility_button.0 .2 - visibility_button.0 .0 == 37
            );
            let record_button = controls
                .iter()
                .find(|control| control.1 == Action::Record)
                .unwrap();
            assert!(
                record_button.2.is_empty()
                    && record_button.0 .2 - record_button.0 .0 == 37
                    && !record_button.3
            );
            let undo = controls
                .iter()
                .find(|control| control.1 == Action::Undo)
                .unwrap();
            assert!(undo.2.is_empty() && undo.0 .2 - undo.0 .0 == 37);
            assert!(!grid.route_menu((30, 70), mixer));
            assert!((100..grid.h - 50)
                .step_by(8)
                .any(|y| grid.route_menu((28, y), mixer)));
        });
        let visible = app(|mixer| mixer.flow);
        action(window, Action::Flow);
        assert_ne!(app(|mixer| mixer.flow), visible);
        action(window, Action::Flow);
        assert_eq!(app(|mixer| mixer.flow), visible);
        // Convert a logical cell centre to client pixels. WM_MOUSE messages
        // pack X in the low word and Y in the high word of LPARAM.
        let point = |pin: Pin| {
            let (x, y) = app(|mixer| {
                let (left, top, right, bottom) = grid.cell(pin, mixer);
                let center = ((left + right) / 2, (top + bottom) / 2);
                assert_eq!(grid.pin(center, mixer), Some(pin));
                center
            });
            LPARAM((((y * height / grid.h) << 16) | (x * width / grid.w)) as isize)
        };
        proc(window, WM_MOUSEMOVE, WPARAM(0), point(Pin(SPEAKERS_IN, 29)));
        app(|mixer| {
            assert_eq!(mixer.endpoints.pin, Some(Pin(SPEAKERS_IN, 29)));
            mixer.refresh();
            assert_eq!(mixer.hover_pin, None);
        });
        REDRAW_REQUESTED.set(false);
        proc(window, WM_TIMER, WPARAM(endpoint_names::TIMER), LPARAM(0));
        assert!(!REDRAW_REQUESTED.get());
        app(|mixer| assert_eq!(mixer.endpoints.pin, None));
        for (group, key) in [(2, "ASIO_TEST_RENDER_15"), (3, "ASIO_TEST_CAPTURE_15")] {
            let Ok(expected) = std::env::var(key) else {
                continue;
            };
            // Stereo endpoint 15 occupies zero-based channels 28 and 29.
            for channel in [28, 29] {
                proc(window, WM_MOUSEMOVE, WPARAM(0), point(Pin(group, channel)));
                app(|mixer| assert_eq!(mixer.endpoints.pin, Some(Pin(group, channel))));
                for _ in 0..50 {
                    proc(window, WM_TIMER, WPARAM(endpoint_names::TIMER), LPARAM(0));
                    if app(|mixer| mixer.endpoints.label(mixer.wdm_width()).is_some()) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                app(|mixer| {
                    assert_eq!(
                        mixer.endpoints.label(mixer.wdm_width()).unwrap(),
                        format!(
                            "{expected}   ·   15 · {} {}   ({})",
                            asio_link_host::tr!(WDM_CHANNEL),
                            channel - 28 + 1,
                            channel + 1
                        )
                    )
                });
                if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
                    preview(
                        window,
                        PathBuf::from(path).with_file_name(format!("hover-{group}-{channel}.bmp")),
                    );
                }
                proc(
                    window,
                    windows::Win32::UI::Controls::WM_MOUSELEAVE,
                    WPARAM(0),
                    LPARAM(0),
                );
                app(|mixer| assert_eq!(mixer.endpoints.pin, None));
            }
        }
        let drag = |source_pin: Pin, target_pin: Pin| {
            let end = point(target_pin);
            proc(window, WM_LBUTTONDOWN, WPARAM(1), point(source_pin));
            proc(window, WM_MOUSEMOVE, WPARAM(1), end);
            proc(window, WM_LBUTTONUP, WPARAM(0), end);
        };
        let at = |x: i32, y: i32| {
            LPARAM((((y * height / grid.h) << 16) | (x * width / grid.w)) as isize)
        };
        let input = Pin(DRIVER_IN, 0);
        let (socket_point, original) = app(|mixer| {
            let (left, _, right, bottom) = grid.cell(input, mixer);
            let x = (left + right) / 2 - ((right - left) / 4).min(9);
            let y = bottom - 6;
            let (route, pin) = grid.wire((x, y), mixer).unwrap();
            assert_eq!(pin, input);
            (at(x, y), route)
        });
        proc(window, WM_LBUTTONDOWN, WPARAM(1), socket_point);
        app(|mixer| assert_eq!(mixer.drag.unwrap().origin, input));
        proc(window, WM_LBUTTONUP, WPARAM(0), socket_point);
        proc(window, WM_LBUTTONDBLCLK, WPARAM(1), socket_point);
        proc(window, WM_LBUTTONUP, WPARAM(0), socket_point);
        app(|mixer| {
            assert!(!mixer.routes.contains(&original));
            mixer.undo();
            assert!(mixer.routes.contains(&original));
        });
        // A fast second press on a connected dot can arrive as DBLCLK.
        // Releasing on another channel must complete the drag, not delete the feed.
        proc(window, WM_LBUTTONDOWN, WPARAM(1), socket_point);
        proc(window, WM_LBUTTONUP, WPARAM(0), socket_point);
        proc(window, WM_LBUTTONDBLCLK, WPARAM(1), socket_point);
        proc(window, WM_LBUTTONUP, WPARAM(0), point(Pin(DRIVER_OUT, 1)));
        app(|mixer| {
            assert!(mixer.routes.contains(&original));
            assert_eq!(
                ends(mixer.selected.unwrap()),
                [Pin(DRIVER_OUT, 1), Pin(HOST_IN, 0)]
            );
            mixer.undo();
            assert!(!mixer.dirty());
        });
        drag(Pin(HOST_OUT, 15), Pin(DRIVER_OUT, 0));
        app(|mixer| {
            let route = mixer.selected.unwrap();
            assert_eq!(ends(route), [Pin(DRIVER_OUT, 0), Pin(HOST_OUT, 15)]);
            assert!(mixer.dirty());
            mixer.undo();
            assert!(mixer.profile.legacy_outputs() && !mixer.dirty());
        });
        let network_control = app(|mixer| {
            grid.controls(mixer)
                .into_iter()
                .find(|control| control.1 == Action::Delay(4, 0))
                .unwrap()
                .0
        });
        let knob = |delta_y| at(network_control.0 + 9, network_control.1 + 10 + delta_y);
        proc(window, WM_MOUSEMOVE, WPARAM(0), knob(0));
        app(|mixer| assert_eq!(mixer.hover, Some(Action::Delay(4, 0))));
        proc(window, WM_LBUTTONDOWN, WPARAM(1), knob(0));
        proc(window, WM_LBUTTONUP, WPARAM(0), knob(-30));
        app(|mixer| {
            assert_eq!(mixer.delay(AUX_IN, 0), -10.);
            mixer.undo();
            assert_eq!(mixer.delay(AUX_IN, 0), 0.);
        });
        proc(
            window,
            windows::Win32::UI::Controls::WM_MOUSELEAVE,
            WPARAM(0),
            LPARAM(0),
        );
        app(|mixer| assert_eq!(mixer.hover, None));
        let master = app(|mixer| {
            grid.controls(mixer)
                .into_iter()
                .find(|control| control.1 == Action::Master(3))
                .unwrap()
                .0
        });
        let gain = |delta_y| at(master.2 - 9, master.1 + 10 + delta_y);
        proc(window, WM_LBUTTONDOWN, WPARAM(1), gain(0));
        proc(window, WM_MOUSEMOVE, WPARAM(1), gain(24));
        app(|mixer| assert!(mixer.profile.group_level(3).unwrap() < 256));
        proc(window, WM_LBUTTONUP, WPARAM(0), gain(30));
        app(|mixer| {
            assert_eq!(mixer.profile.group_level(3), Some(230));
            assert_eq!(mixer.delay(MIX_OUT, 0), 25.);
            assert_eq!(mixer.undo.len(), 1);
            mixer.undo();
            assert_eq!(mixer.profile.group_level(3), Some(256));
        });
        let knob = app(|mixer| {
            grid.controls(mixer)
                .into_iter()
                .find(|control| control.1 == Action::Delay(3, 0))
                .unwrap()
                .0
        });
        let drag_point = |delta_y| at(knob.0 + 10, knob.1 + 9 + delta_y);
        proc(window, WM_LBUTTONDOWN, WPARAM(1), drag_point(0));
        proc(window, WM_MOUSEMOVE, WPARAM(1), drag_point(-30));
        app(|mixer| assert_eq!(mixer.delay(MIX_OUT, 0), 15.));
        proc(window, WM_MOUSEMOVE, WPARAM(1), drag_point(18));
        proc(window, WM_LBUTTONUP, WPARAM(0), drag_point(18));
        app(|mixer| {
            assert_eq!(mixer.delay(MIX_OUT, 0), 31.);
            assert_eq!(mixer.delay(MIX_OUT, 1), 25.);
            assert_eq!(mixer.undo.len(), 1);
            mixer.undo();
            assert_eq!(mixer.delay(MIX_OUT, 0), 25.);
        });
        proc(window, WM_LBUTTONDOWN, WPARAM(1), drag_point(0));
        proc(window, WM_MOUSEMOVE, WPARAM(1), drag_point(120));
        app(|mixer| assert_eq!(mixer.delay(MIX_OUT, 0), 50.));
        proc(window, WM_CAPTURECHANGED, WPARAM(0), LPARAM(0));
        app(|mixer| assert_eq!(mixer.delay(MIX_OUT, 0), 25.));
        proc(window, WM_LBUTTONDOWN, WPARAM(1), drag_point(0));
        proc(window, WM_MOUSEMOVE, WPARAM(1), drag_point(-12));
        app(|mixer| assert_eq!(mixer.delay(MIX_OUT, 0), 21.));
        proc(window, WM_KEYDOWN, WPARAM(27), LPARAM(0));
        app(|mixer| {
            assert_eq!(mixer.delay(MIX_OUT, 0), 25.);
            assert!(mixer.undo.is_empty());
        });
        proc(window, WM_LBUTTONDOWN, WPARAM(1), drag_point(0));
        proc(window, WM_LBUTTONUP, WPARAM(0), drag_point(-300));
        app(|mixer| assert_eq!(mixer.delay(MIX_OUT, 0), -50.));
        proc(window, WM_RBUTTONDOWN, WPARAM(0), drag_point(0));
        app(|mixer| {
            assert_eq!(mixer.delay(MIX_OUT, 0), 25.);
            mixer.undo();
            mixer.undo();
        });
        let (wire, route, count) = app(|mixer| {
            let x = 16 + (grid.w - 32) * 21 / 64;
            let y = grid
                .controls(mixer)
                .into_iter()
                .find(|control| control.1 == Action::Delay(2, 5))
                .unwrap()
                .0
                 .3
                + 10;
            assert!(!grid.route_menu((x, y), mixer));
            let (route, _) = grid.wire((x, y), mixer).unwrap();
            assert_eq!((route.group, route.row), (2, 10));
            assert!(grid.pin((x, y), mixer).is_none());
            assert!(!grid
                .controls(mixer)
                .iter()
                .any(|control| inside((x, y), control.0)));
            (at(x, y), route, mixer.routes.len())
        });
        proc(window, WM_LBUTTONDOWN, WPARAM(1), wire);
        proc(window, WM_LBUTTONUP, WPARAM(0), wire);
        app(|mixer| assert_eq!(mixer.routes.len(), count));
        proc(window, WM_LBUTTONDBLCLK, WPARAM(1), wire);
        proc(window, WM_LBUTTONUP, WPARAM(0), wire);
        app(|mixer| {
            assert_eq!(mixer.routes.len(), count - 1);
            assert!(!mixer.routes.contains(&route));
            mixer.undo();
            assert!(mixer.routes.contains(&route));
        });
        // Grabbing the line itself still moves just the chosen endpoint.
        let [rack, bus] = ends(route);
        proc(window, WM_LBUTTONDOWN, WPARAM(1), wire);
        let near = app(|mixer| mixer.drag.unwrap().origin);
        let target = Pin(near.0, 20);
        proc(window, WM_LBUTTONUP, WPARAM(0), point(target));
        app(|mixer| {
            assert!(!mixer.routes.contains(&route));
            assert_eq!(mixer.routes.len(), count);
            assert_eq!(
                ends(mixer.selected.unwrap()),
                if near == rack {
                    [target, bus]
                } else {
                    [rack, target]
                }
            );
            mixer.undo();
            assert!(mixer.routes.contains(&route));
        });
        let base = app(|mixer| {
            mixer.prefs.looper = true;
            mixer.prefs.net2 = true;
            let base = mixer.encode(false).unwrap();
            mixer.show_pair(NETWORK2_TAB).unwrap();
            mixer.network(AUX_OUT, "127.0.0.1:5051", 96000, 32, 0.);
            mixer.show_pair(LOOPER_TAB).unwrap();
            assert!(mixer.dirty());
            assert_eq!(mixer.count(4), 32);
            base
        });
        drag(Pin(AUX_IN, 23), Pin(HOST_IN, 7));
        drag(Pin(AUX_OUT, 23), Pin(HOST_OUT, 0));
        app(|mixer| {
            assert_eq!(mixer.loop_signal, 1 << 23);
            assert_eq!(mixer.levels.unwrap()[7], 1.);
        });
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            localized_preview(window, path.with_file_name("looper.bmp"));
        }
        app(|mixer| mixer.channels = 64);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            preview(window, PathBuf::from(path).with_file_name("channels64.bmp"));
        }
        drag(Pin(AUX_OUT, 63), Pin(HOST_OUT, 62));
        app(|mixer| {
            let bytes = mixer.encode(false).unwrap();
            assert_eq!(&bytes[..5 * SIZE], base.as_slice());
            assert_eq!(bytes.len(), 9 * SIZE);
            let document = asio_link_core::oas::Document::parse(bytes.clone()).unwrap();
            let looper = document.auxiliary(false).unwrap();
            assert!(looper.routes().any(|route| route.group == 5
                && route.row == 63
                && route.column == 62
                && route.bank == 1));
            assert!(looper
                .routes()
                .any(|route| route.group == 4 && route.row == 23 && route.column == 7));
            assert!(looper
                .routes()
                .any(|route| route.group == 5 && route.row == 23 && route.column == 0));
            for rack in [4, 8, 6, 8, 4] {
                mixer.show_pair(rack).unwrap();
                assert!(mixer
                    .tab_routes()
                    .any(|(id, route)| id == 6 && route.row == 63 && route.column == 62));
                assert_eq!(mixer.encode(false).unwrap(), bytes);
            }
            let temp_profile =
                std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
            mixer.show_pair(LOOPER_TAB).unwrap();
            mixer.save_copy(&temp_profile).unwrap();
            assert!(!mixer.dirty());
            mixer.undo();
            assert!(mixer.dirty());
            for _ in 0..5 {
                mixer.undo()
            }
            assert_eq!(mixer.encode(false).unwrap(), base);
            mixer.load(&temp_profile).unwrap();
            mixer.show_pair(NETWORK2_TAB).unwrap();
            assert_eq!(mixer.encode(false).unwrap(), bytes);
            let rate_offset = mixer.block(AUX_OUT) + NETWORK_RATE;
            assert_eq!(
                &mixer.profile.bytes()[rate_offset..rate_offset + 4],
                &96000u32.to_le_bytes()
            );
            assert!(!mixer.dirty());
            std::fs::remove_file(temp_profile).unwrap();
            mixer.show_pair(NETWORK_TAB).unwrap();
            mixer.probe = None;
            mixer.live = Some(live::Live::simulated(mixer.profile.clone()));
            for id in [6, 8, 4] {
                mixer.show_pair(id).unwrap();
                assert_eq!(mixer.tab(), id);
                assert_eq!(mixer.rack, 4);
                assert_eq!(mixer.encode(false).unwrap(), bytes);
                assert_eq!(mixer.profile.bytes(), base);
            }
            mixer.live = None;
            mixer.hover_pin = Some(Pin(HOST_IN, 7));
        });
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            preview(window, PathBuf::from(path).with_file_name("inactive.bmp"));
        }
        app(|mixer| {
            *mixer = App::example();
            mixer.source = Some(34);
            mixer.measure();
            assert_eq!(mixer.levels.unwrap()[2], 1.);
        });
        // SPEAKERS IN and DRIVER IN feed the same HOST IN. Adding physical
        // monitoring must leave both feeds and the older DAW outputs intact.
        drag(Pin(SPEAKERS_IN, 2), Pin(DRIVER_IN, 0));
        app(|mixer| {
            assert_eq!(
                ends(mixer.selected.unwrap()),
                [Pin(DRIVER_IN, 0), Pin(HOST_IN, 2)]
            );
            mixer.edit(128);
        });
        drag(Pin(SPEAKERS_IN, 2), Pin(DRIVER_OUT, 1));
        app(|mixer| {
            assert_eq!(
                ends(mixer.selected.unwrap()),
                [Pin(DRIVER_OUT, 1), Pin(HOST_IN, 2)]
            );
            let samples = mixer.levels.unwrap();
            assert_eq!((samples[2], samples[33]), (1., 1.));
            mixer.source = Some(0);
            mixer.measure();
            let samples = mixer.levels.unwrap();
            assert_eq!((samples[0], samples[2], samples[33]), (1., 0.5, 0.5));
            mixer.source = Some(65);
            mixer.measure();
            assert_eq!(mixer.levels.unwrap()[33], 1.);
            mixer.source = Some(34);
            mixer.undo();
            mixer.undo();
            mixer.undo();
            assert!(!mixer.dirty());
        });
        drag(Pin(HOST_IN, 2), Pin(HOST_IN, 5));
        app(|mixer| {
            assert_eq!(mixer.levels.unwrap()[5], 1.);
            assert_eq!(mixer.levels.unwrap()[2], 1.);
            mixer.edit(128);
            assert_eq!(mixer.levels.unwrap()[5], 0.5);
        });
        drag(Pin(HOST_IN, 5), Pin(HOST_IN, 7));
        app(|mixer| mixer.channels = 64);
        proc(window, WM_LBUTTONDOWN, WPARAM(1), point(Pin(HOST_IN, 7)));
        proc(window, WM_LBUTTONUP, WPARAM(0), point(Pin(HOST_IN, 63)));
        app(|mixer| {
            let route = mixer.selected.unwrap();
            assert_eq!((route.row, route.column, route.level), (2, 63, 128));
            mixer.undo();
        });
        app(|mixer| mixer.channels = 32);
        app(|mixer| {
            assert_eq!(mixer.levels.unwrap()[7], 0.5);
            mixer.undo();
            mixer.undo();
            mixer.undo();
            assert!(!mixer.dirty());
            let route_count = mixer.routes.len();
            // Pair index 16 represents all 16 stereo pairs.
            mixer.parameter(MIX_OUT, Some(16), 12.5);
            assert_eq!(mixer.delay(MIX_OUT, 15), 12.5);
            mixer.undo();
            mixer.map(2, 0, true);
            mixer.undo();
            assert_eq!(mixer.routes.len(), route_count);
            assert!(!mixer.dirty());
        });
        drag(Pin(SPEAKERS_IN, 3), Pin(HOST_IN, 9));
        proc(window, WM_KEYDOWN, WPARAM(46), LPARAM(0));
        app(|mixer| assert!(!mixer.dirty()));
        app(|mixer| {
            let mut document_bytes = mixer.encode(false).unwrap();
            for id in 6u32..=9 {
                let base = mixer.block(AUX_IN + id % 2);
                let mut record = document_bytes[base..base + SIZE].to_vec();
                record[8..12].copy_from_slice(&id.to_le_bytes());
                document_bytes.extend(record);
            }
            let temp_profile =
                std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
            std::fs::write(&temp_profile, &document_bytes).unwrap();
            mixer.load(&temp_profile).unwrap();
            let sync_offset = mixer.block(AUX_IN) + NETWORK_SYNC;
            mixer.toggle_sync();
            let changed = mixer.encode(false).unwrap();
            assert_ne!(changed[sync_offset], document_bytes[sync_offset]);
            assert_eq!(
                changed
                    .iter()
                    .zip(&document_bytes)
                    .filter(|(x, y)| x != y)
                    .count(),
                1
            );
            mixer.undo();
            assert_eq!(mixer.encode(false).unwrap(), document_bytes);
            mixer.network(AUX_OUT, "127.0.0.1:5051", 48000, 24, 0.);
            let copy = mixer.encode(false).unwrap();
            assert_ne!(copy, document_bytes);
            assert_eq!(copy[PROFILE_SIZE..], document_bytes[PROFILE_SIZE..]);
            assert!(mixer.encode(true).is_err());
            mixer.undo();
            assert_eq!(mixer.encode(false).unwrap(), document_bytes);
            std::fs::remove_file(temp_profile).unwrap();
            *mixer = App::example();
            mixer.measure();
        });
        for file in std::env::var("ASIO_TEST_PROFILES")
            .unwrap_or_default()
            .split(';')
            .filter(|filename| !filename.is_empty())
        {
            let path = PathBuf::from(file);
            app(|mixer| {
                mixer.load(&path).unwrap();
                let file_bytes = std::fs::read(&path).unwrap();
                let is_alp = file_bytes.starts_with(b"ALPX64");
                assert_eq!(mixer.encode(is_alp).unwrap(), file_bytes);

                mixer.parameter(DRIVER_IN, None, 128.);
                mixer.undo();
                assert_eq!(mixer.encode(is_alp).unwrap(), file_bytes);
                mixer.source = Some(32);
                mixer.measure();
                assert!(mixer.levels.is_some());
                eprintln!("{} routes {:?}", mixer.routes.len(), path);
            });
        }
        app(|mixer| {
            if mixer.has_pair(5) || mixer.has_pair(LOOPER_TAB) || mixer.has_pair(NETWORK2_TAB) {
                assert!(mixer.encode(true).is_err());
                return;
            }
            if let Some(first) = mixer.drivers.first() {
                let original_driver = mixer.driver;
                mixer.driver = Some(first.id);
                let session = mixer.encode(true).unwrap();
                let preset = asio_link_host::catalog::Preset::parse(&session).unwrap();
                assert_eq!(preset.profile.bytes(), mixer.profile.bytes());
                mixer.driver = original_driver;
            }
        });
        if let Some(preview_file) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(preview_file);
            localized_preview(window, path.clone());
            let prefs = app(|mixer| {
                let prefs = mixer.prefs.clone();
                mixer.prefs.network = false;
                mixer.prefs.looper = false;
                mixer.prefs.net2 = false;
                mixer.sync_tabs();
                prefs
            });
            localized_preview(window, path.with_file_name("no-tabs.bmp"));
            app(|mixer| {
                mixer.prefs = prefs;
                mixer.sync_tabs();
            });
        }
        app(|mixer| {
            let file = std::env::temp_dir().join(format!(
                "asio-desktop-{:?}.oas",
                windows::core::GUID::new().unwrap()
            ));
            mixer.save_copy(&file).unwrap();
            assert!(mixer.save_copy(&file).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), mixer.encode(false).unwrap());
            std::fs::remove_file(file).unwrap();
            if mixer.has_pair(5) || mixer.has_pair(LOOPER_TAB) || mixer.has_pair(NETWORK2_TAB) {
                return;
            }
            if let Some(first) = mixer.drivers.first() {
                mixer.driver = Some(first.id);
                let session = std::env::temp_dir().join(format!(
                    "asio-desktop-{:?}.alp",
                    windows::core::GUID::new().unwrap()
                ));
                mixer.save_copy(&session).unwrap();
                mixer.channels = 13;
                assert!(mixer.dirty());
                mixer.load(&session).unwrap();
                assert!(!mixer.dirty());
                assert_eq!(mixer.channels, 32);
                std::fs::remove_file(session).unwrap();
            }
        });
        app(|mixer| {
            *mixer = App::example();
            mixer.probe = None;
            mixer.levels = None;
            let mut live = live::Live::simulated(mixer.profile.clone());
            assert_eq!(live.stream().frames(), 256);
            assert_eq!(live.stream().rate(), 48000.);
            assert_eq!(live.stream().latency(), Some([0, 0]));
            live.pulse(32);
            live.pulse(96 - 1);
            live.check_busy_report();
            live::check_fast_read(&mut live);
            mixer.live = Some(live);
            devices::check_tools(mixer, false);
        });
        let mut host = App::example();
        daw::load(&mut host, std::process::id()).unwrap();
        app(|mixer| {
            assert!(live::can_toggle(mixer));
            mixer.daw = host.daw.take();
            devices::check_tools(mixer, true);
            let button = grid
                .controls(mixer)
                .into_iter()
                .find(|control| control.1 == Action::Audio)
                .unwrap();
            assert!(!button.3 && button.2.contains("DAW"));
        });
        tray::check_hosted_menu();
        action(window, Action::Audio);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            daw_previews(window, path);
        }
        tool::managed_dialog_test(window);
        app(|mixer| {
            mixer.daw = None;
            assert!(live::can_toggle(mixer));
        });
        live::tick(window, 71);
        app(|mixer| {
            let activity = &mixer.live.as_ref().unwrap().activity;
            assert_eq!(activity.blocks, 2);
            assert_eq!(activity.wdm.unwrap().runs[0].first, Some(0));
            assert_eq!(activity.wdm.unwrap().runs[1].first, None);
            assert!(activity.timing.max_processing >= activity.timing.processing);
            assert_eq!(activity.rows[2], 1);
            assert_eq!(activity.peaks[2].0[0], 1.);
            assert_eq!(activity.peaks[7].0[31], 1.);
            assert_eq!(activity.peaks[2].0[1], 0.);
            assert_eq!(activity.rows[7], 1 | (1 << 31));
            assert_ne!(activity.rows[3] & 1, 0);
        });
        channel_indicators(window);
        live::tick(window, 71);
        app(|mixer| assert_eq!(mixer.live.as_ref().unwrap().activity.rows, [0; 8]));
        app(|mixer| {
            let path =
                std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
            let original = mixer.profile.bytes().to_vec();
            std::fs::write(&path, empty_profile().bytes()).unwrap();
            mixer.load(&path).unwrap();
            assert!(mixer.routes.is_empty());
            assert_eq!(mixer.live.as_mut().unwrap().pulse(34)[2], 0.);
            let mut invalid_profile = original.clone();
            let delay_offset = mixer.block(SPEAKERS_IN) + asio_link_core::oas::WDM_DELAYS;
            invalid_profile[delay_offset..delay_offset + 8]
                .copy_from_slice(&f64::NAN.to_le_bytes());
            std::fs::write(&path, invalid_profile).unwrap();
            assert!(mixer.load(&path).is_err());
            assert!(mixer.routes.is_empty());
            assert_eq!(mixer.live.as_mut().unwrap().pulse(34)[2], 0.);
            std::fs::write(&path, original).unwrap();
            mixer.load(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            let live = mixer.live.as_mut().unwrap();
            assert_eq!(live.pulse(34)[2], 1.);
            let key = live.stream().add_peer(500).unwrap();
            let mut peer =
                asio_link_host::multi::Remote::open(key, 32, 256, 48000., &empty_profile())
                    .unwrap();
            let thread = std::thread::spawn(move || {
                for _ in 0..2 {
                    assert!(peer.process(|_, _, outputs| outputs[256] = 0.5).unwrap());
                }
            });
            assert!(!live.stream().peer_input(key, None).unwrap());
            let first = live.mock().silence().unwrap();
            assert_eq!((first[1], first[33]), (0., 0.5));
            assert!(live.stream().peer_input(key, Some(true)).unwrap());
            let second = live.mock().silence().unwrap();
            assert_eq!((second[1], second[33]), (0.5, 0.));
            thread.join().unwrap();
            live.stream().remove_peer(key).unwrap();
            live::Live::tick(live, &mixer.profile);
        });
        drag(Pin(HOST_IN, 2), Pin(HOST_IN, 5));
        app(|mixer| {
            assert!(mixer.probe.is_none() && mixer.levels.is_none());
            let levels = mixer.live.as_mut().unwrap().pulse(34);
            assert_eq!((levels[2], levels[5]), (1., 1.));
            mixer.undo();
            assert_eq!(mixer.live.as_mut().unwrap().pulse(34)[2], 1.);
        });
        session::exercise_session(window);
        auxiliary_undo(window);
        slow_recording(window);
        recording_stall(window);
        network_stall(window);
        reset_notifications(window);
        tabs::driver_panel_tab_change_keeps_primary_rack();
        first_block_timeout(window);
        unstable_restarts(window);
        if let Some(exe) = std::env::var_os("ASIO_TEST_CLIENT_EXE") {
            hardware_reset(window, std::path::Path::new(&exe), "hardware");
            hardware_reset(window, std::path::Path::new(&exe), "switch");
            recovery_edges(window);
        }
        close_during_sync(window);
    }
}

#[inline(never)]
unsafe fn auxiliary_undo(window: HWND) {
    for rack in [6, 8] {
        let (original, profile) = app(|mixer| {
            mixer.probe = None;
            let previous_mixer = std::mem::replace(mixer, App::new());
            mixer.show_pair(rack).unwrap();
            mixer.show_pair(NETWORK_TAB).unwrap();
            let mut live = live::Live::simulated(empty_profile());
            let auxiliary = empty_profile();
            if rack == LOOPER_TAB {
                live.stream().looper(Some(&auxiliary)).unwrap();
                live.loop_profile = Some(auxiliary);
                live.looping = true;
            } else {
                live.stream().secondary(Some(&auxiliary)).unwrap();
                live.secondary_profile = Some(auxiliary);
                live.start_network(
                    true,
                    live::Network::Input("127.0.0.1:0".parse().unwrap(), 0., false),
                )
                .unwrap();
            }
            mixer.live = Some(live);
            mixer.show_pair(rack).unwrap();
            (previous_mixer, mixer.encode(false).unwrap())
        });
        action(window, Action::Undo);
        app(|mixer| {
            assert!(mixer.has_pair(rack));
            assert_eq!(mixer.encode(false).unwrap(), profile);
            assert_eq!(mixer.preview, Some(rack));
            assert_eq!(mixer.undo.len(), 1);
            assert!(!mixer.note.is_empty());
            let live = mixer.live.as_mut().unwrap();
            if rack == LOOPER_TAB {
                assert!(live.looping);
                live.stream().looper(None).unwrap();
                live.looping = false;
            } else {
                assert!(live.jobs[crate::live::NETWORK2_IN_JOB].is_some());
                devices::finish(live, 3).unwrap();
            }
        });
        action(window, Action::Undo);
        app(|mixer| {
            assert!(!mixer.has_pair(rack) && mixer.undo.is_empty() && mixer.preview.is_none());
            *mixer = original;
        });
    }
}

unsafe fn click_reset(window: HWND, action: Action, enabled: bool) {
    let (layout, width, height) = layout(window);
    let (area, _, label, ready) = app(|mixer| {
        layout
            .controls(mixer)
            .into_iter()
            .find(|control| control.1 == action)
            .unwrap()
    });
    assert_eq!(ready, enabled);
    assert_eq!(label, "R");
    let x = (area.0 + area.2) * width / (2 * layout.w);
    let y = (area.1 + area.3) * height / (2 * layout.h);
    let point = LPARAM(((y << 16) | x) as isize);
    with_canvas(window, layout, |dc| {
        let background = || {
            app(|mixer| draw(dc, layout, mixer));
            GetPixel(dc, area.0 + 5, (area.1 + area.3) / 2)
        };
        proc(window, WM_MOUSEMOVE, WPARAM(0), LPARAM(0));
        let idle = background();
        proc(window, WM_MOUSEMOVE, WPARAM(0), point);
        assert_eq!(app(|mixer| mixer.hover), Some(action));
        let hover = background();
        proc(window, WM_LBUTTONDOWN, WPARAM(1), point);
        assert_eq!(app(|mixer| mixer.pressed_reset), enabled.then_some(action));
        let pressed = background();
        assert_eq!(idle != hover, enabled);
        assert_eq!(hover != pressed, enabled);
        assert_eq!(pressed == view::color(MINT), enabled);
    });
    proc(window, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
    assert_eq!(app(|mixer| mixer.pressed_reset), None);
    proc(window, WM_LBUTTONDOWN, WPARAM(1), point);
    proc(window, WM_LBUTTONUP, WPARAM(0), point);
    assert_eq!(app(|mixer| mixer.pressed_reset), None);
}
