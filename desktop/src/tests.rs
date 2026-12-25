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
        STATE.with(|s| *s.borrow_mut() = Some(App::new()));
        tool::dialog_roundtrip();
        let win = create_window().unwrap();
        assert!(!IsWindowVisible(win).as_bool());
        tray::check_caption_close(win);
        assert!(!theme::icon(16).0.is_null());
        assert!(!theme::icon(32).0.is_null());
        for px in [16, 32] {
            let green = theme::tray_icon(px, true);
            assert!(!green.0.is_null());
            assert_ne!(green, theme::icon(px));
        }
        let mut title = [0u16; 64];
        let n = GetWindowTextW(win, &mut title);
        assert_eq!(
            String::from_utf16_lossy(&title[..n as usize]),
            concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION"))
        );
        check_surface(win);
        theme::test_menu(win);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            preview(win, path.with_file_name("empty.bmp"));
            mix_preview(win, path.with_file_name("mix03.bmp"));
        }
        app(|a| *a = App::example());
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            app(|a| {
                a.selected = a
                    .routes
                    .iter()
                    .copied()
                    .find(|r| r.group == 3 && r.bank == 1 && r.row == 5 && r.column == 7);
            });
            localized_preview(win, PathBuf::from(path).with_file_name("mix-route.bmp"));
            app(|a| a.selected = None);
        }
        let (l, w, h) = layout(win);
        app(|a| {
            let controls = l.controls(a);
            assert!(!controls
                .iter()
                .any(|c| matches!(c.1, Action::List | Action::Source)));
            let eye = controls.iter().find(|c| c.1 == Action::Flow).unwrap();
            assert!(eye.2.is_empty() && eye.3 && eye.0 .2 - eye.0 .0 == 37);
            let rec = controls.iter().find(|c| c.1 == Action::Record).unwrap();
            assert!(rec.2.is_empty() && rec.0 .2 - rec.0 .0 == 37 && !rec.3);
            let undo = controls.iter().find(|c| c.1 == Action::Undo).unwrap();
            assert!(undo.2.is_empty() && undo.0 .2 - undo.0 .0 == 37);
            assert!(!l.route_menu((30, 70), a));
            assert!((100..l.h - 50).step_by(8).any(|y| l.route_menu((28, y), a)));
        });
        let visible = app(|a| a.flow);
        action(win, Action::Flow);
        assert_ne!(app(|a| a.flow), visible);
        action(win, Action::Flow);
        assert_eq!(app(|a| a.flow), visible);
        let point = |p: Pin| {
            let (x, y) = app(|a| {
                let (left, top, right, bottom) = l.cell(p, a);
                let pt = ((left + right) / 2, (top + bottom) / 2);
                assert_eq!(l.pin(pt, a), Some(p));
                pt
            });
            LPARAM((((y * h / l.h) << 16) | (x * w / l.w)) as isize)
        };
        proc(win, WM_MOUSEMOVE, WPARAM(0), point(Pin(2, 29)));
        app(|a| {
            assert_eq!(a.endpoints.pin, Some(Pin(2, 29)));
            a.refresh();
            assert_eq!(a.hover_pin, None);
        });
        REDRAW_REQUESTED.set(false);
        proc(win, WM_TIMER, WPARAM(endpoint_names::TIMER), LPARAM(0));
        assert!(!REDRAW_REQUESTED.get());
        app(|a| assert_eq!(a.endpoints.pin, None));
        for (g, key) in [(2, "ASIO_TEST_RENDER_15"), (3, "ASIO_TEST_CAPTURE_15")] {
            let Ok(expected) = std::env::var(key) else {
                continue;
            };
            for i in [28, 29] {
                proc(win, WM_MOUSEMOVE, WPARAM(0), point(Pin(g, i)));
                app(|a| assert_eq!(a.endpoints.pin, Some(Pin(g, i))));
                for _ in 0..50 {
                    proc(win, WM_TIMER, WPARAM(endpoint_names::TIMER), LPARAM(0));
                    if app(|a| a.endpoints.label(a.wdm_width()).is_some()) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                app(|a| {
                    assert_eq!(
                        a.endpoints.label(a.wdm_width()).unwrap(),
                        format!(
                            "{expected}   ·   15 · {} {}   ({})",
                            asio_link_host::tr!(WDM_CHANNEL),
                            i - 27,
                            i + 1
                        )
                    )
                });
                if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
                    preview(
                        win,
                        PathBuf::from(path).with_file_name(format!("hover-{g}-{i}.bmp")),
                    );
                }
                proc(
                    win,
                    windows::Win32::UI::Controls::WM_MOUSELEAVE,
                    WPARAM(0),
                    LPARAM(0),
                );
                app(|a| assert_eq!(a.endpoints.pin, None));
            }
        }
        let drag = |p: Pin, q: Pin| {
            let end = point(q);
            proc(win, WM_LBUTTONDOWN, WPARAM(1), point(p));
            proc(win, WM_MOUSEMOVE, WPARAM(1), end);
            proc(win, WM_LBUTTONUP, WPARAM(0), end);
        };
        let at = |x: i32, y: i32| LPARAM((((y * h / l.h) << 16) | (x * w / l.w)) as isize);
        let input = Pin(1, 0);
        let (dot, original) = app(|a| {
            let (left, _, right, bottom) = l.cell(input, a);
            let x = (left + right) / 2 - ((right - left) / 4).min(9);
            let y = bottom - 6;
            let (route, pin) = l.wire((x, y), a).unwrap();
            assert_eq!(pin, input);
            (at(x, y), route)
        });
        proc(win, WM_LBUTTONDOWN, WPARAM(1), dot);
        app(|a| assert_eq!(a.drag.unwrap().origin, input));
        proc(win, WM_LBUTTONUP, WPARAM(0), dot);
        proc(win, WM_LBUTTONDBLCLK, WPARAM(1), dot);
        proc(win, WM_LBUTTONUP, WPARAM(0), dot);
        app(|a| {
            assert!(!a.routes.contains(&original));
            a.undo();
            assert!(a.routes.contains(&original));
        });
        // A fast second press on a connected dot can arrive as DBLCLK.
        // Releasing on another channel must complete the drag, not delete the feed.
        proc(win, WM_LBUTTONDOWN, WPARAM(1), dot);
        proc(win, WM_LBUTTONUP, WPARAM(0), dot);
        proc(win, WM_LBUTTONDBLCLK, WPARAM(1), dot);
        proc(win, WM_LBUTTONUP, WPARAM(0), point(Pin(DRIVER_OUT, 1)));
        app(|a| {
            assert!(a.routes.contains(&original));
            assert_eq!(ends(a.selected.unwrap()), [Pin(DRIVER_OUT, 1), Pin(6, 0)]);
            a.undo();
            assert!(!a.dirty());
        });
        drag(Pin(7, 15), Pin(DRIVER_OUT, 0));
        app(|a| {
            let r = a.selected.unwrap();
            assert_eq!(ends(r), [Pin(DRIVER_OUT, 0), Pin(7, 15)]);
            assert!(a.dirty());
            a.undo();
            assert!(a.profile.legacy_outputs() && !a.dirty());
        });
        let net = app(|a| {
            l.controls(a)
                .into_iter()
                .find(|c| c.1 == Action::Delay(4, 0))
                .unwrap()
                .0
        });
        let knob = |dy| at(net.0 + 9, net.1 + 10 + dy);
        proc(win, WM_MOUSEMOVE, WPARAM(0), knob(0));
        app(|a| assert_eq!(a.hover, Some(Action::Delay(4, 0))));
        proc(win, WM_LBUTTONDOWN, WPARAM(1), knob(0));
        proc(win, WM_LBUTTONUP, WPARAM(0), knob(-30));
        app(|a| {
            assert_eq!(a.delay(4, 0), -10.);
            a.undo();
            assert_eq!(a.delay(4, 0), 0.);
        });
        proc(
            win,
            windows::Win32::UI::Controls::WM_MOUSELEAVE,
            WPARAM(0),
            LPARAM(0),
        );
        app(|a| assert_eq!(a.hover, None));
        let master = app(|a| {
            l.controls(a)
                .into_iter()
                .find(|c| c.1 == Action::Master(3))
                .unwrap()
                .0
        });
        let gain = |dy| at(master.2 - 9, master.1 + 10 + dy);
        proc(win, WM_LBUTTONDOWN, WPARAM(1), gain(0));
        proc(win, WM_MOUSEMOVE, WPARAM(1), gain(24));
        app(|a| assert!(a.profile.group_level(3).unwrap() < 256));
        proc(win, WM_LBUTTONUP, WPARAM(0), gain(30));
        app(|a| {
            assert_eq!(a.profile.group_level(3), Some(230));
            assert_eq!(a.delay(3, 0), 25.);
            assert_eq!(a.undo.len(), 1);
            a.undo();
            assert_eq!(a.profile.group_level(3), Some(256));
        });
        let knob = app(|a| {
            l.controls(a)
                .into_iter()
                .find(|c| c.1 == Action::Delay(3, 0))
                .unwrap()
                .0
        });
        let k = |dy| at(knob.0 + 10, knob.1 + 9 + dy);
        proc(win, WM_LBUTTONDOWN, WPARAM(1), k(0));
        proc(win, WM_MOUSEMOVE, WPARAM(1), k(-30));
        app(|a| assert_eq!(a.delay(3, 0), 15.));
        proc(win, WM_MOUSEMOVE, WPARAM(1), k(18));
        proc(win, WM_LBUTTONUP, WPARAM(0), k(18));
        app(|a| {
            assert_eq!(a.delay(3, 0), 31.);
            assert_eq!(a.delay(3, 1), 25.);
            assert_eq!(a.undo.len(), 1);
            a.undo();
            assert_eq!(a.delay(3, 0), 25.);
        });
        proc(win, WM_LBUTTONDOWN, WPARAM(1), k(0));
        proc(win, WM_MOUSEMOVE, WPARAM(1), k(120));
        app(|a| assert_eq!(a.delay(3, 0), 50.));
        proc(win, WM_CAPTURECHANGED, WPARAM(0), LPARAM(0));
        app(|a| assert_eq!(a.delay(3, 0), 25.));
        proc(win, WM_LBUTTONDOWN, WPARAM(1), k(0));
        proc(win, WM_MOUSEMOVE, WPARAM(1), k(-12));
        app(|a| assert_eq!(a.delay(3, 0), 21.));
        proc(win, WM_KEYDOWN, WPARAM(27), LPARAM(0));
        app(|a| {
            assert_eq!(a.delay(3, 0), 25.);
            assert!(a.undo.is_empty());
        });
        proc(win, WM_LBUTTONDOWN, WPARAM(1), k(0));
        proc(win, WM_LBUTTONUP, WPARAM(0), k(-300));
        app(|a| assert_eq!(a.delay(3, 0), -50.));
        proc(win, WM_RBUTTONDOWN, WPARAM(0), k(0));
        app(|a| {
            assert_eq!(a.delay(3, 0), 25.);
            a.undo();
            a.undo();
        });
        let (wire, route, count) = app(|a| {
            let x = 16 + (l.w - 32) * 21 / 64;
            let y = l
                .controls(a)
                .into_iter()
                .find(|c| c.1 == Action::Delay(2, 5))
                .unwrap()
                .0
                 .3
                + 10;
            assert!(!l.route_menu((x, y), a));
            let (r, _) = l.wire((x, y), a).unwrap();
            assert_eq!((r.group, r.row), (2, 10));
            assert!(l.pin((x, y), a).is_none());
            assert!(!l.controls(a).iter().any(|c| inside((x, y), c.0)));
            (at(x, y), r, a.routes.len())
        });
        proc(win, WM_LBUTTONDOWN, WPARAM(1), wire);
        proc(win, WM_LBUTTONUP, WPARAM(0), wire);
        app(|a| assert_eq!(a.routes.len(), count));
        proc(win, WM_LBUTTONDBLCLK, WPARAM(1), wire);
        proc(win, WM_LBUTTONUP, WPARAM(0), wire);
        app(|a| {
            assert_eq!(a.routes.len(), count - 1);
            assert!(!a.routes.contains(&route));
            a.undo();
            assert!(a.routes.contains(&route));
        });
        // Grabbing the line itself still moves just the chosen endpoint.
        let [rack, bus] = ends(route);
        proc(win, WM_LBUTTONDOWN, WPARAM(1), wire);
        let near = app(|a| a.drag.unwrap().origin);
        let target = Pin(near.0, 20);
        proc(win, WM_LBUTTONUP, WPARAM(0), point(target));
        app(|a| {
            assert!(!a.routes.contains(&route));
            assert_eq!(a.routes.len(), count);
            assert_eq!(
                ends(a.selected.unwrap()),
                if near == rack {
                    [target, bus]
                } else {
                    [rack, target]
                }
            );
            a.undo();
            assert!(a.routes.contains(&route));
        });
        let base = app(|a| {
            a.prefs.looper = true;
            a.prefs.net2 = true;
            let base = a.encode(false).unwrap();
            a.show_pair(8).unwrap();
            a.network(5, "127.0.0.1:5051", 96000, 32, 0.);
            a.show_pair(6).unwrap();
            assert!(a.dirty());
            assert_eq!(a.count(4), 32);
            base
        });
        drag(Pin(4, 23), Pin(6, 7));
        drag(Pin(5, 23), Pin(7, 0));
        app(|a| {
            assert_eq!(a.loop_signal, 1 << 23);
            assert_eq!(a.levels.unwrap()[7], 1.);
        });
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            localized_preview(win, path.with_file_name("looper.bmp"));
        }
        app(|a| a.channels = 64);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            preview(win, PathBuf::from(path).with_file_name("channels64.bmp"));
        }
        drag(Pin(5, 63), Pin(7, 62));
        app(|a| {
            let bytes = a.encode(false).unwrap();
            assert_eq!(&bytes[..5 * SIZE], base.as_slice());
            assert_eq!(bytes.len(), 9 * SIZE);
            let d = asio_link_core::oas::Document::parse(bytes.clone()).unwrap();
            let aux = d.auxiliary(false).unwrap();
            assert!(aux
                .routes()
                .any(|r| r.group == 5 && r.row == 63 && r.column == 62 && r.bank == 1));
            assert!(aux
                .routes()
                .any(|r| r.group == 4 && r.row == 23 && r.column == 7));
            assert!(aux
                .routes()
                .any(|r| r.group == 5 && r.row == 23 && r.column == 0));
            for rack in [4, 8, 6, 8, 4] {
                a.show_pair(rack).unwrap();
                assert!(a
                    .tab_routes()
                    .any(|(id, r)| id == 6 && r.row == 63 && r.column == 62));
                assert_eq!(a.encode(false).unwrap(), bytes);
            }
            let tmp =
                std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
            a.show_pair(6).unwrap();
            a.save_copy(&tmp).unwrap();
            assert!(!a.dirty());
            a.undo();
            assert!(a.dirty());
            for _ in 0..5 {
                a.undo()
            }
            assert_eq!(a.encode(false).unwrap(), base);
            a.load(&tmp).unwrap();
            a.show_pair(8).unwrap();
            assert_eq!(a.encode(false).unwrap(), bytes);
            let i = a.block(5) + 0x8098;
            assert_eq!(&a.profile.bytes()[i..i + 4], &96000u32.to_le_bytes());
            assert!(!a.dirty());
            std::fs::remove_file(tmp).unwrap();
            a.show_pair(4).unwrap();
            a.probe = None;
            a.live = Some(live::Live::simulated(a.profile.clone()));
            for id in [6, 8, 4] {
                a.show_pair(id).unwrap();
                assert_eq!(a.tab(), id);
                assert_eq!(a.rack, 4);
                assert_eq!(a.encode(false).unwrap(), bytes);
                assert_eq!(a.profile.bytes(), base);
            }
            a.live = None;
            a.hover_pin = Some(Pin(6, 7));
        });
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            preview(win, PathBuf::from(path).with_file_name("inactive.bmp"));
        }
        app(|a| {
            *a = App::example();
            a.source = Some(34);
            a.measure();
            assert_eq!(a.levels.unwrap()[2], 1.);
        });
        // SPEAKERS IN and DRIVER IN feed the same HOST IN. Adding physical
        // monitoring must leave both feeds and the older DAW outputs intact.
        drag(Pin(2, 2), Pin(1, 0));
        app(|a| {
            assert_eq!(ends(a.selected.unwrap()), [Pin(1, 0), Pin(6, 2)]);
            a.edit(128);
        });
        drag(Pin(2, 2), Pin(DRIVER_OUT, 1));
        app(|a| {
            assert_eq!(ends(a.selected.unwrap()), [Pin(DRIVER_OUT, 1), Pin(6, 2)]);
            let samples = a.levels.unwrap();
            assert_eq!((samples[2], samples[33]), (1., 1.));
            a.source = Some(0);
            a.measure();
            let samples = a.levels.unwrap();
            assert_eq!((samples[0], samples[2], samples[33]), (1., 0.5, 0.5));
            a.source = Some(65);
            a.measure();
            assert_eq!(a.levels.unwrap()[33], 1.);
            a.source = Some(34);
            a.undo();
            a.undo();
            a.undo();
            assert!(!a.dirty());
        });
        drag(Pin(6, 2), Pin(6, 5));
        app(|a| {
            assert_eq!(a.levels.unwrap()[5], 1.);
            assert_eq!(a.levels.unwrap()[2], 1.);
            a.edit(128);
            assert_eq!(a.levels.unwrap()[5], 0.5);
        });
        drag(Pin(6, 5), Pin(6, 7));
        app(|a| a.channels = 64);
        proc(win, WM_LBUTTONDOWN, WPARAM(1), point(Pin(6, 7)));
        proc(win, WM_LBUTTONUP, WPARAM(0), point(Pin(6, 63)));
        app(|a| {
            let r = a.selected.unwrap();
            assert_eq!((r.row, r.column, r.level), (2, 63, 128));
            a.undo();
        });
        app(|a| a.channels = 32);
        app(|a| {
            assert_eq!(a.levels.unwrap()[7], 0.5);
            a.undo();
            a.undo();
            a.undo();
            assert!(!a.dirty());
            let n = a.routes.len();
            a.parameter(3, Some(16), 12.5);
            assert_eq!(a.delay(3, 15), 12.5);
            a.undo();
            a.map(2, 0, true);
            a.undo();
            assert_eq!(a.routes.len(), n);
            assert!(!a.dirty());
        });
        drag(Pin(2, 3), Pin(6, 9));
        proc(win, WM_KEYDOWN, WPARAM(46), LPARAM(0));
        app(|a| assert!(!a.dirty()));
        app(|a| {
            let mut data = a.encode(false).unwrap();
            for id in 6u32..=9 {
                let base = a.block(4 + id % 2);
                let mut record = data[base..base + SIZE].to_vec();
                record[8..12].copy_from_slice(&id.to_le_bytes());
                data.extend(record);
            }
            let tmp =
                std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
            std::fs::write(&tmp, &data).unwrap();
            a.load(&tmp).unwrap();
            let pos = a.block(4) + 0x8011;
            a.toggle_sync();
            let changed = a.encode(false).unwrap();
            assert_ne!(changed[pos], data[pos]);
            assert_eq!(changed.iter().zip(&data).filter(|(x, y)| x != y).count(), 1);
            a.undo();
            assert_eq!(a.encode(false).unwrap(), data);
            a.network(5, "127.0.0.1:5051", 48000, 24, 0.);
            let copy = a.encode(false).unwrap();
            assert_ne!(copy, data);
            assert_eq!(copy[5 * SIZE..], data[5 * SIZE..]);
            assert!(a.encode(true).is_err());
            a.undo();
            assert_eq!(a.encode(false).unwrap(), data);
            std::fs::remove_file(tmp).unwrap();
            *a = App::example();
            a.measure();
        });
        for file in std::env::var("ASIO_TEST_PROFILES")
            .unwrap_or_default()
            .split(';')
            .filter(|s| !s.is_empty())
        {
            let p = PathBuf::from(file);
            app(|a| {
                a.load(&p).unwrap();
                let orig = std::fs::read(&p).unwrap();
                let alp = orig.starts_with(b"ALPX64");
                assert_eq!(a.encode(alp).unwrap(), orig);

                a.parameter(1, None, 128.);
                a.undo();
                assert_eq!(a.encode(alp).unwrap(), orig);
                a.source = Some(32);
                a.measure();
                assert!(a.levels.is_some());
                eprintln!("{} routes {:?}", a.routes.len(), p);
            });
        }
        app(|a| {
            if a.has_pair(5) || a.has_pair(6) || a.has_pair(8) {
                assert!(a.encode(true).is_err());
                return;
            }
            if let Some(first) = a.drivers.first() {
                let old = a.driver;
                a.driver = Some(first.id);
                let session = a.encode(true).unwrap();
                let s = asio_link_host::catalog::Preset::parse(&session).unwrap();
                assert_eq!(s.profile.bytes(), a.profile.bytes());
                a.driver = old;
            }
        });
        if let Some(p) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(p);
            localized_preview(win, path.clone());
            let prefs = app(|a| {
                let prefs = a.prefs.clone();
                a.prefs.network = false;
                a.prefs.looper = false;
                a.prefs.net2 = false;
                a.sync_tabs();
                prefs
            });
            localized_preview(win, path.with_file_name("no-tabs.bmp"));
            app(|a| {
                a.prefs = prefs;
                a.sync_tabs();
            });
        }
        app(|a| {
            let file = std::env::temp_dir().join(format!(
                "asio-desktop-{:?}.oas",
                windows::core::GUID::new().unwrap()
            ));
            a.save_copy(&file).unwrap();
            assert!(a.save_copy(&file).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), a.encode(false).unwrap());
            std::fs::remove_file(file).unwrap();
            if a.has_pair(5) || a.has_pair(6) || a.has_pair(8) {
                return;
            }
            if let Some(first) = a.drivers.first() {
                a.driver = Some(first.id);
                let session = std::env::temp_dir().join(format!(
                    "asio-desktop-{:?}.alp",
                    windows::core::GUID::new().unwrap()
                ));
                a.save_copy(&session).unwrap();
                a.channels = 13;
                assert!(a.dirty());
                a.load(&session).unwrap();
                assert!(!a.dirty());
                assert_eq!(a.channels, 32);
                std::fs::remove_file(session).unwrap();
            }
        });
        app(|a| {
            *a = App::example();
            a.probe = None;
            a.levels = None;
            let mut live = live::Live::simulated(a.profile.clone());
            assert_eq!(live.stream().frames(), 256);
            assert_eq!(live.stream().rate(), 48000.);
            assert_eq!(live.stream().latency(), Some([0, 0]));
            live.pulse(32);
            live.pulse(96 - 1);
            live.check_busy_report();
            live::check_fast_read(&mut live);
            a.live = Some(live);
            devices::check_tools(a, false);
        });
        let mut host = App::example();
        daw::load(&mut host, std::process::id()).unwrap();
        app(|a| {
            assert!(live::can_toggle(a));
            a.daw = host.daw.take();
            devices::check_tools(a, true);
            let button = l
                .controls(a)
                .into_iter()
                .find(|c| c.1 == Action::Audio)
                .unwrap();
            assert!(!button.3 && button.2.contains("DAW"));
        });
        tray::check_hosted_menu();
        action(win, Action::Audio);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            daw_previews(win, path);
        }
        tool::managed_dialog_test(win);
        app(|a| {
            a.daw = None;
            assert!(live::can_toggle(a));
        });
        live::tick(win, 71);
        app(|a| {
            let activity = &a.live.as_ref().unwrap().activity;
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
        channel_indicators(win);
        live::tick(win, 71);
        app(|a| assert_eq!(a.live.as_ref().unwrap().activity.rows, [0; 8]));
        app(|a| {
            let path =
                std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
            let original = a.profile.bytes().to_vec();
            std::fs::write(&path, empty_profile().bytes()).unwrap();
            a.load(&path).unwrap();
            assert!(a.routes.is_empty());
            assert_eq!(a.live.as_mut().unwrap().pulse(34)[2], 0.);
            let mut bad = original.clone();
            let at = a.block(2) + 0x80a8;
            bad[at..at + 8].copy_from_slice(&f64::NAN.to_le_bytes());
            std::fs::write(&path, bad).unwrap();
            assert!(a.load(&path).is_err());
            assert!(a.routes.is_empty());
            assert_eq!(a.live.as_mut().unwrap().pulse(34)[2], 0.);
            std::fs::write(&path, original).unwrap();
            a.load(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            let l = a.live.as_mut().unwrap();
            assert_eq!(l.pulse(34)[2], 1.);
            let key = l.stream().add_peer(500).unwrap();
            let mut peer =
                asio_link_host::multi::Remote::open(key, 32, 256, 48000., &empty_profile())
                    .unwrap();
            let thread = std::thread::spawn(move || {
                for _ in 0..2 {
                    assert!(peer.process(|_, _, out| out[256] = 0.5).unwrap());
                }
            });
            assert!(!l.stream().peer_input(key, None).unwrap());
            let first = l.mock().silence().unwrap();
            assert_eq!((first[1], first[33]), (0., 0.5));
            assert!(l.stream().peer_input(key, Some(true)).unwrap());
            let second = l.mock().silence().unwrap();
            assert_eq!((second[1], second[33]), (0.5, 0.));
            thread.join().unwrap();
            l.stream().remove_peer(key).unwrap();
            live::Live::tick(l, &a.profile);
        });
        drag(Pin(6, 2), Pin(6, 5));
        app(|a| {
            assert!(a.probe.is_none() && a.levels.is_none());
            let data = a.live.as_mut().unwrap().pulse(34);
            assert_eq!((data[2], data[5]), (1., 1.));
            a.undo();
            assert_eq!(a.live.as_mut().unwrap().pulse(34)[2], 1.);
        });
        session::exercise_session(win);
        auxiliary_undo(win);
        slow_recording(win);
        recording_stall(win);
        network_stall(win);
        reset_notifications(win);
        tabs::driver_panel_tab_change_keeps_primary_rack();
        first_block_timeout(win);
        unstable_restarts(win);
        if let Some(exe) = std::env::var_os("ASIO_TEST_CLIENT_EXE") {
            hardware_reset(win, std::path::Path::new(&exe), "hardware");
            hardware_reset(win, std::path::Path::new(&exe), "switch");
            recovery_edges(win);
        }
        close_during_sync(win);
    }
}

#[inline(never)]
unsafe fn auxiliary_undo(win: HWND) {
    for rack in [6, 8] {
        let (original, profile) = app(|a| {
            a.probe = None;
            let old = std::mem::replace(a, App::new());
            a.show_pair(rack).unwrap();
            a.show_pair(4).unwrap();
            let mut l = live::Live::simulated(empty_profile());
            let aux = empty_profile();
            if rack == 6 {
                l.stream().looper(Some(&aux)).unwrap();
                l.loop_profile = Some(aux);
                l.looping = true;
            } else {
                l.stream().secondary(Some(&aux)).unwrap();
                l.secondary_profile = Some(aux);
                l.start_network(
                    true,
                    live::Network::Input("127.0.0.1:0".parse().unwrap(), 0., false),
                )
                .unwrap();
            }
            a.live = Some(l);
            a.show_pair(rack).unwrap();
            (old, a.encode(false).unwrap())
        });
        action(win, Action::Undo);
        app(|a| {
            assert!(a.has_pair(rack));
            assert_eq!(a.encode(false).unwrap(), profile);
            assert_eq!(a.preview, Some(rack));
            assert_eq!(a.undo.len(), 1);
            assert!(!a.note.is_empty());
            let l = a.live.as_mut().unwrap();
            if rack == 6 {
                assert!(l.looping);
                l.stream().looper(None).unwrap();
                l.looping = false;
            } else {
                assert!(l.jobs[3].is_some());
                devices::finish(l, 3).unwrap();
            }
        });
        action(win, Action::Undo);
        app(|a| {
            assert!(!a.has_pair(rack) && a.undo.is_empty() && a.preview.is_none());
            *a = original;
        });
    }
}

unsafe fn click_reset(win: HWND, action: Action, enabled: bool) {
    let (layout, w, h) = layout(win);
    let (area, _, label, ready) = app(|a| {
        layout
            .controls(a)
            .into_iter()
            .find(|c| c.1 == action)
            .unwrap()
    });
    assert_eq!(ready, enabled);
    assert_eq!(label, "R");
    let x = (area.0 + area.2) * w / (2 * layout.w);
    let y = (area.1 + area.3) * h / (2 * layout.h);
    let point = LPARAM(((y << 16) | x) as isize);
    with_canvas(win, layout, |dc| {
        let background = || {
            app(|a| draw(dc, layout, a));
            GetPixel(dc, area.0 + 5, (area.1 + area.3) / 2)
        };
        proc(win, WM_MOUSEMOVE, WPARAM(0), LPARAM(0));
        let idle = background();
        proc(win, WM_MOUSEMOVE, WPARAM(0), point);
        assert_eq!(app(|a| a.hover), Some(action));
        let hover = background();
        proc(win, WM_LBUTTONDOWN, WPARAM(1), point);
        assert_eq!(app(|a| a.pressed_reset), enabled.then_some(action));
        let pressed = background();
        assert_eq!(idle != hover, enabled);
        assert_eq!(hover != pressed, enabled);
        assert_eq!(pressed == view::color(MINT), enabled);
    });
    proc(win, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
    assert_eq!(app(|a| a.pressed_reset), None);
    proc(win, WM_LBUTTONDOWN, WPARAM(1), point);
    proc(win, WM_LBUTTONUP, WPARAM(0), point);
    assert_eq!(app(|a| a.pressed_reset), None);
}
