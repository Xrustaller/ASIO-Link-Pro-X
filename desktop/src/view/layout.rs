use super::*;

#[derive(Clone, Copy)]
pub(super) struct ChannelRow {
    pub(super) count: u8,
    windows_lanes: Option<u8>,
    columns: i32,
    width: i32,
    top: i32,
    bottom: i32,
}

impl ChannelRow {
    // Keep four device slots fixed when a device is mono or a slot is empty.
    // The device name and status occupy the space before its two meters.
    pub(super) fn windows_slot(self, slot: u8) -> Area {
        let x = |k| {
            WINDOWS_LABEL_END
                + (self.width + 16 - WINDOWS_LABEL_END) * k / asio_link_host::wasapi::SLOTS as i32
        };
        let i = i32::from(slot);
        (x(i) + 2, self.top, x(i + 1) - 2, self.bottom)
    }

    pub(super) fn contains(self, channel: u8) -> bool {
        channel < self.count
            && self
                .windows_lanes
                .is_none_or(|mask| mask & (1 << channel) != 0)
    }

    pub(super) fn cell(self, channel: u8) -> Area {
        if self.windows_lanes.is_some() {
            let (left, top, right, bottom) = self.windows_slot(channel / 2);
            let step = ((right - left) / 6).clamp(28, 62);
            let x = right - (2 - i32::from(channel % 2)) * step;
            return (x + 1, top, x + step - 1, bottom);
        }
        let i = i32::from(channel);
        let x = |k| 16 + self.width * k / self.columns;
        (x(i) + 1, self.top, x(i + 1) - 1, self.bottom)
    }

    fn hit(self, xy: Pt) -> Option<u8> {
        if !(self.top..self.bottom).contains(&xy.1) || !(16..16 + self.width).contains(&xy.0) {
            return None;
        }
        if self.windows_lanes.is_some() {
            return (0..self.count).find(|&i| self.contains(i) && inside(xy, self.cell(i)));
        }
        // Every clickable pixel is strictly inside the column. Check the
        // actual rectangle as well to reject rounded boundaries and gutters.
        let i = ((xy.0 - 16) * self.columns / self.width) as u8;
        (i < self.count && inside(xy, self.cell(i))).then_some(i)
    }
}

pub(super) fn connector(group: u32, (l, t, r, b): Area) -> Pt {
    let shift = ((r - l) / 4).min(9);
    let offset = match group {
        1 => -shift,
        DRIVER_OUT => shift,
        _ => 0,
    };
    let y = if matches!(group, 3 | 5 | 6 | DRIVER_OUT | WINDOWS_IN | WINDOWS_OUT) {
        t + 5
    } else {
        b - 6
    };
    ((l + r) / 2 + offset, y)
}

// Rebuild for each draw or hit test. A device switch, resize or rack change
// must affect visibility and both endpoints at the same time.
pub(super) struct RoutingGrid {
    rows: [ChannelRow; ROWS.len()],
}

impl RoutingGrid {
    pub(super) fn new(layout: Layout, a: &App) -> Self {
        Self {
            rows: ROWS.map(|g| {
                let mut row = layout.channel_row(g, a);
                if !a.editable_group(g) {
                    row.count = 0;
                }
                row
            }),
        }
    }

    fn row(&self, group: u32) -> ChannelRow {
        self.rows[row_index(group)]
    }

    pub(super) fn dot(&self, p: Pin) -> Pt {
        connector(p.0, self.row(p.0).cell(p.1))
    }

    pub(super) fn endpoints(&self, route: Route) -> Option<[Pt; 2]> {
        let pins = ends(route);
        if pins.iter().any(|p| !self.row(p.0).contains(p.1)) {
            return None;
        }
        Some(pins.map(|p| self.dot(p)))
    }
}

fn row_index(group: u32) -> usize {
    ROWS.iter().position(|&g| g == group).unwrap()
}

impl Layout {
    pub(crate) fn for_client(w: i32, h: i32, dpi: i32) -> Self {
        let scale = dpi.max(96);
        Self {
            w: (w * 96 / scale).max(1000),
            h: (h * 96 / scale).max(628),
        }
    }
    pub(crate) fn logical_point(self, (x, y): Pt, w: i32, h: i32) -> Pt {
        (x * self.w / w, y * self.h / h)
    }
    pub fn route_menu(self, xy: Pt, a: &App) -> bool {
        a.preview.is_none()
            && a.available_routes().next().is_some()
            && inside(xy, (14, 99, self.w - 14, self.h - 44))
            && self.pin(xy, a).is_none()
            && self.wire(xy, a).is_none()
            && self.hover(a, xy).0.is_none()
    }
    pub(crate) fn row(self, g: u32, a: &App) -> (i32, i32) {
        // All auxiliary tabs use the same area. Changing tabs must not
        // resize the main channels or move the tab strip under the cursor.
        let main = row_index(4) as i32;
        let rows = main + 2 * i32::from(a.tab_visible(a.tab()));
        let bar = if a.tabs().next().is_some() { 40 } else { 0 };
        let delay = 27;
        let top = |n: i32| {
            let n = n.min(rows);
            99 + (self.h - 143 - 2 * delay - bar) * n / rows
                + delay * i32::from(n > 0)
                + (delay + bar) * i32::from(n >= main)
        };
        match g {
            WINDOWS_IN => (
                top(main),
                top(main + 1 + i32::from(a.count(WINDOWS_OUT) == 0)),
            ),
            WINDOWS_OUT => (
                top(main + i32::from(a.count(WINDOWS_IN) != 0)),
                top(main + 2),
            ),
            _ => {
                let i = row_index(g) as i32;
                (top(i), top(i + 1) - bar * i32::from(g == 3))
            }
        }
    }
    pub(super) fn rows(a: &App) -> impl Iterator<Item = u32> + '_ {
        ROWS.into_iter().filter(move |&g| match g {
            WINDOWS_IN | WINDOWS_OUT => a.tab() == WINDOWS_TAB && a.count(g) != 0,
            4 | 5 => a.tab() != WINDOWS_TAB && a.tab_visible(a.tab()),
            _ => true,
        })
    }
    pub(super) fn compact(group: u32, height: i32) -> bool {
        height < if matches!(group, 2 | 3) { 75 } else { 48 }
    }
    pub(super) fn x(self, i: i32) -> i32 {
        16 + (self.w - 32) * i / 32
    }
    pub(super) fn channel_row(self, g: u32, a: &App) -> ChannelRow {
        let count = a.count(g);
        let columns = match g {
            2 | 3 => 32,
            4 | 5 if a.tab() != 6 => 32,
            1 | DRIVER_OUT => count.max(a.channels as u8).max(16),
            _ => count.max(8),
        };
        let (y, z) = self.row(g, a);
        let windows_lanes = matches!(g, WINDOWS_IN | WINDOWS_OUT).then(|| {
            (0..count)
                .filter(|&i| a.windows_port(Pin(g, i)).is_some())
                .fold(0, |mask, i| mask | (1 << i))
        });
        let (header, inset) = if windows_lanes.is_some() {
            (4, 5)
        } else if Self::compact(g, z - y) {
            (20, 3)
        } else {
            (25, 6)
        };
        ChannelRow {
            count,
            windows_lanes,
            columns: i32::from(columns),
            width: self.w - 32,
            top: y + header,
            bottom: z - if matches!(g, 2 | 3) { 32 } else { inset },
        }
    }
    pub(crate) fn cell(self, p: Pin, a: &App) -> Area {
        self.channel_row(p.0, a).cell(p.1)
    }
    pub fn hovered_pin(self, xy: Pt, a: &App) -> Option<Pin> {
        Layout::rows(a).find_map(|g| self.channel_row(g, a).hit(xy).map(|i| Pin(g, i)))
    }
    pub fn pin(self, xy: Pt, a: &App) -> Option<Pin> {
        // Read-only racks still have meters, but cannot start or accept a cable.
        self.hovered_pin(xy, a).filter(|p| a.editable_group(p.0))
    }
    pub fn wire(self, xy: Pt, a: &App) -> Option<(Route, Pin)> {
        const RADIUS: i32 = 5;
        if !a.flow || a.routes.is_empty() {
            return None;
        }
        let grid = RoutingGrid::new(self, a);
        let mut best = None;
        let mut distance = f64::from(RADIUS);
        // All wires between the same two rows span the same Y range, even
        // when the first channel in the run is hidden. Keep the draw order.
        let candidates = a
            .routes
            .chunk_by(|a, b| a.group == b.group && a.bank == b.bank)
            .filter(|run| {
                if !a.editable_group(run[0].group) {
                    return false;
                }
                let [y, v] = ends(run[0]).map(|p| grid.dot(p).1);
                xy.1 > y.min(v) - RADIUS && xy.1 < y.max(v) + RADIUS
            });
        for &r in candidates.flatten() {
            let Some([(x, y), (u, v)]) = grid.endpoints(r) else {
                continue;
            };
            if xy.0 <= x.min(u) - RADIUS || xy.0 >= x.max(u) + RADIUS {
                continue;
            }
            let (dx, dy) = ((u - x) as f64, (v - y) as f64);
            let (mx, my) = ((xy.0 - x) as f64, (xy.1 - y) as f64);
            let t = ((mx * dx + my * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
            let d = (mx - t * dx).hypot(my - t * dy);
            if d >= f64::from(RADIUS) {
                continue;
            }
            // Endpoints and mouse coordinates are rounded to whole pixels.
            // Prefer the selection only within one pixel of a crossing.
            let score = if Some(r) == a.selected { d - 1. } else { d };
            if score < distance {
                let [p, q] = ends(r);
                best = Some((r, if t < 0.5 { p } else { q }));
                distance = score;
                if score < 0. {
                    break;
                }
            }
        }
        best
    }
    pub fn controls(self, a: &App) -> Vec<(Area, Action, String, bool)> {
        let mut items = Vec::new();
        self.visit_controls(a, |area, action, label, enabled| {
            items.push((area, action, label(), enabled()));
        });
        items
    }

    // Mouse movement needs only hit areas and whether a reset button is live.
    // Avoid formatting text and comparing an entire OAS document for every pixel.
    pub fn hover(self, a: &App, xy: Pt) -> (Option<Action>, bool) {
        let mut result = (None, false);
        self.visit_controls(a, |area, action, _, enabled| {
            if result.0.is_none() && inside(xy, area) {
                result = (Some(action), action.is_reset() && enabled());
            }
        });
        result
    }

    fn visit_controls(
        self,
        a: &App,
        mut add: impl FnMut(Area, Action, &dyn Fn() -> String, &dyn Fn() -> bool),
    ) {
        use asio_link_host::tr;
        use std::cell::LazyCell;
        use Action::*;
        let (w, h) = (self.w, self.h);
        let ready = || !a.switching;
        let always = || true;
        let dirty = LazyCell::new(|| a.dirty());
        add((58, 10, 180, 43), Tool, &|| tr!(MENU_F4).into(), &ready);
        add((14, 59, 146, 88), Devices, &|| tr!(TOOLS).into(), &ready);
        add((154, 59, 191, 88), Record, &String::new, &|| {
            crate::devices::record_enabled(a)
        });
        add(
            (w - 170, 9, w - 16, 44),
            Audio,
            &|| {
                if a.switching {
                    tr!(WAITING_BUTTON)
                } else if crate::live::daw_running(a) {
                    "●  DAW"
                } else if a.live.as_ref().is_some_and(|l| l.started) {
                    tr!(STOP_BUTTON)
                } else {
                    tr!(START_BUTTON)
                }
                .into()
            },
            &|| crate::live::can_toggle(a),
        );
        add((w - 146, 59, w - 109, 88), SaveAs, &String::new, &always);
        add(
            (199, 59, w - 197, 88),
            Profiles,
            &|| format!("{}{}", if *dirty { "●  " } else { "" }, a.label()),
            &ready,
        );
        add((w - 189, 59, w - 152, 88), Save, &String::new, &|| *dirty);
        add((w - 96, 59, w - 59, 88), Flow, &String::new, &ready);
        add((w - 53, 59, w - 16, 88), Undo, &String::new, &|| {
            !a.undo.is_empty()
        });
        if let Some(r) = a.selected {
            add(
                (w - 217, h - 36, w - 16, h - 8),
                Gain,
                &|| asio_link_host::local_format!(FMT_LEVEL, db(r.level)),
                &always,
            )
        }
        if let Some(tag) = crate::updates::available() {
            add(
                (w - 530, 10, w - 385, 43),
                Update,
                &|| format!("↑  {tag}"),
                &ready,
            );
        }
        if let Some(live) = a.live.as_ref().filter(|l| l.primary.is_some()) {
            add(
                (w - 217, 10, w - 181, 43),
                ResetAsio,
                &|| "R".into(),
                &|| {
                    live.started
                        && !a.switching
                        && live.requested_driver().is_none()
                        && matches!(live.activity.daw_progress, Some((1, _)))
                },
            );
        }
        let y = self.row(4, a).0;
        let counts = LazyCell::new(|| {
            let mut counts = [0usize; TAB_IDS.len()];
            for (id, _) in a.tab_routes() {
                counts[tab_index(id)] += 1;
            }
            counts
        });
        for (i, (id, label)) in a.tabs().enumerate() {
            let x = 16 + i as i32 * 156;
            add(
                (x, y - 33, x + 150, y - 4),
                Rack(id),
                &|| {
                    let n = counts[tab_index(id)];
                    if n == 0 {
                        label.into()
                    } else {
                        format!("{label}   ·   {n}")
                    }
                },
                &|| !a.switching && a.tab() != id && (a.tab_available(id) || a.live.is_none()),
            );
        }
        for g in Layout::rows(a).filter(|&g| !matches!(g, 6 | 7 | WINDOWS_IN | WINDOWS_OUT)) {
            let (y, z) = self.row(g, a);
            let compact = Self::compact(g, z - y);
            let (top, bottom) = if compact {
                (y + 1, y + 19)
            } else {
                (y + 2, y + 23)
            };
            if matches!(g, 4 | 5) && a.preview.is_some() {
                continue;
            }
            if g != DRIVER_OUT {
                add(
                    (w - 302, top, w - 208, bottom),
                    Master(g),
                    &|| db(a.profile.group_level(g).unwrap()),
                    &always,
                );
            }
            for k in 0..2 {
                let x = w - 202 + 96 * k;
                add(
                    (x, top, x + 90, bottom),
                    Map(g, k as u8),
                    &|| {
                        if k == 0 {
                            "HOST IN   ▾"
                        } else {
                            "HOST OUT   ▾"
                        }
                        .into()
                    },
                    &always,
                );
            }
            if matches!(g, 4 | 5) && a.tab() != 6 {
                let job = a
                    .live
                    .as_ref()
                    .and_then(|l| l.jobs[(g - 3) as usize].as_ref());
                if g == 4 {
                    let delay = a.delay(4, 0);
                    add(
                        (w - 441, top, w - 344, bottom),
                        Delay(4, 0),
                        &|| format!("{delay:.1} ms"),
                        &|| delay.is_finite(),
                    );
                    add(
                        (w - 340, top, w - 308, bottom),
                        ResetNetwork,
                        &|| "R".into(),
                        &|| {
                            !a.switching
                                && delay.is_finite()
                                && job.is_some_and(|j| j.status() == 1)
                        },
                    );
                }
                add(
                    if compact {
                        (w - 158, y + 20, w - 20, z - 3)
                    } else {
                        (w - 158, y + 28, w - 20, z - 9)
                    },
                    Net(g),
                    &|| {
                        match job {
                            Some(j) if j.lost() != 0 => tr!(LOSS_STOP),
                            Some(j) if j.status() == 3 => tr!(ERROR_STOP),
                            Some(j) if j.status() == 1 => tr!(STOP),
                            Some(_) => tr!(WAITING_STOP),
                            None => tr!(OFFLINE),
                        }
                        .into()
                    },
                    &always,
                );
            }
            if matches!(g, 2 | 3) {
                let step = i32::from(a.wdm_width());
                for j in 0..32 / step {
                    add(
                        (self.x(j * step), z - 31, self.x((j + 1) * step), z - 1),
                        Delay(g, j as usize),
                        &|| {
                            let d = a.delay(g, j as usize);
                            if d.is_finite() {
                                format!("{}ms", (d * 100.).round() / 100.)
                            } else {
                                "—".into()
                            }
                        },
                        &always,
                    )
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(id: &str, channels: usize) -> asio_link_host::wasapi::Endpoint {
        asio_link_host::wasapi::Endpoint {
            id: id.into(),
            name: format!("Audio {id}"),
            channels,
            rate: 48000,
        }
    }

    #[test]
    fn windows_rows_fit_with_and_without_auxiliary_tabs() {
        let mut a = App::new();
        a.channels = 64;
        a.prefs.inputs = 64;
        a.prefs.outputs = 64;
        let l = Layout::for_client(924, 531, 96);
        assert_eq!(l.row(2, &a), (99, 174));
        assert_eq!(l.row(3, &a), (370, 446));
        assert_eq!(l.row(4, &a).0, 486);
        for inputs in [false, true] {
            a.windows.inputs[3] = inputs.then(|| endpoint("in", 2));
            for outputs in [false, true] {
                a.windows.outputs[3] = outputs.then(|| endpoint("out", 2));
                for tabs in [false, true] {
                    a.prefs.network = tabs;
                    a.prefs.looper = tabs;
                    a.prefs.net2 = tabs;
                    a.sync_tabs();
                    if inputs || outputs {
                        a.show_pair(WINDOWS_TAB).unwrap();
                    }
                    let mut bottom = 99;
                    for g in Layout::rows(&a) {
                        let (top, end) = l.row(g, &a);
                        let first_aux = g == 4 || g == WINDOWS_IN || (g == WINDOWS_OUT && !inputs);
                        assert_eq!(top, bottom + if first_aux { 40 } else { 0 });
                        let (_, y, _, z) = l.cell(Pin(g, 0), &a);
                        assert!(y >= top && z - y >= 15 && z <= end, "row {g}");
                        bottom = end;
                    }
                    assert_eq!(bottom, l.h - 44);
                    for (rect, action, _, _) in l.controls(&a) {
                        assert!(rect.3 > rect.1, "{action:?}");
                        assert!(!matches!(
                            action,
                            Action::Master(WINDOWS_IN | WINDOWS_OUT)
                                | Action::Map(WINDOWS_IN | WINDOWS_OUT, _)
                        ));
                    }
                }
            }
        }
    }

    #[test]
    fn windows_pins_and_wires_ignore_empty_slots_and_missing_mono_lanes() {
        let mut a = App::new();
        a.channels = 64;
        a.prefs.inputs = 64;
        a.prefs.outputs = 64;
        a.windows.inputs[1] = Some(endpoint("mic", 1));
        a.windows.inputs[3] = Some(endpoint("stereo", 2));
        a.windows.outputs[2] = Some(endpoint("speakers", 2));
        a.show_pair(WINDOWS_TAB).unwrap();
        let l = Layout::for_client(924, 531, 96);
        for group in [WINDOWS_IN, WINDOWS_OUT] {
            for i in 0..8 {
                let pin = Pin(group, i);
                let area = l.cell(pin, &a);
                let expected = a.windows_port(pin).map(|_| pin);
                assert_eq!(l.pin(connector(group, area), &a), expected);
                assert_eq!(l.pin((area.0 - 1, area.1), &a), None);
            }
        }
        for (port, bus) in [
            (Pin(WINDOWS_IN, 2), Pin(6, 63)),
            (Pin(WINDOWS_OUT, 5), Pin(7, 63)),
        ] {
            let grid = RoutingGrid::new(l, &a);
            let origin = grid.dot(port);
            a.begin(l.pin(origin, &a).unwrap(), None, origin);
            a.drop_at(l.pin(grid.dot(bus), &a));
            let route = a.selected.unwrap();
            assert_eq!(ends(route), [port, bus]);
            assert_eq!(l.wire(origin, &a), Some((route, port)));
            assert!(grid.endpoints(Route { row: 3, ..route }).is_none());
            assert!(grid.endpoints(Route { row: 0, ..route }).is_none());
        }
        let grid = RoutingGrid::new(l, &a);
        let pin = Pin(WINDOWS_IN, 7);
        assert_eq!(l.pin(grid.dot(pin), &a), Some(pin));
        assert_eq!(l.pin(grid.dot(Pin(4, 0)), &a), None);
        crate::view::meter_cells(&a, l, [u64::MAX; 12], |area| {
            assert!(!inside(grid.dot(pin), area));
        });
        a.show_pair(4).unwrap();
        a.prefs.net2 = true;
        a.preview = Some(8);
        let hidden = RoutingGrid::new(l, &a);
        assert_ne!(l.pin(grid.dot(pin), &a), Some(pin));
        for &r in &a.windows.routes {
            assert!(hidden.endpoints(r).is_none());
            assert!(l.wire(grid.dot(ends(r)[0]), &a).is_none());
        }
        a.show_pair(WINDOWS_TAB).unwrap();
        assert!(a.preview.is_none());
        assert_eq!(l.pin(grid.dot(pin), &a), Some(pin));
    }

    #[test]
    fn hit_testing_matches_drawn_channels_including_gutters() {
        let mut a = App::new();
        a.prefs.network = true;
        a.prefs.looper = true;
        for (width, height, dpi, channels, preview) in [
            (924, 531, 96, 32, None),
            (1777, 1073, 144, 64, None),
            (1183, 707, 96, 64, Some(6)),
        ] {
            let layout = Layout::for_client(width, height, dpi);
            a.channels = channels;
            a.prefs.inputs = channels;
            a.prefs.outputs = channels / 2;
            a.preview = preview;
            for g in Layout::rows(&a) {
                let (_, top, _, bottom) = layout.cell(Pin(g, 0), &a);
                let mut expected = vec![None; layout.w as usize];
                if preview.is_none() || !matches!(g, 4 | 5) {
                    for i in 0..a.count(g) {
                        let p = Pin(g, i);
                        let (l, _, r, _) = layout.cell(p, &a);
                        expected[l as usize..r as usize].fill(Some(p));
                    }
                }
                for (x, pin) in expected.into_iter().enumerate() {
                    for (y, hit) in [
                        (top - 1, None),
                        (top, pin),
                        (bottom - 1, pin),
                        (bottom, None),
                    ] {
                        assert_eq!(layout.pin((x as i32, y), &a), hit, "group {g}, {x}, {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn driver_connectors_mirror_each_other_and_stay_inside_the_channel() {
        let mut a = App::new();
        let route = Route {
            group: 1,
            bank: 0,
            row: 0,
            column: 0,
            level: 256,
        };
        a.routes = vec![route];
        for channels in [2, 16, 32, 64] {
            a.channels = channels;
            for (w, h, dpi) in [(924, 531, 96), (1180, 704, 96), (1777, 1073, 144)] {
                let l = Layout::for_client(w, h, dpi);
                let grid = RoutingGrid::new(l, &a);
                let offset = |group| {
                    let pin = Pin(group, 0);
                    let (left, _, right, _) = l.cell(pin, &a);
                    let dot = grid.dot(pin);
                    assert_eq!(l.pin(dot, &a), Some(pin));
                    dot.0 - (left + right) / 2
                };
                assert!(offset(1) < 0);
                assert_eq!(offset(1), -offset(DRIVER_OUT));
                assert_eq!(offset(6), 0);
                assert_eq!(offset(7), 0);
                let input = Pin(1, 0);
                assert_eq!(l.wire(grid.dot(input), &a), Some((route, input)));
            }
        }
    }

    #[test]
    fn wire_bounds_follow_the_bank_even_when_the_first_route_is_hidden() {
        let mut a = App::new();
        let layout = Layout { w: 1183, h: 707 };
        let visible = Route {
            group: 2,
            bank: 1,
            row: 0,
            column: 0,
            level: 256,
        };
        let hidden = Route {
            column: 63,
            ..visible
        };
        a.routes = vec![Route { bank: 0, ..hidden }, hidden, visible];
        let grid = RoutingGrid::new(layout, &a);
        assert!(grid.endpoints(hidden).is_none());
        for (pin, outward) in ends(visible).into_iter().zip([-1, 1]) {
            let (x, y) = grid.dot(pin);
            assert_eq!(layout.wire((x, y + outward * 4), &a), Some((visible, pin)));
            assert_eq!(layout.wire((x, y + outward * 5), &a), None);
        }
    }

    #[test]
    fn selected_wire_wins_at_a_crossing_and_hidden_routes_are_ignored() {
        let mut a = App::new();
        let layout = Layout { w: 1184, h: 704 };
        let left = Route {
            group: DRIVER_OUT,
            bank: 1,
            row: 0,
            column: 1,
            level: 256,
        };
        let right = Route {
            row: 1,
            column: 0,
            ..left
        };
        a.routes = vec![left, right];
        let grid = RoutingGrid::new(layout, &a);
        let [(x, y), (u, v)] = grid.endpoints(left).unwrap();
        let cross = ((x + u) / 2, (y + v) / 2);
        for route in [left, right] {
            a.selected = Some(route);
            assert_eq!(layout.wire(cross, &a).unwrap().0, route);
            let neighbor = if route == left { right } else { left };
            let [(x, y), (u, v)] = grid.endpoints(neighbor).unwrap();
            let near = ((x * 3 + u * 2) / 5, (y * 3 + v * 2) / 5);
            assert_eq!(layout.wire(near, &a).unwrap().0, neighbor);
            for pin in ends(route) {
                assert_eq!(layout.wire(grid.dot(pin), &a), Some((route, pin)));
            }
        }
        a.flow = false;
        assert_eq!(layout.wire(cross, &a), None);
    }
}
