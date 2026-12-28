use super::control;
use super::{buffer_sizes, ToolConfig, GUID, SAMPLE_RATES_HZ};
use crate::model::{LOOPER_TAB, NETWORK2_TAB, NETWORK_TAB};
use asio_link_host::wasapi::Config;

const MAGIC: &[u8; 8] = b"ALTOOL01";
// Tool.bin starts with the magic, two 32-bit values and two channel counts.
// Keep these offsets independent of Rust padding and the size of usize.
const RATE: usize = MAGIC.len();
const BUFFER: usize = RATE + size_of::<u32>();
const INPUTS: usize = BUFFER + size_of::<i32>();
const OUTPUTS: usize = INPUTS + 1;
const FLAGS: usize = OUTPUTS + 1;
const STORED_FLAG_COUNT: usize = 11;
const DRIVER: usize = FLAGS + STORED_FLAG_COUNT;
const HEADER: usize = DRIVER + size_of::<u128>();
pub(super) const AUTO_START_OFFSET: usize = FLAGS + 1;

// Indices in Prefs::flags(), in the same order as the legacy file bytes.
pub(super) const EXTRA_TAB_FLAGS: [usize; 2] = [5, 6]; // LOOPER, NETWORK 2
pub(super) const WDM_START_FLAGS: [usize; 4] = [7, 8, 9, 10]; // clock, format, default device, PCM
pub(super) const STARTUP_FLAGS: [usize; 3] = [1, 3, 4]; // auto-start, minimized, focus
const NETWORK_FLAGS: usize = 6;
const NETWORK_HIDDEN: u8 = 1 << 1;
const WINDOWS_TAG: &[u8; 8] = b"ALPWAS\x01\0";
const WINDOWS_STAMP_BYTES: usize = 8;
const WINDOWS_TRAILER_BYTES: usize = WINDOWS_TAG.len() + WINDOWS_STAMP_BYTES;

// An old snapshot authorizes a session without any Windows devices. This is
// distinct from not requesting automatic startup at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowsBindings(Option<[u8; WINDOWS_STAMP_BYTES]>);

impl WindowsBindings {
    pub(crate) fn matches(self, cfg: &Config) -> bool {
        crate::windows_store::stamp(cfg).is_ok_and(|stamp| stamp == self.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot<'a> {
    pub prefs: Prefs,
    pub driver: Option<GUID>,
    pub profile: &'a [u8],
    pub windows: WindowsBindings,
}

// Preserve the standalone driver's GUID and embedded auto-start profile
// byte for byte when a running instance only edits common preferences.
pub(super) fn common_bytes(base: Option<&[u8]>, prefs: &Prefs) -> Vec<u8> {
    let mut bytes = base
        .map(Vec::from)
        .unwrap_or_else(|| Prefs::default().bytes(None, &[]));
    // The first two flags select WDM and automatic startup for the standalone host.
    bytes[FLAGS + 2..DRIVER].copy_from_slice(&prefs.stored_flags()[2..]);
    bytes
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub hz: u32,
    pub frames: i32,
    pub inputs: usize,
    pub outputs: usize,
    pub wdm: bool,
    pub auto: bool,
    pub login: bool,
    pub minimized: bool,
    pub focus: bool,
    pub network: bool,
    pub looper: bool,
    pub net2: bool,
    pub strict: bool,
    pub format: bool,
    pub default_audio: bool,
    pub allow32: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            hz: 0,
            frames: 0,
            inputs: 32,
            outputs: 32,
            wdm: true,
            auto: false,
            login: false,
            minimized: false,
            focus: false,
            network: true,
            looper: false,
            net2: false,
            strict: false,
            format: false,
            default_audio: false,
            allow32: false,
        }
    }
}

pub(super) fn flag_id(index: usize) -> i32 {
    // NETWORK shares a byte with NETWORK2 on disk. CHECK_UPDATES is stored separately.
    [
        control::WDM,
        control::AUTO_START,
        control::LOGIN,
        control::MINIMIZED,
        control::FOCUS,
        control::LOOPER,
        control::NETWORK2,
        control::STRICT_CLOCK,
        control::MATCH_FORMAT,
        control::DEFAULT_DEVICE,
        control::PCM32,
        control::NETWORK,
    ][index]
}

impl Prefs {
    pub fn tabs(&self) -> impl Iterator<Item = (u8, &'static str)> {
        [
            (NETWORK_TAB, "NETWORK", self.network),
            (LOOPER_TAB, "LOOPER", self.looper),
            (NETWORK2_TAB, "NETWORK 2", self.net2),
        ]
        .into_iter()
        .filter_map(|(id, label, on)| on.then_some((id, label)))
    }

    // Preserve the 45-byte header and the profile offset. Old files have
    // only bit 0 (NETWORK 2) set here, so NETWORK remains visible.
    fn stored_flags(&self) -> [u8; STORED_FLAG_COUNT] {
        let flags = self.flags();
        let mut bytes = std::array::from_fn(|i| u8::from(flags[i]));
        if !self.network {
            bytes[NETWORK_FLAGS] |= NETWORK_HIDDEN;
        }
        bytes
    }

    pub fn config(&self, width: usize) -> ToolConfig {
        let matches_layout = self.inputs.max(self.outputs) == width;
        ToolConfig {
            hz: self.hz,
            frames: self.frames,
            inputs: if matches_layout { self.inputs } else { width },
            outputs: if matches_layout { self.outputs } else { width },
            strict: self.strict,
            allow32: self.allow32,
        }
    }

    pub(crate) fn flags(&self) -> [bool; 12] {
        [
            self.wdm,
            self.auto,
            self.login,
            self.minimized,
            self.focus,
            self.looper,
            self.net2,
            self.strict,
            self.format,
            self.default_audio,
            self.allow32,
            self.network,
        ]
    }

    // Driver, ASIO channel layout and WDM enablement belong to the session.
    // Flags 21..30 and 32 are per Windows user, even when restored from a DAW.
    pub fn use_shared(&mut self, shared: &Self) {
        let local = (self.hz, self.frames, self.inputs, self.outputs, self.wdm);
        self.clone_from(shared);
        (self.hz, self.frames, self.inputs, self.outputs, self.wdm) = local;
    }

    // The menu still shows the previous device until Apply. Only untouched
    // session fields inherit the selected driver's saved values.
    pub(super) fn merge_driver_settings(&mut self, previous: &Self, saved: &Self) {
        if self.hz == previous.hz {
            self.hz = saved.hz;
        }
        if self.frames == previous.frames {
            self.frames = saved.frames;
        }
        if self.wdm == previous.wdm {
            self.wdm = saved.wdm;
        }
        let menu = (self.inputs, self.outputs);
        if self.inputs == previous.inputs {
            self.inputs = saved.inputs;
        }
        if self.outputs == previous.outputs {
            self.outputs = saved.outputs;
        }
        // Combining two valid one-way configurations can disable both ends.
        if self.inputs == 0 && self.outputs == 0 {
            (self.inputs, self.outputs) = menu;
        }
    }

    // Keep edits from this window, adopting concurrent changes only for
    // untouched shared settings. WDM enablement stays session-local.
    pub(super) fn merge_unchanged(&mut self, baseline: &Self, latest: &Self) {
        let old = baseline.flags();
        let mut flags = self.flags();
        for (i, saved) in latest.flags().into_iter().enumerate().skip(1) {
            if flags[i] == old[i] {
                flags[i] = saved;
            }
        }
        *self = Self::parse(self.hz, self.frames, self.inputs, self.outputs, flags)
            .expect("validated audio settings");
    }

    pub(super) fn parse(
        hz: u32,
        frames: i32,
        inputs: usize,
        outputs: usize,
        flags: [bool; 12],
    ) -> Option<Self> {
        if !SAMPLE_RATES_HZ.contains(&hz)
            || !buffer_sizes().contains(&frames)
            || !(1..=64).contains(&inputs.max(outputs))
        {
            return None;
        }
        let [wdm, auto, login, minimized, focus, looper, net2, strict, format, default_audio, allow32, network] =
            flags;
        Some(Self {
            hz,
            frames,
            inputs,
            outputs,
            wdm,
            auto,
            login,
            minimized,
            focus,
            network,
            looper,
            net2,
            strict,
            format,
            default_audio,
            allow32,
        })
    }

    pub(crate) fn bytes(&self, id: Option<GUID>, profile: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(self.hz.to_le_bytes());
        bytes.extend(self.frames.to_le_bytes());
        bytes.extend([self.inputs as u8, self.outputs as u8]);
        bytes.extend(self.stored_flags());
        bytes.extend(id.unwrap_or_default().to_u128().to_le_bytes());
        if self.auto {
            bytes.extend(profile)
        }
        bytes
    }

    pub(crate) fn session_bytes(
        &self,
        id: Option<GUID>,
        profile: &[u8],
        windows: &Config,
    ) -> std::io::Result<Vec<u8>> {
        let mut bytes = self.bytes(id, profile);
        if self.auto {
            if let Some(stamp) = crate::windows_store::stamp(windows)? {
                bytes.extend(WINDOWS_TAG);
                bytes.extend(stamp);
            }
        }
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Snapshot<'_>> {
        use asio_link_core::oas::Document;
        if bytes.len() < HEADER
            || &bytes[..MAGIC.len()] != MAGIC
            || bytes[FLAGS..DRIVER]
                .iter()
                .enumerate()
                .any(|(index, &value)| {
                    value
                        > if index == NETWORK_FLAGS {
                            1 | NETWORK_HIDDEN
                        } else {
                            1
                        }
                })
        {
            return None;
        }
        let prefs = Self::parse(
            u32::from_le_bytes(bytes[RATE..BUFFER].try_into().ok()?),
            i32::from_le_bytes(bytes[BUFFER..INPUTS].try_into().ok()?),
            bytes[INPUTS] as usize,
            bytes[OUTPUTS] as usize,
            std::array::from_fn(|i| {
                if i == STORED_FLAG_COUNT {
                    bytes[FLAGS + NETWORK_FLAGS] & NETWORK_HIDDEN == 0
                } else {
                    bytes[FLAGS + i] & 1 != 0
                }
            }),
        )?;
        let guid = GUID::from_u128(u128::from_le_bytes(bytes[DRIVER..HEADER].try_into().ok()?));
        let id = (guid != GUID::zeroed()).then_some(guid);
        let mut profile = &bytes[HEADER..];
        let mut windows = WindowsBindings::default();
        if prefs.auto {
            id?;
            // Only inspect a suffix outside valid OAS lengths. The last
            // bytes of a complete legacy record are always profile data.
            if !Document::supports_length(profile.len()) {
                let (data, trailer) = profile.split_last_chunk::<WINDOWS_TRAILER_BYTES>()?;
                windows =
                    WindowsBindings(Some(trailer.strip_prefix(WINDOWS_TAG)?.try_into().ok()?));
                profile = data;
            }
            Document::parse(profile.to_vec()).ok()?;
        } else if bytes.len() != HEADER {
            return None;
        }
        Some(Snapshot {
            prefs,
            driver: id,
            profile,
            windows,
        })
    }
}
