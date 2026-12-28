use super::*;

unsafe fn pixels() -> Vec<u32> {
    let (_, bitmap, (width, height)) = surface::cached().unwrap();
    let mut image = BITMAP::default();
    let _ = GdiFlush();
    assert_ne!(
        GetObjectW(
            bitmap.into(),
            size_of::<BITMAP>() as _,
            Some((&raw mut image).cast())
        ),
        0
    );
    assert!(!image.bmBits.is_null());
    std::slice::from_raw_parts(image.bmBits.cast(), (width * height) as usize).to_vec()
}

unsafe fn full(window: HWND) {
    let _ = InvalidateRect(Some(window), None, false);
    paint(window);
}

unsafe fn verify(window: HWND, event: &str) {
    service(window);
    let partial = pixels();
    full(window);
    let complete = pixels();
    let (_, _, (width, _)) = surface::cached().unwrap();
    if let Some(pixel_index) = partial
        .iter()
        .zip(&complete)
        .position(|(partial_pixel, full_pixel)| partial_pixel != full_pixel)
    {
        panic!(
            "{event}: mismatch at {},{} {:x} != {:x}",
            pixel_index % width as usize,
            pixel_index / width as usize,
            partial[pixel_index],
            complete[pixel_index]
        );
    }
}

unsafe fn fixture() -> HWND {
    let mut mixer = App::example();
    mixer.probe = None;
    mixer.channels = 64;
    let mut live = Live::simulated(mixer.profile.clone());
    live.mock().silence().unwrap();
    assert!(live.tick(&mixer.profile));
    mixer.live = Some(live);
    STATE.with(|state| *state.borrow_mut() = Some(mixer));
    let window = create_window().unwrap();
    assert!(!IsWindowVisible(window).as_bool());
    service(window);
    full(window);
    window
}

#[test]
#[ignore = "isolated mock ASIO owner and hidden GDI window"]
fn stationary_peak_hint_and_falling_marker() {
    unsafe {
        let window = fixture();
        let pin = Pin(HOST_OUT, 7);
        let (grid, width, height) = layout(window);
        let (left, top, right, bottom) = app(|mixer| grid.cell(pin, mixer));
        // Pack the cell centre into the low X and high Y words of LPARAM.
        let point = (
            (left + right) * width / (2 * grid.w),
            (top + bottom) * height / (2 * grid.h),
        );
        proc(
            window,
            WM_MOUSEMOVE,
            WPARAM(0),
            LPARAM(((point.1 << 16) | point.0) as isize),
        );
        app(|mixer| {
            assert_eq!(mixer.hover_pin, Some(pin));
            assert_eq!(mixer.endpoints.pin, None);
        });
        full(window);
        service(window);
        let start = Instant::now();
        for (elapsed_ms, level, label) in [
            (0, 0.75, "attack"),
            (300, 0.125, "hold"),
            (1150, 0., "fall"),
            (1600, 0., "silence"),
            (1700, 1.5, "overload"),
        ] {
            app(|mixer| {
                let live = mixer.live.as_mut().unwrap();
                let mut activity = Activity {
                    blocks: elapsed_ms + 1,
                    ..Default::default()
                };
                activity.peaks[7].0[7] = level;
                let now = start + Duration::from_millis(elapsed_ms);
                live.meters.service(&mut activity, now);
                live.clips.observe(&activity, now);
                let peak = if elapsed_ms == 1700 { 1.5 } else { 0.75 };
                assert_eq!(live.last_peak(7, 7), peak);
            });
            verify(window, label);
            if let Some(path) = std::env::var_os("ASIO_PEAK_PREVIEW") {
                crate::tests::preview(window, PathBuf::from(path).join(format!("{label}.bmp")));
            }
        }
        proc(
            window,
            windows::Win32::UI::Controls::WM_MOUSELEAVE,
            WPARAM(0),
            LPARAM(0),
        );
        app(|mixer| {
            assert_eq!(mixer.hover_pin, None);
            mixer.live = None;
        });
        DestroyWindow(window).unwrap();
    }
}

#[test]
#[ignore = "isolated mock ASIO owner and hidden GDI window"]
fn service_matches_full_frame() {
    unsafe {
        let window = fixture();
        for (width, height, dpi) in [(1252, 810, 96), (940, 570, 144)] {
            let bounds = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            proc(
                window,
                WM_DPICHANGED,
                WPARAM(dpi | dpi << 16),
                LPARAM((&raw const bounds) as isize),
            );
            assert!(surface::cached().is_none());
            assert!(!sync_timer(window));
            assert!(app(|mixer| mixer
                .live
                .as_ref()
                .unwrap()
                .meters
                .previous
                .is_none()));
            service(window);
            full(window);
            app(|mixer| {
                let live = mixer.live.as_mut().unwrap();
                live.pulse(32);
                assert!(live.tick(&mixer.profile));
            });
            verify(window, "service peak");
            app(|mixer| mixer.live.as_mut().unwrap().simulate_indicators());
            verify(window, "clip and lost WDM pair");
            app(|mixer| {
                let live = mixer.live.as_mut().unwrap();
                for clipped_at in live.clips.0.iter_mut().flatten().flatten() {
                    *clipped_at -= PEAK_HOLD;
                }
            });
            verify(window, "clip hold expired");
            app(|mixer| mixer.live.as_mut().unwrap().simulate_missing_blocks());
            verify(window, "stalled ASIO");
            app(|mixer| {
                let live = mixer.live.as_mut().unwrap();
                live.mock().silence().unwrap();
                assert!(live.tick(&mixer.profile));
            });
            verify(window, "resumed ASIO");
            app(|mixer| mixer.note = "Status".to_owned());
            verify(window, "status");
        }
        app(|mixer| mixer.live = None);
        DestroyWindow(window).unwrap();
    }
}

#[test]
#[ignore = "compare service repaint CPU with mock ASIO and a hidden GDI window"]
fn measure_service() {
    use windows::Win32::System::Threading::*;
    unsafe {
        let window = fixture();
        let cpu = || {
            // Ten FILETIME ticks equal one microsecond.
            let time = |timestamp: FILETIME| {
                ((timestamp.dwHighDateTime as u64) << 32) | timestamp.dwLowDateTime as u64
            };
            let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
            GetThreadTimes(
                GetCurrentThread(),
                &mut FILETIME::default(),
                &mut FILETIME::default(),
                &mut kernel,
                &mut user,
            )
            .unwrap();
            (time(kernel) + time(user)) / 10
        };
        for mode in ["idle", "signal", "tray"] {
            for optimized in [false, true] {
                let mut runs = [0; 5];
                for elapsed in &mut runs {
                    let before = cpu();
                    for iteration in 0..120 {
                        app(|mixer| {
                            let live = mixer.live.as_mut().unwrap();
                            if mode == "signal" {
                                live.pulse(32 + iteration % 8);
                            } else {
                                live.mock().silence().unwrap();
                            }
                            assert!(live.tick(&mixer.profile));
                        });
                        if mode != "tray" {
                            if optimized {
                                service(window);
                                if GetUpdateRect(window, None, false).as_bool() {
                                    paint(window);
                                }
                            } else {
                                full(window);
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
        app(|mixer| mixer.live = None);
        DestroyWindow(window).unwrap();
    }
}
