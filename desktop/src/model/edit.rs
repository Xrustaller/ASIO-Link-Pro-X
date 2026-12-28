use super::windows_audio::windows_group;
use super::*;
use asio_link_core::oas::Document;

fn write_gain(bytes: &mut [u8], base: usize, value: f64) {
    let offset = base + GROUP_GAIN;
    bytes[offset..offset + size_of::<i32>()].copy_from_slice(&(value as i32).to_le_bytes());
}

// Inverse of ends(). A drag can start at either end of the connection.
fn route_between(from: Pin, to: Pin, level: i32) -> Route {
    debug_assert_ne!(from.bus(), to.bus());
    let (rack, host) = if to.bus() { (from, to) } else { (to, from) };
    Route {
        group: rack.0,
        row: rack.1,
        bank: (host.0 - HOST_IN) as u8,
        column: host.1,
        level,
    }
}

impl App {
    pub fn toggle_sync(&mut self) {
        let before = self.profile.bytes().to_vec();
        let mut bytes = before.clone();
        let offset = self.block(AUX_IN) + NETWORK_SYNC;
        bytes[offset] = u8::from(bytes[offset] == 0);
        self.profile = Profile::parse(bytes).unwrap();
        self.commit(before)
    }

    pub fn network(&mut self, group: u32, address: &str, rate: u32, bits: u16, delay: f64) {
        let before = self.profile.bytes().to_vec();
        let mut bytes = before.clone();
        let base = self.block(group);
        let address_start = base + NETWORK_ADDRESS;
        bytes[address_start..address_start + ADDRESS_BYTES].fill(0);
        bytes[address_start..address_start + address.len()].copy_from_slice(address.as_bytes());
        if group == AUX_OUT {
            bytes[base + NETWORK_BITS..base + NETWORK_RATE]
                .copy_from_slice(&(bits as u32).to_le_bytes());
            bytes[base + NETWORK_RATE..base + NETWORK_RATE + size_of::<u32>()]
                .copy_from_slice(&rate.to_le_bytes());
        } else {
            bytes[base + NETWORK_DELAY..base + WDM_DELAYS].copy_from_slice(&delay.to_le_bytes())
        }
        self.profile = Profile::parse(bytes).unwrap();
        self.commit(before)
    }

    pub(super) fn push_undo(&mut self, snapshot: Vec<u8>) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo
            .push_back((self.rack, snapshot, self.windows.clone()));
    }

    fn commit(&mut self, before: Vec<u8>) {
        if before != self.profile.bytes() {
            self.push_undo(self.canonical(&before));
            self.refresh()
        }
    }

    fn apply_undo(&mut self, document: &Document) -> Result<(), String> {
        // A live auxiliary tab is a preview. Compare the canonical main rack
        // and all other records before using the knob's live delay operation.
        let start = self.delay_offset(AUX_IN, 0);
        let end = start + DELAY_BYTES;
        if let Some(live) = self
            .live
            .as_mut()
            .filter(|live| live.jobs[crate::live::NETWORK_IN_JOB].is_some())
        {
            let current = self.profile.bytes();
            let previous = document.main.bytes();
            if self.rack == NETWORK_TAB
                && current[start..end] != previous[start..end]
                && current[..start] == previous[..start]
                && current[end..] == previous[end..]
                && self.extra == document.extra
            {
                let delay = f64::from_le_bytes(previous[start..end].try_into().unwrap());
                return live.network_delay(delay).map_err(|error| error.to_string());
            }
        }
        self.apply_document(&document.main, &document.extra)
    }

    pub fn undo(&mut self) {
        if self.live.is_none() {
            if let Some((rack, bytes, windows)) = self.undo.pop_back() {
                if self.windows.inputs != windows.inputs || self.windows.outputs != windows.outputs
                {
                    self.windows_names.invalidate();
                }
                self.windows = windows;
                self.show_document(bytes, rack);
                self.sync_tabs();
            }
            return;
        }
        // Undo snapshots use canonical rack order. Keep the current document
        // and history intact until the running graph accepts the replacement.
        let Some((_, bytes, windows)) = self.undo.back() else {
            return;
        };
        let Ok(document) = Document::parse(bytes.clone()) else {
            self.note = asio_link_host::tr!(INVALID_OAS_PROFILE_STRUCTURE).into();
            return;
        };
        let windows = windows.clone();
        let result = if windows == self.windows {
            self.apply_undo(&document)
        } else {
            self.apply_mix(&document.main, &document.extra, &windows)
        };
        if let Err(message) = result {
            self.note = message;
            return;
        }
        self.undo.pop_back();
        self.windows = windows;
        self.profile = document.main;
        self.extra = document.extra;
        self.rack = NETWORK_TAB;
        self.refresh_controls();
        self.sync_tabs();
    }

    pub fn reset_delay(&mut self, group: u32, pair: usize) {
        let knob = Knob {
            group,
            pair: Some(pair),
            initial: self.delay(group, pair),
            y: 0,
        };
        self.knob = Some(knob);
        self.write_knob(knob, if group == SPEAKERS_IN { 0. } else { 25. });
        self.finish_turn(false);
    }

    pub fn turn(&mut self, y: i32) -> bool {
        let Some(knob) = self.knob else { return false };
        const PIXELS_PER_STEP: i32 = 3;
        let steps = (y - knob.y) / PIXELS_PER_STEP;
        let value = if steps == 0 {
            knob.initial
        } else if knob.pair.is_some() {
            // Delay changes by one millisecond per step. NETWORK has a wider range.
            let limit_ms = if knob.group == AUX_IN { 250. } else { 50. };
            (knob.initial + f64::from(steps)).clamp(-limit_ms, limit_ms)
        } else {
            // The original rack control traverses 0..256 in 100 linear steps.
            (knob.initial - f64::from(steps) * f64::from(UNITY) / 100.)
                .clamp(0., f64::from(UNITY))
                .trunc()
        };
        if self.knob_value(knob).to_bits() == value.to_bits() {
            return false;
        }
        self.write_knob(knob, value);
        true
    }

    fn knob_value(&self, knob: Knob) -> f64 {
        match knob.pair {
            Some(pair) => self.delay(knob.group, pair),
            None => self.profile.group_level(knob.group).unwrap() as f64,
        }
    }

    fn knob_bytes(&self, knob: Knob, value: f64) -> Vec<u8> {
        let mut bytes = self.profile.bytes().to_vec();
        let base = self.block(knob.group);
        if let Some(pair) = knob.pair {
            let offset = self.delay_offset(knob.group, pair);
            bytes[offset..offset + DELAY_BYTES].copy_from_slice(&value.to_le_bytes());
        } else {
            write_gain(&mut bytes, base, value);
        }
        bytes
    }

    fn write_knob(&mut self, knob: Knob, value: f64) {
        if let (SPEAKERS_IN | MIX_OUT, Some(pair)) = (knob.group, knob.pair) {
            self.profile.set_wdm_delay(knob.group, pair, value).unwrap();
        } else {
            self.profile = Profile::parse(self.knob_bytes(knob, value)).unwrap();
        }
        if knob.group != AUX_IN || knob.pair.is_none() {
            self.measure();
        }
    }

    pub fn finish_turn(&mut self, cancel: bool) {
        let Some(knob) = self.knob.take() else { return };
        if self.knob_value(knob).to_bits() == knob.initial.to_bits() {
            return;
        }
        if cancel {
            self.write_knob(knob, knob.initial);
            return;
        }
        if knob.group == AUX_IN && knob.pair.is_some() {
            let delay = self.knob_value(knob);
            if let Some(live) = self
                .live
                .as_mut()
                .filter(|live| live.jobs[crate::live::NETWORK_IN_JOB].is_some())
            {
                if let Err(error) = live.network_delay(delay) {
                    self.write_knob(knob, knob.initial);
                    self.note = error.to_string();
                    return;
                }
            }
        }
        let before = self.knob_bytes(knob, knob.initial);
        self.push_undo(self.canonical(&before));
    }

    pub fn parameter(&mut self, group: u32, pair: Option<usize>, value: f64) {
        let before = self.profile.bytes().to_vec();
        let mut bytes = before.clone();
        let base = self.block(group);
        if let Some(pair) = pair {
            // The index after the final WDM pair targets every pair.
            const PAIR_COUNT: usize = 16;
            for pair_index in 0..PAIR_COUNT {
                if pair_index == pair || pair == PAIR_COUNT {
                    let offset = base + WDM_DELAYS + DELAY_BYTES * pair_index;
                    bytes[offset..offset + DELAY_BYTES].copy_from_slice(&value.to_le_bytes())
                }
            }
        } else {
            write_gain(&mut bytes, base, value)
        }
        self.profile = Profile::parse(bytes).unwrap();
        self.commit(before)
    }

    pub fn edit(&mut self, level: i32) {
        if let Some(mut route) = self.selected {
            route.level = level;
            if windows_group(route.group) {
                if !self.change_windows_route(None, route) {
                    return;
                }
            } else {
                let before = self.profile.bytes().to_vec();
                self.profile.set(route).unwrap();
                self.commit(before);
            }
            self.selected = (level >= 0).then_some(route)
        }
    }

    // A route's identity is independent of its gain.
    fn existing_route(&self, route: Route) -> Option<Route> {
        let pins = ends(route);
        self.routes
            .iter()
            .copied()
            .find(|candidate| ends(*candidate) == pins)
    }

    pub fn map(&mut self, group: u32, bank: u8, clear: bool) {
        let before = self.profile.bytes().to_vec();
        if clear {
            for &route in &self.routes {
                if route.group == group && route.bank == bank {
                    self.profile
                        .set(Route {
                            level: DISCONNECTED,
                            ..route
                        })
                        .unwrap()
                }
            }
        } else {
            let host = HOST_IN + u32::from(bank);
            for channel in 0..self.count(group).min(self.count(host)) {
                let route = route_between(Pin(group, channel), Pin(host, channel), UNITY);
                if self.existing_route(route).is_none() {
                    self.profile.set(route).unwrap()
                }
            }
        }
        self.commit(before)
    }

    fn cable_at(&self, pin: Pin) -> Option<Route> {
        let visible = |route: &Route| {
            let pins = ends(*route);
            pins.contains(&pin)
                && self.editable_group(route.group)
                && pins.iter().all(|endpoint| self.has_pin(*endpoint))
        };
        // A shared endpoint alone does not identify which cable to extend.
        self.selected.filter(visible).or_else(|| {
            let mut candidates = self.routes.iter().copied().filter(visible);
            let first = candidates.next()?;
            candidates.next().is_none().then_some(first)
        })
    }

    fn extend_route(&self, drag: Drag, to: Pin) -> Option<Route> {
        // Rack-to-rack gestures share a HOST channel. In either direction
        // prefer the source feed over an unrelated return on the output.
        let (route, target) = if to.input() && (!drag.origin.input() || drag.cable.is_none()) {
            (self.cable_at(to)?, drag.origin)
        } else {
            (drag.cable?, to)
        };
        let [rack, host] = ends(route);
        let fixed = if target.bus() { rack } else { host };
        let level = if drag.origin.input() == to.input() {
            route.level
        } else {
            // The input gain has already been applied before the split.
            UNITY
        };
        Some(route_between(fixed, target, level))
    }

    pub fn begin(&mut self, origin: Pin, wire: Option<Route>, xy: (i32, i32)) {
        let cable = wire.or_else(|| self.cable_at(origin));
        self.selected = cable;
        self.drag = Some(Drag {
            origin,
            cable,
            wire: wire.is_some(),
            xy,
            delete_at: None,
        });
        self.note.clear();
    }

    pub fn drop_at(&mut self, pin: Option<Pin>) {
        let Some(drag) = self.drag.take() else { return };
        if let Some((_, route)) = drag
            .delete_at
            .filter(|_| pin.is_none_or(|endpoint| endpoint == drag.origin))
        {
            self.selected = Some(route);
            self.edit(DISCONNECTED);
            return;
        }
        let Some(to) = pin else { return };
        if to == drag.origin {
            return;
        }
        // A pin starts an additional route. Only a cable grabbed by its line
        // can move, and an output must never replace the input feeding its bus.
        let route = if to.bus() == drag.origin.bus() {
            let Some(route) = self.extend_route(drag, to) else {
                self.note = asio_link_host::tr!(SELECT_A_CONNECTION).into();
                return;
            };
            route
        } else if drag.wire {
            return;
        } else {
            route_between(drag.origin, to, UNITY)
        };
        if let Some(existing) = self.existing_route(route) {
            self.selected = Some(existing);
            self.note = asio_link_host::tr!(CONNECTION_ALREADY_EXISTS).into();
            return;
        }
        let previous = drag
            .cable
            .filter(|_| drag.wire && drag.origin.input() == to.input());
        if windows_group(route.group)
            || previous.is_some_and(|candidate| windows_group(candidate.group))
        {
            if self.change_windows_route(previous, route) {
                self.selected = Some(route);
            }
            return;
        }
        let before = self.profile.bytes().to_vec();
        if let Some(previous) = previous {
            self.profile
                .set(Route {
                    level: DISCONNECTED,
                    ..previous
                })
                .unwrap();
        }
        self.profile.set(route).unwrap();
        self.commit(before);
        self.selected = Some(route)
    }
}

#[cfg(test)]
mod tests;
