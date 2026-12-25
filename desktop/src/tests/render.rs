use super::*;
pub(crate) unsafe fn preview(win: HWND, path: PathBuf) {
    capture(win, path, win == tool::window());
}
pub(crate) unsafe fn capture(win: HWND, path: PathBuf, is_dialog: bool) {
    capture_size(win, path, is_dialog, (1180, 704))
}
unsafe fn capture_size(win: HWND, path: PathBuf, is_dialog: bool, size: (i32, i32)) {
    let (w, h) = if is_dialog {
        let mut r = RECT::default();
        GetWindowRect(win, &mut r).unwrap();
        (r.right - r.left, r.bottom - r.top)
    } else {
        size
    };
    let screen = GetDC(Some(win));
    let dc = CreateCompatibleDC(Some(screen));
    let bitmap = if is_dialog {
        CreateCompatibleBitmap(screen, w, h)
    } else {
        Surface::main_bitmap(screen, w, h)
    };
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
        surface::draw_scaled(dc, Layout::for_client(w, h, 96), w, h);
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
pub(super) unsafe fn localized_preview(win: HWND, path: PathBuf) {
    let previous = asio_link_host::i18n::language();
    let english = path.with_file_name(format!(
        "{}-en.bmp",
        path.file_stem().unwrap().to_string_lossy()
    ));
    asio_link_host::i18n::set_language(asio_link_host::i18n::Language::default());
    preview(win, path);
    asio_link_host::i18n::set_language(asio_link_host::i18n::Language::from_code("en").unwrap());
    preview(win, english);
    asio_link_host::i18n::set_language(previous);
}

// README example: SPEAKERS 08 -> HOST IN 15/16 -> MIX 03, with silent hardware.
pub(super) unsafe fn mix_preview(win: HWND, path: PathBuf) {
    use asio_link_core::oas::{Profile, Route};
    let mut profile = Profile::disconnected();
    for channel in 0..2 {
        for (group, row) in [(2, 14 + channel), (3, 4 + channel)] {
            profile
                .set(Route {
                    group,
                    bank: 0,
                    row,
                    column: 14 + channel,
                    level: 256,
                })
                .unwrap();
        }
    }
    let mut mix = App::stereo_example(profile);
    mix.prefs.network = false;
    mix.prefs.net2 = false;
    mix.prefs.looper = false;
    mix.path = Some("MIX 03.OAS".into());
    for channel in 0..2 {
        mix.source = Some(32 + 14 + channel);
        mix.measure();
        let levels = mix.levels.unwrap();
        assert_eq!(levels[14 + channel], 1.);
        assert_eq!(levels[64 + 4 + channel], 1.);
        assert_eq!(levels[64 + 5 - channel], 0.);
        assert!(levels[32..64].iter().all(|&x| x == 0.));
    }
    mix.selected = mix
        .routes
        .iter()
        .copied()
        .find(|r| r.group == 3 && r.row == 5);
    assert!(mix.selected.is_some() && !mix.dirty());
    let previous = app(|a| std::mem::replace(a, mix));
    localized_preview(win, path);
    app(|a| *a = previous);
}

pub(super) unsafe fn daw_previews(win: HWND, path: PathBuf) {
    let saved = app(|a| {
        let old = (
            a.prefs.clone(),
            a.driver,
            a.path.clone(),
            std::mem::take(&mut a.note),
        );
        a.prefs.network = false;
        a.prefs.looper = false;
        a.prefs.net2 = false;
        a.driver = a
            .drivers
            .iter()
            .find(|driver| driver.name == "UMC ASIO Driver")
            .or_else(|| a.drivers.first())
            .map(|driver| driver.id);
        a.path = Some("Demo.OAS".into());
        old
    });
    capture_size(win, path.with_file_name("compact.bmp"), false, (924, 531));
    preview(win, path.with_file_name("normal.bmp"));
    let channels = app(|a| std::mem::replace(&mut a.channels, 64));
    capture_size(win, path.with_file_name("compact64.bmp"), false, (924, 531));
    localized_preview(win, path.with_file_name("normal64.bmp"));
    app(|a| a.channels = channels);
    app(|a| (a.prefs, a.driver, a.path, a.note) = saved);
}
pub(super) unsafe fn with_canvas(win: HWND, layout: Layout, check: impl FnOnce(HDC)) {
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
fn compact_channel_hit_targets() {
    // Hit testing must not claim the process-wide mock ASIO session.
    let mut a = App::new();
    a.channels = 64;
    let (w, h) = (924, 531);
    let layout = Layout::for_client(w, h, 96);
    for expanded in [false, true] {
        a.prefs.network = expanded;
        for g in [6, 7] {
            for i in 0..64 {
                let p = Pin(g, i);
                let (l, t, r, b) = layout.cell(p, &a);
                let x = (l + r) * w / (2 * layout.w);
                let y = (t + b) * h / (2 * layout.h);
                for dx in -4..=4 {
                    assert_eq!(
                        layout.pin(layout.logical_point((x + dx, y), w, h), &a),
                        Some(p)
                    );
                }
            }
        }
    }
}
#[test]
fn hover_matches_control_bounds_and_save_state() {
    let mut a = App::new();
    a.prefs.looper = true;
    a.prefs.net2 = true;
    let layout = Layout { w: 1180, h: 704 };
    for edit in [None, Some(6), Some(8), None] {
        if let Some(rack) = edit {
            a.show_pair(rack).unwrap();
        } else {
            while !a.undo.is_empty() {
                a.undo();
            }
        }
        let controls = layout.controls(&a);
        assert_eq!(
            controls.iter().find(|c| c.1 == Action::Save).unwrap().3,
            edit.is_some()
        );
        assert_eq!(
            controls
                .iter()
                .find(|c| c.1 == Action::Profiles)
                .unwrap()
                .2
                .starts_with("●"),
            edit.is_some()
        );
        for &((x, y, r, b), _, _, _) in &controls {
            for point in [(x, y), ((x + r) / 2, (y + b) / 2), (r, b)] {
                let expected = controls.iter().find(|c| inside(point, c.0));
                assert_eq!(
                    layout.hover(&a, point),
                    (
                        expected.map(|c| c.1),
                        expected.is_some_and(|c| c.1.is_reset() && c.3)
                    )
                );
            }
        }
    }
}

#[test]
#[ignore = "isolated channel and wire hit testing benchmark"]
fn measure_routing_hits() {
    use std::{hint::black_box, time::Instant};
    let mut a = App::example();
    let layout = Layout { w: 1183, h: 707 };
    for width in [32, 64] {
        a.channels = width;
        for wires in [false, true] {
            let mut times = [0; 7];
            for t in &mut times {
                let start = Instant::now();
                for i in 0..4096 {
                    let point = (i * 13 % layout.w, i * 7 % layout.h);
                    if wires {
                        black_box(layout.wire(point, black_box(&a)));
                    } else {
                        black_box(layout.pin(point, black_box(&a)));
                    }
                }
                *t = start.elapsed().as_nanos() / 4096;
            }
            times.sort_unstable();
            let kind = if wires { "wire" } else { "pin" };
            println!("hits-{width}-{kind} {} ns/hit", times[3]);
        }
    }
}

#[test]
#[ignore = "isolated control hit testing benchmark"]
fn measure_hover() {
    use std::{hint::black_box, time::Instant};
    let mut a = App::new();
    a.prefs.looper = true;
    a.prefs.net2 = true;
    let layout = Layout { w: 1180, h: 704 };
    for rack in [4, 6, 8] {
        a.show_pair(rack).unwrap();
        for optimized in [false, true] {
            let mut times = [0; 5];
            for t in &mut times {
                let start = Instant::now();
                for i in 0..2000 {
                    let point = (i % 1180, i % 704);
                    let hit = if optimized {
                        layout.hover(black_box(&a), point).0
                    } else {
                        // The former mouse path built labels and checked dirty twice.
                        black_box(black_box(&a).dirty());
                        layout
                            .controls(black_box(&a))
                            .into_iter()
                            .find(|c| inside(point, c.0))
                            .map(|c| c.1)
                    };
                    black_box(hit);
                }
                *t = start.elapsed().as_nanos() / 2000;
            }
            times.sort_unstable();
            println!("rack {rack} optimized={optimized} ns/hit: {times:?}");
        }
    }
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
    let bytes: usize = a.undo.iter().map(|(_, snapshot, _)| snapshot.len()).sum();
    assert_eq!(bytes, 20 * 6 * SIZE); // five legacy groups plus hardware outputs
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
pub(super) unsafe fn channel_indicators(win: HWND) {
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
                .warnings
                .policy
                .push("SOUND++ 15 · WDM · 0x80070005".into());
            draw(dc, layout, a);
            assert!(yellow(), "missing Windows Audio warning");
            a.live.as_mut().unwrap().warnings.policy.clear();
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
            assert!(contains(a, Pin(7, 0), 0x108653));
            assert!(!contains(a, Pin(7, 1), 0xff394d));
            assert!(contains(a, Pin(2, a.wdm_width()), 0xff5264));
            assert!(contains(a, Pin(2, a.wdm_width() + 1), 0xff5264));
            assert!(!contains(a, Pin(2, 0), 0xff5264));
            let preview = a.preview;
            let net2 = std::mem::replace(&mut a.prefs.net2, true);
            for (tab, hot) in [(None, 0), (Some(8), 1)] {
                a.preview = tab;
                let p = Pin(5, hot);
                let (x, y, r, b) = layout.cell(p, a);
                let point = ((x + r) / 2, (y + b) / 2);
                assert_eq!(layout.hovered_pin(point, a), Some(p));
                assert_eq!(layout.pin(point, a), tab.is_none().then_some(p));
                draw(dc, layout, a);
                assert!(contains(a, Pin(5, hot), 0xff394d));
                assert!(!contains(a, Pin(5, 1 - hot), 0xff394d));
            }
            a.preview = preview;
            a.prefs.net2 = net2;

            // Draw cached endpoint data only. This fixture never opens WASAPI.
            use asio_link_host::wasapi::{Endpoint, PortStatus};
            let ports = std::mem::take(&mut a.windows);
            let status = std::mem::take(&mut a.live.as_mut().unwrap().windows_status);
            let hovered = a.hover_pin;
            a.windows.inputs[3] = Some(Endpoint {
                id: "capture".into(),
                name: "USB microphone".into(),
                channels: 2,
                rate: 48000,
            });
            a.windows.outputs[0] = Some(Endpoint {
                id: "playback".into(),
                name: "Headphones".into(),
                channels: 2,
                rate: 44100,
            });
            a.live.as_mut().unwrap().windows_status.inputs[3] = PortStatus {
                online: true,
                channels: 2,
                rate: 48000,
                latency_ms: 12,
                drops: 3,
                peaks: [1.25, 0.5],
            };
            a.show_pair(WINDOWS_TAB).unwrap();
            a.hover_pin = Some(Pin(WINDOWS_IN, 7));
            assert!(PeakHint::read(a, std::time::Instant::now()).is_some());
            draw(dc, layout, a);
            assert!(contains(a, Pin(WINDOWS_IN, 6), 0xff394d));
            assert!(contains(a, Pin(WINDOWS_IN, 7), 0x69ea9f));
            assert!(!contains(a, Pin(WINDOWS_IN, 7), 0xff394d));
            assert!(contains(a, Pin(WINDOWS_OUT, 0), 0xff5264));
            let flow = std::mem::replace(&mut a.flow, true);
            let mic = asio_link_core::oas::Route {
                group: WINDOWS_IN,
                row: 6,
                column: 0,
                bank: 0,
                level: 256,
            };
            a.windows.routes.push(mic);
            a.routes.push(mic);
            a.show_pair(4).unwrap();
            draw(dc, layout, a);
            let (left, _, right, bottom) = layout.cell(Pin(6, 0), a);
            assert!(
                (bottom..bottom + 5)
                    .any(|y| (left..right).any(|x| GetPixel(dc, x, y) == view::color(0xe7a1cb))),
                "missing WASAPI mark on HOST IN"
            );
            a.routes.pop();
            a.flow = flow;
            a.preview = preview;
            a.hover_pin = hovered;
            a.live.as_mut().unwrap().windows_status = status;
            a.windows = ports;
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
            if let Some(dir) = std::env::var_os("ASIO_GDI_SNAPSHOTS") {
                capture(win, PathBuf::from(dir).join(format!("{case}.bmp")), false);
            }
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
        surface::invalidate();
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
            assert_eq!(surface::cached().unwrap().2, (w, h));
            let _ = GdiFlush();
            assert_eq!(handles(), *baseline.get_or_insert(handles()));
        }
        DestroyWindow(win).unwrap();
        let _ = GdiFlush();
        assert_eq!(handles() + 2, baseline.unwrap());
        println!("GDI destroyed {}", handles());
    }
}

pub(super) unsafe fn check_surface(win: HWND) {
    let render = || {
        let _ = InvalidateRect(Some(win), None, false);
        paint(win);
        let (dc, bitmap, _) = surface::cached().unwrap();
        (dc, bitmap)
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
        surface::draw_scaled(dc, l, w, h);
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
    assert!(surface::cached().is_none());
    render();
    proc(win, WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
    assert!(surface::cached().is_none());
}
