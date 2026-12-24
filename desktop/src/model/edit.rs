use super::*;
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
        self.undo.push_back((self.rack, snapshot));
    }
    fn commit(&mut self, old: Vec<u8>) {
        if old != self.profile.bytes() {
            self.push_undo(self.canonical(&old));
            self.refresh()
        }
    }
    pub fn undo(&mut self) {
        if self.live.is_none() {
            if let Some((rack, bytes)) = self.undo.pop_back() {
                self.show_document(bytes, rack);
                self.sync_tabs();
            }
            return;
        }
        // Undo snapshots use canonical rack order. Keep the current document
        // and history intact until the running graph accepts the replacement.
        let Some((_, bytes)) = self.undo.back() else {
            return;
        };
        let Ok(doc) = asio_link_core::oas::Document::parse(bytes.clone()) else {
            self.note = asio_link_host::tr!(INVALID_OAS_PROFILE_STRUCTURE).into();
            return;
        };
        if let Err(message) = self.apply_document(&doc.main, &doc.extra) {
            self.note = message;
            return;
        }
        self.undo.pop_back();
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
            let old = self.profile.bytes().to_vec();
            r.level = level;
            self.profile.set(r).unwrap();
            self.commit(old);
            self.selected = (level >= 0).then_some(r)
        }
    }
    pub fn map(&mut self, g: u32, k: u8, clear: bool) {
        let old = self.profile.bytes().to_vec();
        if clear {
            for &r in &self.routes {
                if r.group == g && r.bank == k {
                    self.profile.set(Route { level: -1, ..r }).unwrap()
                }
            }
        } else {
            for i in 0..self.count(g).min(self.count(6 + k as u32)) {
                if !self
                    .routes
                    .iter()
                    .any(|r| r.group == g && r.bank == k && r.row == i && r.column == i)
                {
                    self.profile
                        .set(Route {
                            group: g,
                            bank: k,
                            row: i,
                            column: i,
                            level: 256,
                        })
                        .unwrap()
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
                && pins.iter().all(|p| p.1 < self.count(p.0))
        };
        // A shared endpoint alone does not identify which cable to extend.
        self.selected.filter(visible).or_else(|| {
            let mut candidates = self.routes.iter().copied().filter(visible);
            let first = candidates.next()?;
            candidates.next().is_none().then_some(first)
        })
    }
    fn extend_route(&self, d: Drag, to: Pin) -> Option<Route> {
        // Rack-to-rack gestures share a HOST channel. In either direction
        // prefer the source feed over an unrelated return on the output.
        let (mut route, target) = if !d.origin.input() && to.input() {
            (self.cable_at(to)?, d.origin)
        } else if let Some(route) = d.cable {
            (route, to)
        } else if d.origin.input() && to.input() {
            (self.cable_at(to)?, d.origin)
        } else {
            return None;
        };
        if target.bus() {
            route.bank = (target.0 - 6) as u8;
            route.column = target.1;
        } else {
            route.group = target.0;
            route.row = target.1;
        }
        if d.origin.input() != to.input() {
            // The input gain has already been applied before the split.
            route.level = 256;
        }
        Some(route)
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
        let Some(d) = self.drag.take() else { return };
        if let Some((_, route)) = d.delete_at.filter(|_| pin.is_none_or(|p| p == d.origin)) {
            self.selected = Some(route);
            self.edit(-1);
            return;
        }
        let Some(to) = pin else { return };
        if to == d.origin {
            return;
        }
        let same = to.bus() == d.origin.bus();
        if !same && d.wire {
            return;
        }
        // A pin starts an additional route. Only a cable grabbed by its line
        // can move, and an output must never replace the input feeding its bus.
        let r = if same {
            let Some(r) = self.extend_route(d, to) else {
                self.note = asio_link_host::tr!(SELECT_A_CONNECTION).into();
                return;
            };
            r
        } else {
            let (a, b) = if to.bus() {
                (d.origin, to)
            } else {
                (to, d.origin)
            };
            Route {
                group: a.0,
                row: a.1,
                bank: (b.0 - 6) as u8,
                column: b.1,
                level: 256,
            }
        };
        if let Some(&existing) = self.routes.iter().find(|x| ends(**x) == ends(r)) {
            self.selected = Some(existing);
            self.note = asio_link_host::tr!(CONNECTION_ALREADY_EXISTS).into();
            return;
        }
        let old = self.profile.bytes().to_vec();
        if d.wire && d.origin.input() == to.input() {
            self.profile
                .set(Route {
                    level: -1,
                    ..d.cable.unwrap()
                })
                .unwrap();
        }
        self.profile.set(r).unwrap();
        self.commit(old);
        self.selected = Some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drag(a: &mut App, from: Pin, to: Pin) {
        a.begin(from, None, (0, 0));
        a.drop_at(Some(to));
    }

    #[test]
    fn branch_input_to_outputs_without_replacing_the_feed() {
        let mut a = App::new();
        let input = Pin(1, 0);
        let bus = Pin(6, 3);
        drag(&mut a, input, bus);
        a.edit(128);
        let feed = a.selected.unwrap();
        let base = a.encode(false).unwrap();
        for target in [Pin(DRIVER_OUT, 0), Pin(DRIVER_OUT, 1), Pin(3, 5)] {
            let before = a.routes.clone();
            drag(&mut a, input, target);
            assert!(a.routes.contains(&feed), "lost DRIVER IN -> HOST IN");
            assert!(before.iter().all(|r| a.routes.contains(r)));
            let branch = a.selected.unwrap();
            assert_eq!(ends(branch), [target, bus]);
            assert_eq!(branch.level, 256);
            a.edit(64);
            drag(&mut a, input, target);
            assert_eq!(a.selected.unwrap().level, 64);
            assert_eq!(a.routes.len(), before.len() + 1);
        }
        let disk = a.encode(false).unwrap();
        let mut restored = App::new();
        restored.restore_tool(&disk);
        assert_eq!(restored.routes, a.routes);
        for _ in 0..6 {
            a.undo();
        }
        assert!(a.profile.bytes() == base);
    }

    #[test]
    fn shared_input_and_returns_survive_reverse_drags_and_duplicate_moves() {
        let mut a = App::with_profile(Profile::empty(), None);
        let speakers = Pin(2, 14);
        let mic = Pin(1, 0);
        let bus = Pin(6, 14);
        let out = Pin(DRIVER_OUT, 0);
        drag(&mut a, mic, bus);
        drag(&mut a, speakers, mic);
        let feed = a.selected.unwrap();
        assert_eq!(ends(feed), [speakers, bus]);
        drag(&mut a, speakers, out);
        let monitor = a.selected.unwrap();
        assert_eq!(ends(monitor), [out, bus]);
        assert!(a.routes.iter().any(|r| ends(*r) == [out, Pin(7, 0)]));
        let before = a.encode(false).unwrap();
        drag(&mut a, out, speakers);
        assert_eq!(a.selected, Some(monitor));
        a.begin(bus, Some(monitor), (0, 0));
        a.drop_at(Some(Pin(7, 0)));
        assert!(a.profile.bytes() == before);
        a.undo();
        assert!(a.profile.legacy_outputs());
        assert!(a.routes.contains(&feed));
        drag(&mut a, out, speakers);
        assert!(a.profile.bytes() == before);
        a.edit(-1);
        assert!(a.routes.contains(&feed) && !a.routes.contains(&monitor));
        a.undo();
        assert!(a.profile.bytes() == before);
    }

    #[test]
    fn ambiguous_feed_needs_a_selection_and_hidden_channels_are_ignored() {
        let mut a = App::new();
        a.channels = 64;
        let speakers = Pin(2, 31);
        let out = Pin(DRIVER_OUT, 1);
        drag(&mut a, speakers, Pin(6, 31));
        drag(&mut a, Pin(7, 63), speakers);
        let selected = a.selected.take().unwrap();
        drag(&mut a, speakers, out);
        assert_eq!(a.routes.len(), 2);
        assert!(!a.note.is_empty());
        a.selected = Some(selected);
        drag(&mut a, speakers, out);
        assert_eq!(ends(a.selected.unwrap()), [out, Pin(7, 63)]);
        a.channels = 32;
        a.selected = Some(selected);
        drag(&mut a, speakers, out);
        assert_eq!(ends(a.selected.unwrap()), [out, Pin(6, 31)]);
        assert_eq!(a.routes.len(), 4);
    }

    #[test]
    fn fan_out_in_each_auxiliary_rack_uses_only_its_own_host_bus() {
        let mut a = App::new();
        a.prefs.network = true;
        a.prefs.looper = true;
        a.prefs.net2 = true;
        a.channels = 64;
        for (rack, i) in [(4, 1), (6, 63), (8, 15)] {
            a.show_pair(rack).unwrap();
            let bus = Pin(7, i);
            drag(&mut a, Pin(4, i), bus);
            drag(&mut a, Pin(4, i), Pin(5, i));
            assert_eq!(ends(a.selected.unwrap()), [Pin(5, i), bus]);
        }
        let disk = a.encode(false).unwrap();
        a.restore_tool(&disk);
        for (rack, i) in [(8, 15), (4, 1), (6, 63)] {
            a.show_pair(rack).unwrap();
            assert_eq!(a.routes.len(), 2);
            for g in [4, 5] {
                assert!(a.routes.iter().any(|r| ends(*r) == [Pin(g, i), Pin(7, i)]));
            }
        }
    }
}

#[test]
#[ignore = "isolated mock ASIO delay edit benchmark"]
fn measure_wdm_delay_step() {
    use std::{hint::black_box, time::Instant};
    let mut a = App::new();
    a.live = Some(crate::live::Live::simulated(a.profile.clone()));
    let k = Knob {
        group: 2,
        pair: Some(0),
        y: 0,
        initial: 0.,
    };
    let mut baseline = [0; 7];
    let mut edited = [0; 7];
    for (before, after) in baseline.iter_mut().zip(&mut edited) {
        for (optimized, elapsed) in [(false, before), (true, after)] {
            let original = a.profile.bytes().as_ptr();
            let start = Instant::now();
            for i in 0..4000 {
                let value = black_box((i % 51) as f64);
                if optimized {
                    a.write_knob(k, value);
                } else {
                    a.profile = Profile::parse(a.knob_bytes(k, value)).unwrap();
                    a.live
                        .as_ref()
                        .unwrap()
                        .stream()
                        .update(a.profile.clone())
                        .unwrap();
                }
            }
            *elapsed = start.elapsed().as_nanos() / 4000;
            if optimized {
                assert_eq!(a.profile.bytes().as_ptr(), original);
            }
            assert_eq!(a.delay(2, 0), (3999 % 51) as f64);
            assert!(!a.live.as_ref().unwrap().rejected);
        }
    }
    for (optimized, mut t) in [(false, baseline), (true, edited)] {
        t.sort_unstable();
        println!("WDM optimized={optimized} ns/step {t:?}");
    }
}
