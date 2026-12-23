mod layout;
mod render;
#[cfg(test)]
pub use render::draw;
pub(crate) use render::{asio_status, draw_frame, meter_cells};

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
        7 => "ASIO HOST OUT",
        DRIVER_OUT => "ASIO DRIVER OUT",
        _ => unreachable!(),
    }
}
pub fn tone(g: u32) -> u32 {
    if g == DRIVER_OUT {
        return 0xffad81;
    }
    [
        0, 0xff9385, 0x63e5ab, 0xecc270, 0xb998ff, 0x55d1d6, 0x88beff, 0x93aaff,
    ][g as usize]
}
pub fn route_text(r: Route, rack: u8) -> String {
    format!(
        "{} {:02}   ↔   {} {:02}",
        name(r.group, rack),
        r.row + 1,
        if r.bank == 0 { "HOST IN" } else { "HOST OUT" },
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
    .unwrap_or(asio_link_host::tr!(OFF).into())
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
    if a.saving_flac() {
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
        ResetAsio => tr!(REQUEST_AN_ASIO_RESET_FROM_THE_HOST),
        ResetNetwork => tr!(RESET_INPUT_POSITION_TO_THE_SELECTED_LATENCY),
        Audio => tr!(START_OR_STOP_ASIO),
        Devices => tr!(DEVICE_PANELS_ROUTING_AND_DIAGNOSTICS),
        Flow if a.flow => tr!(HIDE_CONNECTIONS),
        Flow => tr!(SHOW_CONNECTIONS),
        Record => match recording(a) {
            Recording::Idle => tr!(RECORD_UP_TO_8_DRIVER_OUT_MIX),
            Recording::Saving => tr!(SAVING_FLAC),
            Recording::Active => tr!(STOP_FLAC_RECORDING),
            Recording::Error => tr!(FLAC_RECORDING_ERROR_CLOSE_FILE),
            Recording::Drops => tr!(FLAC_RECORDING_DROPS_STOP_RECORDING),
        },
        Net(4) => tr!(TCP_INPUT_ADDRESS_AND_SYNC),
        Net(_) => tr!(TCP_OUTPUT_ADDRESS_AND_FORMAT),
        Update => tr!(OPEN_RELEASE_ON_GITHUB),
        Tool => tr!(ASIO_WDM_AND_LANGUAGE_SETTINGS),
        Rack(id) if !a.has_pair(id) && a.live.is_some() => {
            tr!(MISSING_FROM_PROFILE)
        }
        Rack(_) => tr!(SHOW_RACK_PAIR),
        Profiles | Create | Open => tr!(SELECT_CREATE_OR_OPEN_A_PROFILE),
        SaveAs => tr!(SAVE_AS_CTRL_SHIFT_S),
        Save => tr!(SAVE_CHANGES_CTRL_S),
        Undo => tr!(UNDO_LAST_CHANGE_CTRL_Z),
        Delete => tr!(REMOVE_SELECTED_CONNECTION_DEL),
        Gain => tr!(SELECTED_CONNECTION_GAIN),
        Source => tr!(TEST_ROUTING_OFFLINE),
        Master(_) => tr!(RACK_GAIN_DRAG_UP_OR_DOWN),
        Delay(4, _) => tr!(NETWORK_IN_LATENCY_DRAG_UP_OR_DOWN),
        Delay(g, pair) => {
            if let Some(stats) = a.live.as_ref().and_then(|l| l.activity.wdm.as_ref()) {
                let code = stats.streams[(g - 2) as usize][pair].code;
                let desc = match code {
                    0 => "OK",
                    1 => tr!(STREAMING),
                    2 => tr!(NO_WDM_STREAM),
                    3 => tr!(INACTIVE),
                    4 => tr!(PAUSED_STATUS),
                    5 => tr!(STOPPED),
                    0x80000000 => tr!(SAMPLE_RATE_MISMATCH),
                    0x80000001 => tr!(CANNOT_LOCK_BUFFER),
                    0x80000002 => tr!(UNSUPPORTED_ASIO_FORMAT),
                    0x80000004 => tr!(INVALID_WDM_FORMAT),
                    0x80000069 => tr!(DRIVER_UNAVAILABLE),
                    _ => return format!("WDM {:02} · 0x{code:08X}", pair + 1),
                };
                return format!("{} {:02} · {desc}", name(g, a.tab()), pair + 1);
            }
            tr!(WDM_LATENCY_RIGHT_CLICK_TO_RESET_DOUBLE)
        }
        Map(..) => tr!(CONNECT_1_1_OR_CLEAR_THE_BANK),
        List => tr!(SELECT_A_CONNECTION_FROM_THE_LIST),
    }
    .into()
}
