use super::*;
pub(crate) fn asio_status(a: &App) -> (&'static str, u32) {
    let Some(l) = &a.live else {
        if crate::daw::waiting(a) {
            return (asio_link_host::tr!(WAITING_FOR_ASIO), 0xffc460);
        }
        if a.restoring_audio() {
            return (asio_link_host::tr!(WASAPI_STOPPING), DIM);
        }
        return (asio_link_host::tr!(ASIO_STOPPED), DIM);
    };
    if let Some(reason) = l.waiting() {
        (reason, 0xffc460)
    } else if l.started {
        (if l.wdm { "● ASIO + WDM" } else { "● ASIO" }, MINT)
    } else {
        (asio_link_host::tr!(ASIO_READY), DIM)
    }
}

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
fn wdm_status(a: &App, g: u32, pair: usize) -> (String, u32) {
    let number = pair + 1;
    let Some((l, m)) = a
        .live
        .as_ref()
        .and_then(|l| l.activity.wdm.as_ref().map(|m| (l, m)))
    else {
        return (format!("{number:02}"), DIM);
    };
    if (if g == 2 {
        m.mismatched_hz[pair]
    } else {
        m.mix_mismatched_hz[pair]
    })
    .is_some()
    {
        return (format!("{number:02} Hz!"), 0xff9385);
    }
    let s = m.streams[(g - 2) as usize][pair];
    if let Some(ms) = s.latency_ms(l.stream().rate(), a.delay(g, pair)) {
        return (format!("{number:02} {}ms", ms as i32), MINT);
    }
    let status = match s.code {
        1 => "Ok",
        0 | 2 | 3 => "—",
        4 => asio_link_host::tr!(PAUSE),
        5 => asio_link_host::tr!(STOP_TEXT),
        _ => return (format!("{number:02} Err"), 0xff9385),
    };
    (format!("{number:02} {status}"), DIM)
}
fn wdm_lost(code: u32, mismatch: bool) -> bool {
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
pub unsafe fn draw(dc: HDC, l: Layout, a: &App) {
    draw_frame(dc, l, a, false, l.h)
}
fn frame_fonts(logical: i32, pixels: i32) -> [(i32, i32); 5] {
    // Cancel only downscaling. Bound compensation for minimized windows.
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
    unsafe fn read(dc: HDC, l: Layout) -> Self {
        let mut r = RECT::default();
        if GetClipBox(dc, &mut r) == RGN_ERROR
            || r.left >= r.right
            || r.top >= r.bottom
            || (r.left <= 0 && r.top <= 0 && r.right >= l.w && r.bottom >= l.h)
        {
            return Self(None);
        }
        // Guard rounding between logical and physical pixel coordinates.
        r.left -= 2;
        r.top -= 2;
        r.right += 2;
        r.bottom += 2;
        Self(Some(r))
    }

    fn row(self, y: i32, z: i32) -> bool {
        self.0.is_none_or(|r| r.top < z && r.bottom > y)
    }

    fn wire(self, (x, y): Pt, (u, v): Pt) -> bool {
        // Selected endpoints have radius five and a second line one pixel to the right.
        self.0.is_none_or(|r| {
            x.min(u) - 6 < r.right
                && x.max(u) + 6 >= r.left
                && y.min(v) - 6 < r.bottom
                && y.max(v) + 6 >= r.top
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

pub(crate) unsafe fn draw_frame(dc: HDC, l: Layout, a: &App, meters_only: bool, height: i32) {
    let now = std::time::Instant::now();
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let mut d = Canvas::new(dc, saved, frame_fonts(l.h, height));
    if !meters_only {
        draw_header(&mut d, l, a);
    }
    let clip = Clip::read(dc, l);
    draw_channels(&mut d, l, a, now, meters_only, clip);
    if !meters_only {
        let recorder = recording(a);
        draw_controls(&mut d, l, a, recorder);
        draw_footer(&mut d, l, a, recorder);
    }
    // Keep routes and the drag preview above all labels and controls.
    draw_routes(&mut d, l, a, clip);
    draw_channel_hint(&mut d, l, a, now);
}

unsafe fn draw_header(d: &mut Canvas, l: Layout, a: &App) {
    let dc = d.dc;
    let (w, h) = (l.w, l.h);
    d.rect((0, 0, w, h), BG, BG, 0);
    d.rect((0, 0, w, 53), 0x151d29, 0x151d29, 0);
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

    let driver = a
        .drivers
        .iter()
        .find(|d| Some(d.id) == a.driver)
        .map_or(asio_link_host::tr!(NO_DRIVER_SELECTED_HEADER), |d| {
            d.name.as_str()
        });
    let right = if crate::updates::available().is_some() {
        w - 540
    } else {
        w - 375
    };
    d.label((202, 10, right, 43), driver, TEXT, 1, false);
    let cfg = a.prefs.config(a.channels);
    d.label(
        (w - 370, 10, w - 226, 43),
        &format!("IN {}    OUT {}", cfg.inputs, cfg.outputs),
        DIM,
        0,
        true,
    );
    let tabs = a.tabs().count() as i32;
    if tabs > 0 {
        let split = l.row(4, a).0;
        d.rect((10, split - 40, w - 10, split), 0x111c2a, 0x111c2a, 0);
        d.line((10, split - 40), (w - 10, split - 40), 0x486076);
        if a.preview.is_some() {
            d.label(
                (25 + tabs * 156, split - 33, w - 26, split - 4),
                asio_link_host::tr!(PROFILE_ROUTES_READ_ONLY),
                DIM,
                0,
                false,
            );
        }
    }
}
fn meter_row(a: &App, g: u32) -> Option<usize> {
    Some(match (a.preview, g) {
        (_, WINDOWS_IN | WINDOWS_OUT) => return None,
        (_, DRIVER_OUT) => 0,
        (Some(rack @ (6 | 8)), 4 | 5) => 8 + (rack - 6) as usize + (g - 4) as usize,
        _ => g as usize,
    })
}
fn lost_endpoint(a: &App, Pin(g, i): Pin) -> bool {
    matches!(g, 2 | 3)
        && a.live
            .as_ref()
            .filter(|l| l.started)
            .and_then(|l| l.activity.wdm.as_ref())
            .is_some_and(|m| {
                let pair = usize::from(WdmChannel::new(i, a.wdm_width()).slot);
                let mismatch = if g == 2 {
                    m.mismatched_hz[pair]
                } else {
                    m.mix_mismatched_hz[pair]
                };
                wdm_lost(m.streams[(g - 2) as usize][pair].code, mismatch.is_some())
            })
}
pub(crate) fn meter_cells(a: &App, l: Layout, dirty: [u64; 12], mut mark: impl FnMut(Area)) {
    for g in Layout::rows(a) {
        let Some(row) = meter_row(a, g) else { continue };
        let mut bits = dirty[row];
        if bits == 0 {
            continue;
        }
        let channels = l.channel_row(g, a);
        while bits != 0 {
            let i = bits.trailing_zeros() as u8;
            if i >= channels.count {
                break;
            }
            mark(channels.cell(i));
            bits &= bits - 1;
        }
    }
}
unsafe fn draw_channels(
    d: &mut Canvas,
    l: Layout,
    a: &App,
    now: std::time::Instant,
    meters_only: bool,
    clip: Clip,
) {
    let (dc, w) = (d.dc, l.w);
    let mut labels = Vec::with_capacity(Layout::rows(a).map(|g| usize::from(a.count(g))).sum());
    for g in Layout::rows(a) {
        let (y, z) = l.row(g, a);
        if !clip.row(y, z) {
            continue;
        }
        let compact = Layout::compact(g, z - y);
        let channels = l.channel_row(g, a);
        let c = if matches!(g, 4 | 5) {
            tab_color(a.tab())
        } else {
            tone(g)
        };
        d.rect((10, y, w - 10, z - 1), 0x111923, 0x1e2936, 6);
        let row = meter_row(a, g);
        let title_y = if row.is_none() {
            windows_audio::labels(d, a, g, channels);
            (y + z) / 2
        } else if compact {
            y + 10
        } else {
            y + 12
        };
        d.rect((17, title_y - 6, 21, title_y + 7), c, c, 3);

        if matches!(g, 4 | 5) && a.tab() != 6 && a.preview.is_none() {
            let base = a.block(g);
            let bytes = &a.profile.bytes()[base..base + SIZE];
            let host = String::from_utf8_lossy(&bytes[0x8012..0x8092])
                .split('\0')
                .next()
                .unwrap_or("")
                .to_string();
            let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
            let note = if g == 4 {
                format!("{host}    {}", if bytes[0x8011] != 0 { "AUTO" } else { "" })
            } else {
                format!("{host}      {} Hz   /   {} bit", word(0x8098), word(0x8094))
            };
            let (_, top, _, bottom) = channels.cell(0);
            d.label((l.x(16) + 18, top, w - 165, bottom), &note, DIM, 0, false);
        }
        let row_lost = row.is_some_and(|row| match &a.live {
            Some(l) => l.lost_row(row, now),
            None => a
                .failed_stream
                .is_some_and(|wdm| matches!(row, 0 | 1 | 6 | 7) || wdm && matches!(row, 2 | 3)),
        });
        for i in 0..channels.count {
            if !channels.contains(i) {
                continue;
            }
            let p = Pin(g, i);
            let area = channels.cell(i);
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
            let highlighted = a.selected.is_some_and(|r| ends(r).contains(&p))
                || a.drag.is_some_and(|t| t.origin == p);
            let port = if row.is_none() {
                windows_audio::meter(a, p, now)
            } else {
                WindowsMeter::default()
            };
            let lost = row_lost || port.lost || lost_endpoint(a, p);
            let hot = port.hot
                || row.is_some_and(|row| {
                    a.live.as_ref().is_some_and(|l| l.hot(row, i as usize, now))
                });
            let peak = if lost {
                0.
            } else if row.is_none() {
                port.level
            } else if let (Some(live), Some(row)) = (&a.live, row) {
                live.level(row, i as usize)
            } else if a.rack == 6 && matches!(g, 4 | 5) {
                u8::from(a.loop_signal & (1u64 << p.1) != 0) as f32
            } else if p.1 < 32 {
                a.levels.as_ref().map_or(0., |s| match g {
                    1 => u8::from(a.source == Some(i as usize)) as f32,
                    2 => u8::from(a.source == Some(32 + i as usize)) as f32,
                    6 => s[i as usize].abs(),
                    7 => a.host_out[i as usize],
                    DRIVER_OUT => s[32 + i as usize].abs(),
                    3 => s[64 + i as usize].abs(),
                    _ => 0.,
                })
            } else {
                0.
            };
            let signal = peak > 0.;
            let bg = match g {
                WINDOWS_IN => 0x183138,
                WINDOWS_OUT => 0x322434,
                _ => [
                    0x332724, 0x302229, 0x182d2b, 0x302b22, 0x252339, 0x172b32, 0x1d2b3d, 0x222b40,
                ][if g == DRIVER_OUT { 0 } else { g as usize }],
            };
            d.rect(
                area,
                bg,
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
            let num = if row.is_none() {
                i % 2 + 1
            } else if matches!(g, 2 | 3) {
                WdmChannel::new(i, a.wdm_width()).channel
            } else {
                p.1 + 1
            };
            let (left, top, right, bottom) = area;
            let mut bright = false;
            let inset = if hot && right - left > 7 && bottom - top > 7 {
                d.rect((left + 1, top + 1, right - 1, bottom - 1), bg, 0xff394d, 5);
                2
            } else {
                1
            };
            if signal {
                let height = meter_height(peak, bottom - top - 2 * inset);
                let edge = bottom - inset - height.max(1);
                d.rect(
                    (left + inset, edge, right - inset, bottom - inset),
                    0x69ea9f,
                    0x69ea9f,
                    2,
                );
                bright = edge <= (top + bottom) / 2;
            }
            let line = match (&a.live, row) {
                (Some(live), Some(row)) if live.started && !lost => live.peak_line(row, i as usize),
                (_, None) if !lost => port.line,
                _ => 0.,
            };
            let height = bottom - top - 2 * inset;
            if line > 0. && height >= 2 {
                let y = bottom - inset - meter_height(line, height).max(2);
                d.rect(
                    (left + inset, y, right - inset, y + 2),
                    PEAK_GREEN,
                    PEAK_GREEN,
                    0,
                );
            }
            labels.push((area, num, bright, signal || line > 0., bg, lost));
            let (x, y) = layout::connector(g, area);
            d.rect((x - 2, y - 2, x + 3, y + 3), 0x546479, 0x546479, 4)
        }
    }
    let _ = SetBkMode(dc, OPAQUE);
    let _ = SetBkColor(dc, color(0x111923));
    for g in Layout::rows(a) {
        let (y, z) = l.row(g, a);
        if !clip.row(y, z) {
            continue;
        }
        let area = if matches!(g, WINDOWS_IN | WINDOWS_OUT) {
            (29, y, WINDOWS_LABEL_END, z)
        } else {
            (
                29,
                y,
                390,
                y + if Layout::compact(g, z - y) { 20 } else { 24 },
            )
        };
        d.label(area, name(g, a.tab()), TEXT, 1, false);
    }
    let mut background = None;
    let mut transparent = false;
    for (area, num, bright, metered, bg, lost) in labels {
        if transparent != metered {
            let _ = SetBkMode(dc, if metered { TRANSPARENT } else { OPAQUE });
            transparent = metered;
        }
        if background != Some(bg) {
            let _ = SetBkColor(dc, color(bg));
            background = Some(bg);
        }
        d.channel_number(
            area,
            num,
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
                    d.line((x + dx, y), (x + dx + size, y + size), 0xff5264);
                    d.line((x + dx, y + size - 1), (x + dx + size, y - 1), 0xff5264);
                }
            }
        }
    }
    let _ = SetBkMode(dc, TRANSPARENT);
}
unsafe fn draw_controls(d: &mut Canvas, l: Layout, a: &App, recorder: Recording) {
    for (area, action, label, enabled) in l.controls(a) {
        use Action::*;
        let (bg, edge, fg, font) = match action {
            ResetAsio | ResetNetwork if !enabled => (0x141d29, 0x283545, 0x65768b, 1),
            ResetAsio | ResetNetwork if a.hover == Some(action) => {
                if a.pressed_reset == Some(action) {
                    (MINT, MINT, 0x092a24, 1)
                } else {
                    (0x205249, MINT, 0xe9fff9, 1)
                }
            }
            ResetAsio | ResetNetwork => (0x173833, 0x42967f, MINT, 1),
            Profiles => (0x192735, 0x35485c, MINT, 1),
            Save if enabled => (MINT, MINT, 0x092a24, 1),
            Delay(g, _) => (0x111923, 0x111923, tone(g), 4),
            Master(g) => (0x111923, 0x111923, tone(g), 0),
            Map(..) => (0x1d2a39, 0x324154, 0xc0d1e4, 4),
            Update => (0x173833, 0x34615a, MINT, 1),
            Flow if a.flow => (0x173833, 0x34615a, MINT, 1),
            Record if recorder == Recording::Saving => (0x1a2533, 0x303f51, 0xffc460, 1),
            Record if recorder != Recording::Idle => (0xe12337, 0xff4352, 0xffffff, 1),
            Record if !enabled && a.count(7) == 0 => (0x141d29, 0x283545, 0x65768b, 1),
            Record => (0x1a2533, 0x303f51, 0xff3848, 1),
            Audio if crate::live::daw_running(a) => (0x111923, 0x111923, MINT, 1),
            Audio if !enabled => (0x1a2533, 0x303f51, 0x65768b, 1),
            Audio if a.live.as_ref().is_some_and(|s| s.started) => {
                (0x592634, 0xb24554, 0xffdae0, 1)
            }
            Audio => (0x163833, 0x34615a, MINT, 1),
            Rack(id) if a.tab() == id => (0x203348, tab_color(id), TEXT, 1),
            Rack(id) if enabled => (0x172333, 0x35485c, tab_color(id), 1),
            _ => (0x1a2533, 0x303f51, if enabled { TEXT } else { 0x65768b }, 1),
        };
        d.rect(area, bg, edge, if font == 4 { 4 } else { 7 });
        if action == Record {
            let x = (area.0 + area.2) / 2;
            let y = (area.1 + area.3) / 2;
            match recorder {
                Recording::Saving => {
                    for dx in [-7, 0, 7] {
                        d.rect((x + dx - 2, y - 2, x + dx + 2, y + 2), fg, fg, 4);
                    }
                }
                Recording::Idle => d.rect((x - 6, y - 6, x + 7, y + 7), fg, fg, 13),
                Recording::Active | Recording::Drops | Recording::Error => {
                    d.rect((x - 6, y - 6, x + 6, y + 6), fg, fg, 2);
                    if recorder != Recording::Active {
                        d.rect((x + 9, y - 10, x + 15, y - 4), 0xffce56, 0xffce56, 6);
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
                        d.line(pt(edge[0]), pt(edge[1]), fg);
                    }
                }
            }
            d.rect((x - 3, y - 3, x + 4, y + 4), fg, fg, 7);
            if !a.flow {
                for offset in -2..=1 {
                    d.line(
                        (x - 9, y + 8 + offset),
                        (x + 10, y - 9 + offset),
                        if offset < 0 { bg } else { fg },
                    );
                }
            }
            continue;
        }
        if action == Undo {
            let x = (area.0 + area.2) / 2;
            let y = (area.1 + area.3) / 2;
            // Keep the icon independent of installed symbol fonts.
            d.rect((x - 2, y - 4, x + 9, y + 7), fg, fg, 10);
            d.rect((x - 4, y - 2, x + 7, y + 5), bg, bg, 7);
            d.rect((x - 8, y - 4, x + 3, y - 2), fg, fg, 0);
            d.rect((x - 4, y + 2, x + 1, y + 8), bg, bg, 0);
            for offset in 0..2 {
                d.line((x - 8 + offset, y - 3), (x - 3 + offset, y - 8), fg);
                d.line((x - 8 + offset, y - 3), (x - 3 + offset, y + 2), fg);
            }
            continue;
        }
        if matches!(action, Save | SaveAs) {
            let x = (area.0 + area.2) / 2 - 8;
            let y = (area.1 + area.3) / 2 - 8;
            d.rect((x, y, x + 16, y + 16), fg, fg, 3);
            d.rect((x + 3, y, x + 12, y + 6), bg, bg, 0);
            d.rect((x + 4, y + 9, x + 12, y + 15), bg, bg, 2);
            if action == SaveAs {
                d.rect((x + 9, y + 8, x + 21, y + 20), bg, bg, 4);
                d.rect((x + 14, y + 9, x + 16, y + 19), fg, fg, 0);
                d.rect((x + 10, y + 13, x + 20, y + 15), fg, fg, 0);
            }
            continue;
        }
        if let Rack(id) = action {
            if id == a.tab() {
                d.rect(
                    (area.0, area.3 - 3, area.2, area.3),
                    tab_color(id),
                    tab_color(id),
                    0,
                );
            }
        }
        if action == Profiles {
            let (left, top, right, bottom) = area;
            d.label((left + 10, top, right - 24, bottom), &label, TEXT, 1, false);
            d.label(
                (right - 24, top, right, bottom),
                if enabled { "▾" } else { "" },
                MINT,
                2,
                true,
            );
            continue;
        }
        if let Master(g) = action {
            let (left, top, right, bottom) = area;
            let v = a.profile.group_level(g).unwrap().max(0) as f64;
            let angle = (v.min(256.) / 256. - 0.5) * 4.7;
            let active = a.knob.is_some_and(|k| k.group == g && k.pair.is_none());
            d.label((left, top, right - 19, bottom), &label, fg, font, true);
            d.knob(right - 9, (top + bottom) / 2, angle, active);
            continue;
        }
        if let Delay(g, pair) = action {
            let (left, top, right, bottom) = area;
            let active = a.knob.is_some_and(|k| k.group == g && k.pair == Some(pair));
            let ink = if active { MINT } else { 0xb9e2e0 };
            let ms = a.delay(g, pair);
            let limit = if g == 4 { 250. } else { 50. };
            d.knob(
                left + 10,
                top + 9,
                (ms / limit).clamp(-1., 1.) * 2.35,
                active,
            );
            d.label((left + 19, top, right, top + 17), &label, ink, 4, false);
            if g == 4 {
                continue;
            }
            let (summary, ink) = wdm_status(a, g, pair);
            d.label((left, top + 16, right, bottom), &summary, ink, 4, true);
            continue;
        }
        d.label(area, &label, fg, font, true)
    }
}
unsafe fn draw_footer(d: &mut Canvas, l: Layout, a: &App, recorder: Recording) {
    let (w, h) = (l.w, l.h);
    let hidden = a
        .hover_pin
        .filter(|p| a.flow && p.bus())
        .map(|p| {
            a.tab_routes()
                .filter(|(id, r)| a.tab_visible(*id) && *id != a.tab() && ends(*r)[1] == p)
                .map(|(id, r)| route_text(r, id, a.wdm_width()))
                .take(4)
                .collect::<Vec<_>>()
                .join("   ·   ")
        })
        .unwrap_or_default();
    let mut status_ink = DIM;
    let status = if recorder == Recording::Saving {
        hint(Action::Record, a)
    } else if let Some(live) = a.live.as_ref().filter(|s| s.rejected) {
        live.status()
    } else if let Some(drag) = a.drag {
        pin_text(drag.origin, a.rack, a.wdm_width())
    } else if !hidden.is_empty() {
        hidden
    } else if !a.note.is_empty() {
        a.note.clone()
    } else if let Some(act) = a.hover.filter(|_| a.knob.is_none()) {
        hint(act, a)
    } else if let Some(warning) = a.live.as_ref().and_then(|l| l.warnings.iter().next()) {
        status_ink = 0xffc460;
        warning.clone()
    } else if let Some(r) = a.selected {
        route_text(r, a.rack, a.wdm_width())
    } else if let Some(s) = &a.live {
        s.status()
    } else if let Some(levels) = a.levels {
        let mut counts = levels
            .as_chunks::<32>()
            .0
            .iter()
            .map(|p| p.iter().filter(|v| **v != 0.).count());
        asio_link_host::local_format!(
            FMT_TEST_HOST_OUT_WDM,
            src_label(a.source, a.wdm_width()),
            counts.next().unwrap(),
            counts.next().unwrap(),
            counts.next().unwrap()
        )
    } else {
        String::new()
    };
    let right = if a.selected.is_some() {
        w - 232
    } else {
        w - 16
    };
    let (state, ink) = asio_status(a);
    d.label((17, h - 44, right - 153, h), &status, status_ink, 0, false);
    d.label((right - 145, h - 44, right, h), state, ink, 1, true);
}
unsafe fn draw_routes(d: &mut Canvas, l: Layout, a: &App, clip: Clip) {
    let w = l.w;
    let grid = layout::RoutingGrid::new(l, a);
    if a.flow {
        // Keep the bus end of every hidden cable visible, keyed to its tab.
        let mut marks = [[0u8; 64]; 2];
        for (id, r) in a.tab_routes().filter(|(id, _)| a.tab_visible(*id)) {
            let [p, q] = ends(r);
            if q.1 >= a.count(q.0) {
                continue;
            }
            if id != a.tab() {
                marks[r.bank as usize][r.column as usize] |= 1 << tab_index(id);
            } else if a.preview.is_some() && p.1 < a.count(p.0) {
                let ink = if r.level == 0 {
                    0x607286
                } else {
                    tab_color(id)
                };
                let start = grid.dot(p);
                let end = grid.dot(q);
                d.line(start, end, ink);
                for (x, y) in [start, end] {
                    d.rect((x - 3, y - 3, x + 4, y + 4), ink, BG, 6);
                }
            }
        }
        for (bank, row) in marks.iter().enumerate() {
            for (i, &bits) in row.iter().enumerate().filter(|(_, bits)| **bits != 0) {
                let (left, _, right, bottom) = l.cell(Pin(bank as u32 + 6, i as u8), a);
                let width = ((right - left) / bits.count_ones() as i32).min(18);
                let mut x = (left + right - width * bits.count_ones() as i32) / 2;
                for (k, id) in TAB_IDS.into_iter().enumerate() {
                    if bits & (1 << k) != 0 {
                        let ink = tab_color(id);
                        d.rect((x, bottom, x + width, bottom + 5), ink, BG, 2);
                        x += width;
                    }
                }
            }
        }

        // Draw the selection last without scanning every route twice.
        let mut selected = None;
        for &r in &a.routes {
            let Some([t, u]) = grid.endpoints(r) else {
                continue;
            };
            if !clip.wire(t, u) {
                continue;
            }
            if Some(r) == a.selected {
                selected = Some((r, t, u));
            } else {
                draw_wire(d, a, r, t, u, false);
            }
        }
        if let Some((r, t, u)) = selected {
            draw_wire(d, a, r, t, u, true);
        }
    }
    if let Some(drag) = a.drag {
        let from = if drag.wire {
            drag.cable
                .and_then(|r| ends(r).into_iter().find(|&x| x != drag.origin))
                .unwrap_or(drag.origin)
        } else {
            drag.origin
        };
        let (x, y) = grid.dot(from);
        d.line((x.clamp(6, w - 6), y), drag.xy, MINT)
    }
}

unsafe fn draw_wire(d: &mut Canvas, a: &App, r: Route, t: Pt, u: Pt, hot: bool) {
    let c = if hot {
        0xffffff
    } else if r.level == 0 {
        0x607286
    } else if matches!(r.group, 4 | 5) {
        tab_color(a.tab())
    } else {
        tone(r.group)
    };
    d.line(t, u, c);
    if hot {
        d.line((t.0 + 1, t.1), (u.0 + 1, u.1), c)
    }
    let radius = if hot { 5 } else { 3 };
    for (x, y) in [t, u] {
        d.rect(
            (x - radius, y - radius, x + radius + 1, y + radius + 1),
            c,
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
    pub(crate) fn read(a: &App, now: std::time::Instant) -> Option<Self> {
        let pin @ Pin(g, i) = a.hover_pin?;
        let live = a.live.as_ref()?;
        let Some(row) = meter_row(a, g) else {
            a.windows_port(pin)?;
            let port = windows_audio::meter(a, pin, now);
            return (live.started && !port.lost).then(|| Self::from_peak(pin, port.peak));
        };
        if !live.started
            || i >= a.count(g)
            || !Layout::rows(a).any(|r| r == g)
            || live.lost_row(row, now)
            || lost_endpoint(a, pin)
        {
            return None;
        }
        Some(Self::from_peak(pin, live.last_peak(row, usize::from(i))))
    }

    fn from_peak(pin: Pin, peak: f32) -> Self {
        Self {
            pin,
            tenths: (peak > 0. && peak.is_finite()).then(|| (200. * peak.log10()).round() as i32),
        }
    }

    fn label(self) -> String {
        let value = match self.tenths {
            Some(n) if n > 0 => format!("+{:.1}", n as f32 / 10.),
            Some(n) => format!("{:.1}", n as f32 / 10.),
            None => "−∞".into(),
        };
        asio_link_host::local_format!(FMT_PEAK_DBFS, value)
    }
}

#[test]
fn hint_uses_raw_amplitude_and_dbfs() {
    let hint = |raw| PeakHint::from_peak(Pin(7, 0), raw);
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

unsafe fn draw_channel_hint(d: &mut Canvas, l: Layout, a: &App, now: std::time::Instant) {
    let (dc, w) = (d.dc, l.w);
    if let Some(pin) = a.hover_pin {
        let peak = PeakHint::read(a, now);
        let alias = a
            .endpoints
            .pin
            .filter(|p| *p == pin)
            .and_then(|_| a.endpoints.label(a.wdm_width()))
            .or_else(|| windows_audio::hint(a, pin));
        if peak.is_none() && alias.is_none() {
            return;
        }
        let text = alias.unwrap_or_else(|| pin_text(pin, a.tab(), a.wdm_width()));
        let (left, top, right, _) = l.cell(pin, a);
        let mut size = windows::Win32::Foundation::SIZE::default();
        d.select_font(1);
        let _ = GetTextExtentPoint32W(dc, d.wide(&text), &mut size);
        // Reserve stable space for the number so the bubble never moves with the signal.
        let readout = if peak.is_some() { 146 } else { 0 };
        let width = (size.cx + 26 + readout).clamp(100, w - 32);
        let x = ((left + right - width) / 2).clamp(16, w - 16 - width);
        let ink = tone(pin.0);
        d.rect((x, top - 34, x + width, top - 3), 0x111c2a, ink, 6);
        d.label(
            (x + 8, top - 34, x + width - readout - 8, top - 3),
            &text,
            TEXT,
            1,
            true,
        );
        if let Some(peak) = peak {
            let divider = x + width - readout;
            d.line((divider, top - 27), (divider, top - 10), 0x364659);
            let color = if peak.tenths.is_some_and(|db| db > 0) {
                0xff6879
            } else {
                MINT
            };
            d.label(
                (divider + 3, top - 34, x + width - 4, top - 3),
                &peak.label(),
                color,
                1,
                true,
            );
        }
        d.rect((left, top - 2, right, top), ink, ink, 0);
    }
}
