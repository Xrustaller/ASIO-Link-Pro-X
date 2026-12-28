use super::*;
pub(crate) fn asio_status(model: &App) -> (&'static str, u32) {
    let Some(session) = &model.live else {
        if crate::daw::waiting(model) {
            return (asio_link_host::tr!(WAITING_FOR_ASIO), 0xffc460);
        }
        if model.restoring_audio() {
            return (asio_link_host::tr!(WASAPI_STOPPING), DIM);
        }
        return (asio_link_host::tr!(ASIO_STOPPED), DIM);
    };
    if let Some(reason) = session.waiting() {
        (reason, 0xffc460)
    } else if session.started {
        (
            if session.wdm {
                "● ASIO + WDM"
            } else {
                "● ASIO"
            },
            MINT,
        )
    } else {
        (asio_link_host::tr!(ASIO_READY), DIM)
    }
}

// The bar saturates at full scale. Keep the unclamped peak for the overload indicator and dBFS hint.
fn meter_height(peak: f32, height: i32) -> i32 {
    (peak.clamp(0., 1.) * height as f32).round() as i32
}

const PEAK_GREEN: u32 = 0x108653;
#[test]
fn fixed_full_scale() {
    for (level, percent) in [
        (0., 0),
        (0.1, 10),
        (0.5, 50),
        (1., 100),
        (2., 100),
        (0.1, 10),
    ] {
        assert_eq!(meter_height(level, 100), percent);
    }
}

fn wdm_status(model: &App, group: u32, pair: usize) -> (String, u32) {
    let number = pair + 1;
    let Some((session, monitor)) = model.live.as_ref().and_then(|session| {
        session
            .activity
            .wdm
            .as_ref()
            .map(|monitor| (session, monitor))
    }) else {
        return (format!("{number:02}"), DIM);
    };
    if (if group == SPEAKERS_IN {
        monitor.mismatched_hz[pair]
    } else {
        monitor.mix_mismatched_hz[pair]
    })
    .is_some()
    {
        return (format!("{number:02} Hz!"), 0xff9385);
    }
    let stream = monitor.streams[(group - SPEAKERS_IN) as usize][pair];
    if let Some(ms) = stream.latency_ms(session.stream().rate(), model.delay(group, pair)) {
        return (format!("{number:02} {}ms", ms as i32), MINT);
    }
    let status = match stream.code {
        1 => "Ok",
        0 | 2 | 3 => "—",
        4 => asio_link_host::tr!(PAUSE),
        5 => asio_link_host::tr!(STOP_TEXT),
        _ => return (format!("{number:02} Err"), 0xff9385),
    };
    (format!("{number:02} {status}"), DIM)
}

fn wdm_lost(code: u32, mismatch: bool) -> bool {
    // 5 is stopped. Higher values include driver error codes with the high bit set.
    mismatch || code >= 5
}

#[test]
fn idle_and_paused_channels_are_not_lost() {
    for code in 0..=4 {
        assert!(!wdm_lost(code, false));
    }
    for code in [5, 0x80000064, 0x80000065, 0x80000066] {
        assert!(wdm_lost(code, false));
    }
    assert!(wdm_lost(1, true));
}

#[cfg(test)]
pub unsafe fn draw(dc: HDC, grid: Layout, model: &App) {
    draw_frame(dc, grid, model, false, grid.h)
}

fn frame_fonts(logical: i32, pixels: i32) -> [(i32, i32); 5] {
    // Cancel downscaling down to 80% of the logical height. Add half the
    // divisor to round each font height to the nearest pixel.
    let height = pixels.clamp(logical * 4 / 5, logical).max(1);
    [(12, 400), (13, 600), (14, 600), (20, 700), (11, 500)]
        .map(|(size, weight)| ((size * logical + height / 2) / height, weight))
}

#[test]
fn compact_fonts_keep_their_device_height() {
    let normal = frame_fonts(628, 628);
    assert_eq!(frame_fonts(628, 942), normal);
    for height in 524..628 {
        for ((size, _), (expected, _)) in frame_fonts(628, height).into_iter().zip(normal) {
            assert_eq!((size * height + 314) / 628, expected);
        }
    }
}

// A conservative logical bounding box only. The DC still applies the exact
// (possibly disjoint) clip to all primitives that survive this cheap test.
#[derive(Clone, Copy)]
struct Clip(Option<RECT>);

impl Clip {
    unsafe fn read(dc: HDC, grid: Layout) -> Self {
        let mut bounds = RECT::default();
        if GetClipBox(dc, &mut bounds) == RGN_ERROR
            || bounds.left >= bounds.right
            || bounds.top >= bounds.bottom
            || (bounds.left <= 0
                && bounds.top <= 0
                && bounds.right >= grid.w
                && bounds.bottom >= grid.h)
        {
            return Self(None);
        }
        // Guard rounding between logical and physical pixel coordinates.
        bounds.left -= 2;
        bounds.top -= 2;
        bounds.right += 2;
        bounds.bottom += 2;
        Self(Some(bounds))
    }

    fn row(self, y: i32, bottom: i32) -> bool {
        self.0
            .is_none_or(|bounds| bounds.top < bottom && bounds.bottom > y)
    }

    fn wire(self, (x, y): Pt, (u, v): Pt) -> bool {
        // Selected endpoints have radius five and a second line one pixel to the right.
        self.0.is_none_or(|bounds| {
            x.min(u) - 6 < bounds.right
                && x.max(u) + 6 >= bounds.left
                && y.min(v) - 6 < bounds.bottom
                && y.max(v) + 6 >= bounds.top
        })
    }
}

#[test]
fn clip_keeps_crossings_and_selected_endpoints_near_an_edge() {
    let clip = Clip(Some(RECT {
        left: 100,
        top: 100,
        right: 120,
        bottom: 120,
    }));
    assert!(clip.row(95, 101));
    assert!(!clip.row(120, 144));
    assert!(clip.wire((20, 200), (200, 20)));
    assert!(clip.wire((95, 95), (32, 32)));
    assert!(!clip.wire((30, 104), (91, 135)));
    assert!(!clip.wire((112, 130), (55, 188)));
    let full = Clip(None);
    assert!(full.row(0, 40));
    assert!(full.wire((0, 0), (12, 14)));
}

pub(crate) unsafe fn draw_frame(
    dc: HDC,
    grid: Layout,
    model: &App,
    meters_only: bool,
    height: i32,
) {
    let now = std::time::Instant::now();
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let mut canvas = Canvas::new(dc, saved, frame_fonts(grid.h, height));
    if !meters_only {
        draw_header(&mut canvas, grid, model);
    }
    let clip = Clip::read(dc, grid);
    draw_channels(&mut canvas, grid, model, now, meters_only, clip);
    if !meters_only {
        let recorder = recording(model);
        draw_controls(&mut canvas, grid, model, recorder);
        draw_footer(&mut canvas, grid, model, recorder);
    }
    // Keep routes and the drag preview above all labels and controls.
    draw_routes(&mut canvas, grid, model, clip);
    draw_channel_hint(&mut canvas, grid, model, now);
}

unsafe fn draw_header(canvas: &mut Canvas, grid: Layout, model: &App) {
    let dc = canvas.dc;
    let (width, height) = (grid.w, grid.h);
    canvas.rect((0, 0, width, height), BG, BG, 0);
    canvas.rect((0, 0, width, 53), 0x151d29, 0x151d29, 0);
    use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, DI_NORMAL};
    let _ = DrawIconEx(
        dc,
        16,
        10,
        crate::theme::icon(32),
        32,
        32,
        0,
        None,
        DI_NORMAL,
    );

    let driver = model
        .drivers
        .iter()
        .find(|entry| Some(entry.id) == model.driver)
        .map_or(asio_link_host::tr!(NO_DRIVER_SELECTED_HEADER), |entry| {
            entry.name.as_str()
        });
    let right = if crate::updates::available().is_some() {
        width - 540
    } else {
        width - 375
    };
    canvas.label((202, 10, right, 43), driver, TEXT, 1, false);
    let cfg = model.prefs.config(model.channels);
    canvas.label(
        (width - 370, 10, width - 226, 43),
        &format!("IN {}    OUT {}", cfg.inputs, cfg.outputs),
        DIM,
        0,
        true,
    );
    let tabs = model.tabs().count() as i32;
    if tabs > 0 {
        let split = grid.row(AUX_IN, model).0;
        canvas.rect((10, split - 40, width - 10, split), 0x111c2a, 0x111c2a, 0);
        canvas.line((10, split - 40), (width - 10, split - 40), 0x486076);
        if model.preview.is_some() {
            canvas.label(
                (25 + tabs * 156, split - 33, width - 26, split - 4),
                asio_link_host::tr!(PROFILE_ROUTES_READ_ONLY),
                DIM,
                0,
                false,
            );
        }
    }
}

fn meter_row(model: &App, group: u32) -> Option<usize> {
    Some(match (model.preview, group) {
        (_, WINDOWS_IN | WINDOWS_OUT) => return None,
        (_, DRIVER_OUT) => 0,
        // Preview meters occupy two rows per extra rack, LOOPER at 8 and NETWORK 2 at 10.
        (Some(rack @ (LOOPER_TAB | NETWORK2_TAB)), AUX_IN | AUX_OUT) => {
            8 + usize::from(rack - LOOPER_TAB) + (group - AUX_IN) as usize
        }
        _ => group as usize,
    })
}

fn lost_endpoint(model: &App, Pin(group, i): Pin) -> bool {
    matches!(group, SPEAKERS_IN | MIX_OUT)
        && model
            .live
            .as_ref()
            .filter(|session| session.started)
            .and_then(|session| session.activity.wdm.as_ref())
            .is_some_and(|monitor| {
                let pair = usize::from(WdmChannel::new(i, model.wdm_width()).slot);
                let mismatch = if group == SPEAKERS_IN {
                    monitor.mismatched_hz[pair]
                } else {
                    monitor.mix_mismatched_hz[pair]
                };
                wdm_lost(
                    monitor.streams[(group - SPEAKERS_IN) as usize][pair].code,
                    mismatch.is_some(),
                )
            })
}

pub(crate) fn meter_cells(model: &App, grid: Layout, dirty: [u64; 12], mut mark: impl FnMut(Area)) {
    for group in Layout::rows(model) {
        let Some(row) = meter_row(model, group) else {
            continue;
        };
        let mut bits = dirty[row];
        if bits == 0 {
            continue;
        }
        let channels = grid.channel_row(group, model);
        while bits != 0 {
            let i = bits.trailing_zeros() as u8;
            if i >= channels.count {
                break;
            }
            mark(channels.cell(i));
            bits &= bits - 1; // Clear the lowest set bit, the channel just marked.
        }
    }
}

unsafe fn draw_channels(
    canvas: &mut Canvas,
    grid: Layout,
    model: &App,
    now: std::time::Instant,
    meters_only: bool,
    clip: Clip,
) {
    let (dc, width) = (canvas.dc, grid.w);
    let mut labels = Vec::with_capacity(
        Layout::rows(model)
            .map(|group| usize::from(model.count(group)))
            .sum(),
    );
    for group in Layout::rows(model) {
        let (y, bottom) = grid.row(group, model);
        if !clip.row(y, bottom) {
            continue;
        }
        let compact = Layout::compact(group, bottom - y);
        let channels = grid.channel_row(group, model);
        let accent = if matches!(group, AUX_IN | AUX_OUT) {
            tab_color(model.tab())
        } else {
            tone(group)
        };
        canvas.rect((10, y, width - 10, bottom - 1), 0x111923, 0x1e2936, 6);
        let row = meter_row(model, group);
        let title_y = if row.is_none() {
            windows_audio::labels(canvas, model, group, channels);
            (y + bottom) / 2
        } else if compact {
            y + 10
        } else {
            y + 12
        };
        canvas.rect((17, title_y - 6, 21, title_y + 7), accent, accent, 3);

        if matches!(group, AUX_IN | AUX_OUT) && model.tab() != LOOPER_TAB && model.preview.is_none()
        {
            let base = model.block(group);
            let record = crate::devices::NetworkRecord(&model.profile.bytes()[base..base + SIZE]);
            let host = record.address();
            let note = if group == AUX_IN {
                format!("{host}    {}", if record.auto_sync() { "AUTO" } else { "" })
            } else {
                format!(
                    "{host}      {} Hz   /   {} bit",
                    record.rate_hz(),
                    record.bit_depth()
                )
            };
            let (_, top, _, bottom) = channels.cell(0);
            canvas.label(
                (grid.column_x(16) + 18, top, width - 165, bottom),
                &note,
                DIM,
                0,
                false,
            );
        }
        let row_lost = row.is_some_and(|row| match &model.live {
            Some(session) => session.lost_row(row, now),
            None => model
                .failed_stream
                .is_some_and(|wdm| matches!(row, 0 | 1 | 6 | 7) || wdm && matches!(row, 2 | 3)),
        });
        for channel in 0..channels.count {
            if !channels.contains(channel) {
                continue;
            }
            let pin = Pin(group, channel);
            let area = channels.cell(channel);
            if meters_only
                && !RectVisible(
                    dc,
                    &RECT {
                        left: area.0,
                        top: area.1,
                        right: area.2,
                        bottom: area.3,
                    },
                )
                .as_bool()
            {
                continue;
            }
            let highlighted = model
                .selected
                .is_some_and(|route| ends(route).contains(&pin))
                || model.drag.is_some_and(|drag| drag.origin == pin);
            let port = if row.is_none() {
                windows_audio::meter(model, pin, now)
            } else {
                WindowsMeter::default()
            };
            let lost = row_lost || port.lost || lost_endpoint(model, pin);
            let hot = port.hot
                || row.is_some_and(|row| {
                    model
                        .live
                        .as_ref()
                        .is_some_and(|session| session.hot(row, channel as usize, now))
                });
            let peak = if lost {
                0.
            } else if row.is_none() {
                port.level
            } else if let (Some(live), Some(row)) = (&model.live, row) {
                live.level(row, channel as usize)
            } else if model.rack == LOOPER_TAB && matches!(group, AUX_IN | AUX_OUT) {
                u8::from(model.loop_signal & (1u64 << pin.1) != 0) as f32
            } else if (pin.1 as usize) < PROBE_CHANNELS {
                // The offline probe returns HOST IN, DRIVER OUT and MIX OUT in three planes.
                model.levels.as_ref().map_or(0., |levels| match group {
                    DRIVER_IN => u8::from(model.source == Some(channel as usize)) as f32,
                    SPEAKERS_IN => {
                        u8::from(model.source == Some(PROBE_CHANNELS + channel as usize)) as f32
                    }
                    HOST_IN => levels[channel as usize].abs(),
                    HOST_OUT => model.host_out[channel as usize],
                    DRIVER_OUT => levels[PROBE_CHANNELS + channel as usize].abs(),
                    MIX_OUT => levels[2 * PROBE_CHANNELS + channel as usize].abs(),
                    _ => 0.,
                })
            } else {
                0.
            };
            let signal = peak > 0.;
            let background = match group {
                WINDOWS_IN => 0x183138,
                WINDOWS_OUT => 0x322434,
                _ => [
                    0x332724, 0x302229, 0x182d2b, 0x302b22, 0x252339, 0x172b32, 0x1d2b3d, 0x222b40,
                ][if group == DRIVER_OUT {
                    0
                } else {
                    group as usize
                }],
            };
            canvas.rect(
                area,
                background,
                if hot {
                    0xff394d
                } else if highlighted {
                    0xffffff
                } else if signal {
                    MINT
                } else {
                    0x364659
                },
                7,
            );
            let channel_number = if row.is_none() {
                channel % LANES_PER_SLOT + 1
            } else if matches!(group, SPEAKERS_IN | MIX_OUT) {
                WdmChannel::new(channel, model.wdm_width()).channel
            } else {
                pin.1 + 1
            };
            let (left, top, right, bottom) = area;
            let mut bright = false;
            let inset = if hot && right - left > 7 && bottom - top > 7 {
                canvas.rect(
                    (left + 1, top + 1, right - 1, bottom - 1),
                    background,
                    0xff394d,
                    5,
                );
                2
            } else {
                1
            };
            if signal {
                let height = meter_height(peak, bottom - top - 2 * inset);
                let edge = bottom - inset - height.max(1);
                canvas.rect(
                    (left + inset, edge, right - inset, bottom - inset),
                    0x69ea9f,
                    0x69ea9f,
                    2,
                );
                // Switch to dark text once the fill reaches the centered number.
                bright = edge <= (top + bottom) / 2;
            }
            let line = match (&model.live, row) {
                (Some(live), Some(row)) if live.started && !lost => {
                    live.peak_line(row, channel as usize)
                }
                (_, None) if !lost => port.line,
                _ => 0.,
            };
            let height = bottom - top - 2 * inset;
            if line > 0. && height >= 2 {
                let y = bottom - inset - meter_height(line, height).max(2);
                canvas.rect(
                    (left + inset, y, right - inset, y + 2),
                    PEAK_GREEN,
                    PEAK_GREEN,
                    0,
                );
            }
            labels.push((
                area,
                channel_number,
                bright,
                signal || line > 0.,
                background,
                lost,
            ));
            let (x, y) = layout::connector(group, area);
            canvas.rect((x - 2, y - 2, x + 3, y + 3), 0x546479, 0x546479, 4)
        }
    }
    let _ = SetBkMode(dc, OPAQUE);
    let _ = SetBkColor(dc, color(0x111923));
    for group in Layout::rows(model) {
        let (y, bottom) = grid.row(group, model);
        if !clip.row(y, bottom) {
            continue;
        }
        let area = if matches!(group, WINDOWS_IN | WINDOWS_OUT) {
            (29, y, WINDOWS_LABEL_END, bottom)
        } else {
            (
                29,
                y,
                390,
                y + if Layout::compact(group, bottom - y) {
                    20
                } else {
                    24
                },
            )
        };
        canvas.label(area, name(group, model.tab()), TEXT, 1, false);
    }
    let mut last_background = None;
    let mut transparent = false;
    for (area, channel_number, bright, metered, background, lost) in labels {
        if transparent != metered {
            let _ = SetBkMode(dc, if metered { TRANSPARENT } else { OPAQUE });
            transparent = metered;
        }
        if last_background != Some(background) {
            let _ = SetBkColor(dc, color(background));
            last_background = Some(background);
        }
        canvas.channel_number(
            area,
            channel_number,
            if lost {
                DIM
            } else if bright {
                BG
            } else {
                TEXT
            },
            if area.2 - area.0 < 20 || area.3 - area.1 < 19 {
                4
            } else {
                2
            },
        );
        if lost {
            let (left, top, right, bottom) = area;
            let size = 7.min(right - left - 4).min(bottom - top - 4);
            if size >= 3 {
                let x = right - 3 - size;
                let y = top + 3;
                for dx in [0, 1] {
                    canvas.line((x + dx, y), (x + dx + size, y + size), 0xff5264);
                    canvas.line((x + dx, y + size - 1), (x + dx + size, y - 1), 0xff5264);
                }
            }
        }
    }
    let _ = SetBkMode(dc, TRANSPARENT);
}

// The original knob sweeps approximately 270 degrees. Zero delay points straight up.
const KNOB_SWEEP_RADIANS: f64 = 4.7;
unsafe fn draw_controls(canvas: &mut Canvas, grid: Layout, model: &App, recorder: Recording) {
    for (area, action, label, enabled) in grid.controls(model) {
        use Action::*;
        let (background, edge, foreground, font) = match action {
            ResetAsio | ResetNetwork if !enabled => (0x141d29, 0x283545, 0x65768b, 1),
            ResetAsio | ResetNetwork if model.hover == Some(action) => {
                if model.pressed_reset == Some(action) {
                    (MINT, MINT, 0x092a24, 1)
                } else {
                    (0x205249, MINT, 0xe9fff9, 1)
                }
            }
            ResetAsio | ResetNetwork => (0x173833, 0x42967f, MINT, 1),
            Profiles => (0x192735, 0x35485c, MINT, 1),
            Save if enabled => (MINT, MINT, 0x092a24, 1),
            Delay(group, _) => (0x111923, 0x111923, tone(group), 4),
            Master(group) => (0x111923, 0x111923, tone(group), 0),
            Map(..) => (0x1d2a39, 0x324154, 0xc0d1e4, 4),
            Update => (0x173833, 0x34615a, MINT, 1),
            Flow if model.flow => (0x173833, 0x34615a, MINT, 1),
            Record if recorder == Recording::Saving => (0x1a2533, 0x303f51, 0xffc460, 1),
            Record if recorder != Recording::Idle => (0xe12337, 0xff4352, 0xffffff, 1),
            Record if !enabled && model.count(HOST_OUT) == 0 => (0x141d29, 0x283545, 0x65768b, 1),
            Record => (0x1a2533, 0x303f51, 0xff3848, 1),
            Audio if crate::live::daw_running(model) => (0x111923, 0x111923, MINT, 1),
            Audio if !enabled => (0x1a2533, 0x303f51, 0x65768b, 1),
            Audio if model.live.as_ref().is_some_and(|session| session.started) => {
                (0x592634, 0xb24554, 0xffdae0, 1)
            }
            Audio => (0x163833, 0x34615a, MINT, 1),
            Rack(id) if model.tab() == id => (0x203348, tab_color(id), TEXT, 1),
            Rack(id) if enabled => (0x172333, 0x35485c, tab_color(id), 1),
            _ => (0x1a2533, 0x303f51, if enabled { TEXT } else { 0x65768b }, 1),
        };
        canvas.rect(area, background, edge, if font == 4 { 4 } else { 7 });
        if action == Record {
            let x = (area.0 + area.2) / 2;
            let y = (area.1 + area.3) / 2;
            match recorder {
                Recording::Saving => {
                    for dx in [-7, 0, 7] {
                        canvas.rect(
                            (x + dx - 2, y - 2, x + dx + 2, y + 2),
                            foreground,
                            foreground,
                            4,
                        );
                    }
                }
                Recording::Idle => {
                    canvas.rect((x - 6, y - 6, x + 7, y + 7), foreground, foreground, 13)
                }
                Recording::Active | Recording::Drops | Recording::Error => {
                    canvas.rect((x - 6, y - 6, x + 6, y + 6), foreground, foreground, 2);
                    if recorder != Recording::Active {
                        canvas.rect((x + 9, y - 10, x + 15, y - 4), 0xffce56, 0xffce56, 6);
                    }
                }
            }
            continue;
        }
        if action == Flow {
            let x = (area.0 + area.2) / 2;
            let y = (area.1 + area.3) / 2;
            for side in [-1, 1] {
                for j in [0, 1] {
                    let points = [(-10, 0), (-6, 4), (-2, 6), (2, 6), (6, 4), (10, 0)];
                    for edge in points.windows(2) {
                        let pt = |(u, v): (i32, i32)| (x + u, y + side * (v - j));
                        canvas.line(pt(edge[0]), pt(edge[1]), foreground);
                    }
                }
            }
            canvas.rect((x - 3, y - 3, x + 4, y + 4), foreground, foreground, 7);
            if !model.flow {
                for offset in -2..=1 {
                    canvas.line(
                        (x - 9, y + 8 + offset),
                        (x + 10, y - 9 + offset),
                        if offset < 0 { background } else { foreground },
                    );
                }
            }
            continue;
        }
        if action == Undo {
            let x = (area.0 + area.2) / 2;
            let y = (area.1 + area.3) / 2;
            // Keep the icon independent of installed symbol fonts.
            canvas.rect((x - 2, y - 4, x + 9, y + 7), foreground, foreground, 10);
            canvas.rect((x - 4, y - 2, x + 7, y + 5), background, background, 7);
            canvas.rect((x - 8, y - 4, x + 3, y - 2), foreground, foreground, 0);
            canvas.rect((x - 4, y + 2, x + 1, y + 8), background, background, 0);
            for offset in 0..2 {
                canvas.line((x - 8 + offset, y - 3), (x - 3 + offset, y - 8), foreground);
                canvas.line((x - 8 + offset, y - 3), (x - 3 + offset, y + 2), foreground);
            }
            continue;
        }
        if matches!(action, Save | SaveAs) {
            let x = (area.0 + area.2) / 2 - 8;
            let y = (area.1 + area.3) / 2 - 8;
            canvas.rect((x, y, x + 16, y + 16), foreground, foreground, 3);
            canvas.rect((x + 3, y, x + 12, y + 6), background, background, 0);
            canvas.rect((x + 4, y + 9, x + 12, y + 15), background, background, 2);
            if action == SaveAs {
                canvas.rect((x + 9, y + 8, x + 21, y + 20), background, background, 4);
                canvas.rect((x + 14, y + 9, x + 16, y + 19), foreground, foreground, 0);
                canvas.rect((x + 10, y + 13, x + 20, y + 15), foreground, foreground, 0);
            }
            continue;
        }
        if let Rack(id) = action {
            if id == model.tab() {
                canvas.rect(
                    (area.0, area.3 - 3, area.2, area.3),
                    tab_color(id),
                    tab_color(id),
                    0,
                );
            }
        }
        if action == Profiles {
            let (left, top, right, bottom) = area;
            canvas.label((left + 10, top, right - 24, bottom), &label, TEXT, 1, false);
            canvas.label(
                (right - 24, top, right, bottom),
                if enabled { "▾" } else { "" },
                MINT,
                2,
                true,
            );
            continue;
        }
        if let Master(group) = action {
            let (left, top, right, bottom) = area;
            let level = f64::from(model.profile.group_level(group).unwrap().max(0));
            let unity = f64::from(asio_link_core::oas::UNITY);
            let angle = (level.min(unity) / unity - 0.5) * KNOB_SWEEP_RADIANS;
            let active = model
                .knob
                .is_some_and(|knob| knob.group == group && knob.pair.is_none());
            canvas.label(
                (left, top, right - 19, bottom),
                &label,
                foreground,
                font,
                true,
            );
            canvas.knob(right - 9, (top + bottom) / 2, angle, active);
            continue;
        }
        if let Delay(group, pair) = action {
            let (left, top, right, bottom) = area;
            let active = model
                .knob
                .is_some_and(|knob| knob.group == group && knob.pair == Some(pair));
            let ink = if active { MINT } else { 0xb9e2e0 };
            let ms = model.delay(group, pair);
            let limit = if group == AUX_IN {
                MAX_NETWORK_DELAY_MS
            } else {
                MAX_WDM_DELAY_MS
            };
            canvas.knob(
                left + 10,
                top + 9,
                (ms / limit).clamp(-1., 1.) * (KNOB_SWEEP_RADIANS / 2.),
                active,
            );
            canvas.label((left + 19, top, right, top + 17), &label, ink, 4, false);
            if group == AUX_IN {
                continue;
            }
            let (summary, ink) = wdm_status(model, group, pair);
            canvas.label((left, top + 16, right, bottom), &summary, ink, 4, true);
            continue;
        }
        canvas.label(area, &label, foreground, font, true)
    }
}

unsafe fn draw_footer(canvas: &mut Canvas, grid: Layout, model: &App, recorder: Recording) {
    let (width, height) = (grid.w, grid.h);
    let hidden = model
        .hover_pin
        .filter(|pin| model.flow && pin.bus())
        .map(|pin| {
            model
                .tab_routes()
                .filter(|(id, route)| {
                    model.tab_visible(*id) && *id != model.tab() && ends(*route)[1] == pin
                })
                .map(|(id, route)| route_text(route, id, model.wdm_width()))
                .take(4)
                .collect::<Vec<_>>()
                .join("   ·   ")
        })
        .unwrap_or_default();
    let mut status_ink = DIM;
    let status = if recorder == Recording::Saving {
        hint(Action::Record, model)
    } else if let Some(live) = model.live.as_ref().filter(|session| session.rejected) {
        live.status()
    } else if let Some(drag) = model.drag {
        pin_text(drag.origin, model.rack, model.wdm_width())
    } else if !hidden.is_empty() {
        hidden
    } else if !model.note.is_empty() {
        model.note.clone()
    } else if let Some(act) = model.hover.filter(|_| model.knob.is_none()) {
        hint(act, model)
    } else if let Some(warning) = model
        .live
        .as_ref()
        .and_then(|session| session.warnings.iter().next())
    {
        status_ink = 0xffc460;
        warning.clone()
    } else if let Some(route) = model.selected {
        route_text(route, model.rack, model.wdm_width())
    } else if let Some(session) = &model.live {
        session.status()
    } else if let Some(levels) = model.levels {
        let mut counts = levels
            .as_chunks::<PROBE_CHANNELS>()
            .0
            .iter()
            .map(|bank| bank.iter().filter(|sample| **sample != 0.).count());
        asio_link_host::local_format!(
            FMT_TEST_HOST_OUT_WDM,
            src_label(model.source, model.wdm_width()),
            counts.next().unwrap(),
            counts.next().unwrap(),
            counts.next().unwrap()
        )
    } else {
        String::new()
    };
    let right = if model.selected.is_some() {
        width - 232
    } else {
        width - 16
    };
    let (state, ink) = asio_status(model);
    canvas.label(
        (17, height - layout::FOOTER_HEIGHT, right - 153, height),
        &status,
        status_ink,
        0,
        false,
    );
    canvas.label(
        (right - 145, height - layout::FOOTER_HEIGHT, right, height),
        state,
        ink,
        1,
        true,
    );
}

unsafe fn draw_routes(canvas: &mut Canvas, bounds: Layout, model: &App, clip: Clip) {
    let width = bounds.w;
    let grid = layout::RoutingGrid::new(bounds, model);
    if model.flow {
        // Keep the bus end of every hidden cable visible, keyed to its tab.
        // One bit per tab, for each of the 64 channels in each host bank.
        let mut marks = [[0u8; 64]; 2];
        for (id, route) in model.tab_routes().filter(|(id, _)| model.tab_visible(*id)) {
            let [rack_pin, host_pin] = ends(route);
            if host_pin.1 >= model.count(host_pin.0) {
                continue;
            }
            if id != model.tab() {
                marks[route.bank as usize][route.column as usize] |= 1 << tab_index(id);
            } else if model.preview.is_some() && rack_pin.1 < model.count(rack_pin.0) {
                let ink = if route.level == 0 {
                    0x607286
                } else {
                    tab_color(id)
                };
                let start = grid.dot(rack_pin);
                let end = grid.dot(host_pin);
                canvas.line(start, end, ink);
                for (x, y) in [start, end] {
                    canvas.rect((x - 3, y - 3, x + 4, y + 4), ink, BG, 6);
                }
            }
        }
        for (bank, row) in marks.iter().enumerate() {
            for (channel, &bits) in row.iter().enumerate().filter(|(_, bits)| **bits != 0) {
                let (left, _, right, bottom) =
                    bounds.cell(Pin(HOST_IN + bank as u32, channel as u8), model);
                let mark_width = ((right - left) / bits.count_ones() as i32).min(18);
                let mut x = (left + right - mark_width * bits.count_ones() as i32) / 2;
                for (tab, id) in TAB_IDS.into_iter().enumerate() {
                    if bits & (1 << tab) != 0 {
                        let ink = tab_color(id);
                        canvas.rect((x, bottom, x + mark_width, bottom + 5), ink, BG, 2);
                        x += mark_width;
                    }
                }
            }
        }

        // Draw the selection last without scanning every route twice.
        let mut selected = None;
        for &route in &model.routes {
            let Some([start_point, end_point]) = grid.endpoints(route) else {
                continue;
            };
            if !clip.wire(start_point, end_point) {
                continue;
            }
            if Some(route) == model.selected {
                selected = Some((route, start_point, end_point));
            } else {
                draw_wire(canvas, model, route, start_point, end_point, false);
            }
        }
        if let Some((route, start_point, end_point)) = selected {
            draw_wire(canvas, model, route, start_point, end_point, true);
        }
    }
    if let Some(drag) = model.drag {
        let from = if drag.wire {
            drag.cable
                .and_then(|route| ends(route).into_iter().find(|&x| x != drag.origin))
                .unwrap_or(drag.origin)
        } else {
            drag.origin
        };
        let (x, y) = grid.dot(from);
        canvas.line((x.clamp(6, width - 6), y), drag.xy, MINT)
    }
}

unsafe fn draw_wire(
    canvas: &mut Canvas,
    model: &App,
    route: Route,
    start_point: Pt,
    end_point: Pt,
    selected: bool,
) {
    let ink = if selected {
        0xffffff
    } else if route.level == 0 {
        0x607286
    } else if matches!(route.group, AUX_IN | AUX_OUT) {
        tab_color(model.tab())
    } else {
        tone(route.group)
    };
    canvas.line(start_point, end_point, ink);
    // The selected cable is two pixels wide, with larger handles at both ends.
    if selected {
        canvas.line(
            (start_point.0 + 1, start_point.1),
            (end_point.0 + 1, end_point.1),
            ink,
        )
    }
    let radius = if selected { 5 } else { 3 };
    for (x, y) in [start_point, end_point] {
        canvas.rect(
            (x - radius, y - radius, x + radius + 1, y + radius + 1),
            ink,
            0x202c38,
            radius * 2,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeakHint {
    pub(crate) pin: Pin,
    tenths: Option<i32>,
}

impl PeakHint {
    pub(crate) fn read(model: &App, now: std::time::Instant) -> Option<Self> {
        let pin @ Pin(group, i) = model.hover_pin?;
        let live = model.live.as_ref()?;
        let Some(row) = meter_row(model, group) else {
            model.windows_port(pin)?;
            let port = windows_audio::meter(model, pin, now);
            return (live.started && !port.lost).then(|| Self::from_peak(pin, port.peak));
        };
        if !live.started
            || i >= model.count(group)
            || !Layout::rows(model).any(|row_group| row_group == group)
            || live.lost_row(row, now)
            || lost_endpoint(model, pin)
        {
            return None;
        }
        Some(Self::from_peak(pin, live.last_peak(row, usize::from(i))))
    }

    fn from_peak(pin: Pin, peak: f32) -> Self {
        Self {
            pin,
            // Store tenths of a decibel so equal readouts share the same hover state.
            tenths: (peak > 0. && peak.is_finite())
                .then(|| ((10. * 20.) * peak.log10()).round() as i32),
        }
    }

    fn label(self) -> String {
        let value = match self.tenths {
            Some(tenths) if tenths > 0 => format!("+{:.1}", tenths as f32 / 10.),
            Some(tenths) => format!("{:.1}", tenths as f32 / 10.),
            None => "−∞".into(),
        };
        asio_link_host::local_format!(FMT_PEAK_DBFS, value)
    }
}

#[test]
fn hint_uses_raw_amplitude_and_dbfs() {
    let hint = |raw| PeakHint::from_peak(Pin(HOST_OUT, 0), raw);
    for (raw, text) in [
        (0., "−∞"),
        (0.1, "-20.0"),
        (0.5, "-6.0"),
        (1., "0.0"),
        (1.5, "+3.5"),
    ] {
        assert!(hint(raw).label().contains(text));
    }
    assert!(hint(0.5) == hint(0.50001));
}

unsafe fn draw_channel_hint(
    canvas: &mut Canvas,
    grid: Layout,
    model: &App,
    now: std::time::Instant,
) {
    let (dc, window_width) = (canvas.dc, grid.w);
    if let Some(pin) = model.hover_pin {
        let peak = PeakHint::read(model, now);
        // Reserve stable space for the number so the bubble never moves with the signal.
        let readout = if peak.is_some() { 146 } else { 0 };
        let max_width = window_width - 2 * layout::GRID_MARGIN;
        const PADDING: i32 = 26;
        canvas.select_font(1);
        let mut measure = |text: &str| {
            let mut size = windows::Win32::Foundation::SIZE::default();
            let _ = GetTextExtentPoint32W(dc, canvas.wide(text), &mut size);
            size.cx
        };
        let lines = if let Some(lines) =
            windows_audio::hint(model, pin, max_width - PADDING, readout, &mut measure)
        {
            lines
        } else {
            let alias = model
                .endpoints
                .pin
                .filter(|p| *p == pin)
                .and_then(|_| model.endpoints.label(model.wdm_width()));
            if peak.is_none() && alias.is_none() {
                return;
            }
            let title = alias.unwrap_or_else(|| pin_text(pin, model.tab(), model.wdm_width()));
            [title, String::new(), String::new()]
        };
        let (left, top, right, _) = grid.cell(pin, model);
        let mut title_top = top - HINT_HEIGHT;
        let mut width = measure(&lines[0]) + readout;
        for line in lines[1..].iter().filter(|s| !s.is_empty()) {
            width = width.max(measure(line));
            title_top -= HINT_LINE;
        }
        let width = (width + PADDING).clamp(100, max_width);
        let x = ((left + right - width) / 2).clamp(
            layout::GRID_MARGIN,
            window_width - layout::GRID_MARGIN - width,
        );
        let ink = tone(pin.0);
        let title_bottom = title_top + HINT_HEIGHT - 3;
        canvas.rect((x, title_top, x + width, top - 3), 0x111c2a, ink, 6);
        canvas.label(
            (x + 8, title_top, x + width - readout - 8, title_bottom),
            &lines[0],
            TEXT,
            1,
            true,
        );
        // Share the title's bottom padding with the first line of details.
        let mut y = title_bottom - 4;
        for line in lines[1..].iter().filter(|s| !s.is_empty()) {
            canvas.label(
                (x + 8, y, x + width - 8, y + HINT_LINE),
                line,
                TEXT,
                1,
                true,
            );
            y += HINT_LINE;
        }
        if let Some(peak) = peak {
            let divider = x + width - readout;
            canvas.line(
                (divider, title_top + 7),
                (divider, title_bottom - 7),
                0x364659,
            );
            let color = if peak.tenths.is_some_and(|db| db > 0) {
                0xff6879
            } else {
                MINT
            };
            canvas.label(
                (divider + 3, title_top, x + width - 4, title_bottom),
                &peak.label(),
                color,
                1,
                true,
            );
        }
        canvas.rect((left, top - 2, right, top), ink, ink, 0);
    }
}
