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
    pub fn begin(&mut self, origin: Pin, wire: Option<Route>, xy: (i32, i32)) {
        let mut candidates = self
            .routes
            .iter()
            .copied()
            .filter(|r| ends(*r).contains(&origin));
        let first = candidates.next();
        let cable = wire
            .or(self.selected.filter(|r| ends(*r).contains(&origin)))
            .or(if candidates.next().is_none() {
                first
            } else {
                None
            });
        self.selected = cable;
        self.drag = Some(Drag {
            origin,
            cable,
            wire: wire.is_some(),
            xy,
        });
        self.note.clear();
    }
    pub fn drop_at(&mut self, pin: Option<Pin>) {
        let (Some(d), Some(to)) = (self.drag.take(), pin) else {
            return;
        };
        if to == d.origin {
            return;
        }
        let same = to.bus() == d.origin.bus();
        if !same && d.wire {
            return;
        }
        let mut r = if same {
            let Some(mut r) = d.cable else {
                self.note = asio_link_host::tr!(SELECT_A_CONNECTION).into();
                return;
            };
            if to.bus() {
                r.bank = (to.0 - 6) as u8;
                r.column = to.1
            } else {
                r.group = to.0;
                r.row = to.1
            }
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
        if same {
            let from = d.cable.unwrap();
            self.profile.set(Route { level: -1, ..from }).unwrap();
            r.level = from.level
        }
        self.profile.set(r).unwrap();
        self.commit(old);
        self.selected = Some(r)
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
    let mut times = [[0; 7]; 2];
    for pass in 0..7 {
        for optimized in [false, true] {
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
            times[usize::from(optimized)][pass] = start.elapsed().as_nanos() / 4000;
            if optimized {
                assert_eq!(a.profile.bytes().as_ptr(), original);
            }
            assert_eq!(a.delay(2, 0), (3999 % 51) as f64);
            assert!(!a.live.as_ref().unwrap().rejected);
        }
    }
    for (i, t) in times.iter_mut().enumerate() {
        t.sort_unstable();
        println!(
            "WDM optimized={} ns/step {t:?}; full profile copies/step {}",
            i == 1,
            if i == 1 { 0 } else { 2 }
        );
    }
}
