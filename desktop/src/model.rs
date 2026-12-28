//! Mixer state. A pin identifies a rack and a zero-based channel, independently
//! of the rack's current on-screen position.
mod document;
mod edit;
mod windows_audio;

use asio_link_core::oas::{
    Profile, Route, DELAY_BYTES, DISCONNECTED, GROUP_GAIN, GROUP_ID, METADATA, UNITY, WDM_DELAYS,
};
pub use asio_link_core::oas::{DRIVER_OUT, PROFILE_SIZE, RECORD_SIZE as SIZE};
pub(crate) use asio_link_core::oas::{
    NETWORK_ADDRESS, NETWORK_ADDRESS_BYTES as ADDRESS_BYTES, NETWORK_BITS, NETWORK_DELAY,
    NETWORK_RATE, NETWORK_SYNC,
};
use asio_link_host::wasapi::Config as WindowsAudio;
pub use asio_link_host::wasapi::{WINDOWS_IN, WINDOWS_OUT};
use asio_link_host::{
    catalog::{drivers, Entry, Preset},
    probe::Probe,
};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use windows::core::GUID;
const UNDO_LIMIT: usize = 20;
// A double-click may turn into a drag while the second press is held.
const DOUBLE_CLICK_SLOP_PX: u32 = 4;

// ALP starts with an 8-byte signature, a 36-byte GUID and a u32 channel count.
const ALP_CHANNEL_COUNT_OFFSET: usize = 8 + 36;
const ALP_HEADER_BYTES: usize = ALP_CHANNEL_COUNT_OFFSET + size_of::<u32>();

// Rack IDs 1..5 are stored in the OAS records. The two host buses correspond
// to matrix banks 0 and 1. Auxiliary tabs share the same two editable rows.
pub const DRIVER_IN: u32 = 1;
pub const SPEAKERS_IN: u32 = 2;
pub const MIX_OUT: u32 = 3;
pub const AUX_IN: u32 = 4;
pub const AUX_OUT: u32 = 5;
pub const HOST_IN: u32 = 6;
pub const HOST_OUT: u32 = 7;
pub const ROWS: [u32; 10] = [
    SPEAKERS_IN,
    DRIVER_IN,
    HOST_IN,
    HOST_OUT,
    DRIVER_OUT,
    MIX_OUT,
    AUX_IN,
    AUX_OUT,
    WINDOWS_IN,
    WINDOWS_OUT,
];
// Tab IDs for OAS pairs are the record IDs of their inputs, not pin groups.
pub const NETWORK_TAB: u8 = 4;
pub const LOOPER_TAB: u8 = 6;
pub const NETWORK2_TAB: u8 = 8;
// A UI tab only. Never use this as a rack index in the OAS document.
pub const WINDOWS_TAB: u8 = 12;
pub const TAB_IDS: [u8; 4] = [NETWORK_TAB, LOOPER_TAB, NETWORK2_TAB, WINDOWS_TAB];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin(pub u32, pub u8);
impl Pin {
    pub fn bus(self) -> bool {
        matches!(self.0, HOST_IN | HOST_OUT)
    }

    fn input(self) -> bool {
        matches!(self.0, DRIVER_IN | SPEAKERS_IN | AUX_IN | WINDOWS_IN)
    }
}

pub fn ends(route: Route) -> [Pin; 2] {
    [
        Pin(route.group, route.row),
        Pin(HOST_IN + u32::from(route.bank), route.column),
    ]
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
        if self.delete_at.is_some_and(|((x, y), _)| {
            x.abs_diff(xy.0) > DOUBLE_CLICK_SLOP_PX || y.abs_diff(xy.1) > DOUBLE_CLICK_SLOP_PX
        }) {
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
    header: [u8; ALP_HEADER_BYTES],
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
    // The offline probe returns three 32-channel runs: HOST IN, DRIVER OUT and MIX OUT.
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
    let mut profile = Profile::empty();
    let mut link = |group, bank, row, column| {
        profile
            .set(Route {
                group,
                bank,
                row,
                column,
                level: UNITY,
            })
            .unwrap()
    };
    for channel in 0..32 {
        if channel < 2 {
            link(DRIVER_IN, 0, channel, channel);
            link(SPEAKERS_IN, 1, channel, channel)
        } else {
            link(SPEAKERS_IN, 0, channel, channel)
        }
        // Leave MIX 15/16 empty and shift 3..14 past the first two stereo pairs.
        if channel != 14 && channel != 15 {
            link(
                MIX_OUT,
                1,
                channel,
                if (2..14).contains(&channel) {
                    channel + 2
                } else {
                    channel
                },
            )
        }
    }
    profile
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
        let mut mixer = Self {
            daw: None,
            prefs: Default::default(),
            saved: profile.bytes().to_vec(),
            windows: WindowsAudio::default(),
            windows_names: Default::default(),
            saved_windows: WindowsAudio::default(),
            extra: Vec::new(),
            rack: NETWORK_TAB,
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
            wdm_width: asio_link_host::vad::configured_layout()
                .map_or(2, |layout| layout.settings().1 as u8),
            path: None,
            profiles: Default::default(),
            undo: VecDeque::new(),
            note: String::new(),
        };
        mixer.refresh();
        mixer
    }

    pub fn block(&self, group: u32) -> usize {
        self.profile
            .bytes()
            .as_chunks::<SIZE>()
            .0
            .iter()
            .position(|record| record[GROUP_ID] == group as u8)
            .unwrap()
            * SIZE
    }

    fn delay_offset(&self, group: u32, pair: usize) -> usize {
        self.block(group)
            + if group == AUX_IN {
                NETWORK_DELAY
            } else {
                WDM_DELAYS + DELAY_BYTES * pair
            }
    }

    pub fn delay(&self, group: u32, pair: usize) -> f64 {
        let offset = self.delay_offset(group, pair);
        f64::from_le_bytes(
            self.profile.bytes()[offset..offset + DELAY_BYTES]
                .try_into()
                .unwrap(),
        )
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
            AUX_IN | AUX_OUT => {
                !self.windows_tab && self.preview.is_none() && self.tab_visible(self.rack)
            }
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
            .unwrap_or(NETWORK_TAB);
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
            .filter(|route| matches!(route.group, AUX_IN | AUX_OUT))
            .map(|&route| (self.rack, route))
            .chain(self.other_routes.iter().copied())
            .chain(
                self.windows
                    .routes
                    .iter()
                    .map(|&route| (WINDOWS_TAB, route)),
            )
    }

    pub fn available_routes(&self) -> impl Iterator<Item = Route> + '_ {
        self.routes.iter().copied().filter(|route| {
            self.editable_group(route.group)
                && (!matches!(route.group, DRIVER_OUT | WINDOWS_IN | WINDOWS_OUT)
                    || ends(*route).iter().all(|pin| self.has_pin(*pin)))
        })
    }

    pub fn wdm_width(&self) -> u8 {
        self.live
            .as_ref()
            .and_then(|live| live.activity.wdm.as_ref())
            // WDM always exposes 32 pins, either 4 × 8 or 16 × 2.
            .map_or(
                self.wdm_width,
                |monitor| if monitor.devices == 4 { 8 } else { 2 },
            )
    }

    pub fn count(&self, group: u32) -> u8 {
        let config = self.prefs.config(self.channels);
        match group {
            WINDOWS_IN | WINDOWS_OUT => self.windows_count(group),
            DRIVER_IN => self
                .live
                .as_ref()
                .map_or(2, |live| live.stream().physical()[0].clamp(0, 64) as u8),
            DRIVER_OUT => self
                .live
                .as_ref()
                .map_or(2, |live| live.stream().physical()[1].clamp(0, 64) as u8),
            HOST_IN => config.inputs as u8,
            HOST_OUT => config.outputs as u8,
            AUX_IN | AUX_OUT if self.tab() == LOOPER_TAB => self.channels as u8,
            AUX_IN | AUX_OUT => 16,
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
        let Some(source_channel) = self.source else {
            self.probe = None;
            return;
        };
        let profile = self.profile.clone();
        let prepared = if let Some(probe) = &self.probe {
            probe.update(profile).is_ok()
        } else {
            self.probe = Probe::new(profile).ok();
            self.probe.is_some()
        };
        if prepared {
            let probe = self.probe.as_mut().unwrap();
            self.levels = if self.rack == LOOPER_TAB {
                // Always start with empty feedback and advance exactly one return.
                let result = (|| -> Result<[f32; 96], asio_link_host::Error> {
                    probe.stream().looper(Some(&self.profile))?;
                    let mut first = probe.measure(source_channel)?;
                    self.loop_signal = probe.stream().looper_signal();
                    let delayed = probe.silence()?;
                    for (peak, delayed_peak) in first.iter_mut().zip(delayed) {
                        if delayed_peak.abs() > peak.abs() {
                            *peak = delayed_peak
                        }
                    }
                    Ok(first)
                })();
                let _ = probe.stream().looper(None);
                result.ok()
            } else {
                probe.measure(source_channel).ok()
            };
            self.host_out = probe.stream().take_meter_peaks().1[HOST_OUT as usize].0;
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
            self.routes.extend((0..64).map(|channel| Route {
                group: DRIVER_OUT,
                bank: 1,
                row: channel,
                column: channel,
                level: UNITY,
            }));
        }
        if self.preview.is_some_and(|tab_id| !self.has_pair(tab_id)) {
            self.preview = None;
        }
        self.other_routes.clear();
        for pair in self.extra.as_chunks::<{ 2 * SIZE }>().0 {
            if !matches!(pair[GROUP_ID], LOOPER_TAB | NETWORK2_TAB) {
                continue;
            }
            let tab_id = if pair[GROUP_ID] == self.rack {
                NETWORK_TAB
            } else {
                pair[GROUP_ID]
            };
            self.other_routes
                .extend(Profile::block_routes(pair).map(|mut route| {
                    // Each pair has an even input ID and an odd output ID.
                    route.group = AUX_IN + route.group % 2;
                    (tab_id, route)
                }));
        }
    }

    pub fn refresh(&mut self) {
        self.refresh_controls();
        self.measure()
    }
}
