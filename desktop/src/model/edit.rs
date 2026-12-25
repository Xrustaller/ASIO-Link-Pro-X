use super::windows_audio::windows_group;
use super::*;
use asio_link_core::oas::Document;

const UNITY_GAIN: i32 = 256;

// Inverse of ends(). A drag can start at either end of the connection.
fn route_between(from: Pin, to: Pin, level: i32) -> Route {
    debug_assert_ne!(from.bus(), to.bus());
    let (rack, host) = if to.bus() { (from, to) } else { (to, from) };
    Route {
        group: rack.0,
        row: rack.1,
        bank: (host.0 - 6) as u8,
        column: host.1,
        level,
    }
}

impl App {
    pub fn toggle_sync(&mut self) {
        let old = self.profile.bytes().to_vec();
        let mut b = old.clone();
        let offset = self.block(4) + 0x8011;
        b[offset] = u8::from(b[offset] == 0);
        self.profile = Profile::parse(b).unwrap();
        self.commit(old)
    }
    pub fn network(&mut self, g: u32, addr: &str, rate: u32, bits: u16, delay: f64) {
        let old = self.profile.bytes().to_vec();
        let mut b = old.clone();
        let o = self.block(g);
        b[o + 0x8012..o + 0x8092].fill(0);
        b[o + 0x8012..o + 0x8012 + addr.len()].copy_from_slice(addr.as_bytes());
        if g == 5 {
            b[o + 0x8094..o + 0x8098].copy_from_slice(&(bits as u32).to_le_bytes());
            b[o + 0x8098..o + 0x809c].copy_from_slice(&rate.to_le_bytes());
        } else {
            b[o + 0x80a0..o + 0x80a8].copy_from_slice(&delay.to_le_bytes())
        }
        self.profile = Profile::parse(b).unwrap();
        self.commit(old)
    }
    pub(super) fn push_undo(&mut self, snapshot: Vec<u8>) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo
            .push_back((self.rack, snapshot, self.windows.clone()));
    }
    fn commit(&mut self, old: Vec<u8>) {
        if old != self.profile.bytes() {
            self.push_undo(self.canonical(&old));
            self.refresh()
        }
    }
    fn apply_undo(&mut self, doc: &Document) -> Result<(), String> {
        // A live auxiliary tab is a preview. Compare the canonical main rack
        // and all other records before using the knob's live delay operation.
        let start = self.delay_offset(4, 0);
        let end = start + 8;
        if let Some(live) = self.live.as_mut().filter(|l| l.jobs[1].is_some()) {
            let current = self.profile.bytes();
            let previous = doc.main.bytes();
            if self.rack == 4
                && current[start..end] != previous[start..end]
                && current[..start] == previous[..start]
                && current[end..] == previous[end..]
                && self.extra == doc.extra
            {
                let delay = f64::from_le_bytes(previous[start..end].try_into().unwrap());
                return live.network_delay(delay).map_err(|e| e.to_string());
            }
        }
        self.apply_document(&doc.main, &doc.extra)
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
        let Ok(doc) = Document::parse(bytes.clone()) else {
            self.note = asio_link_host::tr!(INVALID_OAS_PROFILE_STRUCTURE).into();
            return;
        };
        let windows = windows.clone();
        let result = if windows == self.windows {
            self.apply_undo(&doc)
        } else {
            self.apply_mix(&doc.main, &doc.extra, &windows)
        };
        if let Err(message) = result {
            self.note = message;
            return;
        }
        self.undo.pop_back();
        self.windows = windows;
        self.profile = doc.main;
        self.extra = doc.extra;
        self.rack = 4;
        self.refresh_controls();
        self.sync_tabs();
    }
    pub fn reset_delay(&mut self, group: u32, pair: usize) {
        let k = Knob {
            group,
            pair: Some(pair),
            initial: self.delay(group, pair),
            y: 0,
        };
        self.knob = Some(k);
        self.write_knob(k, if group == 2 { 0. } else { 25. });
        self.finish_turn(false);
    }
    pub fn turn(&mut self, y: i32) -> bool {
        let Some(k) = self.knob else { return false };
        let steps = (y - k.y) / 3;
        let value = if steps == 0 {
            k.initial
        } else if k.pair.is_some() {
            let limit = if k.group == 4 { 250. } else { 50. };
            (k.initial + f64::from(steps)).clamp(-limit, limit)
        } else {
            // The original rack control traverses 0..256 in 100 linear steps.
            (k.initial - f64::from(steps) * 256. / 100.)
                .clamp(0., 256.)
                .trunc()
        };
        if self.knob_value(k).to_bits() == value.to_bits() {
            return false;
        }
        self.write_knob(k, value);
        true
    }
    fn knob_value(&self, k: Knob) -> f64 {
        match k.pair {
            Some(pair) => self.delay(k.group, pair),
            None => self.profile.group_level(k.group).unwrap() as f64,
        }
    }
    fn knob_bytes(&self, k: Knob, value: f64) -> Vec<u8> {
        let mut b = self.profile.bytes().to_vec();
        let base = self.block(k.group);
        if let Some(pair) = k.pair {
            let pos = self.delay_offset(k.group, pair);
            b[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
        } else {
            b[base + 12..base + 16].copy_from_slice(&(value as i32).to_le_bytes());
        }
        b
    }
    fn write_knob(&mut self, k: Knob, value: f64) {
        if let (2 | 3, Some(pair)) = (k.group, k.pair) {
            self.profile.set_wdm_delay(k.group, pair, value).unwrap();
        } else {
            self.profile = Profile::parse(self.knob_bytes(k, value)).unwrap();
        }
        if k.group != 4 || k.pair.is_none() {
            self.measure();
        }
    }
    pub fn finish_turn(&mut self, cancel: bool) {
        let Some(k) = self.knob.take() else { return };
        if self.knob_value(k).to_bits() == k.initial.to_bits() {
            return;
        }
        if cancel {
            self.write_knob(k, k.initial);
            return;
        }
        if k.group == 4 && k.pair.is_some() {
            let delay = self.knob_value(k);
            if let Some(l) = self.live.as_mut().filter(|l| l.jobs[1].is_some()) {
                if let Err(e) = l.network_delay(delay) {
                    self.write_knob(k, k.initial);
                    self.note = e.to_string();
                    return;
                }
            }
        }
        let old = self.knob_bytes(k, k.initial);
        self.push_undo(self.canonical(&old));
    }
    pub fn parameter(&mut self, g: u32, pair: Option<usize>, value: f64) {
        let old = self.profile.bytes().to_vec();
        let mut b = old.clone();
        let o = self.block(g);
        if let Some(pair) = pair {
            for i in 0..16 {
                if i == pair || pair == 16 {
                    let p = o + 0x80a8 + 8 * i;
                    b[p..p + 8].copy_from_slice(&value.to_le_bytes())
                }
            }
        } else {
            b[o + 12..o + 16].copy_from_slice(&(value as i32).to_le_bytes())
        }
        self.profile = Profile::parse(b).unwrap();
        self.commit(old)
    }
    pub fn edit(&mut self, level: i32) {
        if let Some(mut r) = self.selected {
            r.level = level;
            if windows_group(r.group) {
                if !self.change_windows_route(None, r) {
                    return;
                }
            } else {
                let old = self.profile.bytes().to_vec();
                self.profile.set(r).unwrap();
                self.commit(old);
            }
            self.selected = (level >= 0).then_some(r)
        }
    }
    // A route's identity is independent of its gain.
    fn existing_route(&self, route: Route) -> Option<Route> {
        let pins = ends(route);
        self.routes.iter().copied().find(|r| ends(*r) == pins)
    }
    pub fn map(&mut self, group: u32, bank: u8, clear: bool) {
        let old = self.profile.bytes().to_vec();
        if clear {
            for &r in &self.routes {
                if r.group == group && r.bank == bank {
                    self.profile.set(Route { level: -1, ..r }).unwrap()
                }
            }
        } else {
            let host = 6 + u32::from(bank);
            for i in 0..self.count(group).min(self.count(host)) {
                let route = route_between(Pin(group, i), Pin(host, i), UNITY_GAIN);
                if self.existing_route(route).is_none() {
                    self.profile.set(route).unwrap()
                }
            }
        }
        self.commit(old)
    }
    fn cable_at(&self, pin: Pin) -> Option<Route> {
        let visible = |r: &Route| {
            let pins = ends(*r);
            pins.contains(&pin)
                && (!matches!(r.group, 4 | 5)
                    || (self.preview.is_none() && self.tab_visible(self.rack)))
                && pins.iter().all(|p| self.has_pin(*p))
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
            UNITY_GAIN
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
            .filter(|_| pin.is_none_or(|p| p == drag.origin))
        {
            self.selected = Some(route);
            self.edit(-1);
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
            route_between(drag.origin, to, UNITY_GAIN)
        };
        if let Some(existing) = self.existing_route(route) {
            self.selected = Some(existing);
            self.note = asio_link_host::tr!(CONNECTION_ALREADY_EXISTS).into();
            return;
        }
        let previous = drag
            .cable
            .filter(|_| drag.wire && drag.origin.input() == to.input());
        if windows_group(route.group) || previous.is_some_and(|r| windows_group(r.group)) {
            if self.change_windows_route(previous, route) {
                self.selected = Some(route);
            }
            return;
        }
        let old = self.profile.bytes().to_vec();
        if let Some(previous) = previous {
            self.profile
                .set(Route {
                    level: -1,
                    ..previous
                })
                .unwrap();
        }
        self.profile.set(route).unwrap();
        self.commit(old);
        self.selected = Some(route)
    }
}

#[cfg(test)]
mod tests;
