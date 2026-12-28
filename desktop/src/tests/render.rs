use super::*;
pub(crate) unsafe fn preview(window: HWND, path: PathBuf) {
    capture(window, path, window == tool::window());
}

pub(crate) unsafe fn capture(window: HWND, path: PathBuf, is_dialog: bool) {
    capture_size(window, path, is_dialog, (1180, 704))
}

unsafe fn capture_size(window: HWND, path: PathBuf, is_dialog: bool, size: (i32, i32)) {
    let (width, height) = if is_dialog {
        let mut bounds = RECT::default();
        GetWindowRect(window, &mut bounds).unwrap();
        (bounds.right - bounds.left, bounds.bottom - bounds.top)
    } else {
        size
    };
    let screen = GetDC(Some(window));
    let dc = CreateCompatibleDC(Some(screen));
    let bitmap = if is_dialog {
        CreateCompatibleBitmap(screen, width, height)
    } else {
        Surface::main_bitmap(screen, width, height)
    };
    let previous_bitmap = SelectObject(dc, bitmap.into());
    if is_dialog {
        SendMessageW(
            window,
            WM_PRINT,
            Some(WPARAM(dc.0 as usize)),
            Some(LPARAM(
                (PRF_NONCLIENT | PRF_CLIENT | PRF_CHILDREN | PRF_ERASEBKGND) as isize,
            )),
        );
    } else {
        surface::draw_scaled(dc, Layout::for_client(width, height, 96), width, height);
    }
    let _ = SelectObject(dc, previous_bitmap);
    let mut info = BITMAPINFO::default();
    // A BMP wraps a 32-bit DIB in a 14-byte file header. Store the planes
    // and bits per pixel as adjacent 16-bit fields in one little-endian word.
    const INFO_BYTES: usize = size_of::<BITMAPINFOHEADER>();
    const PIXEL_OFFSET: usize = 14 + INFO_BYTES;
    const PLANES_AND_DEPTH: u32 = 1 | (32 << 16);
    let mut pixels = vec![0u8; PIXEL_OFFSET + (width * height) as usize * size_of::<u32>()];
    let file_size = pixels.len() as u32;
    pixels[0..2].copy_from_slice(b"BM");
    for (offset, value) in [
        (2, file_size),
        (10, PIXEL_OFFSET as u32),
        (14, INFO_BYTES as u32),
        (18, width as u32),
        (22, height as u32),
        (26, PLANES_AND_DEPTH),
    ] {
        pixels[offset..offset + 4].copy_from_slice(&value.to_le_bytes())
    }
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: INFO_BYTES as u32,
        biWidth: width,
        biHeight: height,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    assert_eq!(
        GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            Some(pixels[PIXEL_OFFSET..].as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS
        ),
        height
    );
    std::fs::write(path, pixels).unwrap();
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    ReleaseDC(Some(window), screen);
}

pub(super) unsafe fn localized_preview(window: HWND, path: PathBuf) {
    let previous = asio_link_host::i18n::language();
    let english = path.with_file_name(format!(
        "{}-en.bmp",
        path.file_stem().unwrap().to_string_lossy()
    ));
    asio_link_host::i18n::set_language(asio_link_host::i18n::Language::default());
    preview(window, path);
    asio_link_host::i18n::set_language(asio_link_host::i18n::Language::from_code("en").unwrap());
    preview(window, english);
    asio_link_host::i18n::set_language(previous);
}

// README example: SPEAKERS 08 -> HOST IN 15/16 -> MIX 03, with silent hardware.
pub(super) unsafe fn mix_preview(window: HWND, path: PathBuf) {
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
        .find(|route| route.group == 3 && route.row == 5);
    assert!(mix.selected.is_some() && !mix.dirty());
    let previous = app(|mixer| std::mem::replace(mixer, mix));
    localized_preview(window, path);
    app(|mixer| *mixer = previous);
}

pub(super) unsafe fn daw_previews(window: HWND, path: PathBuf) {
    let saved = app(|mixer| {
        let previous_state = (
            mixer.prefs.clone(),
            mixer.driver,
            mixer.path.clone(),
            std::mem::take(&mut mixer.note),
        );
        mixer.prefs.network = false;
        mixer.prefs.looper = false;
        mixer.prefs.net2 = false;
        mixer.driver = mixer
            .drivers
            .iter()
            .find(|driver| driver.name == "UMC ASIO Driver")
            .or_else(|| mixer.drivers.first())
            .map(|driver| driver.id);
        mixer.path = Some("Demo.OAS".into());
        previous_state
    });
    capture_size(
        window,
        path.with_file_name("compact.bmp"),
        false,
        (924, 531),
    );
    preview(window, path.with_file_name("normal.bmp"));
    let channels = app(|mixer| std::mem::replace(&mut mixer.channels, 64));
    capture_size(
        window,
        path.with_file_name("compact64.bmp"),
        false,
        (924, 531),
    );
    localized_preview(window, path.with_file_name("normal64.bmp"));
    app(|mixer| mixer.channels = channels);
    app(|mixer| (mixer.prefs, mixer.driver, mixer.path, mixer.note) = saved);
}

pub(super) unsafe fn with_canvas(window: HWND, layout: Layout, check: impl FnOnce(HDC)) {
    let screen = GetDC(Some(window));
    let dc = CreateCompatibleDC(Some(screen));
    let bitmap = CreateCompatibleBitmap(screen, layout.w, layout.h);
    let previous_bitmap = SelectObject(dc, bitmap.into());
    check(dc);
    let _ = SelectObject(dc, previous_bitmap);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    ReleaseDC(Some(window), screen);
}

#[test]
fn compact_channel_hit_targets() {
    // Hit testing must not claim the process-wide mock ASIO session.
    let mut mixer = App::new();
    mixer.channels = 64;
    let (width, height) = (924, 531);
    let layout = Layout::for_client(width, height, 96);
    for expanded in [false, true] {
        mixer.prefs.network = expanded;
        for group in [6, 7] {
            for channel in 0..64 {
                let pin = Pin(group, channel);
                let (left, top, right, bottom) = layout.cell(pin, &mixer);
                let x = (left + right) * width / (2 * layout.w);
                let y = (top + bottom) * height / (2 * layout.h);
                for dx in -4..=4 {
                    assert_eq!(
                        layout.pin(layout.logical_point((x + dx, y), width, height), &mixer),
                        Some(pin)
                    );
                }
            }
        }
    }
}

#[test]
fn hover_matches_control_bounds_and_save_state() {
    let mut mixer = App::new();
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    let layout = Layout { w: 1180, h: 704 };
    for edit in [None, Some(6), Some(8), None] {
        if let Some(rack) = edit {
            mixer.show_pair(rack).unwrap();
        } else {
            while !mixer.undo.is_empty() {
                mixer.undo();
            }
        }
        let controls = layout.controls(&mixer);
        assert_eq!(
            controls
                .iter()
                .find(|control| control.1 == Action::Save)
                .unwrap()
                .3,
            edit.is_some()
        );
        assert_eq!(
            controls
                .iter()
                .find(|control| control.1 == Action::Profiles)
                .unwrap()
                .2
                .starts_with("●"),
            edit.is_some()
        );
        for &((x, y, right, bottom), _, _, _) in &controls {
            for point in [(x, y), ((x + right) / 2, (y + bottom) / 2), (right, bottom)] {
                let expected = controls.iter().find(|control| inside(point, control.0));
                assert_eq!(
                    layout.hover(&mixer, point),
                    (
                        expected.map(|control| control.1),
                        expected.is_some_and(|control| control.1.is_reset() && control.3)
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
    let mut mixer = App::example();
    let layout = Layout { w: 1183, h: 707 };
    for width in [32, 64] {
        mixer.channels = width;
        for wires in [false, true] {
            let mut times = [0; 7];
            for started in &mut times {
                let start = Instant::now();
                // Walk both axes with different strides to exercise cell edges and gaps.
                for iteration in 0..4096 {
                    let point = (iteration * 13 % layout.w, iteration * 7 % layout.h);
                    if wires {
                        black_box(layout.wire(point, black_box(&mixer)));
                    } else {
                        black_box(layout.pin(point, black_box(&mixer)));
                    }
                }
                *started = start.elapsed().as_nanos() / 4096;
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
    let mut mixer = App::new();
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    let layout = Layout { w: 1180, h: 704 };
    for rack in [4, 6, 8] {
        mixer.show_pair(rack).unwrap();
        for optimized in [false, true] {
            let mut times = [0; 5];
            for started in &mut times {
                let start = Instant::now();
                for iteration in 0..2000 {
                    let point = (iteration % 1180, iteration % 704);
                    let hit = if optimized {
                        layout.hover(black_box(&mixer), point).0
                    } else {
                        // The former mouse path built labels and checked dirty twice.
                        black_box(black_box(&mixer).dirty());
                        layout
                            .controls(black_box(&mixer))
                            .into_iter()
                            .find(|control| inside(point, control.0))
                            .map(|control| control.1)
                    };
                    black_box(hit);
                }
                *started = start.elapsed().as_nanos() / 2000;
            }
            times.sort_unstable();
            println!("rack {rack} optimized={optimized} ns/hit: {times:?}");
        }
    }
}

#[test]
fn undo_keeps_last_twenty_changes() {
    let mut mixer = App::new();
    let mut expected = Vec::new();
    for step in 0..200 {
        if step >= 180 {
            expected.push(mixer.profile.bytes().to_vec());
        }
        let pair = step % 16;
        mixer.knob = Some(Knob {
            group: SPEAKERS_IN,
            pair: Some(pair),
            initial: mixer.delay(SPEAKERS_IN, pair),
            y: 0,
        });
        mixer.turn(-3);
        mixer.finish_turn(false);
    }
    let bytes: usize = mixer
        .undo
        .iter()
        .map(|(_, snapshot, _)| snapshot.len())
        .sum();
    assert_eq!(bytes, 20 * 6 * SIZE); // five legacy groups plus hardware outputs
    assert_eq!(mixer.undo.len(), 20);
    for snapshot in expected.iter().rev() {
        mixer.undo();
        assert_eq!(mixer.profile.bytes(), snapshot);
    }
    assert!(mixer.undo.is_empty());
    mixer.undo();
    assert_eq!(mixer.profile.bytes(), &expected[0]);

    // Route edits and adding a rack share the same history.
    for _ in 0..20 {
        mixer.toggle_sync();
    }
    mixer.map(2, 0, false);
    assert_eq!(mixer.undo.len(), 20);
    mixer.show_pair(LOOPER_TAB).unwrap();
    assert_eq!(mixer.undo.len(), 20);
    mixer.undo();
    assert!(!mixer.has_pair(LOOPER_TAB));
    mixer.undo();
    assert_eq!(mixer.profile.bytes(), &expected[0]);
}

#[test]
fn rack_visibility() {
    let mut mixer = App::new();
    let layout = Layout { w: 1180, h: 704 };
    let mut tabs = layout
        .controls(&mixer)
        .into_iter()
        .filter(|control| matches!(control.1, Action::Rack(_)));
    assert!(tabs.next().unwrap().1 == Action::Rack(4));
    assert!(tabs.next().is_none());
    mixer.prefs.network = false;
    mixer.prefs.looper = true;
    mixer.sync_tabs();
    assert!(!mixer.has_pair(LOOPER_TAB));
    assert!(layout
        .controls(&mixer)
        .iter()
        .any(|control| control.1 == Action::Rack(6) && control.3));
    mixer.show_pair(LOOPER_TAB).unwrap();
    mixer.show_pair(NETWORK2_TAB).unwrap();
    let bytes = mixer.encode(false).unwrap();
    for mask in 0..8 {
        mixer.prefs.network = mask & 1 != 0;
        mixer.prefs.looper = mask & 2 != 0;
        mixer.prefs.net2 = mask & 4 != 0;
        mixer.sync_tabs();
        let controls = layout.controls(&mixer);
        let tabs = controls
            .iter()
            .filter_map(|control| match control.1 {
                Action::Rack(id) => Some((id, control.0 .0)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let expected = [4, 6, 8]
            .into_iter()
            .enumerate()
            .filter(|(tab_index, _)| mask & (1 << tab_index) != 0)
            .map(|(_, id)| id)
            .collect::<Vec<_>>();
        assert_eq!(tabs.iter().map(|tab| tab.0).collect::<Vec<_>>(), expected);
        for (tab_index, (_, x)) in tabs.iter().enumerate() {
            assert_eq!(*x, 16 + tab_index as i32 * 156);
        }
        assert_eq!(mixer.tab_visible(mixer.tab()), mask != 0);
        let bottom = layout.cell(Pin(MIX_OUT, 0), &mixer).3;
        assert_eq!(bottom == layout.h - 44 - 32, mask == 0);
        if mask == 0 {
            assert!(!controls.iter().any(|control| matches!(
                control.1,
                Action::Net(_)
                    | Action::ResetNetwork
                    | Action::Master(4 | 5)
                    | Action::Map(4 | 5, _)
            )));
            assert!(layout.pin((24, bottom - 5), &mixer) == Some(Pin(MIX_OUT, 0)));
        }
        assert_eq!(mixer.encode(false).unwrap(), bytes);
    }
}

pub(super) unsafe fn channel_indicators(window: HWND) {
    let layout = Layout { w: 1180, h: 704 };
    with_canvas(window, layout, |dc| {
        app(|mixer| {
            let hover = mixer.hover.take();
            let note = std::mem::take(&mut mixer.note);
            let yellow = || {
                (layout.h - 40..layout.h - 4).any(|y| {
                    (17..320).any(|x| {
                        // GDI may blend every glyph pixel with the background.
                        let [right, group, bottom, _] = GetPixel(dc, x, y).0.to_le_bytes();
                        right > 170 && group > 120 && group < 215 && bottom < 120
                    })
                })
            };
            mixer
                .live
                .as_mut()
                .unwrap()
                .warnings
                .policy
                .push("SOUND++ 15 · WDM · 0x80070005".into());
            draw(dc, layout, mixer);
            assert!(yellow(), "missing Windows Audio warning");
            mixer.live.as_mut().unwrap().warnings.policy.clear();
            draw(dc, layout, mixer);
            assert!(!yellow(), "stale Windows Audio warning");
            mixer.note = note;
            mixer.hover = hover;
            mixer.live.as_mut().unwrap().simulate_indicators();
            draw(dc, layout, mixer);
            let contains = |mixer: &App, pin, ink| {
                let (x, y, right, bottom) = layout.cell(pin, mixer);
                (y..bottom).any(|pixel_y| {
                    (x..right).any(|pixel_x| GetPixel(dc, pixel_x, pixel_y) == view::color(ink))
                })
            };
            assert!(contains(mixer, Pin(HOST_OUT, 0), 0xff394d));
            assert!(contains(mixer, Pin(HOST_OUT, 0), 0x108653));
            assert!(!contains(mixer, Pin(HOST_OUT, 1), 0xff394d));
            assert!(contains(
                mixer,
                Pin(SPEAKERS_IN, mixer.wdm_width()),
                0xff5264
            ));
            assert!(contains(
                mixer,
                Pin(SPEAKERS_IN, mixer.wdm_width() + 1),
                0xff5264
            ));
            assert!(!contains(mixer, Pin(SPEAKERS_IN, 0), 0xff5264));
            let preview = mixer.preview;
            let net2 = std::mem::replace(&mut mixer.prefs.net2, true);
            for (tab, hot) in [(None, 0), (Some(8), 1)] {
                mixer.preview = tab;
                let pin = Pin(AUX_OUT, hot);
                let (x, y, right, bottom) = layout.cell(pin, mixer);
                let point = ((x + right) / 2, (y + bottom) / 2);
                assert_eq!(layout.hovered_pin(point, mixer), Some(pin));
                assert_eq!(layout.pin(point, mixer), tab.is_none().then_some(pin));
                draw(dc, layout, mixer);
                assert!(contains(mixer, Pin(AUX_OUT, hot), 0xff394d));
                assert!(!contains(mixer, Pin(AUX_OUT, 1 - hot), 0xff394d));
            }
            mixer.preview = preview;
            mixer.prefs.net2 = net2;

            // Draw cached endpoint data only. This fixture never opens WASAPI.
            use asio_link_host::wasapi::{Endpoint, PortStatus};
            let ports = std::mem::take(&mut mixer.windows);
            let status = std::mem::take(&mut mixer.live.as_mut().unwrap().windows_status);
            let hovered = mixer.hover_pin;
            mixer.windows.inputs[3] = Some(Endpoint {
                id: "capture".into(),
                name: "USB microphone".into(),
                channels: 2,
                rate: 48000,
            });
            mixer.windows.outputs[0] = Some(Endpoint {
                id: "playback".into(),
                name: "Headphones".into(),
                channels: 2,
                rate: 44100,
            });
            mixer.live.as_mut().unwrap().windows_status.inputs[3] = PortStatus {
                online: true,
                channels: 2,
                rate: 48000,
                latency_ms: 12,
                drops: 3,
                events: asio_link_host::wasapi::PortEvents {
                    underruns: 3,
                    ..Default::default()
                },
                peaks: [1.25, 0.5],
            };
            mixer.show_pair(WINDOWS_TAB).unwrap();
            mixer.hover_pin = Some(Pin(WINDOWS_IN, 7));
            assert!(PeakHint::read(mixer, std::time::Instant::now()).is_some());
            draw(dc, layout, mixer);
            assert!(contains(mixer, Pin(WINDOWS_IN, 6), 0xff394d));
            assert!(contains(mixer, Pin(WINDOWS_IN, 7), 0x69ea9f));
            assert!(!contains(mixer, Pin(WINDOWS_IN, 7), 0xff394d));
            assert!(contains(mixer, Pin(WINDOWS_OUT, 0), 0xff5264));
            let flow = std::mem::replace(&mut mixer.flow, true);
            let microphone = asio_link_core::oas::Route {
                group: WINDOWS_IN,
                row: 6,
                column: 0,
                bank: 0,
                level: 256,
            };
            mixer.windows.routes.push(microphone);
            mixer.routes.push(microphone);
            mixer.show_pair(NETWORK_TAB).unwrap();
            draw(dc, layout, mixer);
            let (left, _, right, bottom) = layout.cell(Pin(HOST_IN, 0), mixer);
            assert!(
                (bottom..bottom + 5)
                    .any(|y| (left..right).any(|x| GetPixel(dc, x, y) == view::color(0xe7a1cb))),
                "missing WASAPI mark on HOST IN"
            );
            mixer.routes.pop();
            mixer.flow = flow;
            mixer.preview = preview;
            mixer.hover_pin = hovered;
            mixer.live.as_mut().unwrap().windows_status = status;
            mixer.windows = ports;
        })
    });
    if let Some(path) = std::env::var_os("ASIO_INDICATORS") {
        preview(window, path.into());
    }
}

#[test]
#[ignore = "local GDI timing, run in isolation"]
fn measure_gdi() {
    use windows::Win32::System::Threading::*;
    unsafe {
        let cpu = || {
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            GetThreadTimes(
                GetCurrentThread(),
                &mut FILETIME::default(),
                &mut FILETIME::default(),
                &mut kernel,
                &mut user,
            )
            .unwrap();
            // FILETIME counts 100 ns ticks. Ten ticks make one microsecond.
            let ticks =
                |time: FILETIME| ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
            (ticks(kernel) + ticks(user)) / 10
        };
        let handles = || GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
        STATE.with(|state| *state.borrow_mut() = Some(App::example()));
        let window = create_window().unwrap();
        assert!(!IsWindowVisible(window).as_bool());
        for case in ["idle", "64ch", "drag", "duplicate"] {
            app(|mixer| {
                mixer.channels = if case == "idle" { 32 } else { 64 };
                mixer.drag = None;
                if matches!(case, "drag" | "duplicate") {
                    mixer.begin(Pin(SPEAKERS_IN, 0), None, (30, 180));
                }
            });
            for _ in 0..5 {
                let _ = InvalidateRect(Some(window), None, false);
                paint(window);
            }
            let _ = GdiFlush();
            if let Some(dir) = std::env::var_os("ASIO_GDI_SNAPSHOTS") {
                capture(
                    window,
                    PathBuf::from(dir).join(format!("{case}.bmp")),
                    false,
                );
            }
            let before = handles();
            let mut times = [0; 5];
            let mut paints = 0;
            for sample in &mut times {
                let start = cpu();
                for iteration in 0..80 {
                    REDRAW_REQUESTED.set(false);
                    if matches!(case, "drag" | "duplicate") {
                        let x = if case == "drag" {
                            40 + iteration * 6
                        } else {
                            200
                        };
                        proc(window, WM_MOUSEMOVE, WPARAM(1), LPARAM(x | (300 << 16)));
                    } else if case == "64ch" {
                        let _ = InvalidateRect(Some(window), None, false);
                    }
                    if case == "64ch" || REDRAW_REQUESTED.get() {
                        paint(window);
                        paints += 1;
                    }
                }
                let _ = GdiFlush();
                *sample = cpu() - start;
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
        // The reusable surface owns one memory DC and one bitmap.
        assert_eq!(handles() + 2, cached);
        let mut baseline = None;
        for iteration in 0..24 {
            SetWindowPos(
                window,
                None,
                0,
                0,
                1100 + iteration * 5,
                720 + iteration,
                SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
            if iteration == 0 {
                let _ = GdiFlush();
                println!("GDI after SetWindowPos, before paint {}", handles());
            }
            paint(window);
            let (_, width, height) = layout(window);
            assert_eq!(surface::cached().unwrap().2, (width, height));
            let _ = GdiFlush();
            assert_eq!(handles(), *baseline.get_or_insert(handles()));
        }
        DestroyWindow(window).unwrap();
        let _ = GdiFlush();
        assert_eq!(handles() + 2, baseline.unwrap());
        println!("GDI destroyed {}", handles());
    }
}

pub(super) unsafe fn check_surface(window: HWND) {
    let render = || {
        let _ = InvalidateRect(Some(window), None, false);
        paint(window);
        let (dc, bitmap, _) = surface::cached().unwrap();
        (dc, bitmap)
    };
    let original = render();
    app(|mixer| mixer.begin(Pin(SPEAKERS_IN, 0), None, (310, 250)));
    assert_eq!(render(), original);
    for (x, expected) in [(450, true), (450, false), (480, true)] {
        REDRAW_REQUESTED.set(false);
        proc(window, WM_MOUSEMOVE, WPARAM(1), LPARAM(x | (300 << 16)));
        assert_eq!(REDRAW_REQUESTED.get(), expected);
    }
    app(|mixer| {
        mixer.drag = None;
        mixer.selected = None;
        mixer.knob = Some(Knob {
            group: SPEAKERS_IN,
            pair: Some(0),
            initial: mixer.delay(SPEAKERS_IN, 0),
            y: 0,
        });
        assert!(!mixer.turn(1));
        assert!(mixer.turn(-6));
        assert!(!mixer.turn(-7));
        mixer.finish_turn(true);
    });
    assert_eq!(render(), original);
    // Compare the repainted surface with a fresh one after removing the cable.
    let (grid, width, height) = layout(window);
    with_canvas(
        window,
        Layout {
            w: width,
            h: height,
        },
        |dc| {
            surface::draw_scaled(dc, grid, width, height);
            for y in (0..height).step_by(13) {
                for x in (0..width).step_by(17) {
                    assert_eq!(GetPixel(dc, x, y), GetPixel(original.0, x, y));
                }
            }
        },
    );
    let mut rect = RECT::default();
    GetWindowRect(window, &mut rect).unwrap();
    proc(
        window,
        WM_DPICHANGED,
        WPARAM(144 | (144 << 16)),
        LPARAM((&rect as *const RECT) as isize),
    );
    assert!(surface::cached().is_none());
    render();
    proc(window, WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
    assert!(surface::cached().is_none());
}
