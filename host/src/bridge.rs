use super::*;
use asio_link_core::oas::Profile;
use asio_link_core::{
    wdm::{Bus, Delays, Outcome, Routing},
    LegacyDeviceLayout,
};
use std::{
    borrow::Cow,
    cell::UnsafeCell,
    sync::Arc,
    time::{Duration, Instant},
};
pub type Transfer = unsafe extern "system" fn(*mut u8, usize) -> i32;
#[derive(Clone)]
enum Transport {
    Callback(Transfer),
    Native(Arc<vad::Link>),
}
impl Transport {
    unsafe fn exchange(&self, b: &mut [u8]) -> Option<usize> {
        match self {
            Self::Callback(send) => usize::try_from(send(b.as_mut_ptr(), b.len())).ok(),
            Self::Native(link) => link.exchange(b),
        }
    }
}
struct Endpoint {
    bus: Bus,
    send: Transport,
    capture: Vec<f64>,
}
#[link(name = "winmm")]
extern "system" {
    pub(crate) fn timeGetTime() -> u32;
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClientCallbacks {
    plain: Option<unsafe extern "system" fn(i32, i32)>,
    pub(super) rate: Option<unsafe extern "system" fn(f64)>,
    pub(super) message: Option<unsafe extern "system" fn(i32, i32, Ptr, *mut f64) -> i32>,
    pub(super) timed: Option<unsafe extern "system" fn(Ptr, i32, i32) -> Ptr>,
}

/// Only public IASIO clients and the offline probe consume virtual PCM.
/// The desktop mixer and both DAW transports operate on the f64 planes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BufferUse {
    Mixer,
    Client,
}

pub(super) struct ClientChannel {
    pub input: bool,
    pub index: usize,
    codec: Channel,
    // u64 storage guarantees alignment for every ASIO sample type.
    data: [Vec<u64>; 2],
}
// ASIOTimeInfo flags are independent. Never read an unspecified field.
const SYSTEM_TIME_VALID: u32 = 1;
const SAMPLE_POSITION_VALID: u32 = 2;
unsafe fn asio_counter(words: *const u32, index: usize) -> u64 {
    // ASIOTimeStamp and ASIOSamples are high DWORD first on Windows.
    (u64::from(words.add(index).read_unaligned()) << 32)
        | u64::from(words.add(index + 1).read_unaligned())
}

enum CallbackClock {
    Windows { stamp: u64, at: Instant },
    Driver { stamp: u64, at: Instant },
}
impl CallbackClock {
    // Sample Windows uptime once, outside the callback. Instant then tracks
    // sub-millisecond buffers and keeps advancing across timeGetTime rollover.
    fn windows(millis: u32, at: Instant) -> Self {
        Self::Windows {
            stamp: u64::from(millis) * 1_000_000,
            at,
        }
    }

    fn update(&mut self, driver: Option<u64>, now: Instant) -> (u64, bool) {
        if let Some(stamp) = driver {
            // Compare only genuine hardware timestamps, even across a gap
            // of plain callbacks. A forward counter wrap is not a rollback.
            let reset = match self {
                Self::Driver {
                    stamp: previous, ..
                } => previous.wrapping_sub(stamp) as i64 > 1_000_000_000,
                Self::Windows { .. } => false,
            };
            *self = Self::Driver { stamp, at: now };
            return (stamp, reset);
        }
        // Keep the last known epoch if hardware timeInfo is temporarily absent.
        let (Self::Windows { stamp, at } | Self::Driver { stamp, at }) = *self;
        let elapsed = now.saturating_duration_since(at);
        (stamp.wrapping_add(elapsed.as_nanos() as u64), false)
    }
}

mod hardware;
use hardware::HardwareRoutes;

pub(super) struct Client {
    pub channels: Vec<ClientChannel>,
    pub(super) input_meter_samples: usize,
    pub(super) buffer_use: BufferUse,
    hardware_routes: HardwareRoutes,
    pub(super) hardware: Vec<f64>,
    input: Matrix,
    mix: Vec<f64>,
    tmp: Vec<f64>,
    frames: usize,
    pub(super) callbacks: ClientCallbacks,
    endpoint: Option<Endpoint>,
    pub(super) peers: Vec<multi::Peer>,
    sample_position: u64,
    clock: CallbackClock,
    pub(crate) ports: Option<media::Ports>,
    pub(crate) timing: Timing,
    pub(super) period: Option<Duration>,
    activity: Option<Box<[Meter; 8]>>,
    meter_feed: Option<Arc<meter_feed::Feed>>,
    tool: Option<ToolSignal>,
}
mod callback;

struct Settings {
    profile: Profile,
    active_rate: Option<f64>,
}

enum PeerRole {
    Primary(multi::Capabilities),
    Client { to_input: bool },
}

/// One private hosted IASIO reference. Stream controls run serially on the
/// owner thread. Read-only queries can occur inside an application callback.
pub struct Bridge {
    object: Ptr,
    settings: Mutex<Settings>,
    count: usize,
    session: UnsafeCell<Option<Session>>,
    transport: Option<(LegacyDeviceLayout, Transport)>,
}
impl Bridge {
    /// # Safety
    /// The caller provides a live x64 IASIO interface, observes its apartment
    /// and preserves all driver buffer and callback guarantees of Session::attach.
    pub unsafe fn new(object: Ptr, profile: Profile, count: usize) -> Result<Self> {
        if object.is_null() || count == 0 || count > i32::MAX as usize {
            return Err(Error::InvalidConfig);
        }
        call!(object, 1, u32);
        Ok(Self {
            object,
            settings: Mutex::new(Settings {
                profile,
                active_rate: None,
            }),
            count,
            session: UnsafeCell::new(None),
            transport: None,
        })
    }
    /// # Safety
    /// Transport must be valid until the last release, synchronous and
    /// must never retain the packet address or call stream controls.
    pub unsafe fn transport(&mut self, layout: LegacyDeviceLayout, send: Transfer) {
        self.transport = Some((layout, Transport::Callback(send)))
    }
    /// Attach only to a newly constructed host. A busy VAD is left alone.
    pub fn attach_vad(&mut self) -> std::result::Result<LegacyDeviceLayout, vad::Fault> {
        if self.transport.is_some() || self.session.get_mut().is_some() {
            return Err(vad::Fault::Busy);
        }
        let (layout, link) = vad::Link::open()?;
        self.bind_link(layout, link);
        Ok(layout)
    }
    pub(crate) fn bind_link(&mut self, layout: LegacyDeviceLayout, link: vad::Link) {
        self.transport = Some((layout, Transport::Native(Arc::new(link))));
    }
    /// Serialize with lifecycle calls. Busy means nothing was committed.
    /// No driver calls, allocations or frees while the render graph is locked.
    pub fn update_profile(&self, profile: Profile) -> Result<()> {
        self.apply_profile(Cow::Owned(profile))
    }

    fn apply_profile(&self, profile: Cow<'_, Profile>) -> Result<()> {
        let mut settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        if let Some(rate) = settings
            .active_rate
            .filter(|_| settings.profile.matches_except_wdm_delays(&profile))
        {
            if self.transport.is_some() {
                let delays =
                    Delays::prepare(&profile, rate as u32).map_err(|_| Error::InvalidConfig)?;
                let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
                let endpoint = guard
                    .as_mut()
                    .and_then(|g| g.client.as_mut())
                    .and_then(|c| c.endpoint.as_mut())
                    .ok_or(Error::Init)?;
                endpoint
                    .bus
                    .set_delays(delays)
                    .map_err(|_| Error::InvalidConfig)?;
            }
            // Only commit the two 128-byte tables after the graph accepts
            // the change. On Busy, the next attempt compares against the
            // last applied document and can still include routing edits.
            settings.profile.copy_wdm_delays_from(&profile);
            return Ok(());
        }
        let mut input =
            Matrix::from_profile(&profile, 1, 0, false).map_err(|_| Error::InvalidConfig)?;
        let mut output =
            Matrix::from_profile(&profile, 1, 1, false).map_err(|_| Error::InvalidConfig)?;
        if let Some(rate) = settings.active_rate {
            let mut hardware_routes = HardwareRoutes::prepare(&profile)?;
            let mut plan = media::Plan::new(&profile)?;
            let mut routing = self
                .transport
                .as_ref()
                .map(|_| Routing::prepare(&profile, rate as u32))
                .transpose()
                .map_err(|_| Error::InvalidConfig)?;
            let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
            let graph = guard.as_mut().ok_or(Error::Init)?;
            let client = graph.client.as_mut().ok_or(Error::Init)?;
            match (&mut client.endpoint, &mut routing) {
                (Some(e), Some(r)) => e.bus.swap_routing(r).map_err(|_| Error::InvalidConfig)?,
                (None, None) => (),
                _ => return Err(Error::Init),
            }
            if let Some(ports) = &mut client.ports {
                std::mem::swap(&mut ports.plan, &mut plan)
            }
            std::mem::swap(&mut client.input, &mut input);
            std::mem::swap(&mut client.hardware_routes, &mut hardware_routes);
            std::mem::swap(&mut graph.mix, &mut output);
            drop(guard);
        }
        settings.profile = profile.into_owned();
        Ok(())
    }
    /// Register only after createBuffers. The key belongs to one client
    /// and is invalidated on removal or disposal of this buffer set.
    pub fn add_peer(&self, timeout_ms: u32) -> Result<multi::Key> {
        self.join_peer(Some(timeout_ms), PeerRole::Client { to_input: false })
    }
    fn join_peer(&self, timeout_ms: Option<u32>, role: PeerRole) -> Result<multi::Key> {
        let settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        let rate = settings.active_rate.ok_or(Error::Init)?;
        let frames = {
            let guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
            guard.as_ref().ok_or(Error::Init)?.frames
        };
        let mut peer = multi::Peer::new(self.count, frames, rate, timeout_ms)?;
        // Publish the complete routing decision in the same graph update as
        // registration. A retry can never leave a partially configured peer.
        match role {
            PeerRole::Primary(capabilities) => {
                peer.primary = true;
                peer.capabilities(capabilities);
            }
            PeerRole::Client { to_input } => peer.to_input = to_input,
        }
        let key = peer.key;
        let (mut li, mut lo) = (0, 0);
        let rc = unsafe { call!(self.object,10,i32,*mut i32=>&mut li,*mut i32=>&mut lo) };
        if rc == 0 {
            peer.latency(li, lo)
        } else {
            peer.latency(-1, -1)
        }
        let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let c = guard
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .ok_or(Error::Init)?;
        if let Some(tool) = &c.tool {
            peer.widths(tool.config.inputs, tool.config.outputs);
        }
        if peer.primary && c.peers.iter().any(|p| p.primary) {
            return Err(Error::Busy);
        }
        c.peers.try_reserve(1).map_err(|_| Error::Allocation)?;
        c.peers.push(peer);
        if let Some(e) = &mut c.endpoint {
            e.bus.shared_speakers(true)
        }
        Ok(key)
    }
    pub fn remove_peer(&self, key: multi::Key) -> Result<()> {
        let settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        settings.active_rate.ok_or(Error::Init)?;
        let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let c = guard
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .ok_or(Error::Init)?;
        let i = c
            .peers
            .iter()
            .position(|p| p.key == key)
            .ok_or(Error::InvalidConfig)?;
        let peer = c.peers.remove(i);
        if let Some(e) = &mut c.endpoint {
            e.bus.shared_speakers(!c.peers.is_empty())
        }
        drop(guard);
        drop(peer);
        Ok(())
    }
    pub fn raw(&self) -> Ptr {
        self.object
    }
    pub fn count(&self) -> i32 {
        self.count as i32
    }
    unsafe fn describe(&self) -> Result<Vec<Info>> {
        let (mut ni, mut no) = (0, 0);
        check(
            9,
            call!(self.object,9,i32,*mut i32=>&mut ni,*mut i32=>&mut no),
        )?;
        let mut info = Vec::new();
        info.try_reserve_exact(self.count * 2)
            .map_err(|_| Error::Allocation)?;
        let (mut kind, mut group) = (18, 0);
        for (input, n) in [(1, ni), (0, no)] {
            for index in 0..self.count as i32 {
                let mut ch = Info {
                    input,
                    index,
                    ..Default::default()
                };
                if index < n && call!(self.object,18,i32,*mut Info=>&mut ch) == 0 {
                    kind = ch.kind;
                    group = ch.group;
                } else {
                    ch = Info {
                        input,
                        index,
                        kind,
                        group,
                        ..Default::default()
                    };
                    let label =
                        format!("Link{}{}", if input == 1 { "In" } else { "Out" }, index + 1);
                    ch.name[..label.len()].copy_from_slice(label.as_bytes());
                }
                info.push(ch);
            }
        }
        Ok(info)
    }
    /// # Safety
    /// The destination must be a writable ASIOChannelInfo.
    pub unsafe fn info(&self, out: *mut Info) -> i32 {
        if out.is_null() {
            return -998;
        }
        let n = (*out).index;
        if n < 0 || n >= self.count() {
            return -1000;
        }
        let Ok(mut desc) = self.describe() else {
            return -997;
        };
        *out = desc.swap_remove(n as usize + if (*out).input == 0 { self.count } else { 0 });
        0
    }
    /// # Safety
    /// Caller supplies n initialized descriptors, valid callbacks through
    /// dispose, and serializes control operations outside callbacks.
    pub unsafe fn create(
        &self,
        ptr: *mut Buffer,
        n: i32,
        frames: i32,
        callbacks: *const ClientCallbacks,
    ) -> Result<()> {
        if (*self.session.get()).is_some() {
            return Err(Error::Busy);
        }
        if ptr.is_null()
            || n <= 0
            || n as usize > self.count * 2
            || frames <= 0
            || callbacks.is_null()
        {
            return Err(Error::InvalidConfig);
        }
        let callbacks = *callbacks;
        if callbacks.plain.is_none() && callbacks.timed.is_none() {
            return Err(Error::InvalidConfig);
        }
        let descriptors = std::slice::from_raw_parts_mut(ptr, n as usize);
        self.create_buffers(descriptors, frames, callbacks, BufferUse::Client)
    }

    unsafe fn create_buffers(
        &self,
        descriptors: &mut [Buffer],
        frames: i32,
        callbacks: ClientCallbacks,
        buffer_use: BufferUse,
    ) -> Result<()> {
        if descriptors.is_empty() || frames <= 0 {
            return Err(Error::InvalidConfig);
        }
        let desc = self.describe()?;
        let mut channels: Vec<ClientChannel> = Vec::new();
        channels
            .try_reserve_exact(descriptors.len())
            .map_err(|_| Error::Allocation)?;
        let f = frames as usize;
        for b in descriptors.iter() {
            let input = b.input == 1;
            let index = b.index as usize;
            if !matches!(b.input, 0 | 1)
                || index >= self.count
                || channels
                    .iter()
                    .any(|c| c.input == input && c.index == index)
            {
                return Err(Error::InvalidConfig);
            }
            let kind = desc[index + if input { 0 } else { self.count }].kind;
            let format = Format::from_asio(kind).ok_or(Error::Unsupported(kind))?;
            let codec = Channel {
                format,
                stride: format.width(),
            };
            let words = match buffer_use {
                BufferUse::Client => (f * codec.stride).div_ceil(8),
                BufferUse::Mixer => 0,
            };
            channels.push(ClientChannel {
                input,
                index,
                codec,
                data: [zeros(words)?, zeros(words)?],
            });
        }
        let mut settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        let matrix = |k| {
            Matrix::from_profile(&settings.profile, 1, k, false).map_err(|_| Error::InvalidConfig)
        };
        let client = Client {
            channels,
            hardware_routes: HardwareRoutes::prepare(&settings.profile)?,
            hardware: Vec::new(),
            input_meter_samples: 0,
            buffer_use,
            input: matrix(0)?,
            mix: zeros(f * self.count)?,
            tmp: match buffer_use {
                BufferUse::Client => zeros(f)?,
                BufferUse::Mixer => Vec::new(),
            },
            frames: f,
            callbacks,
            endpoint: None,
            peers: Vec::new(),
            sample_position: 0,
            clock: CallbackClock::windows(timeGetTime(), Instant::now()),
            ports: None,
            timing: Timing::default(),
            period: None,
            activity: None,
            meter_feed: None,
            tool: None,
        };
        let output = matrix(1)?;
        call!(self.object, 1, u32);
        let mut session = Session::open(
            self.object,
            None,
            frames,
            self.count,
            self.count,
            output,
            Some(client),
        )?;
        let endpoint = match self.transport.clone() {
            Some((layout, send)) => {
                let mut bus = Bus::new(
                    layout,
                    &settings.profile,
                    f,
                    session.rate as u32,
                    self.count,
                )
                .map_err(|_| Error::InvalidConfig)?;
                if let Transport::Native(link) = &send {
                    link.prepare(f).map_err(|_| Error::Init)?;
                    bus.use_native_packets();
                    session.vad = Some(link.clone());
                }
                Some(Endpoint {
                    bus,
                    send,
                    capture: zeros(32 * f)?,
                })
            }
            None => None,
        };
        {
            let mut guard = GRAPH.lock().unwrap_or_else(|e| e.into_inner());
            let c = guard
                .as_mut()
                .and_then(|g| g.client.as_mut())
                .ok_or(Error::Init)?;
            c.endpoint = endpoint;
            if buffer_use == BufferUse::Client {
                for (d, l) in descriptors.iter_mut().zip(&mut c.channels) {
                    d.halves = [l.data[0].as_mut_ptr().cast(), l.data[1].as_mut_ptr().cast()];
                }
            }
        }
        settings.active_rate = Some(session.rate);
        *self.session.get() = Some(session);
        Ok(())
    }
    /// # Safety
    /// Control methods must be serialized and never invoked from the callback.
    pub unsafe fn start(&self) -> Result<()> {
        (*self.session.get()).as_mut().ok_or(Error::Init)?.start()
    }
    /// # Safety
    /// Same contract as start.
    pub unsafe fn stop(&self) -> Result<()> {
        (*self.session.get()).as_mut().ok_or(Error::Init)?.stop()
    }
    /// # Safety
    /// Same contract as start. Invalidates all client buffer pointers.
    pub unsafe fn dispose(&self) -> Result<()> {
        let mut settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        drop((*self.session.get()).take().ok_or(Error::Init)?);
        settings.active_rate = None;
        Ok(())
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        drop(self.session.get_mut().take());
        unsafe {
            call!(self.object, 2, u32);
        }
    }
}

mod activity;
mod meter_feed;
pub(crate) use activity::active;
pub use activity::{Activity, Meter, ResetReason, Timing};
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolConfig {
    pub hz: u32,
    pub frames: i32,
    pub inputs: usize,
    pub outputs: usize,
    pub strict: bool,
    pub allow32: bool,
}
impl ToolConfig {
    fn buffer(self, min: i32, max: i32, preferred: i32, step: i32, rate: f64) -> Result<i32> {
        if min < 0 || max < min || self.frames < 0 {
            return Err(Error::InvalidConfig);
        }
        let n = if self.frames != 0 {
            self.frames.clamp(min, max)
        } else if preferred == 0 {
            // Aim for 10 ms without exceeding the driver's supported sizes.
            let target = ((rate / 100.) as i32).clamp(min, max);
            match step {
                _ if min == max => min,
                -1 => {
                    let upper = (target as u32).next_power_of_two();
                    if upper <= max as u32 {
                        upper as i32
                    } else {
                        (upper / 2) as i32
                    }
                }
                2.. => {
                    let lower = target - (target - min) % step;
                    if lower < target && max - lower >= step {
                        lower + step
                    } else {
                        lower
                    }
                }
                _ => target,
            }
        } else {
            preferred
        };
        if n <= 0 || n < min || n > max {
            return Err(Error::InvalidConfig);
        }
        Ok(n)
    }
}
struct ToolSignal {
    config: ToolConfig,
    rate: f64,
    tone: bool,
    through: bool,
}
impl ToolSignal {
    fn add(&self, pos: u64, f: usize, input: &[f64], output: &mut [f64]) {
        // Tool 140008d90 generates a half-scale sine. Send IN to OUT
        // replaces it for matching channel numbers in the second pass.
        for ch in 0..self.config.outputs {
            let lane = &mut output[ch * f..(ch + 1) * f];
            if self.through && ch < self.config.inputs {
                for (y, x) in lane.iter_mut().zip(&input[ch * f..]) {
                    *y += *x
                }
            } else if self.tone {
                for (i, y) in lane.iter_mut().enumerate() {
                    let n = (pos as u32).wrapping_add(i as u32);
                    *y += 0.5 * (n as f64 * (std::f64::consts::TAU * 440. / self.rate)).sin()
                }
            }
        }
    }
}
pub struct Standalone {
    meter_feed: Arc<meter_feed::Feed>,
    pub pcm_bits: u16,
    bridge: Bridge,
    pub(super) buffers: Vec<Buffer>,
    rate: f64,
    frames: i32,
    physical: [i32; 2],
    latency: std::cell::Cell<Option<[i32; 2]>>,
}
mod standalone;
pub use standalone::DawReset;
#[cfg(test)]
mod tool_tests {
    use super::*;
    #[test]
    fn channel_peaks_hold_transients_across_blocks() {
        let mut meter = Meter::default();
        meter.record(&[0., -0.75, 0., 0.125], 2);
        meter.record(&[0.25, 0., -0.5, 0.], 2);
        assert_eq!(&meter.0[..3], &[0.75, 0.5, 0.]);
    }
    #[test]
    fn preferred_and_forced_buffer() {
        let mut c = ToolConfig::default();
        assert_eq!(c.buffer(64, 1024, 256, -1, 48000.), Ok(256));
        assert_eq!(c.buffer(64, 1024, 0, 1, 44100.), Ok(441));
        c.frames = 4;
        assert_eq!(c.buffer(64, 1024, 256, -1, 48000.), Ok(64));
        c.frames = 2048;
        assert_eq!(c.buffer(64, 1024, 256, -1, 48000.), Ok(1024));
        assert!(c.buffer(512, 64, 256, -1, 48000.).is_err());
    }
    #[test]
    fn short_buffer_and_granularity_without_preference() {
        let c = ToolConfig::default();
        assert_eq!(c.buffer(32, 32, 0, 0, 48000.), Ok(32));
        assert_eq!(c.buffer(32, 1024, 0, -1, 48000.), Ok(512));
        assert_eq!(c.buffer(32, 400, 0, -1, 48000.), Ok(256));
        assert_eq!(c.buffer(24, 1024, 0, 64, 48000.), Ok(536));
        assert_eq!(c.buffer(24, 500, 0, 64, 48000.), Ok(472));
        assert_eq!(c.buffer(32, 1024, 0, 32, 48000.), Ok(480));
        assert!(c.buffer(33, 50, 0, -1, 48000.).is_err());
        assert!(c.buffer(0, 0, 0, 0, 48000.).is_err());
        assert!(c.buffer(32, 128, 256, -1, 48000.).is_err());
    }
    #[test]
    fn stereo_tone_and_smaller_input() {
        let mut t = ToolSignal {
            config: ToolConfig {
                inputs: 1,
                outputs: 2,
                ..Default::default()
            },
            rate: 48000.,
            tone: true,
            through: true,
        };
        let input = vec![0.25; 96000];
        let mut out = vec![0.; 96000];
        t.add(0, 48000, &input, &mut out);
        assert!(out[..48000].iter().all(|v| *v == 0.25));
        assert_eq!(
            out[48000..]
                .windows(2)
                .filter(|x| x[0] <= 0. && x[1] > 0.)
                .count(),
            440
        );
        assert!(out.iter().all(|v| v.abs() <= 0.5));
        t.through = false;
        let mut block = vec![0.; 512];
        t.add(256, 256, &input, &mut block);
        assert_eq!(block[..256], out[48256..48512]);
    }
}

#[test]
fn short_plain_callbacks_have_distinct_timestamps() {
    let now = Instant::now();
    let mut clock = CallbackClock::windows(1000, now);
    for elapsed in [0, 666_667, 1_333_333, 2_000_000] {
        let at = now + Duration::from_nanos(elapsed);
        assert_eq!(clock.update(None, at), (1_000_000_000 + elapsed, false));
    }
}

#[test]
fn callback_clock_rollovers_and_source_changes() {
    let now = Instant::now();
    let mut clock = CallbackClock::windows(u32::MAX - 1, now);
    let stamp = clock.update(None, now);
    let now = now + Duration::from_millis(3);
    assert_eq!(clock.update(None, now), (stamp.0 + 3_000_000, false));
    // The device epoch can be much smaller than the Windows uptime.
    assert_eq!(
        clock.update(Some(2_000_000_000), now),
        (2_000_000_000, false)
    );
    assert_eq!(
        clock.update(None, now + Duration::from_secs(3)),
        (5_000_000_000, false)
    );
    assert_eq!(
        clock.update(Some(1_000_000_000), now + Duration::from_secs(4)),
        (1_000_000_000, false)
    );
    let mut clock = CallbackClock::Driver {
        stamp: u64::MAX - 100,
        at: now,
    };
    assert_eq!(clock.update(Some(25), now), (25, false));
    assert_eq!(clock.update(Some(0), now), (0, false));
}
