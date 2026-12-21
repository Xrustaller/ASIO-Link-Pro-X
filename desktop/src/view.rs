mod layout;
mod render;
#[cfg(test)]
pub use render::draw;
pub(crate) use render::{draw_frame, meter_cells};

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
    selected_font: Option<usize>,
    text_color: Option<u32>,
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
            selected_font: None,
            text_color: None,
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
    unsafe fn select_font(&mut self, font: usize) {
        if self.selected_font != Some(font)
            && !SelectObject(self.dc, self.fonts[font].into()).0.is_null()
        {
            self.selected_font = Some(font);
        }
    }

    unsafe fn label(&mut self, area: Area, txt: &str, fg: u32, font: usize, center: bool) {
        // Some user32 builds read the first UTF-16 unit even for a zero count.
        if txt.is_empty() {
            return;
        }
        self.wide(txt);
        self.draw_text(area, fg, font, center);
    }

    unsafe fn channel_number(&mut self, area: Area, num: u8, fg: u32, font: usize) {
        self.text.clear();
        if num >= 10 {
            self.text.push(u16::from(b'0' + num / 10));
        }
        self.text.push(u16::from(b'0' + num % 10));
        self.draw_text(area, fg, font, true);
    }

    unsafe fn draw_text(&mut self, (l, t, r, b): Area, fg: u32, font: usize, center: bool) {
        self.select_font(font);
        if self.text_color != Some(fg) && SetTextColor(self.dc, color(fg)).0 != u32::MAX {
            self.text_color = Some(fg);
        }
        let mut area = RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        };
        DrawTextW(
            self.dc,
            &mut self.text,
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
            "Панели устройств, маршруты и диагностика",
            "Device panels, routing and diagnostics"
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
