use super::*;

// All values here are logical pixels. Painting and hit-testing use the same grid.
const BASE_DPI: i32 = 96;
pub(super) const GRID_MARGIN: i32 = 16;
const HEADER_HEIGHT: i32 = 99;
pub(super) const FOOTER_HEIGHT: i32 = 44;
const WDM_COLUMNS: u8 = 32;
const DELAY_STRIP_HEIGHT: i32 = 27;
const TAB_STRIP_HEIGHT: i32 = 40;
const TAB_WIDTH: i32 = 150;
const CONTROL_GAP: i32 = 6;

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
        let x = |boundary| {
            WINDOWS_LABEL_END
                + (self.width + GRID_MARGIN - WINDOWS_LABEL_END) * boundary
                    / asio_link_host::wasapi::SLOTS as i32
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
            let (left, top, right, bottom) = self.windows_slot(channel / LANES_PER_SLOT);
            // Reserve about two thirds for the name and one sixth per meter.
            let step = ((right - left) / 6).clamp(28, 62);
            let x =
                right - (i32::from(LANES_PER_SLOT) - i32::from(channel % LANES_PER_SLOT)) * step;
            return (x + 1, top, x + step - 1, bottom);
        }
        let i = i32::from(channel);
        let x = |boundary| GRID_MARGIN + self.width * boundary / self.columns;
        (x(i) + 1, self.top, x(i + 1) - 1, self.bottom)
    }

    fn hit(self, pointer: Pt) -> Option<u8> {
        if !(self.top..self.bottom).contains(&pointer.1)
            || !(GRID_MARGIN..GRID_MARGIN + self.width).contains(&pointer.0)
        {
            return None;
        }
        if self.windows_lanes.is_some() {
            return (0..self.count).find(|&i| self.contains(i) && inside(pointer, self.cell(i)));
        }
        // Every clickable pixel is strictly inside the column. Check the
        // actual rectangle as well to reject rounded boundaries and gutters.
        let i = ((pointer.0 - GRID_MARGIN) * self.columns / self.width) as u8;
        (i < self.count && inside(pointer, self.cell(i))).then_some(i)
    }
}

pub(super) fn connector(group: u32, (left, top, right, bottom): Area) -> Pt {
    // Offset driver pins in opposite directions to separate parallel cables.
    let shift = ((right - left) / 4).min(9);
    let offset = match group {
        DRIVER_IN => -shift,
        DRIVER_OUT => shift,
        _ => 0,
    };
    let y = if matches!(
        group,
        MIX_OUT | AUX_OUT | HOST_IN | DRIVER_OUT | WINDOWS_IN | WINDOWS_OUT
    ) {
        top + 5
    } else {
        bottom - 6
    };
    ((left + right) / 2 + offset, y)
}

// Rebuild for each draw or hit test. A device switch, resize or rack change
// must affect visibility and both endpoints at the same time.
pub(super) struct RoutingGrid {
    rows: [ChannelRow; ROWS.len()],
}

impl RoutingGrid {
    pub(super) fn new(layout: Layout, model: &App) -> Self {
        Self {
            rows: ROWS.map(|group| {
                let mut row = layout.channel_row(group, model);
                if !model.editable_group(group) {
                    row.count = 0;
                }
                row
            }),
        }
    }

    fn row(&self, group: u32) -> ChannelRow {
        self.rows[row_index(group)]
    }

    pub(super) fn dot(&self, pin: Pin) -> Pt {
        connector(pin.0, self.row(pin.0).cell(pin.1))
    }

    pub(super) fn endpoints(&self, route: Route) -> Option<[Pt; 2]> {
        let pins = ends(route);
        if pins.iter().any(|pin| !self.row(pin.0).contains(pin.1)) {
            return None;
        }
        Some(pins.map(|pin| self.dot(pin)))
    }
}

fn row_index(group: u32) -> usize {
    ROWS.iter()
        .position(|&candidate| candidate == group)
        .unwrap()
}

impl Layout {
    pub(crate) fn for_client(width: i32, height: i32, dpi: i32) -> Self {
        // At compact sizes keep the layout intact and scale the canvas as a whole.
        let scale = dpi.max(BASE_DPI);
        Self {
            w: (width * BASE_DPI / scale).max(1000),
            h: (height * BASE_DPI / scale).max(628),
        }
    }

    pub(crate) fn logical_point(self, (x, y): Pt, width: i32, height: i32) -> Pt {
        (x * self.w / width, y * self.h / height)
    }

    pub fn route_menu(self, pointer: Pt, model: &App) -> bool {
        model.preview.is_none()
            && model.available_routes().next().is_some()
            && inside(
                pointer,
                (14, HEADER_HEIGHT, self.w - 14, self.h - FOOTER_HEIGHT),
            )
            && self.pin(pointer, model).is_none()
            && self.wire(pointer, model).is_none()
            && self.hover(model, pointer).0.is_none()
    }

    pub(crate) fn row(self, group: u32, model: &App) -> (i32, i32) {
        // All auxiliary tabs use the same area. Changing tabs must not
        // resize the main channels or move the tab strip under the cursor.
        let main_rows = row_index(AUX_IN) as i32;
        let row_count = main_rows + 2 * i32::from(model.tab_visible(model.tab()));
        let tab_height = if model.tabs().next().is_some() {
            TAB_STRIP_HEIGHT
        } else {
            0
        };
        // Divide the remaining height evenly, then put the two WDM delay strips
        // back below SPEAKERS IN and MIX OUT. The tab strip follows MIX OUT.
        let row_space =
            self.h - HEADER_HEIGHT - FOOTER_HEIGHT - 2 * DELAY_STRIP_HEIGHT - tab_height;
        let top = |row: i32| {
            let row = row.min(row_count);
            HEADER_HEIGHT
                + row_space * row / row_count
                + DELAY_STRIP_HEIGHT * i32::from(row > 0)
                + (DELAY_STRIP_HEIGHT + tab_height) * i32::from(row >= main_rows)
        };
        match group {
            // A single visible Windows direction takes both auxiliary rows.
            WINDOWS_IN => (
                top(main_rows),
                top(main_rows + 1 + i32::from(model.count(WINDOWS_OUT) == 0)),
            ),
            WINDOWS_OUT => (
                top(main_rows + i32::from(model.count(WINDOWS_IN) != 0)),
                top(main_rows + 2),
            ),
            _ => {
                let i = row_index(group) as i32;
                (
                    top(i),
                    top(i + 1) - tab_height * i32::from(group == MIX_OUT),
                )
            }
        }
    }

    pub(super) fn rows(model: &App) -> impl Iterator<Item = u32> + '_ {
        ROWS.into_iter().filter(move |&group| match group {
            WINDOWS_IN | WINDOWS_OUT => model.tab() == WINDOWS_TAB && model.count(group) != 0,
            AUX_IN | AUX_OUT => model.tab() != WINDOWS_TAB && model.tab_visible(model.tab()),
            _ => true,
        })
    }

    pub(super) fn compact(group: u32, height: i32) -> bool {
        // WDM rows need a delay strip under the same channel and header area.
        let has_delay_strip = matches!(group, SPEAKERS_IN | MIX_OUT);
        height < 48 + DELAY_STRIP_HEIGHT * i32::from(has_delay_strip)
    }

    pub(super) fn column_x(self, boundary: i32) -> i32 {
        GRID_MARGIN + (self.w - 2 * GRID_MARGIN) * boundary / i32::from(WDM_COLUMNS)
    }

    pub(super) fn channel_row(self, group: u32, model: &App) -> ChannelRow {
        let count = model.count(group);
        // Keep driver pins aligned with their host columns. The right half of
        // a NETWORK row is reserved for its address and transport controls.
        let columns = match group {
            SPEAKERS_IN | MIX_OUT => WDM_COLUMNS,
            AUX_IN | AUX_OUT if model.tab() != LOOPER_TAB => WDM_COLUMNS,
            DRIVER_IN | DRIVER_OUT => count.max(model.channels as u8).max(16),
            _ => count.max(8),
        };
        let (top, bottom) = self.row(group, model);
        let windows_lanes = matches!(group, WINDOWS_IN | WINDOWS_OUT).then(|| {
            (0..count)
                .filter(|&i| model.windows_port(Pin(group, i)).is_some())
                .fold(0, |mask, i| mask | (1 << i))
        });
        let (header, inset) = if windows_lanes.is_some() {
            (4, 5)
        } else if Self::compact(group, bottom - top) {
            (20, 3)
        } else {
            (25, 6)
        };
        ChannelRow {
            count,
            windows_lanes,
            columns: i32::from(columns),
            width: self.w - 2 * GRID_MARGIN,
            top: top + header,
            bottom: bottom
                - if matches!(group, SPEAKERS_IN | MIX_OUT) {
                    32
                } else {
                    inset
                },
        }
    }

    pub(crate) fn cell(self, pin: Pin, model: &App) -> Area {
        self.channel_row(pin.0, model).cell(pin.1)
    }

    pub fn hovered_pin(self, pointer: Pt, model: &App) -> Option<Pin> {
        Layout::rows(model).find_map(|group| {
            self.channel_row(group, model)
                .hit(pointer)
                .map(|i| Pin(group, i))
        })
    }

    pub fn pin(self, pointer: Pt, model: &App) -> Option<Pin> {
        // Read-only racks still have meters, but cannot start or accept a cable.
        self.hovered_pin(pointer, model)
            .filter(|pin| model.editable_group(pin.0))
    }

    pub fn wire(self, pointer: Pt, model: &App) -> Option<(Route, Pin)> {
        const RADIUS: i32 = 5;
        if !model.flow || model.routes.is_empty() {
            return None;
        }
        let grid = RoutingGrid::new(self, model);
        let mut best = None;
        let mut distance = f64::from(RADIUS);
        // All wires between the same two rows span the same Y range, even
        // when the first channel in the run is hidden. Keep the draw order.
        let candidates = model
            .routes
            .chunk_by(|first, next_route| {
                first.group == next_route.group && first.bank == next_route.bank
            })
            .filter(|run| {
                if !model.editable_group(run[0].group) {
                    return false;
                }
                let [y, end_y] = ends(run[0]).map(|first_pin| grid.dot(first_pin).1);
                pointer.1 > y.min(end_y) - RADIUS && pointer.1 < y.max(end_y) + RADIUS
            });
        for &route in candidates.flatten() {
            let Some([(x, y), (end_x, end_y)]) = grid.endpoints(route) else {
                continue;
            };
            if pointer.0 <= x.min(end_x) - RADIUS || pointer.0 >= x.max(end_x) + RADIUS {
                continue;
            }
            let (dx, dy) = ((end_x - x) as f64, (end_y - y) as f64);
            let (mx, my) = ((pointer.0 - x) as f64, (pointer.1 - y) as f64);
            // Project onto the finite cable segment. The nearer half selects the end to move.
            let projection = ((mx * dx + my * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
            let distance_to_wire = (mx - projection * dx).hypot(my - projection * dy);
            if distance_to_wire >= f64::from(RADIUS) {
                continue;
            }
            // Endpoints and mouse coordinates are rounded to whole pixels.
            // Prefer the selection only within one pixel of a crossing.
            let score = if Some(route) == model.selected {
                distance_to_wire - 1.
            } else {
                distance_to_wire
            };
            if score < distance {
                let [first_pin, last_pin] = ends(route);
                best = Some((
                    route,
                    if projection < 0.5 {
                        first_pin
                    } else {
                        last_pin
                    },
                ));
                distance = score;
                if score < 0. {
                    break;
                }
            }
        }
        best
    }

    pub fn controls(self, model: &App) -> Vec<(Area, Action, String, bool)> {
        let mut items = Vec::new();
        self.visit_controls(model, |area, action, label, enabled| {
            items.push((area, action, label(), enabled()));
        });
        items
    }

    // Mouse movement needs only hit areas and whether a reset button is live.
    // Avoid formatting text and comparing an entire OAS document for every pixel.
    pub fn hover(self, model: &App, pointer: Pt) -> (Option<Action>, bool) {
        let mut result = (None, false);
        self.visit_controls(model, |area, action, _, enabled| {
            if result.0.is_none() && inside(pointer, area) {
                result = (Some(action), action.is_reset() && enabled());
            }
        });
        result
    }

    fn visit_controls(
        self,
        model: &App,
        mut add: impl FnMut(Area, Action, &dyn Fn() -> String, &dyn Fn() -> bool),
    ) {
        use asio_link_host::tr;
        use std::cell::LazyCell;
        use Action::*;
        let (width, height) = (self.w, self.h);
        let ready = || !model.switching;
        let always = || true;
        let dirty = LazyCell::new(|| model.dirty());
        add((58, 10, 180, 43), Tool, &|| tr!(MENU_F4).into(), &ready);
        add((14, 59, 146, 88), Devices, &|| tr!(TOOLS).into(), &ready);
        add((154, 59, 191, 88), Record, &String::new, &|| {
            crate::devices::record_enabled(model)
        });
        add(
            (width - 170, 9, width - 16, 44),
            Audio,
            &|| {
                if model.switching {
                    tr!(WAITING_BUTTON)
                } else if crate::live::daw_running(model) {
                    "●  DAW"
                } else if model.live.as_ref().is_some_and(|session| session.started) {
                    tr!(STOP_BUTTON)
                } else {
                    tr!(START_BUTTON)
                }
                .into()
            },
            &|| crate::live::can_toggle(model),
        );
        add(
            (width - 146, 59, width - 109, 88),
            SaveAs,
            &String::new,
            &always,
        );
        add(
            (199, 59, width - 197, 88),
            Profiles,
            &|| format!("{}{}", if *dirty { "●  " } else { "" }, model.label()),
            &ready,
        );
        add(
            (width - 189, 59, width - 152, 88),
            Save,
            &String::new,
            &|| *dirty,
        );
        add((width - 96, 59, width - 59, 88), Flow, &String::new, &ready);
        add(
            (width - 53, 59, width - 16, 88),
            Undo,
            &String::new,
            &|| !model.undo.is_empty(),
        );
        if let Some(route) = model.selected {
            add(
                (width - 217, height - 36, width - 16, height - 8),
                Gain,
                &|| asio_link_host::local_format!(FMT_LEVEL, db(route.level)),
                &always,
            )
        }
        if let Some(tag) = crate::updates::available() {
            add(
                (width - 530, 10, width - 385, 43),
                Update,
                &|| format!("↑  {tag}"),
                &ready,
            );
        }
        if let Some(live) = model
            .live
            .as_ref()
            .filter(|session| session.primary.is_some())
        {
            add(
                (width - 217, 10, width - 181, 43),
                ResetAsio,
                &|| "R".into(),
                &|| {
                    live.started
                        && !model.switching
                        && live.requested_driver().is_none()
                        && matches!(live.activity.daw_progress, Some((1, _)))
                },
            );
        }
        let y = self.row(AUX_IN, model).0;
        let counts = LazyCell::new(|| {
            let mut counts = [0usize; TAB_IDS.len()];
            for (id, _) in model.tab_routes() {
                counts[tab_index(id)] += 1;
            }
            counts
        });
        for (i, (id, label)) in model.tabs().enumerate() {
            let x = GRID_MARGIN + i as i32 * (TAB_WIDTH + CONTROL_GAP);
            add(
                (x, y - 33, x + TAB_WIDTH, y - 4),
                Rack(id),
                &|| {
                    let route_count = counts[tab_index(id)];
                    if route_count == 0 {
                        label.into()
                    } else {
                        format!("{label}   ·   {route_count}")
                    }
                },
                &|| {
                    !model.switching
                        && model.tab() != id
                        && (model.tab_available(id) || model.live.is_none())
                },
            );
        }
        for group in Layout::rows(model)
            .filter(|&group| !matches!(group, HOST_IN | HOST_OUT | WINDOWS_IN | WINDOWS_OUT))
        {
            let (y, row_bottom) = self.row(group, model);
            let compact = Self::compact(group, row_bottom - y);
            let (top, bottom) = if compact {
                (y + 1, y + 19)
            } else {
                (y + 2, y + 23)
            };
            if matches!(group, AUX_IN | AUX_OUT) && model.preview.is_some() {
                continue;
            }
            if group != DRIVER_OUT {
                add(
                    (width - 302, top, width - 208, bottom),
                    Master(group),
                    &|| db(model.profile.group_level(group).unwrap()),
                    &always,
                );
            }
            for bank in 0..2 {
                let x = width - 202 + (90 + CONTROL_GAP) * bank;
                add(
                    (x, top, x + 90, bottom),
                    Map(group, bank as u8),
                    &|| {
                        if bank == 0 {
                            "HOST IN   ▾"
                        } else {
                            "HOST OUT   ▾"
                        }
                        .into()
                    },
                    &always,
                );
            }
            if matches!(group, AUX_IN | AUX_OUT) && model.tab() != LOOPER_TAB {
                let job_index = if group == AUX_IN {
                    crate::live::NETWORK_IN_JOB
                } else {
                    crate::live::NETWORK_OUT_JOB
                };
                let job = model
                    .live
                    .as_ref()
                    .and_then(|session| session.jobs[job_index].as_ref());
                if group == AUX_IN {
                    let delay = model.delay(AUX_IN, 0);
                    add(
                        (width - 441, top, width - 344, bottom),
                        Delay(AUX_IN, 0),
                        &|| format!("{delay:.1} ms"),
                        &|| delay.is_finite(),
                    );
                    add(
                        (width - 340, top, width - 308, bottom),
                        ResetNetwork,
                        &|| "R".into(),
                        &|| {
                            !model.switching
                                && delay.is_finite()
                                && job.is_some_and(|job| job.status() == crate::devices::JOB_ACTIVE)
                        },
                    );
                }
                add(
                    if compact {
                        (width - 158, y + 20, width - 20, row_bottom - 3)
                    } else {
                        (width - 158, y + 28, width - 20, row_bottom - 9)
                    },
                    Net(group),
                    &|| {
                        match job {
                            Some(job) if job.lost() != 0 => tr!(LOSS_STOP),
                            Some(job) if job.status() == crate::devices::JOB_FAILED => {
                                tr!(ERROR_STOP)
                            }
                            Some(job) if job.status() == crate::devices::JOB_ACTIVE => tr!(STOP),
                            Some(_) => tr!(WAITING_STOP),
                            None => tr!(OFFLINE),
                        }
                        .into()
                    },
                    &always,
                );
            }
            if matches!(group, SPEAKERS_IN | MIX_OUT) {
                let device_width = i32::from(model.wdm_width());
                for slot in 0..i32::from(WDM_COLUMNS) / device_width {
                    add(
                        (
                            self.column_x(slot * device_width),
                            row_bottom - 31,
                            self.column_x((slot + 1) * device_width),
                            row_bottom - 1,
                        ),
                        Delay(group, slot as usize),
                        &|| {
                            let delay_ms = model.delay(group, slot as usize);
                            if delay_ms.is_finite() {
                                format!("{}ms", (delay_ms * 100.).round() / 100.)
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
        let mut model = App::new();
        model.channels = 64;
        model.prefs.inputs = 64;
        model.prefs.outputs = 64;
        let layout = Layout::for_client(924, 531, 96);
        assert_eq!(layout.row(SPEAKERS_IN, &model), (99, 174));
        assert_eq!(layout.row(MIX_OUT, &model), (370, 446));
        assert_eq!(layout.row(AUX_IN, &model).0, 486);
        for inputs in [false, true] {
            model.windows.inputs[3] = inputs.then(|| endpoint("in", 2));
            for outputs in [false, true] {
                model.windows.outputs[3] = outputs.then(|| endpoint("out", 2));
                for tabs in [false, true] {
                    model.prefs.network = tabs;
                    model.prefs.looper = tabs;
                    model.prefs.net2 = tabs;
                    model.sync_tabs();
                    if inputs || outputs {
                        model.show_pair(WINDOWS_TAB).unwrap();
                    }
                    let mut bottom = 99;
                    for group in Layout::rows(&model) {
                        let (top, end) = layout.row(group, &model);
                        let first_aux = group == AUX_IN
                            || group == WINDOWS_IN
                            || (group == WINDOWS_OUT && !inputs);
                        assert_eq!(top, bottom + if first_aux { 40 } else { 0 });
                        let (_, y, _, z) = layout.cell(Pin(group, 0), &model);
                        assert!(y >= top && z - y >= 15 && z <= end, "row {group}");
                        bottom = end;
                    }
                    assert_eq!(bottom, layout.h - 44);
                    for (rect, action, _, _) in layout.controls(&model) {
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
        let mut model = App::new();
        model.channels = 64;
        model.prefs.inputs = 64;
        model.prefs.outputs = 64;
        model.windows.inputs[1] = Some(endpoint("mic", 1));
        model.windows.inputs[3] = Some(endpoint("stereo", 2));
        model.windows.outputs[2] = Some(endpoint("speakers", 2));
        model.show_pair(WINDOWS_TAB).unwrap();
        let layout = Layout::for_client(924, 531, 96);
        for group in [WINDOWS_IN, WINDOWS_OUT] {
            for i in 0..8 {
                let pin = Pin(group, i);
                let area = layout.cell(pin, &model);
                let expected = model.windows_port(pin).map(|_| pin);
                assert_eq!(layout.pin(connector(group, area), &model), expected);
                assert_eq!(layout.pin((area.0 - 1, area.1), &model), None);
            }
        }
        for (port, bus) in [
            (Pin(WINDOWS_IN, 2), Pin(HOST_IN, 63)),
            (Pin(WINDOWS_OUT, 5), Pin(HOST_OUT, 63)),
        ] {
            let grid = RoutingGrid::new(layout, &model);
            let origin = grid.dot(port);
            model.begin(layout.pin(origin, &model).unwrap(), None, origin);
            model.drop_at(layout.pin(grid.dot(bus), &model));
            let route = model.selected.unwrap();
            assert_eq!(ends(route), [port, bus]);
            assert_eq!(layout.wire(origin, &model), Some((route, port)));
            assert!(grid.endpoints(Route { row: 3, ..route }).is_none());
            assert!(grid.endpoints(Route { row: 0, ..route }).is_none());
        }
        let grid = RoutingGrid::new(layout, &model);
        let pin = Pin(WINDOWS_IN, 7);
        assert_eq!(layout.pin(grid.dot(pin), &model), Some(pin));
        assert_eq!(layout.pin(grid.dot(Pin(AUX_IN, 0)), &model), None);
        crate::view::meter_cells(&model, layout, [u64::MAX; 12], |area| {
            assert!(!inside(grid.dot(pin), area));
        });
        model.show_pair(NETWORK_TAB).unwrap();
        model.prefs.net2 = true;
        model.preview = Some(8);
        let hidden = RoutingGrid::new(layout, &model);
        assert_ne!(layout.pin(grid.dot(pin), &model), Some(pin));
        for &r in &model.windows.routes {
            assert!(hidden.endpoints(r).is_none());
            assert!(layout.wire(grid.dot(ends(r)[0]), &model).is_none());
        }
        model.show_pair(WINDOWS_TAB).unwrap();
        assert!(model.preview.is_none());
        assert_eq!(layout.pin(grid.dot(pin), &model), Some(pin));
    }

    #[test]
    fn hit_testing_matches_drawn_channels_including_gutters() {
        let mut model = App::new();
        model.prefs.network = true;
        model.prefs.looper = true;
        for (width, height, dpi, channels, preview) in [
            (924, 531, 96, 32, None),
            (1777, 1073, 144, 64, None),
            (1183, 707, 96, 64, Some(6)),
        ] {
            let layout = Layout::for_client(width, height, dpi);
            model.channels = channels;
            model.prefs.inputs = channels;
            model.prefs.outputs = channels / 2;
            model.preview = preview;
            for group in Layout::rows(&model) {
                let (_, top, _, bottom) = layout.cell(Pin(group, 0), &model);
                let mut expected = vec![None; layout.w as usize];
                if preview.is_none() || !matches!(group, AUX_IN | AUX_OUT) {
                    for i in 0..model.count(group) {
                        let channel = Pin(group, i);
                        let (left, _, right, _) = layout.cell(channel, &model);
                        expected[left as usize..right as usize].fill(Some(channel));
                    }
                }
                for (x, pin) in expected.into_iter().enumerate() {
                    for (y, hit) in [
                        (top - 1, None),
                        (top, pin),
                        (bottom - 1, pin),
                        (bottom, None),
                    ] {
                        assert_eq!(
                            layout.pin((x as i32, y), &model),
                            hit,
                            "group {group}, {x}, {y}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn driver_connectors_mirror_each_other_and_stay_inside_the_channel() {
        let mut model = App::new();
        let route = Route {
            group: 1,
            bank: 0,
            row: 0,
            column: 0,
            level: 256,
        };
        model.routes = vec![route];
        for channels in [2, 16, 32, 64] {
            model.channels = channels;
            for (width, height, dpi) in [(924, 531, 96), (1180, 704, 96), (1777, 1073, 144)] {
                let layout = Layout::for_client(width, height, dpi);
                let grid = RoutingGrid::new(layout, &model);
                let offset = |group| {
                    let pin = Pin(group, 0);
                    let (left, _, right, _) = layout.cell(pin, &model);
                    let dot = grid.dot(pin);
                    assert_eq!(layout.pin(dot, &model), Some(pin));
                    dot.0 - (left + right) / 2
                };
                assert!(offset(1) < 0);
                assert_eq!(offset(1), -offset(DRIVER_OUT));
                assert_eq!(offset(6), 0);
                assert_eq!(offset(7), 0);
                let input = Pin(DRIVER_IN, 0);
                assert_eq!(layout.wire(grid.dot(input), &model), Some((route, input)));
            }
        }
    }

    #[test]
    fn wire_bounds_follow_the_bank_even_when_the_first_route_is_hidden() {
        let mut model = App::new();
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
        model.routes = vec![Route { bank: 0, ..hidden }, hidden, visible];
        let grid = RoutingGrid::new(layout, &model);
        assert!(grid.endpoints(hidden).is_none());
        for (pin, outward) in ends(visible).into_iter().zip([-1, 1]) {
            let (x, y) = grid.dot(pin);
            assert_eq!(
                layout.wire((x, y + outward * 4), &model),
                Some((visible, pin))
            );
            assert_eq!(layout.wire((x, y + outward * 5), &model), None);
        }
    }

    #[test]
    fn selected_wire_wins_at_a_crossing_and_hidden_routes_are_ignored() {
        let mut model = App::new();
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
        model.routes = vec![left, right];
        let grid = RoutingGrid::new(layout, &model);
        let [(x, y), (u, v)] = grid.endpoints(left).unwrap();
        let cross = ((x + u) / 2, (y + v) / 2);
        for route in [left, right] {
            model.selected = Some(route);
            assert_eq!(layout.wire(cross, &model).unwrap().0, route);
            let neighbor = if route == left { right } else { left };
            let [(x, y), (u, v)] = grid.endpoints(neighbor).unwrap();
            let near = ((x * 3 + u * 2) / 5, (y * 3 + v * 2) / 5);
            assert_eq!(layout.wire(near, &model).unwrap().0, neighbor);
            for pin in ends(route) {
                assert_eq!(layout.wire(grid.dot(pin), &model), Some((route, pin)));
            }
        }
        model.flow = false;
        assert_eq!(layout.wire(cross, &model), None);
    }
}
