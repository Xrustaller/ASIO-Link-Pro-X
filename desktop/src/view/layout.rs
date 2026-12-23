use super::*;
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
            && inside(xy, (14, self.top(0, a), self.w - 14, self.top(8, a)))
            && self.pin(xy, a).is_none()
            && self.wire(xy, a).is_none()
            && self.hover(a, xy).0.is_none()
    }
    pub(super) fn top(self, i: i32, a: &App) -> i32 {
        let expanded = a.tab_visible(a.tab());
        let rows = if expanded { 8 } else { 6 };
        let bar = if a.prefs.tabs().next().is_some() {
            40
        } else {
            0
        };
        let i = i.min(rows);
        99 + (self.h - 197 - bar) * i / rows
            + 27 * (i32::from(i > 0) + i32::from(i > 5))
            + bar * i32::from(i >= 6)
    }
    pub(crate) fn row(self, g: u32, a: &App) -> (i32, i32) {
        let i = ROWS.iter().position(|&x| x == g).unwrap() as i32;
        let strip = i == 5 && a.prefs.tabs().next().is_some();
        (self.top(i, a), self.top(i + 1, a) - 40 * i32::from(strip))
    }
    pub(super) fn rows(a: &App) -> impl Iterator<Item = u32> {
        ROWS.into_iter()
            .take(if a.tab_visible(a.tab()) { 8 } else { 6 })
    }
    pub(super) fn x(self, i: i32) -> i32 {
        16 + (self.w - 32) * i / 32
    }
    pub(crate) fn cell(self, p: Pin, a: &App) -> Area {
        let i = p.1 as i32;
        let n = match p.0 {
            2 | 3 => 32,
            4 | 5 if a.tab() != 6 => 32,
            1 | DRIVER_OUT => a.count(p.0).max(a.channels as u8).max(16),
            _ => a.count(p.0).max(8),
        };
        let x = |k| 16 + (self.w - 32) * k / i32::from(n);
        let (y, z) = self.row(p.0, a);
        (
            x(i) + 1,
            y + 25,
            x(i + 1) - 1,
            z - if matches!(p.0, 2 | 3) { 32 } else { 6 },
        )
    }
    pub(super) fn dot(self, p: Pin, a: &App) -> Pt {
        let (l, t, r, b) = self.cell(p, a);
        (
            (l + r) / 2
                + if p.0 == DRIVER_OUT {
                    ((r - l) / 4).min(9)
                } else {
                    0
                },
            if matches!(p.0, 3 | 5 | 6 | DRIVER_OUT) {
                t + 5
            } else {
                b - 6
            },
        )
    }
    pub fn pin(self, xy: Pt, a: &App) -> Option<Pin> {
        for g in Layout::rows(a) {
            if a.preview.is_some() && matches!(g, 4 | 5) {
                continue;
            }
            for i in 0..a.count(g) {
                let p = Pin(g, i);
                if inside(xy, self.cell(p, a)) {
                    return Some(p);
                }
            }
        }
        None
    }
    pub(super) fn shown(self, r: Route, a: &App) -> bool {
        a.flow
            && !((a.preview.is_some() || !a.tab_visible(a.tab())) && matches!(r.group, 4 | 5))
            && ends(r).iter().all(|p| p.1 < a.count(p.0))
    }
    pub fn wire(self, xy: Pt, a: &App) -> Option<(Route, Pin)> {
        let mut best = None;
        let mut distance = 5.0;
        for &r in &a.routes {
            if !self.shown(r, a) {
                continue;
            }
            let [p, q] = ends(r);
            let (x, y) = self.dot(p, a);
            let (u, v) = self.dot(q, a);
            let (dx, dy) = ((u - x) as f64, (v - y) as f64);
            let (mx, my) = ((xy.0 - x) as f64, (xy.1 - y) as f64);
            let t = ((mx * dx + my * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
            let d = (mx - t * dx).hypot(my - t * dy);
            if d < distance || (Some(r) == a.selected && d < 5.) {
                best = Some((r, if t < 0.5 { p } else { q }));
                distance = d;
                if Some(r) == a.selected {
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
            a.live.is_some() && !a.saving_flac()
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
            let mut counts = [0usize; 3];
            for (id, _) in a.tab_routes() {
                counts[usize::from((id - 4) / 2)] += 1;
            }
            counts
        });
        for (i, (id, label)) in a.prefs.tabs().enumerate() {
            let x = 16 + i as i32 * 156;
            add(
                (x, y - 33, x + 150, y - 4),
                Rack(id),
                &|| {
                    let n = counts[usize::from((id - 4) / 2)];
                    if n == 0 {
                        label.into()
                    } else {
                        format!("{label}   ·   {n}")
                    }
                },
                &|| !a.switching && a.tab() != id && (a.has_pair(id) || a.live.is_none()),
            );
        }
        for g in Layout::rows(a).filter(|g| !matches!(g, 6 | 7)) {
            let (y, z) = self.row(g, a);
            if matches!(g, 4 | 5) && a.preview.is_some() {
                continue;
            }
            if g != DRIVER_OUT {
                add(
                    (w - 302, y + 2, w - 208, y + 23),
                    Master(g),
                    &|| db(a.profile.group_level(g).unwrap()),
                    &always,
                );
            }
            for k in 0..2 {
                let x = w - 202 + 96 * k;
                add(
                    (x, y + 2, x + 90, y + 23),
                    Map(g, k as u8),
                    &|| {
                        if k == 0 {
                            "IN MIX   ▾"
                        } else {
                            "OUT MIX   ▾"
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
                        (w - 441, y + 2, w - 344, y + 23),
                        Delay(4, 0),
                        &|| format!("{delay:.1} ms"),
                        &|| delay.is_finite(),
                    );
                    add(
                        (w - 340, y + 2, w - 308, y + 23),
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
                    (w - 158, y + 28, w - 20, z - 9),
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
