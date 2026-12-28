mod channels;
pub(crate) use channels::{name, pin_text, route_text, src_label, WdmChannel, TEST_SOURCES};
mod layout;
mod render;
mod windows_audio;
#[cfg(test)]
pub use render::draw;
pub(crate) use render::{asio_status, draw_frame, meter_cells, PeakHint};

use crate::model::*;
pub(crate) mod about;
use asio_link_core::oas::Route;
use windows::{
    core::w,
    Win32::{Foundation::*, Graphics::Gdi::*},
};
pub type Pt = (i32, i32);
// Like Win32 RECT, areas include the left/top edges and exclude the right/bottom.
pub type Area = (i32, i32, i32, i32);
// Preserve fixed slot and probe numbering even with a mono device or 64 ASIO channels.
const LANES_PER_SLOT: u8 = 2;
pub(crate) const PROBE_CHANNELS: usize = 32;
pub(crate) const MAX_WDM_DELAY_MS: f64 = 50.;
pub(crate) const MAX_NETWORK_DELAY_MS: f64 = 250.;
const WINDOWS_LABEL_END: i32 = 162;
const HINT_HEIGHT: i32 = 34;
const HINT_LINE: i32 = 22;

// Invalidate the previous bubble too when the new text needs fewer lines.
pub(crate) fn hint_repaint_height(pin: Pin) -> i32 {
    if matches!(pin.0, WINDOWS_IN | WINDOWS_OUT) {
        HINT_HEIGHT + 2 * HINT_LINE
    } else {
        HINT_HEIGHT
    }
}

#[derive(Default)]
pub(crate) struct WindowsMeter {
    pub level: f32,
    pub line: f32,
    pub peak: f32,
    pub hot: bool,
    pub lost: bool,
}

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

pub fn inside((x, y): Pt, (left, top, right, bottom): Area) -> bool {
    x >= left && x < right && y >= top && y < bottom
}

pub fn tone(group: u32) -> u32 {
    match group {
        DRIVER_OUT => 0xffad81,
        WINDOWS_IN => 0x68cddd,
        WINDOWS_OUT => 0xe7a1cb,
        // Legacy group IDs are one-based. The first entry pads the palette.
        _ => [
            0, 0xff9385, 0x63e5ab, 0xecc270, 0xb998ff, 0x55d1d6, 0x88beff, 0x93aaff,
        ][group as usize],
    }
}

pub fn db(level: i32) -> String {
    if level <= 0 {
        "−∞ dB".into()
    } else {
        // OAS stores linear amplitude. A gain of UNITY corresponds to 0 dB.
        format!(
            "{:.1} dB",
            20. * (level as f64 / f64::from(asio_link_core::oas::UNITY)).log10()
        )
    }
}

pub(crate) const BG: u32 = 0x0d121a;
pub(crate) const TEXT: u32 = 0xe6edf7;
pub(crate) const DIM: u32 = 0x9badc1;
pub(crate) const MINT: u32 = 0x68e8c1;
pub(crate) fn color(rgb: u32) -> COLORREF {
    // Palette literals use 0xRRGGBB, while COLORREF stores 0x00BBGGRR.
    COLORREF(rgb.swap_bytes() >> 8)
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
        let fonts = styles.map(|(height, weight)| {
            CreateFontW(
                -height,
                0,
                0,
                0,
                weight,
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

    unsafe fn rect(
        &self,
        (left, top, right, bottom): Area,
        background: u32,
        edge: u32,
        diameter: i32,
    ) {
        let _ = SetDCBrushColor(self.dc, color(background));
        let _ = SetDCPenColor(self.dc, color(edge));
        let _ = RoundRect(self.dc, left, top, right, bottom, diameter, diameter);
    }

    unsafe fn line(&self, (x, y): Pt, (end_x, end_y): Pt, ink: u32) {
        let _ = SetDCPenColor(self.dc, color(ink));
        let _ = MoveToEx(self.dc, x, y, None);
        let _ = LineTo(self.dc, end_x, end_y);
    }

    unsafe fn knob(&self, x: i32, y: i32, angle: f64, active: bool) {
        let ink = if active { MINT } else { 0xb9e2e0 };
        // Include the center pixel in the odd-sized knob.
        const RADIUS: i32 = 7;
        self.rect(
            (x - RADIUS, y - RADIUS, x + RADIUS + 1, y + RADIUS + 1),
            ink,
            ink,
            2 * RADIUS + 1,
        );
        self.line(
            (x, y),
            (
                x + (f64::from(RADIUS) * angle.sin()).round() as i32,
                y - (f64::from(RADIUS) * angle.cos()).round() as i32,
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

    unsafe fn label(&mut self, area: Area, text: &str, foreground: u32, font: usize, center: bool) {
        // Some user32 builds read the first UTF-16 unit even for a zero count.
        if text.is_empty() {
            return;
        }
        self.wide(text);
        self.draw_text(area, foreground, font, center);
    }

    unsafe fn channel_number(&mut self, area: Area, number: u8, foreground: u32, font: usize) {
        self.text.clear();
        // All channel numbers fit in two digits. Reuse the UTF-16 scratch buffer.
        if number >= 10 {
            self.text.push(u16::from(b'0' + number / 10));
        }
        self.text.push(u16::from(b'0' + number % 10));
        self.draw_text(area, foreground, font, true);
    }

    unsafe fn draw_text(
        &mut self,
        (left, top, right, bottom): Area,
        foreground: u32,
        font: usize,
        center: bool,
    ) {
        self.select_font(font);
        if self.text_color != Some(foreground)
            && SetTextColor(self.dc, color(foreground)).0 != u32::MAX
        {
            self.text_color = Some(foreground);
        }
        let mut area = RECT {
            left,
            top,
            right,
            bottom,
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

fn tab_index(id: u8) -> usize {
    TAB_IDS.iter().position(|&n| n == id).expect("routing tab")
}

fn tab_color(id: u8) -> u32 {
    match id {
        LOOPER_TAB => 0xf2bd69,
        NETWORK2_TAB => 0x55d1d6,
        WINDOWS_TAB => 0xe7a1cb,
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

pub(crate) fn recording(model: &App) -> Recording {
    if model.saving_flac() {
        return Recording::Saving;
    }
    match model
        .live
        .as_ref()
        .and_then(|session| session.jobs[crate::live::RECORDING_JOB].as_ref())
    {
        Some(job) if job.status() == crate::devices::JOB_FAILED => Recording::Error,
        Some(job) if job.lost() != 0 => Recording::Drops,
        Some(_) => Recording::Active,
        None => Recording::Idle,
    }
}

fn hint(act: Action, model: &App) -> String {
    use asio_link_host::tr;
    use Action::*;
    match act {
        ResetAsio => tr!(REQUEST_AN_ASIO_RESET_FROM_THE_HOST),
        ResetNetwork => tr!(RESET_INPUT_POSITION_TO_THE_SELECTED_LATENCY),
        Audio => tr!(START_OR_STOP_ASIO),
        Devices => tr!(DEVICE_PANELS_ROUTING_AND_DIAGNOSTICS),
        Flow if model.flow => tr!(HIDE_CONNECTIONS),
        Flow => tr!(SHOW_CONNECTIONS),
        Record => match recording(model) {
            Recording::Idle if model.count(HOST_OUT) == 0 => tr!(NO_HOST_OUTPUTS_TO_RECORD),
            Recording::Idle => tr!(RECORD_UP_TO_8_HOST_OUT),
            Recording::Saving => tr!(SAVING_FLAC),
            Recording::Active => tr!(STOP_FLAC_RECORDING),
            Recording::Error => tr!(FLAC_RECORDING_ERROR_CLOSE_FILE),
            Recording::Drops => tr!(FLAC_RECORDING_DROPS_STOP_RECORDING),
        },
        Net(AUX_IN) => tr!(TCP_INPUT_ADDRESS_AND_SYNC),
        Net(_) => tr!(TCP_OUTPUT_ADDRESS_AND_FORMAT),
        Update => tr!(OPEN_RELEASE_ON_GITHUB),
        Tool => tr!(ASIO_WDM_AND_LANGUAGE_SETTINGS),
        Rack(WINDOWS_TAB) => tr!(WINDOWS_AUDIO_DEVICES),
        Rack(id) if !model.tab_available(id) && model.live.is_some() => {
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
        Delay(AUX_IN, _) => {
            return asio_link_host::local_format!(FMT_NETWORK_IN_LATENCY, name(AUX_IN, model.tab()))
        }
        Delay(group, pair) => {
            if let Some(stats) = model
                .live
                .as_ref()
                .and_then(|session| session.activity.wdm.as_ref())
            {
                let code = stats.streams[(group - SPEAKERS_IN) as usize][pair].code;
                // Stream statuses come from ASIOVADPRO. Keep unknown driver errors visible in hex.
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
                    _ => {
                        return format!(
                            "{} {:02} · 0x{code:08X}",
                            name(group, model.tab()),
                            pair + 1
                        )
                    }
                };
                return format!("{} {:02} · {desc}", name(group, model.tab()), pair + 1);
            }
            tr!(WDM_LATENCY_RIGHT_CLICK_TO_RESET_DOUBLE)
        }
        Map(..) => tr!(CONNECT_1_1_OR_CLEAR_THE_BANK),
        List => tr!(SELECT_A_CONNECTION_FROM_THE_LIST),
    }
    .into()
}
