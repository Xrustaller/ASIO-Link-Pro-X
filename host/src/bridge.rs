//! Prepare routing and buffer ownership outside the ASIO callback.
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
// Wire values from ASIOError used by IASIO::getChannelInfo.
const ASE_NOT_PRESENT: i32 = -1000;
const ASE_INVALID_PARAMETER: i32 = -998;
const ASE_INVALID_MODE: i32 = -997;

pub type Transfer = unsafe extern "system" fn(*mut u8, usize) -> i32;
#[derive(Clone)]
enum Transport {
    Callback(Transfer),
    Native(Arc<vad::Link>),
}

impl Transport {
    unsafe fn exchange(&self, packet: &mut [u8], block_start: Instant) -> Option<usize> {
        match self {
            Self::Callback(send) => usize::try_from(send(packet.as_mut_ptr(), packet.len())).ok(),
            Self::Native(link) => link.exchange(packet, block_start),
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
// Nanosecond timestamps can jitter. A backward jump beyond one second
// indicates that the device restarted its clock.
const CLOCK_REWIND_NS: i64 = 1_000_000_000;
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
            stamp: u64::from(millis) * 1_000_000, // Windows reports milliseconds, ASIO expects nanoseconds.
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
                } => previous.wrapping_sub(stamp) as i64 > CLOCK_REWIND_NS,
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

mod device;
mod hardware;
use hardware::HardwareRoutes;

pub(super) struct Client {
    pub channels: Vec<ClientChannel>,
    pub(super) input_meter_samples: usize,
    pub(super) buffer_use: BufferUse,
    hardware_routes: HardwareRoutes,
    pub(super) hardware: Vec<f64>,
    input_routes: Matrix,
    host_input: Vec<f64>,
    decoded_channel: Vec<f64>,
    frames: usize,
    pub(super) callbacks: ClientCallbacks,
    endpoint: Option<Endpoint>,
    pub(super) peers: Vec<multi::Peer>,
    sample_position: u64,
    clock: CallbackClock,
    pub(crate) ports: Option<media::Ports>,
    pub(crate) windows: Option<Box<crate::wasapi::Rack>>,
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
    // Only the owner thread changes the session. A synchronous callback
    // can query the bridge while a control call is in progress.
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
        call!(object, asio_slot::ADD_REF, u32);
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
        self.apply_mix(profile, None)
    }

    fn apply_mix(
        &self,
        profile: Cow<'_, Profile>,
        windows: Option<&mut Option<Box<crate::wasapi::Rack>>>,
    ) -> Result<()> {
        let mut settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        if windows.is_some() && settings.active_rate.is_none() {
            return Err(Error::Init);
        }
        if let Some(rate) = settings
            .active_rate
            .filter(|_| windows.is_none() && settings.profile.matches_except_wdm_delays(&profile))
        {
            if self.transport.is_some() {
                let delays =
                    Delays::prepare(&profile, rate as u32).map_err(|_| Error::InvalidConfig)?;
                let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
                let endpoint = guard
                    .as_mut()
                    .and_then(|graph| graph.client.as_mut())
                    .and_then(|client| client.endpoint.as_mut())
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
        // DRIVER IN (group 1) can feed either HOST IN or HOST OUT directly.
        let mut to_host_in =
            Matrix::from_profile(&profile, 1, 0, false).map_err(|_| Error::InvalidConfig)?;
        let mut to_host_out =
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
                (Some(endpoint), Some(prepared_routing)) => endpoint
                    .bus
                    .swap_routing(prepared_routing)
                    .map_err(|_| Error::InvalidConfig)?,
                (None, None) => (),
                _ => return Err(Error::Init),
            }
            if let Some(ports) = &mut client.ports {
                std::mem::swap(&mut ports.plan, &mut plan)
            }
            std::mem::swap(&mut client.input_routes, &mut to_host_in);
            std::mem::swap(&mut client.hardware_routes, &mut hardware_routes);
            std::mem::swap(&mut graph.input_to_output, &mut to_host_out);
            // A callback must never observe the old microphone connected to
            // the new profile's destinations, even for one ASIO block.
            if let Some(next) = windows {
                std::mem::swap(&mut client.windows, next);
            }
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
        // Preserve the unknown-latency sentinel if the driver declines this query.
        let [input_latency, output_latency] = self.device_latency().unwrap_or([-1, -1]);
        peer.latency(input_latency, output_latency);
        let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let client = guard
            .as_mut()
            .and_then(|graph| graph.client.as_mut())
            .ok_or(Error::Init)?;
        if let Some(tool) = &client.tool {
            peer.widths(tool.config.inputs, tool.config.outputs);
        }
        if peer.primary && client.peers.iter().any(|peer| peer.primary) {
            return Err(Error::Busy);
        }
        client.peers.try_reserve(1).map_err(|_| Error::Allocation)?;
        client.peers.push(peer);
        if let Some(endpoint) = &mut client.endpoint {
            endpoint.bus.shared_speakers(true)
        }
        Ok(key)
    }

    pub fn remove_peer(&self, key: multi::Key) -> Result<()> {
        let settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        settings.active_rate.ok_or(Error::Init)?;
        let mut guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let client = guard
            .as_mut()
            .and_then(|graph| graph.client.as_mut())
            .ok_or(Error::Init)?;
        let peer_index = client
            .peers
            .iter()
            .position(|peer| peer.key == key)
            .ok_or(Error::InvalidConfig)?;
        let peer = client.peers.remove(peer_index);
        if let Some(endpoint) = &mut client.endpoint {
            endpoint.bus.shared_speakers(!client.peers.is_empty())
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
        let (mut physical_inputs, mut physical_outputs) = (0, 0);
        check(
            asio_slot::GET_CHANNELS,
            call!(
                self.object, asio_slot::GET_CHANNELS, i32,
                *mut i32 => &mut physical_inputs,
                *mut i32 => &mut physical_outputs,
            ),
        )?;
        let mut info = Vec::new();
        info.try_reserve_exact(self.count * 2)
            .map_err(|_| Error::Allocation)?;
        // Keep the most recent physical channel format for virtual lanes.
        // Before the first successful query, use ASIOSTInt32LSB (18).
        let (mut kind, mut group) = (18, 0);
        for (input, physical_count) in [(1, physical_inputs), (0, physical_outputs)] {
            for index in 0..self.count as i32 {
                let mut channel = Info {
                    input,
                    index,
                    ..Default::default()
                };
                if index < physical_count
                    && call!(self.object, asio_slot::GET_CHANNEL_INFO, i32, *mut Info => &mut channel)
                        == 0
                {
                    kind = channel.kind;
                    group = channel.group;
                } else {
                    channel = Info {
                        input,
                        index,
                        kind,
                        group,
                        ..Default::default()
                    };
                    let label =
                        format!("Link{}{}", if input == 1 { "In" } else { "Out" }, index + 1);
                    channel.name[..label.len()].copy_from_slice(label.as_bytes());
                }
                info.push(channel);
            }
        }
        Ok(info)
    }

    /// # Safety
    /// The destination must be a writable ASIOChannelInfo.
    pub unsafe fn info(&self, out: *mut Info) -> i32 {
        if out.is_null() {
            return ASE_INVALID_PARAMETER;
        }
        let index = (*out).index;
        if index < 0 || index >= self.count() {
            return ASE_NOT_PRESENT;
        }
        let Ok(mut descriptions) = self.describe() else {
            return ASE_INVALID_MODE;
        };
        // describe() appends all output descriptors after the input bank.
        *out = descriptions
            .swap_remove(index as usize + if (*out).input == 0 { self.count } else { 0 });
        0
    }

    /// # Safety
    /// Caller supplies buffer_count initialized descriptors, valid callbacks through
    /// dispose, and serializes control operations outside callbacks.
    pub unsafe fn create(
        &self,
        buffers: *mut Buffer,
        buffer_count: i32,
        frames: i32,
        callbacks: *const ClientCallbacks,
    ) -> Result<()> {
        if (*self.session.get()).is_some() {
            return Err(Error::Busy);
        }
        if buffers.is_null()
            || buffer_count <= 0
            || buffer_count as usize > self.count * 2
            || frames <= 0
            || callbacks.is_null()
        {
            return Err(Error::InvalidConfig);
        }
        let callbacks = *callbacks;
        if callbacks.plain.is_none() && callbacks.timed.is_none() {
            return Err(Error::InvalidConfig);
        }
        let descriptors = std::slice::from_raw_parts_mut(buffers, buffer_count as usize);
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
        let descriptions = self.describe()?;
        let mut channels: Vec<ClientChannel> = Vec::new();
        channels
            .try_reserve_exact(descriptors.len())
            .map_err(|_| Error::Allocation)?;
        let frames_per_channel = frames as usize;
        for descriptor in descriptors.iter() {
            let input = descriptor.input == 1;
            let index = descriptor.index as usize;
            if !matches!(descriptor.input, 0 | 1)
                || index >= self.count
                || channels
                    .iter()
                    .any(|client| client.input == input && client.index == index)
            {
                return Err(Error::InvalidConfig);
            }
            let kind = descriptions[index + if input { 0 } else { self.count }].kind;
            let format = Format::from_asio(kind).ok_or(Error::Unsupported(kind))?;
            let codec = Channel {
                format,
                stride: format.width(),
            };
            let words = match buffer_use {
                BufferUse::Client => (frames_per_channel * codec.stride).div_ceil(size_of::<u64>()),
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
        let matrix = |bank| {
            Matrix::from_profile(&settings.profile, 1, bank, false)
                .map_err(|_| Error::InvalidConfig)
        };
        let client = Client {
            channels,
            hardware_routes: HardwareRoutes::prepare(&settings.profile)?,
            hardware: Vec::new(),
            input_meter_samples: 0,
            buffer_use,
            input_routes: matrix(0)?,
            host_input: zeros(frames_per_channel * self.count)?,
            decoded_channel: match buffer_use {
                BufferUse::Client => zeros(frames_per_channel)?,
                BufferUse::Mixer => Vec::new(),
            },
            frames: frames_per_channel,
            callbacks,
            endpoint: None,
            peers: Vec::new(),
            sample_position: 0,
            clock: CallbackClock::windows(timeGetTime(), Instant::now()),
            ports: None,
            windows: None,
            timing: Timing::default(),
            period: None,
            activity: None,
            meter_feed: None,
            tool: None,
        };
        let to_host_out = matrix(1)?;
        call!(self.object, asio_slot::ADD_REF, u32);
        let mut session = Session::open(
            self.object,
            None,
            frames,
            self.count,
            self.count,
            to_host_out,
            Some(client),
        )?;
        let endpoint = match self.transport.clone() {
            Some((layout, send)) => {
                let mut bus = Bus::new(
                    layout,
                    &settings.profile,
                    frames_per_channel,
                    session.rate as u32,
                    self.count,
                )
                .map_err(|_| Error::InvalidConfig)?;
                if let Transport::Native(link) = &send {
                    link.prepare(frames_per_channel, session.rate)
                        .map_err(|_| Error::Init)?;
                    bus.use_native_packets();
                    session.vad = Some(link.clone());
                }
                Some(Endpoint {
                    bus,
                    send,
                    // Both ASIOVADPRO layouts expose 32 capture lanes (16×2 or 4×8).
                    capture: zeros(WDM_CHANNELS * frames_per_channel)?,
                })
            }
            None => None,
        };
        {
            let mut guard = GRAPH.lock().unwrap_or_else(|e| e.into_inner());
            let client = guard
                .as_mut()
                .and_then(|graph| graph.client.as_mut())
                .ok_or(Error::Init)?;
            client.endpoint = endpoint;
            if buffer_use == BufferUse::Client {
                for (descriptor, channel) in descriptors.iter_mut().zip(&mut client.channels) {
                    descriptor.halves = [
                        channel.data[0].as_mut_ptr().cast(),
                        channel.data[1].as_mut_ptr().cast(),
                    ];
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
            call!(self.object, asio_slot::RELEASE, u32);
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

struct ToolSignal {
    config: ToolConfig,
    rate: f64,
    tone: bool,
    through: bool,
}

impl ToolSignal {
    fn add(&self, position: u64, frames: usize, input: &[f64], output: &mut [f64]) {
        // Tool 140008d90 generates a half-scale sine. Send IN to OUT
        // replaces it for matching channel numbers in the second pass.
        const TEST_TONE_HZ: f64 = 440.;
        const TEST_AMPLITUDE: f64 = 0.5;
        for channel in 0..self.config.outputs {
            let lane = &mut output[channel * frames..(channel + 1) * frames];
            if self.through && channel < self.config.inputs {
                for (output_sample, input_sample) in lane.iter_mut().zip(&input[channel * frames..])
                {
                    *output_sample += *input_sample
                }
            } else if self.tone {
                for (offset, output_sample) in lane.iter_mut().enumerate() {
                    // Match the original tone generator’s 32-bit sample counter.
                    let sample_index = (position as u32).wrapping_add(offset as u32);
                    *output_sample += TEST_AMPLITUDE
                        * (sample_index as f64 * (std::f64::consts::TAU * TEST_TONE_HZ / self.rate))
                            .sin()
                }
            }
        }
    }
}

pub struct Standalone {
    meter_feed: Arc<meter_feed::Feed>,
    wdm_recovery: Option<std::cell::RefCell<vad::Recovery>>,
    pub(crate) windows_monitor: std::cell::RefCell<crate::wasapi::Devices>,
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
    fn stereo_tone_and_smaller_input() {
        let mut signal = ToolSignal {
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
        let mut output = vec![0.; 96000];
        signal.add(0, 48000, &input, &mut output);
        assert!(output[..48000].iter().all(|sample| *sample == 0.25));
        assert_eq!(
            output[48000..]
                .windows(2)
                .filter(|pair| pair[0] <= 0. && pair[1] > 0.)
                .count(),
            440
        );
        assert!(output.iter().all(|sample| sample.abs() <= 0.5));
        signal.through = false;
        let mut block = vec![0.; 512];
        signal.add(256, 256, &input, &mut block);
        assert_eq!(block[..256], output[48256..48512]);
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
