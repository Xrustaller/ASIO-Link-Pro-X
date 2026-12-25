mod document;
mod edit;
mod windows_audio;

use asio_link_core::oas::{Profile, Route};
use asio_link_host::{
    catalog::{drivers, Entry, Preset},
    probe::Probe,
};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use windows::core::GUID;
const UNDO_LIMIT: usize = 20;
pub use asio_link_core::oas::{DRIVER_OUT, PROFILE_SIZE, RECORD_SIZE as SIZE};
use asio_link_host::wasapi::Config as WindowsAudio;
pub use asio_link_host::wasapi::{WINDOWS_IN, WINDOWS_OUT};
pub const ROWS: [u32; 10] = [2, 1, 6, 7, DRIVER_OUT, 3, 4, 5, WINDOWS_IN, WINDOWS_OUT];
// A UI tab only. Never use this as a rack index in the OAS document.
pub const WINDOWS_TAB: u8 = 12;
pub const TAB_IDS: [u8; 4] = [4, 6, 8, WINDOWS_TAB];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin(pub u32, pub u8);
impl Pin {
    pub fn bus(self) -> bool {
        self.0 == 6 || self.0 == 7
    }
    fn input(self) -> bool {
        matches!(self.0, 1 | 2 | 4 | WINDOWS_IN)
    }
}
pub fn ends(r: Route) -> [Pin; 2] {
    [Pin(r.group, r.row), Pin(6 + r.bank as u32, r.column)]
}
#[derive(Clone, Copy)]
pub struct Drag {
    pub origin: Pin,
    pub cable: Option<Route>,
    pub wire: bool,
    pub xy: (i32, i32),
    pub delete_at: Option<((i32, i32), Route)>,
}
impl Drag {
    pub fn move_to(&mut self, xy: (i32, i32)) -> bool {
        // A second mouse-down may start a drag even if Windows reports a double-click.
        if self
            .delete_at
            .is_some_and(|((x, y), _)| x.abs_diff(xy.0) > 4 || y.abs_diff(xy.1) > 4)
        {
            self.delete_at = None;
        }
        std::mem::replace(&mut self.xy, xy) != xy
    }
}
#[derive(Clone, Copy)]
pub struct Knob {
    pub group: u32,
    pub pair: Option<usize>,
    pub y: i32,
    pub initial: f64,
}
#[derive(Clone, Copy)]
struct SavedSession {
    id: GUID,
    channels: usize,
    header: [u8; 48],
}

pub struct App {
    pub daw: Option<crate::daw::Session>,
    pub knob: Option<Knob>,
    pub prefs: crate::tool::Prefs,
    pub profile: Profile,
    pub windows: WindowsAudio,
    pub(crate) windows_names: crate::endpoint_names::WindowsNames,
    pub(crate) saved_windows: WindowsAudio,
    pub routes: Vec<Route>,
    pub selected: Option<Route>,
    pub drag: Option<Drag>,
    // Live previews never swap the network pair used by the audio engine.
    pub preview: Option<u8>,
    windows_tab: bool,
    pub other_routes: Vec<(u8, Route)>,
    pub drivers: Vec<Entry>,
    pub driver: Option<GUID>,
    pub channels: usize,
    pub source: Option<usize>,
    pub levels: Option<[f32; 96]>,
    pub host_out: [f32; 64],
    pub loop_signal: u64,
    pub(crate) probe: Option<Probe>,
    pub live: Option<crate::live::Live>,
    pub last_wdm_failure: Option<crate::devices::WdmSummary>,
    pub finalizing: Option<crate::devices::Finalizing>,
    /// A failed stream stays marked until the next successful open. Value includes WDM.
    pub failed_stream: Option<bool>,
    pub switching: bool,
    pending_tab_sync: bool,
    pub flow: bool,
    pub hover: Option<crate::view::Action>,
    pub pressed_reset: Option<crate::view::Action>,
    pub hover_pin: Option<Pin>,
    pub endpoints: crate::endpoint_names::Hover,
    wdm_width: u8,
    pub path: Option<PathBuf>,
    pub profiles: crate::profiles::Library,
    saved: Vec<u8>,
    extra: Vec<u8>,
    pub rack: u8,
    saved_session: Option<SavedSession>,
    pub undo: VecDeque<(u8, Vec<u8>, WindowsAudio)>,
    pub note: String,
}
pub(crate) fn empty_profile() -> Profile {
    Profile::disconnected()
}
#[cfg(test)]
fn demo() -> Profile {
    let mut p = Profile::empty();
    let mut link = |group, bank, row, column| {
        p.set(Route {
            group,
            bank,
            row,
            column,
            level: 256,
        })
        .unwrap()
    };
    for i in 0..32 {
        if i < 2 {
            link(1, 0, i, i);
            link(2, 1, i, i)
        } else {
            link(2, 0, i, i)
        }
        if i != 14 && i != 15 {
            link(3, 1, i, if (2..14).contains(&i) { i + 2 } else { i })
        }
    }
    p
}
impl App {
    pub fn new() -> Self {
        Self::with_profile(empty_profile(), None)
    }
    #[cfg(test)]
    pub fn example() -> Self {
        Self::with_profile(demo(), Some(32))
    }
    #[cfg(test)]
    pub fn stereo_example(profile: Profile) -> Self {
        let mut app = Self::with_profile(profile, None);
        app.wdm_width = 2;
        app
    }
    fn with_profile(profile: Profile, source: Option<usize>) -> Self {
        let mut a = Self {
            daw: None,
            prefs: Default::default(),
            saved: profile.bytes().to_vec(),
            windows: WindowsAudio::default(),
            windows_names: Default::default(),
            saved_windows: WindowsAudio::default(),
            extra: Vec::new(),
            rack: 4,
            saved_session: None,
            profile,
            routes: vec![],
            selected: None,
            drag: None,
            knob: None,
            preview: None,
            windows_tab: false,
            other_routes: vec![],
            drivers: drivers().unwrap_or_default(),
            driver: None,
            channels: 32,
            source,
            levels: None,
            host_out: [0.; 64],
            loop_signal: 0,
            probe: None,
            live: None,
            last_wdm_failure: None,
            finalizing: None,
            failed_stream: None,
            switching: false,
            pending_tab_sync: false,
            flow: true,
            hover: None,
            pressed_reset: None,
            hover_pin: None,
            endpoints: Default::default(),
            wdm_width: asio_link_host::vad::configured_layout().map_or(2, |v| v.settings().1 as u8),
            path: None,
            profiles: Default::default(),
            undo: VecDeque::new(),
            note: String::new(),
        };
        a.refresh();
        a
    }

    pub fn block(&self, g: u32) -> usize {
        self.profile
            .bytes()
            .as_chunks::<SIZE>()
            .0
            .iter()
            .position(|s| s[8] == g as u8)
            .unwrap()
            * SIZE
    }
    fn delay_offset(&self, g: u32, pair: usize) -> usize {
        self.block(g) + if g == 4 { 0x80a0 } else { 0x80a8 + 8 * pair }
    }
    pub fn delay(&self, g: u32, pair: usize) -> f64 {
        let i = self.delay_offset(g, pair);
        f64::from_le_bytes(self.profile.bytes()[i..i + 8].try_into().unwrap())
    }
    pub fn tabs(&self) -> impl Iterator<Item = (u8, &'static str)> + '_ {
        self.prefs
            .tabs()
            .chain(self.has_windows().then_some((WINDOWS_TAB, "WASAPI")))
    }
    pub fn tab_visible(&self, id: u8) -> bool {
        if id == WINDOWS_TAB {
            self.has_windows()
        } else {
            self.prefs.tabs().any(|(tab, _)| tab == id)
        }
    }
    pub fn tab_available(&self, id: u8) -> bool {
        if id == WINDOWS_TAB {
            self.has_windows()
        } else {
            self.has_pair(id)
        }
    }
    pub fn editable_group(&self, group: u32) -> bool {
        match group {
            WINDOWS_IN | WINDOWS_OUT => self.windows_tab,
            4 | 5 => !self.windows_tab && self.preview.is_none() && self.tab_visible(self.rack),
            _ => true,
        }
    }
    pub(crate) fn finish_switch(&mut self) {
        self.switching = false;
        if self.pending_tab_sync {
            self.sync_tabs();
        }
    }
    pub fn sync_tabs(&mut self) {
        // A driver can pump settings messages while Live is temporarily
        // detached. Wait until it is known whether to preview or swap racks.
        self.pending_tab_sync = self.switching;
        if self.pending_tab_sync || self.tab_visible(self.tab()) {
            return;
        }
        // Never create a rack just because its tab became visible.
        let next = self
            .tabs()
            .map(|(id, _)| id)
            .find(|&id| self.tab_available(id))
            .unwrap_or(4);
        self.drag = None;
        // A shared settings change can hide the rack before mouse-up.
        // Cancel the preview while its original controls are still active.
        self.finish_turn(true);
        self.selected = None;
        self.hover_pin = None;
        if self.tab() != next {
            let note = std::mem::take(&mut self.note);
            let _ = self.show_pair(next);
            self.note = note;
        }
    }
    pub fn tab(&self) -> u8 {
        if self.windows_tab {
            WINDOWS_TAB
        } else {
            self.preview.unwrap_or(self.rack)
        }
    }
    pub fn tab_routes(&self) -> impl Iterator<Item = (u8, Route)> + '_ {
        self.routes
            .iter()
            .filter(|r| matches!(r.group, 4 | 5))
            .map(|&r| (self.rack, r))
            .chain(self.other_routes.iter().copied())
            .chain(self.windows.routes.iter().map(|&r| (WINDOWS_TAB, r)))
    }
    pub fn available_routes(&self) -> impl Iterator<Item = Route> + '_ {
        self.routes.iter().copied().filter(|r| {
            self.editable_group(r.group)
                && (!matches!(r.group, DRIVER_OUT | WINDOWS_IN | WINDOWS_OUT)
                    || ends(*r).iter().all(|p| self.has_pin(*p)))
        })
    }
    pub fn wdm_width(&self) -> u8 {
        self.live
            .as_ref()
            .and_then(|l| l.activity.wdm.as_ref())
            .map_or(self.wdm_width, |m| if m.devices == 4 { 8 } else { 2 })
    }
    pub fn count(&self, g: u32) -> u8 {
        let cfg = self.prefs.config(self.channels);
        match g {
            WINDOWS_IN | WINDOWS_OUT => self.windows_count(g),
            1 => self
                .live
                .as_ref()
                .map_or(2, |s| s.stream().physical()[0].clamp(0, 64) as u8),
            DRIVER_OUT => self
                .live
                .as_ref()
                .map_or(2, |s| s.stream().physical()[1].clamp(0, 64) as u8),
            6 => cfg.inputs as u8,
            7 => cfg.outputs as u8,
            4 | 5 if self.tab() == 6 => self.channels as u8,
            4 | 5 => 16,
            _ => 32, // Both WDM layouts expose 32 pins.
        }
    }
    pub fn measure(&mut self) {
        self.loop_signal = 0;
        self.levels = None;
        self.note.clear();
        if let Some(live) = &mut self.live {
            live.apply(&self.profile);
            return;
        }
        let Some(src) = self.source else {
            self.probe = None;
            return;
        };
        let profile = self.profile.clone();
        let ok = if let Some(probe) = &self.probe {
            probe.update(profile).is_ok()
        } else {
            self.probe = Probe::new(profile).ok();
            self.probe.is_some()
        };
        if ok {
            let probe = self.probe.as_mut().unwrap();
            self.levels = if self.rack == 6 {
                // Always start with empty feedback and advance exactly one return.
                let result = (|| -> Result<[f32; 96], asio_link_host::Error> {
                    probe.stream().looper(Some(&self.profile))?;
                    let mut first = probe.measure(src)?;
                    self.loop_signal = probe.stream().looper_signal();
                    let delayed = probe.silence()?;
                    for (to, x) in first.iter_mut().zip(delayed) {
                        if x.abs() > to.abs() {
                            *to = x
                        }
                    }
                    Ok(first)
                })();
                let _ = probe.stream().looper(None);
                result.ok()
            } else {
                probe.measure(src).ok()
            };
            self.host_out = probe.stream().take_meter_peaks().1[7].0;
        }
        if self.levels.is_none() {
            self.note = asio_link_host::tr!(TEST_FAILED_CHECK_WDM_LATENCY).into()
        }
    }
    fn refresh_controls(&mut self) {
        self.note.clear();
        self.drag = None;
        self.knob = None;
        self.selected = None;
        self.hover_pin = None;
        self.routes = self.profile.routes().collect();
        self.routes.extend_from_slice(&self.windows.routes);
        if self.profile.legacy_outputs() {
            // Keep the entire diagonal available across driver/width changes.
            self.routes.extend((0..64).map(|i| Route {
                group: DRIVER_OUT,
                bank: 1,
                row: i,
                column: i,
                level: 256,
            }));
        }
        if self.preview.is_some_and(|id| !self.has_pair(id)) {
            self.preview = None;
        }
        self.other_routes.clear();
        for pair in self.extra.as_chunks::<{ 2 * SIZE }>().0 {
            if !matches!(pair[8], 6 | 8) {
                continue;
            }
            let id = if pair[8] == self.rack { 4 } else { pair[8] };
            self.other_routes
                .extend(Profile::block_routes(pair).map(|mut r| {
                    r.group = 4 + r.group % 2;
                    (id, r)
                }));
        }
    }
    pub fn refresh(&mut self) {
        self.refresh_controls();
        self.measure()
    }
}
