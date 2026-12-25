use super::{sizes, ToolConfig, GUID, RATES};
use asio_link_host::wasapi::Config;

const MAGIC: &[u8; 8] = b"ALTOOL01";
const FLAGS: usize = 18;
const DRIVER: usize = FLAGS + 11;
const HEADER: usize = DRIVER + 16;
const WINDOWS_TAG: &[u8; 8] = b"ALPWAS\x01\0";

// An old snapshot authorizes a session without any Windows devices. This is
// distinct from not requesting automatic startup at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowsBindings(Option<[u8; 8]>);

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
    // 31 is the startup update check, stored separately.
    if index == 11 {
        32
    } else {
        20 + index as i32
    }
}
impl Prefs {
    pub fn tabs(&self) -> impl Iterator<Item = (u8, &'static str)> {
        [
            (4, "NETWORK", self.network),
            (6, "LOOPER", self.looper),
            (8, "NETWORK 2", self.net2),
        ]
        .into_iter()
        .filter_map(|(id, label, on)| on.then_some((id, label)))
    }
    // Preserve the 45-byte header and the profile offset. Old files have
    // only bit 0 (NETWORK 2) set here, so NETWORK remains visible.
    fn stored_flags(&self) -> [u8; 11] {
        let flags = self.flags();
        let mut bytes = std::array::from_fn(|i| u8::from(flags[i]));
        bytes[6] |= u8::from(!self.network) << 1;
        bytes
    }
    pub fn config(&self, width: usize) -> ToolConfig {
        let same = self.inputs.max(self.outputs) == width;
        ToolConfig {
            hz: self.hz,
            frames: self.frames,
            inputs: if same { self.inputs } else { width },
            outputs: if same { self.outputs } else { width },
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
        b: [bool; 12],
    ) -> Option<Self> {
        if !RATES.contains(&hz)
            || !sizes().contains(&frames)
            || !(1..=64).contains(&inputs.max(outputs))
        {
            return None;
        }
        let [wdm, auto, login, minimized, focus, looper, net2, strict, format, default_audio, allow32, network] =
            b;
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
        let mut b = MAGIC.to_vec();
        b.extend(self.hz.to_le_bytes());
        b.extend(self.frames.to_le_bytes());
        b.extend([self.inputs as u8, self.outputs as u8]);
        b.extend(self.stored_flags());
        b.extend(id.unwrap_or_default().to_u128().to_le_bytes());
        if self.auto {
            b.extend(profile)
        }
        b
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
    pub(crate) fn decode(b: &[u8]) -> Option<Snapshot<'_>> {
        use asio_link_core::oas::Document;
        if b.len() < HEADER
            || &b[..MAGIC.len()] != MAGIC
            || b[FLAGS..DRIVER]
                .iter()
                .enumerate()
                .any(|(i, &v)| v > if i == 6 { 3 } else { 1 })
        {
            return None;
        }
        let cfg = Self::parse(
            u32::from_le_bytes(b[8..12].try_into().ok()?),
            i32::from_le_bytes(b[12..16].try_into().ok()?),
            b[16] as usize,
            b[17] as usize,
            std::array::from_fn(|i| {
                if i == 11 {
                    b[FLAGS + 6] & 2 == 0
                } else {
                    b[FLAGS + i] & 1 != 0
                }
            }),
        )?;
        let guid = GUID::from_u128(u128::from_le_bytes(b[DRIVER..HEADER].try_into().ok()?));
        let id = (guid != GUID::zeroed()).then_some(guid);
        let mut profile = &b[HEADER..];
        let mut windows = WindowsBindings::default();
        if cfg.auto {
            id?;
            // Only inspect a suffix outside valid OAS lengths. The last
            // bytes of a complete legacy record are always profile data.
            if !Document::supports_length(profile.len()) {
                let (data, trailer) = profile.split_last_chunk::<16>()?;
                windows =
                    WindowsBindings(Some(trailer.strip_prefix(WINDOWS_TAG)?.try_into().ok()?));
                profile = data;
            }
            Document::parse(profile.to_vec()).ok()?;
        } else if b.len() != HEADER {
            return None;
        }
        Some(Snapshot {
            prefs: cfg,
            driver: id,
            profile,
            windows,
        })
    }
}
