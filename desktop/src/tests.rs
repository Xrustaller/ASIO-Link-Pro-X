use super::*;
pub(crate) unsafe fn preview(win: HWND, path: PathBuf) {
    capture(win, path, win == tool::window());
}
pub(crate) unsafe fn capture(win: HWND, path: PathBuf, is_dialog: bool) {
    let (w, h) = if is_dialog {
        let mut r = RECT::default();
        GetWindowRect(win, &mut r).unwrap();
        (r.right - r.left, r.bottom - r.top)
    } else {
        (1180, 704)
    };
    let screen = GetDC(Some(win));
    let dc = CreateCompatibleDC(Some(screen));
    let bitmap = CreateCompatibleBitmap(screen, w, h);
    let old = SelectObject(dc, bitmap.into());
    if is_dialog {
        SendMessageW(
            win,
            WM_PRINT,
            Some(WPARAM(dc.0 as usize)),
            Some(LPARAM(
                (PRF_NONCLIENT | PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize,
            )),
        );
    } else {
        app(|a| draw(dc, Layout { w, h }, a));
    }
    let _ = SelectObject(dc, old);
    let mut info = BITMAPINFO::default();
    let mut pixels = vec![0u8; 54 + (w * h * 4) as usize];
    let len = pixels.len() as u32;
    pixels[0..2].copy_from_slice(b"BM");
    for (i, v) in [
        (2, len),
        (10, 54),
        (14, 40),
        (18, w as u32),
        (22, h as u32),
        (26, 0x200001),
    ] {
        pixels[i..i + 4].copy_from_slice(&v.to_le_bytes())
    }
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: 40,
        biWidth: w,
        biHeight: h,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    assert_eq!(
        GetDIBits(
            dc,
            bitmap,
            0,
            h as u32,
            Some(pixels[54..].as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS
        ),
        h
    );
    std::fs::write(path, pixels).unwrap();
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    ReleaseDC(Some(win), screen);
}
unsafe fn with_canvas(win: HWND, layout: Layout, check: impl FnOnce(HDC)) {
    let screen = GetDC(Some(win));
    let dc = CreateCompatibleDC(Some(screen));
    let bitmap = CreateCompatibleBitmap(screen, layout.w, layout.h);
    let old = SelectObject(dc, bitmap.into());
    check(dc);
    let _ = SelectObject(dc, old);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    ReleaseDC(Some(win), screen);
}
#[test]
fn undo_keeps_last_twenty_changes() {
    let mut a = App::new();
    let mut expected = Vec::new();
    for step in 0..200 {
        if step >= 180 {
            expected.push(a.profile.bytes().to_vec());
        }
        let pair = step % 16;
        a.knob = Some(Knob {
            group: 2,
            pair: Some(pair),
            initial: a.delay(2, pair),
            y: 0,
        });
        a.turn(-3);
        a.finish_turn(false);
    }
    let bytes: usize = a.undo.iter().map(|(_, snapshot)| snapshot.len()).sum();
    assert_eq!(bytes, 20 * 5 * SIZE);
    assert_eq!(a.undo.len(), 20);
    for snapshot in expected.iter().rev() {
        a.undo();
        assert_eq!(a.profile.bytes(), snapshot);
    }
    assert!(a.undo.is_empty());
    a.undo();
    assert_eq!(a.profile.bytes(), &expected[0]);

    // Route edits and adding a rack share the same history.
    for _ in 0..20 {
        a.toggle_sync();
    }
    a.map(2, 0, false);
    assert_eq!(a.undo.len(), 20);
    a.show_pair(6).unwrap();
    assert_eq!(a.undo.len(), 20);
    a.undo();
    assert!(!a.has_pair(6));
    a.undo();
    assert_eq!(a.profile.bytes(), &expected[0]);
}

#[test]
fn rack_visibility() {
    let mut a = App::new();
    let layout = Layout { w: 1180, h: 704 };
    let mut tabs = layout
        .controls(&a)
        .into_iter()
        .filter(|c| matches!(c.1, Action::Rack(_)));
    assert!(tabs.next().unwrap().1 == Action::Rack(4));
    assert!(tabs.next().is_none());
    a.prefs.network = false;
    a.prefs.looper = true;
    a.sync_tabs();
    assert!(!a.has_pair(6));
    assert!(layout
        .controls(&a)
        .iter()
        .any(|c| c.1 == Action::Rack(6) && c.3));
    a.show_pair(6).unwrap();
    a.show_pair(8).unwrap();
    let bytes = a.encode(false).unwrap();
    for mask in 0..8 {
        a.prefs.network = mask & 1 != 0;
        a.prefs.looper = mask & 2 != 0;
        a.prefs.net2 = mask & 4 != 0;
        a.sync_tabs();
        let controls = layout.controls(&a);
        let tabs = controls
            .iter()
            .filter_map(|c| match c.1 {
                Action::Rack(id) => Some((id, c.0 .0)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let expected = [4, 6, 8]
            .into_iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, id)| id)
            .collect::<Vec<_>>();
        assert_eq!(tabs.iter().map(|t| t.0).collect::<Vec<_>>(), expected);
        for (i, (_, x)) in tabs.iter().enumerate() {
            assert_eq!(*x, 16 + i as i32 * 156);
        }
        assert_eq!(a.tab_visible(a.tab()), mask != 0);
        let bottom = layout.cell(Pin(3, 0), &a).3;
        assert_eq!(bottom == layout.h - 44 - 32, mask == 0);
        if mask == 0 {
            assert!(!controls.iter().any(|c| matches!(
                c.1,
                Action::Net(_)
                    | Action::ResetNetwork
                    | Action::Master(4 | 5)
                    | Action::Map(4 | 5, _)
            )));
            assert!(layout.pin((24, bottom - 5), &a) == Some(Pin(3, 0)));
        }
        assert_eq!(a.encode(false).unwrap(), bytes);
    }
}
unsafe fn channel_indicators(win: HWND) {
    let layout = Layout { w: 1180, h: 704 };
    with_canvas(win, layout, |dc| {
        app(|a| {
            let hover = a.hover.take();
            let note = std::mem::take(&mut a.note);
            let yellow = || {
                (layout.h - 40..layout.h - 4).any(|y| {
                    (17..320).any(|x| {
                        // GDI may blend every glyph pixel with the background.
                        let [r, g, b, _] = GetPixel(dc, x, y).0.to_le_bytes();
                        r > 170 && g > 120 && g < 215 && b < 120
                    })
                })
            };
            a.live
                .as_mut()
                .unwrap()
                .policy_warnings
                .push("SOUND++ 15 · WDM · 0x80070005".into());
            draw(dc, layout, a);
            assert!(yellow(), "missing Windows Audio warning");
            a.live.as_mut().unwrap().policy_warnings.clear();
            draw(dc, layout, a);
            assert!(!yellow(), "stale Windows Audio warning");
            a.note = note;
            a.hover = hover;
            a.live.as_mut().unwrap().simulate_indicators();
            draw(dc, layout, a);
            let contains = |a: &App, pin, ink| {
                let (x, y, r, b) = layout.cell(pin, a);
                (y..b).any(|j| (x..r).any(|i| GetPixel(dc, i, j) == view::color(ink)))
            };
            assert!(contains(a, Pin(7, 0), 0xff394d));
            assert!(!contains(a, Pin(7, 1), 0xff394d));
            assert!(contains(a, Pin(2, a.wdm_width()), 0xff5264));
            assert!(contains(a, Pin(2, a.wdm_width() + 1), 0xff5264));
            assert!(!contains(a, Pin(2, 0), 0xff5264));
            let preview = a.preview;
            let net2 = std::mem::replace(&mut a.prefs.net2, true);
            for (tab, hot) in [(None, 0), (Some(8), 1)] {
                a.preview = tab;
                draw(dc, layout, a);
                assert!(contains(a, Pin(5, hot), 0xff394d));
                assert!(!contains(a, Pin(5, 1 - hot), 0xff394d));
            }
            a.preview = preview;
            a.prefs.net2 = net2;
        })
    });
    if let Some(path) = std::env::var_os("ASIO_INDICATORS") {
        preview(win, path.into());
    }
}
#[test]
#[ignore = "local GDI timing, run in isolation"]
fn measure_gdi() {
    use windows::Win32::System::Threading::*;
    unsafe {
        let cpu = || {
            let mut k = FILETIME::default();
            let mut u = FILETIME::default();
            GetThreadTimes(
                GetCurrentThread(),
                &mut FILETIME::default(),
                &mut FILETIME::default(),
                &mut k,
                &mut u,
            )
            .unwrap();
            let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
            (ticks(k) + ticks(u)) / 10
        };
        let handles = || GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
        STATE.with(|s| *s.borrow_mut() = Some(App::example()));
        let win = create_window().unwrap();
        assert!(!IsWindowVisible(win).as_bool());
        for case in ["idle", "64ch", "drag", "duplicate"] {
            app(|a| {
                a.channels = if case == "idle" { 32 } else { 64 };
                a.drag = None;
                if matches!(case, "drag" | "duplicate") {
                    a.begin(Pin(2, 0), None, (30, 180));
                }
            });
            for _ in 0..5 {
                let _ = InvalidateRect(Some(win), None, false);
                paint(win);
            }
            let _ = GdiFlush();
            let before = handles();
            let mut times = [0; 5];
            let mut paints = 0;
            for t in &mut times {
                let start = cpu();
                for i in 0..80 {
                    REDRAW_REQUESTED.set(false);
                    if matches!(case, "drag" | "duplicate") {
                        let x = if case == "drag" { 40 + i * 6 } else { 200 };
                        proc(win, WM_MOUSEMOVE, WPARAM(1), LPARAM(x | (300 << 16)));
                    } else if case == "64ch" {
                        let _ = InvalidateRect(Some(win), None, false);
                    }
                    if case == "64ch" || REDRAW_REQUESTED.get() {
                        paint(win);
                        paints += 1;
                    }
                }
                let _ = GdiFlush();
                *t = cpu() - start;
            }
            assert_eq!(
                paints,
                match case {
                    "idle" => 0,
                    "duplicate" => 1,
                    _ => 400,
                }
            );
            assert_eq!(handles(), before);
            times.sort_unstable();
            println!(
                "GDI {case} paints {paints} cpu_us/80 {times:?} handles {before} -> {} peak {}",
                handles(),
                GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS_PEAK)
            );
        }
        let cached = handles();
        SURFACE.take();
        let _ = GdiFlush();
        assert_eq!(handles() + 2, cached);
        let mut baseline = None;
        for i in 0..24 {
            SetWindowPos(
                win,
                None,
                0,
                0,
                1100 + i * 5,
                720 + i,
                SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
            if i == 0 {
                let _ = GdiFlush();
                println!("GDI after SetWindowPos, before paint {}", handles());
            }
            paint(win);
            let (_, w, h) = layout(win);
            SURFACE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().size, (w, h)));
            let _ = GdiFlush();
            assert_eq!(handles(), *baseline.get_or_insert(handles()));
        }
        DestroyWindow(win).unwrap();
        let _ = GdiFlush();
        assert_eq!(handles() + 2, baseline.unwrap());
        println!("GDI destroyed {}", handles());
    }
}

unsafe fn check_surface(win: HWND) {
    let render = || {
        let _ = InvalidateRect(Some(win), None, false);
        paint(win);
        SURFACE.with_borrow(|slot| {
            let surface = slot.as_ref().unwrap();
            (surface.dc, surface.bitmap)
        })
    };
    let original = render();
    app(|a| a.begin(Pin(2, 0), None, (310, 250)));
    assert_eq!(render(), original);
    for (x, expected) in [(450, true), (450, false), (480, true)] {
        REDRAW_REQUESTED.set(false);
        proc(win, WM_MOUSEMOVE, WPARAM(1), LPARAM(x | (300 << 16)));
        assert_eq!(REDRAW_REQUESTED.get(), expected);
    }
    app(|a| {
        a.drag = None;
        a.selected = None;
        a.knob = Some(Knob {
            group: 2,
            pair: Some(0),
            initial: a.delay(2, 0),
            y: 0,
        });
        assert!(!a.turn(1));
        assert!(a.turn(-6));
        assert!(!a.turn(-7));
        a.finish_turn(true);
    });
    assert_eq!(render(), original);
    // Compare the repainted surface with a fresh one after removing the cable.
    let (l, w, h) = layout(win);
    with_canvas(win, Layout { w, h }, |dc| {
        draw_scaled(dc, l, w, h);
        for y in (0..h).step_by(13) {
            for x in (0..w).step_by(17) {
                assert_eq!(GetPixel(dc, x, y), GetPixel(original.0, x, y));
            }
        }
    });
    let mut rect = RECT::default();
    GetWindowRect(win, &mut rect).unwrap();
    proc(
        win,
        WM_DPICHANGED,
        WPARAM(144 | (144 << 16)),
        LPARAM((&rect as *const RECT) as isize),
    );
    SURFACE.with_borrow(|s| assert!(s.is_none()));
    render();
    proc(win, WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
    SURFACE.with_borrow(|s| assert!(s.is_none()));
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
            concat!("ASIO Link Pro X ", env!("CARGO_PKG_VERSION"))
        );
        check_surface(win);
        theme::test_menu(win);
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            preview(win, PathBuf::from(path).with_file_name("empty.bmp"));
        }
        app(|a| *a = App::example());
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
                        format!("{expected}   ·   29–30")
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
            preview(win, path.with_file_name("looper.bmp"));
            asio_link_host::set_english(true);
            preview(win, path.with_file_name("looper-en.bmp"));
            asio_link_host::set_english(false);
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
            a.live = Some(live::Live::simulated(
                asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap(),
            ));
            for id in [6, 8, 4] {
                a.show_pair(id).unwrap();
                assert_eq!(a.tab(), id);
                assert_eq!(a.rack, 4);
                assert_eq!(a.encode(false).unwrap(), bytes);
                assert_eq!(a.profile.bytes(), base);
            }
            a.live = None;
            a.hover_bus = Some(Pin(6, 7));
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
        drag(Pin(6, 2), Pin(6, 5));
        app(|a| {
            assert_eq!(a.levels.unwrap()[5], 1.);
            assert_eq!(a.levels.unwrap()[2], 0.);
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
                assert_eq!(a.encode(false).unwrap(), orig);

                a.parameter(1, None, 128.);
                a.undo();
                assert_eq!(a.encode(false).unwrap(), orig);
                a.source = Some(32);
                a.measure();
                assert!(a.levels.is_some());
                eprintln!("{} routes {:?}", a.routes.len(), p);
            });
        }
        app(|a| {
            if a.encode(false).unwrap().len() != 5 * SIZE {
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
            preview(win, path.clone());
            let prefs = app(|a| {
                let prefs = a.prefs.clone();
                a.prefs.network = false;
                a.prefs.looper = false;
                a.prefs.net2 = false;
                a.sync_tabs();
                prefs
            });
            preview(win, path.with_file_name("no-tabs.bmp"));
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
            if a.encode(false).unwrap().len() != 5 * SIZE {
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
            let mut live = live::Live::simulated(
                asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap(),
            );
            assert_eq!(live.stream().frames(), 256);
            assert_eq!(live.stream().rate(), 48000.);
            assert_eq!(live.stream().latency(), Some([0, 0]));
            live.pulse(32);
            live.pulse(96 - 1);
            a.live = Some(live);
        });
        let mut host = App::example();
        daw::load(&mut host, std::process::id()).unwrap();
        app(|a| {
            assert!(live::can_toggle(a));
            a.daw = host.daw.take();
            let button = l
                .controls(a)
                .into_iter()
                .find(|c| c.1 == Action::Audio)
                .unwrap();
            assert!(!button.3 && button.2.contains("DAW"));
        });
        action(win, Action::Audio);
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
            assert_eq!((data[2], data[5]), (0., 1.));
            a.undo();
            assert_eq!(a.live.as_mut().unwrap().pulse(34)[2], 1.);
        });
        let tmp =
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
        app(|a| {
            let live = a.live.as_mut().unwrap();
            live.jobs[0] = Some(live.stream().record(&tmp).unwrap());
            assert_eq!(recording(a), Recording::Active);
        });
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            preview(win, PathBuf::from(path).with_file_name("recording.bmp"));
        }
        app(|a| {
            let live = a.live.as_mut().unwrap();
            live.recover = true;
            assert!(!live.can_recover());
            live.recover = false;
            live.pulse(32);
            live.pulse(33);
        });
        action(win, Action::Record);
        wait_flac(win);
        app(|a| {
            assert_eq!(recording(a), Recording::Idle);
            let live = a.live.as_mut().unwrap();
            let bytes = std::fs::read(&tmp).unwrap();
            assert_eq!(
                u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
                512
            );
            std::fs::remove_file(tmp).unwrap();
            if let Some(exe) = std::env::var_os("ASIO_TEST_CLIENT_EXE") {
                use asio_link_host::invite::Invite;
                let key = live.stream().add_peer(5).unwrap();
                let invite = Invite {
                    key,
                    rate: 48000.,
                    frames: 256,
                    channels: 32,
                    profile: asio_link_core::oas::Document::parse(a.profile.bytes().to_vec())
                        .unwrap(),
                };
                let ticket = invite.publish(std::path::Path::new(&exe)).unwrap();
                assert!(invite.publish(std::path::Path::new(&exe)).is_err());
                let run = |mode: &str| {
                    let result = std::process::Command::new(&exe)
                        .args(["-B", "tests/client_com.py", mode])
                        .current_dir(
                            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                                .parent()
                                .unwrap(),
                        )
                        .output()
                        .unwrap();
                    assert!(
                        result.status.success(),
                        "client_com.py {mode}: {} {} {}",
                        result.status,
                        String::from_utf8_lossy(&result.stdout),
                        String::from_utf8_lossy(&result.stderr)
                    );
                };
                run("yes");
                assert_eq!(live.stream().peer_status(key), Some(2));
                run("yes");
                drop(ticket);
                run("no");
                live.stream().remove_peer(key).unwrap();
                let marker = std::env::temp_dir()
                    .join(format!("{:?}.ready", windows::core::GUID::new().unwrap()));
                let mut child = std::process::Command::new(&exe)
                    .args(["-B", "tests/client_com.py", "daw"])
                    .arg(&marker)
                    .current_dir(
                        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                            .parent()
                            .unwrap(),
                    )
                    .spawn()
                    .unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !marker.exists() && std::time::Instant::now() < deadline {
                    assert!(child.try_wait().unwrap().is_none());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let key = live.stream().add_daw(500).unwrap();
                assert!(live.stream().add_daw(500).is_err());
                let ticket = Invite {
                    key,
                    rate: 48000.,
                    frames: 256,
                    channels: 32,
                    profile: daw::direct(32),
                }
                .publish_daw(std::path::Path::new(&exe), child.id())
                .unwrap();
                std::fs::remove_file(marker).unwrap();
                while live.stream().peer_status(key) != Some(1)
                    && std::time::Instant::now() < deadline
                {
                    assert!(child.try_wait().unwrap().is_none());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert_eq!(live.stream().peer_status(key), Some(1));
                assert_eq!(live.mock().change_latency([23, 41]), 1);
                assert!(!live.stream().poll().unwrap().reset);
                assert_eq!(live.stream().latency(), Some([23, 41]));
                assert_eq!(live.mock().notify(5), 1);
                assert!(!live.stream().poll().unwrap().reset);
                live.stream().request_daw_reset(key).unwrap();
                let signal = live.pulse(34);
                assert_eq!((signal[2], signal[39]), (1., 0.5));
                assert_eq!(live.mock().silence().unwrap()[39], 0.);
                assert!(child.wait().unwrap().success());
                drop(ticket);
                live.stream().remove_peer(key).unwrap();
                eprintln!("Primary DAW COM callback and HOST IN MIX passed");
                // Separate COM process sends on LOOPER 64. The server contributes
                // 0.5 and the client 0.25, then both see exactly one block of 0.75.
                use asio_link_core::oas::{Document, Profile, Route};
                let key = live.stream().add_peer(500).unwrap();
                let mut host = Profile::parse(a.profile.bytes().to_vec()).unwrap();
                let mut peer = Profile::parse(a.profile.bytes().to_vec()).unwrap();
                for (p, send, receive, level) in [(&mut host, 0, 9, 128), (&mut peer, 1, 10, 256)] {
                    p.set(Route {
                        group: 5,
                        bank: 1,
                        row: 63,
                        column: send,
                        level,
                    })
                    .unwrap();
                    p.set(Route {
                        group: 4,
                        bank: 0,
                        row: 63,
                        column: receive,
                        level: 256,
                    })
                    .unwrap();
                }
                let mut bytes = a.profile.bytes().to_vec();
                for block in bytes.chunks_exact_mut(SIZE) {
                    block[16..0x8010].fill(255);
                }
                for g in [4u32, 5] {
                    let start = peer
                        .bytes()
                        .chunks_exact(SIZE)
                        .position(|b| b[8] == g as u8)
                        .unwrap()
                        * SIZE;
                    let mut block = peer.bytes()[start..start + SIZE].to_vec();
                    block[8..12].copy_from_slice(&(g + 2).to_le_bytes());
                    bytes.extend(block);
                }
                let ticket = Invite {
                    key,
                    rate: 48000.,
                    frames: 256,
                    channels: 32,
                    profile: Document::parse(bytes).unwrap(),
                }
                .publish(std::path::Path::new(&exe))
                .unwrap();
                live.stream().looper(Some(&host)).unwrap();
                let mut child = std::process::Command::new(&exe)
                    .args(["-B", "tests/client_com.py", "looper"])
                    .current_dir(
                        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                            .parent()
                            .unwrap(),
                    )
                    .spawn()
                    .unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while live.stream().peer_status(key) != Some(1)
                    && std::time::Instant::now() < deadline
                {
                    assert!(child.try_wait().unwrap().is_none());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert_eq!(live.stream().peer_status(key), Some(1));
                let first = live.pulse(32);
                assert_eq!((first[9], first[33]), (0., 0.25));
                let next = live.mock().silence().unwrap();
                assert_eq!((next[9], next[39]), (0.75, 0.75));
                let last = live.mock().silence().unwrap();
                assert_eq!((last[9], last[39]), (0., 0.));
                assert!(child.wait().unwrap().success());
                drop(ticket);
                live.stream().remove_peer(key).unwrap();
                live.stream().looper(None).unwrap();
            }
            let mut aux = asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap();
            for (group, bank, column) in [(5, 1, 0), (4, 0, 9)] {
                aux.set(asio_link_core::oas::Route {
                    group,
                    bank,
                    row: 0,
                    column,
                    level: 256,
                })
                .unwrap()
            }
            live.stream().looper(Some(&aux)).unwrap();
            assert_eq!(live.pulse(32)[9], 0.);
            assert_eq!(live.mock().silence().unwrap()[9], 1.);
            assert_eq!(live.mock().silence().unwrap()[9], 0.);
            let m = live.stream().poll().unwrap();
            assert_eq!(m.aux_peaks[0].0[0], 1.);
            assert_eq!(m.aux_peaks[1].0[0], 1.);
            live.stream().looper(None).unwrap();
            for (rate, sync, threshold) in [(48000, false, 0.999), (44100, true, 0.5)] {
                live.stream().secondary(Some(&aux)).unwrap();
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
                    unreachable!()
                };
                drop(listener);
                live.jobs[3] = Some(live.stream().listen(true, addr, 0., sync).unwrap());
                live.jobs[4] = Some(live.stream().transmit(true, addr, rate, 24).unwrap());
                live.pulse(32);
                let mut received = false;
                for _ in 0..100 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    if live.mock().silence().unwrap()[9] > threshold {
                        received = true;
                        break;
                    }
                }
                assert!(received);
                let m = live.stream().poll().unwrap();
                assert!(m.aux_peaks[2].0[0] > threshold);
                assert!(m.aux_peaks[3].0[0] > 0.);
                if rate == 48000 {
                    assert!(live.stream().reset_network_input(true, -251.).is_err());
                    live.stream().reset_network_input(true, 10.).unwrap();
                    live.pulse(32);
                    let mut after = None;
                    for i in 0..100 {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        if live.mock().silence().unwrap()[9] > threshold {
                            after = Some(i);
                            break;
                        }
                    }
                    assert!(after.is_some_and(|i| i >= 2));
                }
                devices::finish(live, 3).unwrap();
                devices::finish(live, 4).unwrap();
            }
            let p = a.live.as_mut().unwrap().mock();
            // 938 x 256 frames at 48 kHz, then a single impulse at frame 0.
            for _ in 0..938 {
                assert_eq!(p.silence().unwrap(), [0.; 96]);
            }
            let data = p.measure(32).unwrap();
            assert_eq!(data[32], 1.);
            assert_eq!(data[64], 1.);
            p.wdm_block(None).unwrap();
            let mut first = [0i16; 256];
            first[0] = 32767;
            assert_eq!(p.wdm_block(Some(first)).unwrap()[32], 1.);
            assert_eq!(
                p.stream().poll().unwrap().wdm.unwrap().runs[0].first,
                Some(0)
            );
            if let Some(dir) = std::env::var_os("ASIO_ONSET_DIR") {
                let dir = PathBuf::from(dir);
                let bytes = std::fs::read(dir.join("input.pcm")).unwrap();
                for muted in [0, 24] {
                    let mut job = p
                        .stream()
                        .record(&dir.join(format!("capture-{muted}.flac")))
                        .unwrap();
                    for _ in 0..10 {
                        p.wdm_block(None).unwrap();
                    }
                    for (i, buf) in bytes.chunks(512).enumerate() {
                        let mut raw = [0i16; 256];
                        if i >= muted {
                            for (v, b) in raw.iter_mut().zip(buf.chunks_exact(2)) {
                                *v = i16::from_le_bytes([b[0], b[1]])
                            }
                        }
                        p.wdm_block(Some(raw)).unwrap();
                    }
                    p.stream().stop_record();
                    job.finish().unwrap();
                    assert_eq!(job.lost(), 0);
                    let stats = p.stream().poll().unwrap().wdm.unwrap();
                    assert!((muted * 256..muted * 256 + 16)
                        .contains(&(stats.runs[0].first.unwrap() as usize)));
                }
            }
            p.request_rate(44100);
            let live = a.live.as_mut().unwrap();

            live.recover = true;
            assert!(live.can_recover());
        });
        live::tick(win, 71);
        app(|a| {
            let live = a.live.as_mut().unwrap();
            assert_eq!(live.stream().rate(), 44100.);
            assert!(live.recover);
            assert!(live.wdm);
            let mut first = [0i16; 256];
            first[0] = 32767;
            assert_eq!(live.mock().wdm_block(Some(first)).unwrap()[32], 1.);
            assert!(live.mock().request_buffer_change());
            live.recover = true;
        });
        live::tick(win, 71);
        app(|a| {
            let live = a.live.as_mut().unwrap();
            assert!(live.recover);
            assert_eq!(live.stream().frames(), 512);
            assert_eq!(live.stream().rate(), 44100.);
            assert_eq!(live.pulse(32)[32], 1.);
            live.recover = false;
            assert!(live.mock().request_reset());
        });
        live::tick(win, 71);
        app(|a| {
            assert!(a.live.is_none() && a.levels.is_some());
            assert!(a.note.contains("сброс"));
            a.probe = None;
            let mut live = live::Live::simulated(
                asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap(),
            );
            live.recover = true;
            live.mock().request_rate(0);
            a.live = Some(live);
        });
        live::tick(win, 71);
        app(|a| {
            assert!(a.live.is_none() && !a.switching && a.levels.is_some());
            assert!(a.note.contains("частота"));
        });
        auxiliary_undo(win);
        slow_recording(win);
        recording_stall(win);
        network_stall(win);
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

unsafe fn wait_flac(win: HWND) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while app(|a| a.finalizing.is_some()) {
        assert!(
            std::time::Instant::now() < deadline,
            "FLAC timer did not finish"
        );
        let mut msg = MSG::default();
        if PeekMessageW(&mut msg, Some(win), WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
            if msg.wParam.0 == devices::FLAC_TIMER {
                DispatchMessageW(&msg);
            }
        } else {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
#[inline(never)]
unsafe fn close_during_sync(win: HWND) {
    use std::{sync::mpsc::sync_channel, time::Duration};
    let path = std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
    let (release, gate) = sync_channel(1);
    app(|a| {
        *a = App::new();
        let mut l = live::Live::simulated(empty_profile());
        l.jobs[0] = Some(
            l.mock()
                .record_with(&path, move |step| {
                    if step == asio_link_host::probe::RecordingIo::Sync {
                        gate.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                    Ok(())
                })
                .unwrap(),
        );
        l.pulse(64);
        a.live = Some(l);
    });
    let start = std::time::Instant::now();
    proc(win, WM_CLOSE, WPARAM(0), LPARAM(0));
    assert!(start.elapsed() < Duration::from_millis(250));
    assert!(IsWindow(Some(win)).as_bool());
    assert!(app(|a| a.finalizing.as_ref().unwrap().closing));
    release.send(()).unwrap();
    wait_flac(win);
    assert!(!IsWindow(Some(win)).as_bool());
    std::fs::remove_file(path).unwrap();
}
#[inline(never)]
unsafe fn slow_recording(win: HWND) {
    use asio_link_host::probe::RecordingIo::{Sync, Write};
    use std::{
        sync::mpsc::sync_channel,
        time::{Duration, Instant},
    };
    let dir = std::env::var_os("ASIO_ONSET_DIR");
    let path = dir
        .as_ref()
        .map(|d| PathBuf::from(d).join("slow.flac"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        });
    let (reached, wait) = sync_channel(2);
    let (release, gate) = sync_channel(2);
    app(|a| {
        a.probe = None;
        let mut l = live::Live::simulated(empty_profile());
        let mut first = true;
        l.jobs[0] = Some(
            l.mock()
                .record_with(&path, move |step| {
                    if first || step == Sync {
                        first = false;
                        reached.send(step).unwrap();
                        let _ = gate.recv_timeout(Duration::from_millis(800));
                    }
                    Ok(())
                })
                .unwrap(),
        );
        for source in [64, 65, 66] {
            l.pulse(source);
        }
        a.live = Some(l);
    });
    assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), Write);
    let start = Instant::now();
    action(win, Action::Record);
    eprintln!("Stop recording during write: {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_millis(250));
    let responsive = || {
        assert_eq!(app(|a| recording(a)), Recording::Saving);
        let flow = app(|a| a.flow);
        action(win, Action::Flow);
        assert_ne!(flow, app(|a| a.flow));
        action(win, Action::Record);
        app(|a| {
            assert!(a.live.as_ref().unwrap().jobs[0].is_none());
            assert!(a.finalizing.is_some());
            a.live.as_mut().unwrap().pulse(67);
        });
    };
    responsive();
    release.send(()).unwrap();
    assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), Sync);
    responsive();
    release.send(()).unwrap();
    wait_flac(win);
    assert_eq!(app(|a| recording(a)), Recording::Idle);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
        3 * 256
    );
    if dir.is_none() {
        std::fs::remove_file(path).unwrap();
    }
    for failure in [Write, Sync] {
        let path =
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
        app(|a| {
            let l = a.live.as_mut().unwrap();
            l.jobs[0] = Some(
                l.mock()
                    .record_with(&path, move |stage| {
                        if stage == failure {
                            return Err(std::io::Error::other(format!("failure {stage:?}")));
                        }
                        Ok(())
                    })
                    .unwrap(),
            );
            l.pulse(64);
        });
        if failure == Write {
            let until = Instant::now() + Duration::from_secs(2);
            while app(|a| recording(a)) != Recording::Error {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            live::tick(win, 71);
        } else {
            action(win, Action::Record);
        }
        wait_flac(win);
        app(|a| {
            assert_eq!(a.note, format!("FLAC · failure {failure:?}"));
            a.note.clear();
        });
        std::fs::remove_file(path).unwrap();
    }
    app(|a| a.live = None);
}
#[inline(never)]
unsafe fn recording_stall(win: HWND) {
    let dir = std::env::var_os("ASIO_ONSET_DIR");
    let path = match &dir {
        Some(dir) => PathBuf::from(dir).join("stall.flac"),
        None => {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        }
    };
    app(|a| {
        a.probe = None;
        let mut l = live::Live::simulated(
            asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap(),
        );
        l.jobs[0] = Some(l.stream().record(&path).unwrap());
        for source in [64, 65, 66] {
            assert_eq!(l.pulse(source)[source - 32], 1.);
        }
        a.note.clear();
        a.live = Some(l);
    });
    live::tick(win, 71);
    app(|a| {
        assert_eq!(recording(a), Recording::Active);
        assert_eq!(a.live.as_ref().unwrap().activity.blocks, 3);
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    live::tick(win, 71);
    wait_flac(win);
    app(|a| {
        assert_eq!(recording(a), Recording::Idle);
        assert!(
            a.note.contains("Запись") && a.note.contains("нет блоков ASIO"),
            "{}",
            a.note
        );
        let l = a.live.as_mut().unwrap();
        assert!(l.started && l.waiting().is_none());
        assert_eq!(l.pulse(32)[32], 1.);
    });
    live::tick(win, 71);
    app(|a| {
        assert_eq!(a.live.as_ref().unwrap().activity.blocks, 1);
        assert_eq!(recording(a), Recording::Idle);
        a.live = None;
        a.note.clear();
    });
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    assert_eq!(
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
        3 * 256
    );
    if dir.is_none() {
        std::fs::remove_file(path).unwrap();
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

#[inline(never)]
unsafe fn network_stall(win: HWND) {
    use live::{
        Live,
        Network::{Input, Output},
    };
    use std::{
        net::{SocketAddr, TcpListener},
        time::Duration,
    };
    fn address() -> std::net::SocketAddrV4 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        addr
    }
    fn profile(source: u8, destination: u8) -> asio_link_core::oas::Profile {
        let mut p = empty_profile();
        for (group, bank, column) in [(5, 1, source), (4, 0, destination)] {
            p.set(asio_link_core::oas::Route {
                group,
                bank,
                row: 0,
                column,
                level: 256,
            })
            .unwrap();
        }
        p
    }
    fn verify(l: &mut Live, cross: bool) {
        for (source, destination) in if cross {
            vec![(64, 9)]
        } else {
            vec![(64, 8), (65, 9)]
        } {
            l.pulse(source);
            assert!(
                (0..100).any(|_| {
                    std::thread::sleep(Duration::from_millis(5));
                    let data = l.mock().silence().unwrap();
                    assert_eq!(data[17 - destination], 0.);
                    data[destination] > 0.99
                }),
                "no TCP return on channel {destination}"
            );
        }
    }
    // Feed the real receiver part of a handshake or a PCM packet. A peer
    // sending one byte every 40 ms defeats a per-read 500 ms timeout.
    {
        use std::{
            io::{Read, Write},
            net::TcpStream,
            time::Instant,
        };
        let mut l = Live::simulated(profile(0, 8));
        let capture = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(dest) = capture.local_addr().unwrap() else {
            unreachable!()
        };
        l.start_network(false, Output(dest, 48000, 16)).unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        while l.jobs[2].as_ref().unwrap().status() != 1 {
            assert!(Instant::now() < until, "TCP test sender did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (mut socket, _) = capture.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut prefix = [0; 100];
        socket.read_exact(&mut prefix[..60]).unwrap();
        l.pulse(64);
        socket.read_exact(&mut prefix[60..]).unwrap();
        devices::finish(&mut l, 2).unwrap();
        app(|a| a.live = Some(l));
        for (second, bytes) in [(false, 4), (true, 100)] {
            let addr = address();
            app(|a| {
                let l = a.live.as_mut().unwrap();
                if second {
                    l.stream().secondary(Some(&profile(1, 9))).unwrap();
                }
                l.start_network(second, Input(addr, 0., false)).unwrap();
            });
            let mut socket = TcpStream::connect(addr).unwrap();
            socket.set_nodelay(true).unwrap();
            socket.write_all(&prefix[..bytes]).unwrap();
            let slow = std::thread::spawn(move || {
                for _ in 0..24 {
                    std::thread::sleep(Duration::from_millis(40));
                    if socket.write_all(&[0]).is_err() {
                        break;
                    }
                }
            });
            std::thread::sleep(Duration::from_millis(120));
            let slot = if second { 3 } else { 1 };
            assert_eq!(
                app(|a| a.live.as_ref().unwrap().jobs[slot]
                    .as_ref()
                    .unwrap()
                    .status()),
                u8::from(second)
            );
            let started = Instant::now();
            PostMessageW(Some(win), WM_APP + 2, WPARAM(0), LPARAM(0)).unwrap();
            if second {
                devices::control(|l| devices::finish(l, slot)).unwrap();
            } else {
                action(win, Action::Net(4));
            }
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, Some(win), WM_APP + 2, WM_APP + 2, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
            let elapsed = started.elapsed();
            eprintln!("Partial TCP packet, slot {slot}: {elapsed:?}");
            slow.join().unwrap();
            assert!(elapsed < Duration::from_millis(250));
            assert!(app(
                |a| !a.switching && a.live.as_ref().unwrap().jobs[slot].is_none()
            ));
        }
        app(|a| a.live = None);
    }
    for cross in [false, true] {
        let (original, settings) = app(|a| {
            let old = std::mem::replace(&mut a.profile, profile(0, 8));
            let mut l = Live::simulated(profile(0, 8));
            let aux = profile(1, 9);
            l.stream().secondary(Some(&aux)).unwrap();
            l.secondary_profile = Some(aux);
            let first = address();
            l.start_network(false, Input(first, 10., false)).unwrap();
            let second = address();
            l.start_network(true, Input(second, 0., false)).unwrap();
            if cross {
                devices::finish(&mut l, 1).unwrap();
                l.start_network(false, Output(second, 48000, 24)).unwrap();
            } else {
                l.start_network(false, Output(first, 48000, 16)).unwrap();
                l.start_network(true, Output(second, 48000, 24)).unwrap();
            }
            verify(&mut l, cross);
            let mut expected = l.network_settings();
            if cross {
                expected[0] = None;
            } else {
                expected[0] = Some(Input(first, 0., false));
            }
            a.live = Some(l);
            a.note.clear();
            (old, expected)
        });
        click_reset(win, Action::ResetNetwork, !cross);
        if !cross {
            assert_eq!(
                app(|a| a.live.as_ref().unwrap().network_settings()),
                settings
            );
        }
        live::tick(win, 71);
        std::thread::sleep(Duration::from_secs(3));
        live::tick(win, 71);
        app(|a| {
            let l = a.live.as_mut().unwrap();
            assert_eq!(l.activity.blocks, 0, "stream not restarted");
            assert_eq!(l.network_settings(), settings, "{}", a.note);
            for (job, spec) in l.jobs[1..].iter().zip(settings) {
                assert_eq!(job.is_some(), spec.is_some());
            }
            verify(l, cross);
            assert!(a.note.is_empty(), "{}", a.note);
            a.live = None;
            a.profile = original;
        });
    }
}

#[inline(never)]
unsafe fn first_block_timeout(win: HWND) {
    app(|a| {
        let mut l = live::Live::simulated(
            asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap(),
        );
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
unsafe fn unstable_restarts(win: HWND) {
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
        hardware_reset(HWND::default(), std::path::Path::new(&exe), "resume");
    }
}

#[inline(never)]
unsafe fn hardware_reset(win: HWND, exe: &std::path::Path, mode: &str) {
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
        let mut l = live::Live::simulated(
            asio_link_core::oas::Profile::parse(a.profile.bytes().to_vec()).unwrap(),
        );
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
fn negotiation(exe: &std::path::Path) {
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
    for expected in [Some((44100, 256)), Some((44100, 512)), None] {
        let s = probe.stream();
        let key = s.add_daw_configured(500, true, true).unwrap();
        let ticket = Invite {
            key,
            rate: s.rate(),
            frames: s.frames() as u32,
            channels: 32,
            profile: daw::direct(32),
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
            if want.1 == 512 {
                assert!(probe.request_buffer_change())
            } else {
                probe.request_rate(want.0)
            }
            probe = probe.reopen(daw::direct(32).main).unwrap();
        } else {
            assert!(child.wait().unwrap().success());
        }
    }
}

#[inline(never)]
unsafe fn recovery_edges(win: HWND) {
    use asio_link_host::{invite::Invite, multi::Remote};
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
        let mut l = live::Live::simulated(daw::direct(32).main);
        daw::publish(a, &mut l, false).unwrap();
        let key = l.stream().add_peer(50).unwrap();
        l.stream().peer_input(key, Some(true)).unwrap();
        l.clients.push(
            Invite {
                key,
                rate: 48000.,
                frames: 256,
                channels: 32,
                profile: daw::direct(32),
            }
            .publish(&std::env::current_exe().unwrap())
            .unwrap(),
        );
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
    let mut old = client();
    app(|a| {
        let l = a.live.as_mut().unwrap();
        l.simulate_missing_blocks();
        assert!(l.tick(&a.profile));
        assert_eq!(l.activity.daw_progress, Some((1, 0)));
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
    assert_eq!(old.take_events(), (8, 0, 512));
    assert_eq!(Invite::current().unwrap().frames, 512);
    let next = client();
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert_eq!(l.clients.len(), 1);
        assert!(l.stream().peer_input(l.clients[0].key, None).unwrap());
        assert!(l.mock().request_reset()); // second reset before the first block
    });
    live::tick(win, 71);
    assert_eq!(next.take_notices(), 8);
    let starved = client();
    live::tick(win, 71);
    app(|a| {
        let l = a.live.as_mut().unwrap();
        assert_eq!(l.activity.daw_progress, Some((1, 0)));
        l.simulate_missing_blocks();
        assert!(l.lost_row(1, std::time::Instant::now()));
    });
    live::tick(win, 71);
    assert_eq!(starved.take_notices(), 8);
    app(|a| {
        assert!(a.live.as_ref().unwrap().waiting().is_some());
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
unsafe fn check_driver_switch(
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
        tool::choose_test_driver(win, pick);
        while app(|a| a.live.as_ref().and_then(|l| l.requested_driver()).is_some()) {
            live::tick(win, 71);
            wait();
        }
        if i == 3 {
            app(|a| {
                assert!(a.live.is_none() && !a.switching && a.failed_stream.is_some());
                assert_eq!(daw::saved_driver(a), Some(replacement));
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
