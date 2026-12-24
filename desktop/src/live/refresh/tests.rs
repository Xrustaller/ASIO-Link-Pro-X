use super::*;

unsafe fn pixels() -> Vec<u32> {
    let (_, bmp, (w, h)) = surface::cached().unwrap();
    let mut image = BITMAP::default();
    let _ = GdiFlush();
    assert_ne!(
        GetObjectW(
            bmp.into(),
            size_of::<BITMAP>() as _,
            Some((&raw mut image).cast())
        ),
        0
    );
    assert!(!image.bmBits.is_null());
    std::slice::from_raw_parts(image.bmBits.cast(), (w * h) as usize).to_vec()
}

unsafe fn full(win: HWND) {
    let _ = InvalidateRect(Some(win), None, false);
    paint(win);
}

unsafe fn verify(win: HWND, event: &str) {
    service(win);
    let partial = pixels();
    full(win);
    let complete = pixels();
    let (_, _, (w, _)) = surface::cached().unwrap();
    if let Some(i) = partial.iter().zip(&complete).position(|(p, c)| p != c) {
        panic!(
            "{event}: mismatch at {},{} {:x} != {:x}",
            i % w as usize,
            i / w as usize,
            partial[i],
            complete[i]
        );
    }
}

unsafe fn fixture() -> HWND {
    let mut a = App::example();
    a.probe = None;
    a.channels = 64;
    let mut live = Live::simulated(a.profile.clone());
    live.mock().silence().unwrap();
    assert!(live.tick(&a.profile));
    a.live = Some(live);
    STATE.with(|s| *s.borrow_mut() = Some(a));
    let win = create_window().unwrap();
    assert!(!IsWindowVisible(win).as_bool());
    service(win);
    full(win);
    win
}

#[test]
#[ignore = "isolated mock ASIO owner and hidden GDI window"]
fn stationary_peak_hint_and_falling_marker() {
    unsafe {
        let win = fixture();
        let pin = Pin(7, 7);
        let (grid, w, h) = layout(win);
        let (x, y, r, b) = app(|a| grid.cell(pin, a));
        let point = ((x + r) * w / (2 * grid.w), (y + b) * h / (2 * grid.h));
        proc(
            win,
            WM_MOUSEMOVE,
            WPARAM(0),
            LPARAM(((point.1 << 16) | point.0) as isize),
        );
        app(|a| {
            assert_eq!(a.hover_pin, Some(pin));
            assert_eq!(a.endpoints.pin, None);
        });
        full(win);
        service(win);
        let start = Instant::now();
        for (ms, level, label) in [
            (0, 0.75, "attack"),
            (300, 0.125, "hold"),
            (1150, 0., "fall"),
            (1600, 0., "silence"),
            (1700, 1.5, "overload"),
        ] {
            app(|a| {
                let live = a.live.as_mut().unwrap();
                let mut activity = Activity {
                    blocks: ms + 1,
                    ..Default::default()
                };
                activity.peaks[7].0[7] = level;
                let now = start + Duration::from_millis(ms);
                live.meters.service(&mut activity, now);
                live.clips.observe(&activity, now);
                let peak = if ms == 1700 { 1.5 } else { 0.75 };
                assert_eq!(live.last_peak(7, 7), peak);
            });
            verify(win, label);
            if let Some(path) = std::env::var_os("ASIO_PEAK_PREVIEW") {
                crate::tests::preview(win, PathBuf::from(path).join(format!("{label}.bmp")));
            }
        }
        proc(
            win,
            windows::Win32::UI::Controls::WM_MOUSELEAVE,
            WPARAM(0),
            LPARAM(0),
        );
        app(|a| {
            assert_eq!(a.hover_pin, None);
            a.live = None;
        });
        DestroyWindow(win).unwrap();
    }
}

#[test]
#[ignore = "isolated mock ASIO owner and hidden GDI window"]
fn service_matches_full_frame() {
    unsafe {
        let win = fixture();
        for (w, h, dpi) in [(1252, 810, 96), (940, 570, 144)] {
            let r = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            proc(
                win,
                WM_DPICHANGED,
                WPARAM(dpi | dpi << 16),
                LPARAM((&raw const r) as isize),
            );
            assert!(surface::cached().is_none());
            assert!(!sync_timer(win));
            assert!(app(|a| a.live.as_ref().unwrap().meters.previous.is_none()));
            service(win);
            full(win);
            app(|a| {
                let l = a.live.as_mut().unwrap();
                l.pulse(32);
                assert!(l.tick(&a.profile));
            });
            verify(win, "service peak");
            app(|a| a.live.as_mut().unwrap().simulate_indicators());
            verify(win, "clip and lost WDM pair");
            app(|a| {
                let l = a.live.as_mut().unwrap();
                for at in l.clips.0.iter_mut().flatten().flatten() {
                    *at -= PEAK_HOLD;
                }
            });
            verify(win, "clip hold expired");
            app(|a| a.live.as_mut().unwrap().simulate_missing_blocks());
            verify(win, "stalled ASIO");
            app(|a| {
                let l = a.live.as_mut().unwrap();
                l.mock().silence().unwrap();
                assert!(l.tick(&a.profile));
            });
            verify(win, "resumed ASIO");
            app(|a| a.note = "Status".to_owned());
            verify(win, "status");
        }
        app(|a| a.live = None);
        DestroyWindow(win).unwrap();
    }
}

#[test]
#[ignore = "compare service repaint CPU with mock ASIO and a hidden GDI window"]
fn measure_service() {
    use windows::Win32::System::Threading::*;
    unsafe {
        let win = fixture();
        let cpu = || {
            let time = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
            let (mut k, mut u) = (FILETIME::default(), FILETIME::default());
            GetThreadTimes(
                GetCurrentThread(),
                &mut FILETIME::default(),
                &mut FILETIME::default(),
                &mut k,
                &mut u,
            )
            .unwrap();
            (time(k) + time(u)) / 10
        };
        for mode in ["idle", "signal", "tray"] {
            for optimized in [false, true] {
                let mut runs = [0; 5];
                for elapsed in &mut runs {
                    let before = cpu();
                    for i in 0..120 {
                        app(|a| {
                            let l = a.live.as_mut().unwrap();
                            if mode == "signal" {
                                l.pulse(32 + i % 8);
                            } else {
                                l.mock().silence().unwrap();
                            }
                            assert!(l.tick(&a.profile));
                        });
                        if mode != "tray" {
                            if optimized {
                                service(win);
                                if GetUpdateRect(win, None, false).as_bool() {
                                    paint(win);
                                }
                            } else {
                                full(win);
                            }
                        }
                    }
                    let _ = GdiFlush();
                    *elapsed = cpu() - before;
                }
                runs.sort_unstable();
                println!("{mode} optimized={optimized} cpu us/120 ticks {runs:?}");
            }
        }
        app(|a| a.live = None);
        DestroyWindow(win).unwrap();
    }
}
