use crate::model::*;
pub(crate) mod about;
use asio_link_core::oas::Route;
use windows::{
    core::w,
    Win32::{Foundation::*, Graphics::Gdi::*},
};
pub type Pt = (i32, i32);
pub type Area = (i32, i32, i32, i32);
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    ResetAsio,
    ResetNetwork,
    Audio,
    Devices,
    Flow,
    Record,
    Net(u32),
    Tool,
    Update,
    Rack(u8),
    Profiles,
    Create,
    Open,
    SaveAs,
    Save,
    Undo,
    Delete,
    Gain,
    Source,
    Master(u32),
    Delay(u32, usize),
    Map(u32, u8),
    List,
}
impl Action {
    pub fn is_reset(self) -> bool {
        matches!(self, Self::ResetAsio | Self::ResetNetwork)
    }
}
#[derive(Clone, Copy)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
}
pub fn inside((x, y): Pt, (l, t, r, b): Area) -> bool {
    x >= l && x < r && y >= t && y < b
}
pub fn name(g: u32, rack: u8) -> &'static str {
    match g {
        1 => "ASIO DRIVER IN",
        2 => "ASIOVADPRO SPEAKERS IN",
        3 => "ASIOVADPRO MIX OUT",
        4 if rack == 6 => "LOOPER IN",
        5 if rack == 6 => "LOOPER OUT",
        4 if rack == 8 => "NETWORK 2 IN",
        5 if rack == 8 => "NETWORK 2 OUT",
        4 => "NETWORK IN",
        5 => "NETWORK OUT",
        6 => "ASIO HOST IN MIX",
        _ => "ASIO DRIVER OUT MIX",
    }
}
pub fn tone(g: u32) -> u32 {
    [
        0, 0xff9385, 0x63e5ab, 0xecc270, 0xb998ff, 0x55d1d6, 0x88beff, 0x93aaff,
    ][g as usize]
}
pub fn route_text(r: Route, rack: u8) -> String {
    format!(
        "{} {:02}   ↔   {} {:02}",
        name(r.group, rack),
        r.row + 1,
        if r.bank == 0 { "HOST" } else { "OUT" },
        r.column + 1
    )
}
pub fn db(v: i32) -> String {
    if v <= 0 {
        "−∞ dB".into()
    } else {
        format!("{:.1} dB", 20. * (v as f64 / 256.).log10())
    }
}
pub fn src_label(s: Option<usize>) -> String {
    s.map(|n| {
        format!(
            "{}  {:02}",
            ["ASIO IN", "WDM IN", "DAW OUT"][n / 32],
            n % 32 + 1
        )
    })
    .unwrap_or(asio_link_host::tr!("Выкл.", "Off").into())
}
impl Layout {
    pub fn route_menu(self, xy: Pt, a: &App) -> bool {
        a.preview.is_none()
            && !a.routes.is_empty()
            && inside(xy, (14, self.top(0, a), self.w - 14, self.top(7, a)))
            && self.pin(xy, a).is_none()
            && self.wire(xy, a).is_none()
            && !self.controls(a).iter().any(|c| inside(xy, c.0))
    }
    fn top(self, i: i32, a: &App) -> i32 {
        let expanded = a.tab_visible(a.tab());
        let rows = if expanded { 7 } else { 5 };
        let bar = if a.prefs.tabs().next().is_some() {
            40
        } else {
            0
        };
        let i = i.min(rows);
        99 + (self.h - 169 - bar) * i / rows
            + 13 * (i32::from(i > 0) + i32::from(i > 4))
            + bar * i32::from(i >= 5)
    }
    fn row(self, g: u32, a: &App) -> (i32, i32) {
        let i = ROWS.iter().position(|&x| x == g).unwrap() as i32;
        let strip = i == 4 && a.prefs.tabs().next().is_some();
        (self.top(i, a), self.top(i + 1, a) - 40 * i32::from(strip))
    }
    fn rows(a: &App) -> impl Iterator<Item = u32> {
        ROWS.into_iter()
            .take(if a.tab_visible(a.tab()) { 7 } else { 5 })
    }
    fn x(self, i: i32) -> i32 {
        16 + (self.w - 32) * i / 32
    }
    pub(crate) fn cell(self, p: Pin, a: &App) -> Area {
        let i = p.1 as i32;
        let n = match p.0 {
            2 | 3 => 32,
            4 | 5 if a.tab() != 6 => 32,
            1 => a.count(1).max(a.channels as u8).max(16),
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
    fn dot(self, p: Pin, a: &App) -> Pt {
        let (l, t, r, b) = self.cell(p, a);
        (
            (l + r) / 2,
            if matches!(p.0, 3 | 5 | 6) {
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
    fn shown(self, r: Route, a: &App) -> bool {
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
        use Action::*;
        let w = self.w;
        let h = self.h;
        let idle = a.live.is_none() && !a.switching;
        let primary = a.live.as_ref().filter(|l| l.primary.is_some());
        let mut c = vec![
            (
                (58, 10, 180, 43),
                Tool,
                asio_link_host::tr!("Настройки  F4", "Settings  F4").into(),
                !a.switching,
            ),
            (
                (14, 59, 126, 88),
                Devices,
                asio_link_host::tr!("Устройства ▾", "Devices ▾").into(),
                !a.switching,
            ),
            (
                (134, 59, 171, 88),
                Record,
                String::new(),
                a.live.is_some() && a.finalizing.is_none(),
            ),
            (
                (w - 170, 9, w - 16, 44),
                Audio,
                if a.switching {
                    asio_link_host::tr!("Ожидание…", "Waiting…")
                } else if crate::live::daw_running(a) {
                    "●  DAW"
                } else if a.live.as_ref().is_some_and(|l| !l.started) {
                    asio_link_host::tr!("▶  Старт", "▶  Start")
                } else if a.live.is_some() {
                    asio_link_host::tr!("■  Стоп", "■  Stop")
                } else {
                    asio_link_host::tr!("▶  Старт", "▶  Start")
                }
                .into(),
                crate::live::can_toggle(a),
            ),
            ((w - 146, 59, w - 109, 88), SaveAs, String::new(), true),
            (
                (179, 59, w - 197, 88),
                Profiles,
                format!("{}{}", if a.dirty() { "●  " } else { "" }, a.label()),
                !a.switching,
            ),
            ((w - 189, 59, w - 152, 88), Save, String::new(), a.dirty()),
            ((w - 96, 59, w - 59, 88), Flow, String::new(), !a.switching),
            (
                (w - 53, 59, w - 16, 88),
                Undo,
                String::new(),
                !a.undo.is_empty(),
            ),
        ];
        if let Some(r) = a.selected {
            c.push((
                (w - 217, h - 36, w - 16, h - 8),
                Gain,
                asio_link_host::local_format!("Уровень  {}    ▾", "Level  {}    ▾", db(r.level)),
                true,
            ))
        }
        if let Some(tag) = crate::updates::available() {
            c.push((
                (w - 530, 10, w - 385, 43),
                Update,
                format!("↑  {tag}"),
                !a.switching,
            ));
        }
        if let Some(live) = primary {
            let ready = live.started
                && !a.switching
                && live.requested_driver().is_none()
                && matches!(live.activity.daw_progress, Some((1, _)));
            c.push(((w - 217, 10, w - 181, 43), ResetAsio, "R".into(), ready));
        }
        let y = self.row(4, a).0;
        let mut counts = [0usize; 3];
        for (id, _) in a.tab_routes() {
            counts[usize::from((id - 4) / 2)] += 1;
        }
        for (i, (id, label)) in a.prefs.tabs().enumerate() {
            let x = 16 + i as i32 * 156;
            let n = counts[usize::from((id - 4) / 2)];
            c.push((
                (x, y - 33, x + 150, y - 4),
                Rack(id),
                if n == 0 {
                    label.into()
                } else {
                    format!("{label}   ·   {n}")
                },
                !a.switching && a.tab() != id && (a.has_pair(id) || idle),
            ));
        }
        for g in 1..=if a.tab_visible(a.tab()) { 5 } else { 3 } {
            let (y, z) = self.row(g, a);
            if matches!(g, 4 | 5) && a.preview.is_some() {
                continue;
            }
            c.push((
                (w - 302, y + 2, w - 208, y + 23),
                Master(g),
                db(a.profile.group_level(g).unwrap()),
                true,
            ));
            for k in 0..2 {
                let x = w - 202 + 96 * k;
                c.push((
                    (x, y + 2, x + 90, y + 23),
                    Map(g, k as u8),
                    if k == 0 {
                        "IN MIX   ▾"
                    } else {
                        "OUT MIX   ▾"
                    }
                    .into(),
                    true,
                ))
            }
            if matches!(g, 4 | 5) && a.tab() != 6 && a.preview.is_none() {
                let job = a
                    .live
                    .as_ref()
                    .and_then(|l| l.jobs[(g - 3) as usize].as_ref());
                if g == 4 {
                    let delay = a.delay(4, 0);
                    c.push((
                        (w - 441, y + 2, w - 344, y + 23),
                        Delay(4, 0),
                        format!("{delay:.1} ms"),
                        delay.is_finite(),
                    ));
                    c.push((
                        (w - 340, y + 2, w - 308, y + 23),
                        ResetNetwork,
                        "R".into(),
                        !a.switching && delay.is_finite() && job.is_some_and(|j| j.status() == 1),
                    ));
                }
                let label = match job {
                    Some(j) if j.lost() != 0 => asio_link_host::tr!("Потери · стоп", "Loss · stop"),
                    Some(j) if j.status() == 3 => {
                        asio_link_host::tr!("Ошибка · стоп", "Error · stop")
                    }
                    Some(j) if j.status() == 1 => asio_link_host::tr!("● Стоп", "● Stop"),
                    Some(_) => asio_link_host::tr!("Ожидание · стоп", "Waiting · stop"),
                    None => asio_link_host::tr!("Сеть выкл. ▾", "Offline ▾"),
                };
                c.push(((w - 158, y + 28, w - 20, z - 9), Net(g), label.into(), true))
            }
            if matches!(g, 2 | 3) {
                let count = 32 / i32::from(a.wdm_width());
                let step = 32 / count;
                for j in 0..count {
                    let x = self.x(j * step);
                    let d = a.delay(g, j as usize);
                    c.push((
                        (x, z - 31, self.x((j + 1) * step), z - 1),
                        Delay(g, j as usize),
                        if d.is_finite() {
                            format!("{}ms", (d * 100.).round() / 100.)
                        } else {
                            "—".into()
                        },
                        true,
                    ))
                }
            }
        }
        c
    }
}
pub(crate) const BG: u32 = 0x0d121a;
pub(crate) const TEXT: u32 = 0xe6edf7;
pub(crate) const DIM: u32 = 0x9badc1;
pub(crate) const MINT: u32 = 0x68e8c1;
pub(crate) fn color(v: u32) -> COLORREF {
    COLORREF(v.swap_bytes() >> 8)
}
struct Canvas {
    dc: HDC,
    fonts: [HFONT; 5],
    saved: i32,
    text: Vec<u16>,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            let _ = RestoreDC(self.dc, self.saved);
            for font in self.fonts {
                let _ = DeleteObject(font.into());
            }
        }
    }
}
impl Canvas {
    // Restore the original DC before releasing the selected fonts.
    unsafe fn new(dc: HDC, saved: i32, styles: [(i32, i32); 5]) -> Self {
        let fonts = styles.map(|(h, b)| {
            CreateFontW(
                -h,
                0,
                0,
                0,
                b,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            )
        });
        let _ = SetBkMode(dc, TRANSPARENT);
        let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
        let _ = SelectObject(dc, GetStockObject(DC_PEN));

        Self {
            dc,
            fonts,
            saved,
            text: Vec::with_capacity(128),
        }
    }
    fn wide(&mut self, text: &str) -> &mut [u16] {
        self.text.clear();
        self.text.extend(text.encode_utf16());
        &mut self.text
    }

    unsafe fn rect(&self, (l, t, r, b): Area, bg: u32, edge: u32, rad: i32) {
        let _ = SetDCBrushColor(self.dc, color(bg));
        let _ = SetDCPenColor(self.dc, color(edge));
        let _ = RoundRect(self.dc, l, t, r, b, rad, rad);
    }
    unsafe fn line(&self, (x, y): Pt, (u, v): Pt, c: u32) {
        let _ = SetDCPenColor(self.dc, color(c));
        let _ = MoveToEx(self.dc, x, y, None);
        let _ = LineTo(self.dc, u, v);
    }
    unsafe fn knob(&self, x: i32, y: i32, angle: f64, active: bool) {
        let ink = if active { MINT } else { 0xb9e2e0 };
        self.rect((x - 7, y - 7, x + 8, y + 8), ink, ink, 15);
        self.line(
            (x, y),
            (
                x + (7. * angle.sin()).round() as i32,
                y - (7. * angle.cos()).round() as i32,
            ),
            BG,
        );
    }
    unsafe fn label(&mut self, (l, t, r, b): Area, txt: &str, fg: u32, font: usize, center: bool) {
        // Some user32 builds read the first UTF-16 unit even for a zero count.
        if txt.is_empty() {
            return;
        }
        let _ = SelectObject(self.dc, self.fonts[font].into());
        let _ = SetTextColor(self.dc, color(fg));
        let mut area = RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        DrawTextW(
            self.dc,
            self.wide(txt),
            &mut area,
            DT_NOPREFIX
                | DT_SINGLELINE
                | DT_VCENTER
                | DT_END_ELLIPSIS
                | if center { DT_CENTER } else { DT_LEFT },
        );
    }
}
fn tab_color(id: u8) -> u32 {
    match id {
        6 => 0xf2bd69,
        8 => 0x55d1d6,
        _ => 0xb998ff,
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Recording {
    Idle,
    Saving,
    Active,
    Error,
    Drops,
}
pub(crate) fn recording(a: &App) -> Recording {
    if a.finalizing.is_some() {
        return Recording::Saving;
    }
    match a.live.as_ref().and_then(|l| l.jobs[0].as_ref()) {
        Some(j) if j.status() == 3 => Recording::Error,
        Some(j) if j.lost() != 0 => Recording::Drops,
        Some(_) => Recording::Active,
        None => Recording::Idle,
    }
}
fn hint(act: Action, a: &App) -> String {
    use asio_link_host::tr;
    use Action::*;
    match act {
        ResetAsio => tr!(
            "Запросить сброс ASIO у хоста",
            "Request an ASIO reset from the host"
        ),
        ResetNetwork => tr!(
            "Сбросить позицию приёма к заданной задержке",
            "Reset input position to the selected latency"
        ),
        Audio => tr!("Запуск и остановка ASIO", "Start or stop ASIO"),
        Devices => tr!(
            "Панели устройств, Multi-client и диагностика",
            "Device panels, Multi-client and diagnostics"
        ),
        Flow if a.flow => tr!("Скрыть связи", "Hide connections"),
        Flow => tr!("Показать связи", "Show connections"),
        Record => match recording(a) {
            Recording::Idle => tr!(
                "Записать в FLAC · до 8 каналов DRIVER OUT MIX",
                "Record up to 8 DRIVER OUT MIX channels to FLAC"
            ),
            Recording::Saving => tr!("Сохранение FLAC…", "Saving FLAC…"),
            Recording::Active => tr!("Остановить запись FLAC", "Stop FLAC recording"),
            Recording::Error => tr!(
                "Ошибка записи FLAC · закрыть файл",
                "FLAC recording error · close file"
            ),
            Recording::Drops => tr!(
                "Потери при записи FLAC · остановить запись",
                "FLAC recording drops · stop recording"
            ),
        },
        Net(4) => tr!(
            "Приём по TCP · адрес и синхронизация",
            "TCP input · address and sync"
        ),
        Net(_) => tr!(
            "Передача по TCP · адрес и формат",
            "TCP output · address and format"
        ),
        Update => tr!("Открыть релиз на GitHub", "Open release on GitHub"),
        Tool => tr!(
            "Настройки ASIO, WDM и языка",
            "ASIO, WDM and language settings"
        ),
        Rack(id) if !a.has_pair(id) && a.live.is_some() => {
            tr!("Нет в профиле", "Missing from profile")
        }
        Rack(_) => tr!("Показать пару шин", "Show rack pair"),
        Profiles | Create | Open => tr!(
            "Выбрать профиль, создать или открыть файл",
            "Select, create or open a profile"
        ),
        SaveAs => tr!("Сохранить как… · Ctrl+Shift+S", "Save as… · Ctrl+Shift+S"),
        Save => tr!("Сохранить изменения · Ctrl+S", "Save changes · Ctrl+S"),
        Undo => tr!(
            "Отменить последнее изменение · Ctrl+Z",
            "Undo last change · Ctrl+Z"
        ),
        Delete => tr!(
            "Убрать выбранную связь · Del",
            "Remove selected connection · Del"
        ),
        Gain => tr!("Уровень выбранной связи", "Selected connection gain"),
        Source => tr!("Тест маршрутов без запуска ASIO", "Test routing offline"),
        Master(_) => tr!(
            "Уровень шины · тяните вверх или вниз",
            "Rack gain · drag up or down"
        ),
        Delay(4, _) => tr!(
            "Задержка NETWORK IN · тяните вверх или вниз",
            "NETWORK IN latency · drag up or down"
        ),
        Delay(g, pair) => {
            if let Some(stats) = a.live.as_ref().and_then(|l| l.activity.wdm.as_ref()) {
                let code = stats.streams[(g - 2) as usize][pair].code;
                let desc = match code {
                    0 => "OK",
                    1 => tr!("Передача звука", "Streaming"),
                    2 => tr!("Нет потока WDM", "No WDM stream"),
                    3 => tr!("Неактивно", "Inactive"),
                    4 => tr!("Пауза", "Paused"),
                    5 => tr!("Остановлено", "Stopped"),
                    0x80000000 => tr!("Частоты не совпадают", "Sample rate mismatch"),
                    0x80000001 => tr!("Буфер недоступен", "Cannot lock buffer"),
                    0x80000002 => tr!("Формат ASIO не поддерживается", "Unsupported ASIO format"),
                    0x80000004 => tr!("Ошибка формата WDM", "Invalid WDM format"),
                    0x80000069 => tr!("Драйвер недоступен", "Driver unavailable"),
                    _ => return format!("WDM {:02} · 0x{code:08X}", pair + 1),
                };
                return format!("{} {:02} · {desc}", name(g, a.tab()), pair + 1);
            }
            tr!(
                "Задержка WDM · ПКМ — сброс · двойной щелчок по числу — ввод",
                "WDM latency · right-click to reset · double-click value to edit"
            )
        }
        Map(..) => tr!(
            "Создать связи 1–1 или очистить банк",
            "Connect 1–1 or clear the bank"
        ),
        List => tr!(
            "Выбрать связь из списка",
            "Select a connection from the list"
        ),
    }
    .into()
}
fn meter_height(peak: f32, height: i32) -> i32 {
    (peak.clamp(0., 1.) * height as f32).round() as i32
}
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
        return (format!("L {}ms", ms as i32), MINT);
    }
    let status = match s.code {
        1 => "Ok",
        0 | 2 | 3 => "—",
        4 => asio_link_host::tr!("Пауза", "Pause"),
        5 => asio_link_host::tr!("Стоп", "Stop"),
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
pub unsafe fn draw(dc: HDC, l: Layout, a: &App) {
    let now = std::time::Instant::now();
    let saved = SaveDC(dc);
    if saved == 0 {
        return;
    }
    let mut d = Canvas::new(
        dc,
        saved,
        [(12, 400), (13, 600), (14, 600), (20, 700), (11, 500)],
    );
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

    let driver = a.drivers.iter().find(|d| Some(d.id) == a.driver).map_or(
        asio_link_host::tr!("Драйвер не выбран", "No driver selected"),
        |d| d.name.as_str(),
    );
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
    if a.prefs.tabs().next().is_some() {
        let split = l.row(4, a).0;
        d.rect((10, split - 40, w - 10, split), 0x111c2a, 0x111c2a, 0);
        d.line((10, split - 40), (w - 10, split - 40), 0x486076);
        if a.preview.is_some() {
            d.label(
                (493, split - 33, w - 26, split - 4),
                asio_link_host::tr!("Маршруты профиля · просмотр", "Profile routes · read only"),
                DIM,
                0,
                false,
            );
        }
    }
    let mut labels = Vec::new();
    for g in Layout::rows(a) {
        let (y, z) = l.row(g, a);
        let c = if matches!(g, 4 | 5) {
            tab_color(a.tab())
        } else {
            tone(g)
        };
        d.rect((10, y, w - 10, z - 1), 0x111923, 0x1e2936, 6);
        d.rect((17, y + 6, 21, y + 19), c, c, 3);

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
            d.label((l.x(16) + 18, y + 25, w - 165, z - 6), &note, DIM, 0, false);
        }
        let row = match (a.preview, g) {
            (Some(rack @ (6 | 8)), 4 | 5) => 8 + (rack - 6) as usize + (g - 4) as usize,
            _ => g as usize,
        };
        let row_lost = match &a.live {
            Some(l) => l.lost_row(row, now),
            None => a
                .failed_stream
                .is_some_and(|wdm| matches!(row, 1 | 6 | 7) || wdm && matches!(row, 2 | 3)),
        };
        for i in 0..a.count(g) {
            let p = Pin(g, i);
            let area = l.cell(p, a);
            let highlighted = a.selected.is_some_and(|r| ends(r).contains(&p))
                || a.drag.is_some_and(|t| t.origin == p);
            let lost = row_lost
                || matches!(g, 2 | 3)
                    && a.live
                        .as_ref()
                        .filter(|l| l.started)
                        .and_then(|l| l.activity.wdm.as_ref())
                        .is_some_and(|m| {
                            let pair = usize::from(i / a.wdm_width());
                            let mismatch = if g == 2 {
                                m.mismatched_hz[pair]
                            } else {
                                m.mix_mismatched_hz[pair]
                            };
                            wdm_lost(m.streams[row - 2][pair].code, mismatch.is_some())
                        });
            let hot = a.live.as_ref().is_some_and(|l| l.hot(row, i as usize, now));
            let peak = if lost {
                0.
            } else if let Some(live) = &a.live {
                let meter = if row >= 8 {
                    &live.activity.aux_peaks[row - 8]
                } else {
                    &live.activity.peaks[row]
                };
                meter.0[i as usize]
            } else if a.rack == 6 && matches!(g, 4 | 5) {
                u8::from(a.loop_signal & (1u64 << p.1) != 0) as f32
            } else if p.1 < 32 {
                a.levels.as_ref().map_or(0., |s| match g {
                    1 => u8::from(a.source == Some(i as usize)) as f32,
                    2 => u8::from(a.source == Some(32 + i as usize)) as f32,
                    6 => s[i as usize].abs(),
                    7 => s[32 + i as usize].abs(),
                    3 => s[64 + i as usize].abs(),
                    _ => 0.,
                })
            } else {
                0.
            };
            let signal = peak > 0.;
            let bg = [
                0, 0x302229, 0x182d2b, 0x302b22, 0x252339, 0x172b32, 0x1d2b3d, 0x222b40,
            ][g as usize];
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
            let num = if matches!(g, 2 | 3) {
                1 + i % a.wdm_width()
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
            labels.push((area, num, bright, signal, bg, lost));
            let (x, y) = l.dot(p, a);
            d.rect((x - 2, y - 2, x + 3, y + 3), 0x546479, 0x546479, 4)
        }
    }
    let _ = SetBkMode(dc, OPAQUE);
    let _ = SetBkColor(dc, color(0x111923));
    for g in Layout::rows(a) {
        let (y, _) = l.row(g, a);
        d.label((29, y, 390, y + 24), name(g, a.tab()), TEXT, 1, false);
    }
    for (area, num, bright, signal, bg, lost) in labels {
        let _ = SetBkMode(dc, if signal { TRANSPARENT } else { OPAQUE });
        let _ = SetBkColor(dc, color(bg));
        d.label(
            area,
            &num.to_string(),
            if lost {
                DIM
            } else if bright {
                BG
            } else {
                TEXT
            },
            if area.2 - area.0 < 20 { 4 } else { 2 },
            true,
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
    let recorder = recording(a);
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
    let hidden = a
        .hover_bus
        .filter(|_| a.flow)
        .map(|p| {
            a.tab_routes()
                .filter(|(id, r)| a.tab_visible(*id) && *id != a.tab() && ends(*r)[1] == p)
                .map(|(id, r)| route_text(r, id))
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
        format!("{} {:02}", name(drag.origin.0, a.rack), drag.origin.1 + 1)
    } else if !hidden.is_empty() {
        hidden
    } else if !a.note.is_empty() {
        a.note.clone()
    } else if let Some(act) = a.hover.filter(|_| a.knob.is_none()) {
        hint(act, a)
    } else if let Some(warning) = a.live.as_ref().and_then(|l| l.policy_warnings.first()) {
        status_ink = 0xffc460;
        warning.clone()
    } else if let Some(r) = a.selected {
        route_text(r, a.rack)
    } else if let Some(s) = &a.live {
        s.status()
    } else if let Some(levels) = a.levels {
        let mut counts = levels
            .as_chunks::<32>()
            .0
            .iter()
            .map(|p| p.iter().filter(|v| **v != 0.).count());
        asio_link_host::local_format!(
            "Тест {}   ·   Host {}   Out {}   WDM {}",
            "Test {}   ·   Host {}   Out {}   WDM {}",
            src_label(a.source),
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
    let (state, ink) = match a.live.as_ref() {
        Some(l) if l.waiting().is_some() => (l.waiting().unwrap(), 0xffc460),
        Some(l) if l.started => (if l.wdm { "● ASIO + WDM" } else { "● ASIO" }, MINT),
        Some(_) => (asio_link_host::tr!("ASIO готов", "ASIO ready"), DIM),
        None => (asio_link_host::tr!("ASIO остановлен", "ASIO stopped"), DIM),
    };
    d.label((17, h - 44, right - 153, h), &status, status_ink, 0, false);
    d.label((right - 145, h - 44, right, h), state, ink, 1, true);
    // Keep routes and the drag preview above all labels and controls.
    if a.flow {
        // Keep the bus end of every hidden cable visible, keyed to its tab.
        let mut marks = [[0u8; 64]; 2];
        for (id, r) in a.tab_routes().filter(|(id, _)| a.tab_visible(*id)) {
            let [p, q] = ends(r);
            if q.1 >= a.count(q.0) {
                continue;
            }
            if id != a.tab() {
                marks[r.bank as usize][r.column as usize] |= 1 << ((id - 4) / 2);
            } else if a.preview.is_some() && p.1 < a.count(p.0) {
                let ink = if r.level == 0 {
                    0x607286
                } else {
                    tab_color(id)
                };
                let start = l.dot(p, a);
                let end = l.dot(q, a);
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
                for k in 0..3 {
                    if bits & (1 << k) != 0 {
                        let ink = tab_color(4 + 2 * k);
                        d.rect((x, bottom, x + width, bottom + 5), ink, BG, 2);
                        x += width;
                    }
                }
            }
        }
    }
    for hot in [false, true] {
        for &r in &a.routes {
            if hot != (a.selected == Some(r)) || !l.shown(r, a) {
                continue;
            }
            let [p, q] = ends(r);
            let t = l.dot(p, a);
            let u = l.dot(q, a);
            let c = if hot {
                0xffffff
            } else if r.level == 0 {
                0x607286
            } else {
                if matches!(r.group, 4 | 5) {
                    tab_color(a.tab())
                } else {
                    tone(r.group)
                }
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
    }
    if let Some(drag) = a.drag {
        let from = if drag.wire {
            drag.cable
                .and_then(|r| ends(r).into_iter().find(|&x| x != drag.origin))
                .unwrap_or(drag.origin)
        } else {
            drag.origin
        };
        let (x, y) = l.dot(from, a);
        d.line((x.clamp(6, w - 6), y), drag.xy, MINT)
    }
    if let (Some(pin), Some(text)) = (a.endpoints.pin, a.endpoints.label(a.wdm_width())) {
        let (left, top, right, _) = l.cell(pin, a);
        let mut size = windows::Win32::Foundation::SIZE::default();
        let _ = SelectObject(dc, d.fonts[1].into());
        let _ = GetTextExtentPoint32W(dc, d.wide(&text), &mut size);
        let width = (size.cx + 26).clamp(100, w - 32);
        let x = ((left + right - width) / 2).clamp(16, w - 16 - width);
        let ink = tone(pin.0);
        d.rect((x, top - 34, x + width, top - 3), 0x111c2a, ink, 6);
        d.label(
            (x + 8, top - 34, x + width - 8, top - 3),
            &text,
            TEXT,
            1,
            true,
        );
        d.rect((left, top, right, top + 2), ink, ink, 0);
    }
}
