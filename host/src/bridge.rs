use super::*;
use asio_link_core::oas::Profile;
use asio_link_core::{
    wdm::{Bus, Delays, Outcome, Routing},
    LegacyDeviceLayout,
};
use std::{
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
    Windows(u64),
    Driver { stamp: u64, at: Instant },
}
impl CallbackClock {
    fn update(
        &mut self,
        driver: Option<u64>,
        now: Instant,
        millis: impl FnOnce() -> u32,
    ) -> (u64, bool) {
        if let Some(stamp) = driver {
            // Compare only genuine hardware timestamps, even across a gap
            // of plain callbacks. A forward counter wrap is not a rollback.
            let reset = match self {
                Self::Driver {
                    stamp: previous, ..
                } => previous.wrapping_sub(stamp) as i64 > 1_000_000_000,
                Self::Windows(_) => false,
            };
            *self = Self::Driver { stamp, at: now };
            return (stamp, reset);
        }
        let stamp = match self {
            Self::Windows(ms) => {
                // Extend timeGetTime across its 32-bit rollover.
                *ms += u64::from(millis().wrapping_sub(*ms as u32));
                ms.wrapping_mul(1_000_000)
            }
            Self::Driver { stamp, at } => {
                // Preserve the driver's epoch when timeInfo is temporarily absent.
                stamp.wrapping_add(now.saturating_duration_since(*at).as_nanos() as u64)
            }
        };
        (stamp, false)
    }
}

pub(super) struct Client {
    pub channels: Vec<ClientChannel>,
    input: Matrix,
    mix: Vec<f64>,
    tmp: Vec<f64>,
    frames: usize,
    pub(super) callbacks: ClientCallbacks,
    endpoint: Option<Endpoint>,
    peers: Vec<multi::Peer>,
    sample_position: u64,
    clock: CallbackClock,
    pub(crate) ports: Option<media::Ports>,
    pub(crate) timing: Timing,
    pub(super) period: Option<Duration>,
    activity: Option<Box<[Meter; 8]>>,
    tool: Option<ToolSignal>,
}
impl Client {
    pub(super) unsafe fn process(
        &mut self,
        half: usize,
        t: Ptr,
        direct: i32,
        source: &[f64],
        output: &mut [f64],
        callback_start: std::time::Instant,
    ) {
        let f = self.frames;
        if self.input.render(f, source, &mut self.mix).is_err() {
            return;
        }
        let peers = !self.peers.is_empty();
        let words = t.cast::<u32>();
        let flags = if !t.is_null()
            && (peers
                || self
                    .endpoint
                    .as_ref()
                    .is_some_and(|e| matches!(e.send, Transport::Native(_))))
        {
            words.add(12).read_unaligned()
        } else {
            0
        };
        let stamp = if peers || self.endpoint.is_some() {
            let driver = (flags & SYSTEM_TIME_VALID != 0).then(|| asio_counter(words, 6));
            let (stamp, reset) = self.clock.update(driver, callback_start, || timeGetTime());
            if reset {
                let _ = RESET.compare_exchange(0, CLOCK_RESET, Ordering::AcqRel, Ordering::Acquire);
            }
            stamp
        } else {
            0
        };
        let position = if peers && flags & SAMPLE_POSITION_VALID != 0 {
            asio_counter(words, 8)
        } else {
            self.sample_position
        };
        self.sample_position = position.wrapping_add(f as u64);
        let speakers_ready = self.endpoint.as_mut().is_some_and(|e| {
            let send = &e.send;
            let start = self.period.map(|_| Instant::now());
            let complete = matches!(
                e.bus
                    .read(&mut self.mix, output, stamp, |b| send.exchange(b)),
                Ok(Outcome::Complete)
            );
            if let Some(start) = start {
                self.timing.wdm_read = start.elapsed().as_micros() as u64;
            }
            complete
        });
        // MIX-only sessions defer reads. Native writes negotiate their own
        // formats and can continue through a failed SPEAKERS transaction.
        let ready = speakers_ready
            || self
                .endpoint
                .as_ref()
                .is_some_and(|e| matches!(e.send, Transport::Native(_)));
        if let Some(ports) = &mut self.ports {
            ports.receive(
                &mut self.mix,
                output,
                self.activity.as_mut().map(|a| &mut a[4]),
            );
        }
        // The deadline includes earlier work. Client timing begins only here.
        let clients_start = (!self.peers.is_empty()).then(Instant::now);
        let speakers = self
            .endpoint
            .as_ref()
            .filter(|_| speakers_ready)
            .map(|e| e.bus.speaker_samples());
        // Every participant reads the same previous block before it is
        // cleared for accumulation, even if a client later misses its deadline.
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        for peer in self.peers.iter_mut().filter(|p| !p.primary) {
            peer.publish(
                source,
                speakers,
                half,
                direct,
                stamp,
                position,
                looper.as_deref(),
            );
        }
        if let Some(data) = looper.as_deref_mut() {
            data.fill(0.)
        }
        if clients_start.is_some() {
            let mut capture = self
                .endpoint
                .as_mut()
                .filter(|_| ready)
                .map(|e| e.capture.as_mut_slice());
            if let Some(data) = capture.as_deref_mut() {
                data.fill(0.)
            }
            // Route selected clients into this block before publishing HOST IN MIX.
            // All participants share the original block deadline.
            for peer in self.peers.iter_mut().filter(|p| p.to_input) {
                if peer.collect(
                    callback_start,
                    &mut self.mix,
                    capture.as_deref_mut(),
                    looper.as_deref_mut(),
                ) {
                    self.timing.missed = self.timing.missed.saturating_add(1);
                }
            }
            for peer in self.peers.iter_mut().filter(|p| p.primary) {
                peer.publish(&self.mix, None, half, direct, stamp, position, None);
            }
        }
        for lane in self.channels.iter_mut().filter(|l| l.input) {
            let start = lane.index * f;
            let raw = std::slice::from_raw_parts_mut(
                lane.data[half].as_mut_ptr().cast(),
                f * lane.codec.stride,
            );
            if lane
                .codec
                .encode(&self.mix[start..start + f], raw, 256, None)
                .is_err()
            {
                return;
            }
        }
        if let Some(cb) = self
            .callbacks
            .timed
            .filter(|_| !t.is_null() || self.callbacks.plain.is_none())
        {
            cb(t, half as i32, direct);
        } else if let Some(cb) = self.callbacks.plain {
            cb(half as i32, direct)
        }
        if let Some(tool) = &self.tool {
            tool.add(position, f, &self.mix, output);
        }
        for lane in self.channels.iter().filter(|l| !l.input) {
            let start = lane.index * f;
            let raw =
                std::slice::from_raw_parts(lane.data[half].as_ptr().cast(), f * lane.codec.stride);
            if lane
                .codec
                .decode(raw, &mut self.tmp, 256, false, None)
                .is_err()
            {
                return;
            }
            for (dst, sample) in output[start..start + f].iter_mut().zip(&self.tmp) {
                *dst += sample;
            }
        }
        if let Some(start) = clients_start {
            let mut capture = self
                .endpoint
                .as_mut()
                .filter(|_| ready)
                .map(|e| e.capture.as_mut_slice());
            for peer in self.peers.iter_mut().filter(|p| !p.to_input) {
                if peer.collect(
                    callback_start,
                    output,
                    capture.as_deref_mut(),
                    looper.as_deref_mut(),
                ) {
                    self.timing.missed = self.timing.missed.saturating_add(1);
                }
            }
            self.timing.clients = start.elapsed().as_micros() as u64;
            self.timing.max_clients = self.timing.max_clients.max(self.timing.clients);
        }
        if let Some(ports) = &mut self.ports {
            ports.send(&self.mix, output, self.activity.as_mut().map(|a| &mut a[5]));
        }
        if let Some(rows) = &mut self.activity {
            rows[1].record(source, f);
            rows[6].record(&self.mix, f);
            rows[7].record(output, f);
        }
        if ready {
            if let Some(e) = &mut self.endpoint {
                let send = &e.send;
                let start = self.period.map(|_| Instant::now());
                let written = e.bus.write_shared(
                    &self.mix,
                    output,
                    clients_start.map(|_| e.capture.as_slice()),
                    stamp,
                    |b| send.exchange(b),
                );
                if let Some(start) = start {
                    self.timing.wdm_write = start.elapsed().as_micros() as u64;
                }
                if let Some(rows) = &mut self.activity {
                    rows[2].record(e.bus.speaker_samples(), f);
                    if matches!(written, Ok(Outcome::Complete)) {
                        for (dst, peak) in rows[3].0.iter_mut().zip(e.bus.capture_peaks()) {
                            *dst = dst.max(*peak);
                        }
                    }
                }
            }
        }
    }
}

struct Settings {
    profile: Profile,
    active_rate: Option<f64>,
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
        let mut settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        if let Some(rate) = settings.active_rate.filter(|_| {
            self.transport.is_some() && settings.profile.matches_except_wdm_delays(&profile)
        }) {
            let delays =
                Delays::prepare(&profile, rate as u32).map_err(|_| Error::InvalidConfig)?;
            {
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
            settings.profile = profile;
            return Ok(());
        }
        let mut input =
            Matrix::from_profile(&profile, 1, 0, false).map_err(|_| Error::InvalidConfig)?;
        let mut output =
            Matrix::from_profile(&profile, 1, 1, false).map_err(|_| Error::InvalidConfig)?;
        if let Some(rate) = settings.active_rate {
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
            std::mem::swap(&mut graph.mix, &mut output);
            drop(guard);
        }
        settings.profile = profile;
        Ok(())
    }
    /// Register only after createBuffers. The key belongs to one client
    /// and is invalidated on removal or disposal of this buffer set.
    pub fn add_peer(&self, timeout_ms: u32) -> Result<multi::Key> {
        self.join_peer(Some(timeout_ms), false)
    }
    fn join_peer(&self, timeout_ms: Option<u32>, primary: bool) -> Result<multi::Key> {
        let settings = self.settings.try_lock().map_err(|_| Error::Busy)?;
        let rate = settings.active_rate.ok_or(Error::Init)?;
        let frames = {
            let guard = GRAPH.try_lock().map_err(|_| Error::Busy)?;
            guard.as_ref().ok_or(Error::Init)?.frames
        };
        let mut peer = multi::Peer::new(self.count, frames, rate, timeout_ms)?;
        peer.primary = primary;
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
        if primary && c.peers.iter().any(|p| p.primary) {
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
        let desc = self.describe()?;
        let mut channels: Vec<ClientChannel> = Vec::new();
        channels
            .try_reserve_exact(n as usize)
            .map_err(|_| Error::Allocation)?;
        let descriptors = std::slice::from_raw_parts_mut(ptr, n as usize);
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
            let words = (f * codec.stride).div_ceil(8);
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
            input: matrix(0)?,
            mix: zeros(f * self.count)?,
            tmp: zeros(f)?,
            frames: f,
            callbacks,
            endpoint: None,
            peers: Vec::new(),
            sample_position: 0,
            clock: CallbackClock::Windows(0),
            ports: None,
            timing: Timing::default(),
            period: None,
            activity: None,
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
            for (d, l) in descriptors.iter_mut().zip(&mut c.channels) {
                d.halves = [l.data[0].as_mut_ptr().cast(), l.data[1].as_mut_ptr().cast()];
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

#[derive(Debug, Clone, Copy)]
pub struct Meter(pub [f32; 64]);
impl Default for Meter {
    fn default() -> Self {
        Self([0.; 64])
    }
}
impl Meter {
    pub(crate) fn record(&mut self, samples: &[f64], frames: usize) {
        for (peak, channel) in self.0.iter_mut().zip(samples.chunks_exact(frames)) {
            let value = channel.iter().fold(0.0_f64, |p, x| p.max(x.abs()));
            *peak = peak.max(value as f32);
        }
    }
}
pub(crate) fn active(samples: &[f64], frames: usize) -> u64 {
    samples
        .chunks_exact(frames)
        .take(64)
        .enumerate()
        .fold(0, |bits, (i, ch)| {
            bits | ((ch.iter().any(|&v| v != 0.) as u64) << i)
        })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// Durations in microseconds for the last callback, including graph contention.
    pub processing: u64,
    pub graph_wait: u64,
    pub wdm_read: u64,
    pub wdm_write: u64,
    pub output: u64,
    pub overruns: u64,
    pub clients: u64,
    pub max_processing: u64,
    pub max_clients: u64,
    pub missed: u64,
    pub overloads: u64,
}
impl Timing {
    pub(super) fn begin(&mut self, graph_wait: Duration) {
        self.graph_wait = graph_wait.as_micros() as u64;
        self.wdm_read = 0;
        self.wdm_write = 0;
        self.clients = 0;
        self.output = 0;
    }
    pub(super) fn finish(&mut self, elapsed: Duration, period: Duration) {
        self.processing = elapsed.as_micros() as u64;
        self.max_processing = self.max_processing.max(self.processing);
        if elapsed > period {
            self.overruns = self.overruns.saturating_add(1);
        }
    }
}
/// Activity since the last successful poll, including single-sample transients.
#[derive(Default, Debug)]
pub struct Activity {
    pub timing: Timing,
    pub wdm: Option<asio_link_core::wdm::Monitor>,
    pub rows: [u64; 8],
    pub peaks: [Meter; 8],
    pub aux_peaks: [Meter; 4],
    pub blocks: u64,
    pub reset: bool,
    pub reset_reason: Option<ResetReason>,
    pub daw_progress: Option<(u64, u64)>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetReason {
    Stalled,
    Wdm,
    Clock,
    Driver,
    Rate,
    Buffer,
}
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
    fn buffer(self, min: i32, max: i32, preferred: i32, rate: f64) -> Result<i32> {
        if min < 0 || max < min || self.frames < 0 {
            return Err(Error::InvalidConfig);
        }
        let n = if self.frames != 0 {
            self.frames.clamp(min, max)
        } else if preferred == 0 {
            min.max((rate / 100.) as i32)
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
    pub pcm_bits: u16,
    bridge: Bridge,
    pub(super) buffers: Vec<Buffer>,
    rate: f64,
    frames: i32,
    physical: [i32; 2],
    latency: std::cell::Cell<Option<[i32; 2]>>,
}
unsafe extern "system" fn silent_client(_: i32, _: i32) {}
unsafe extern "system" fn standalone_message(
    selector: i32,
    value: i32,
    _: Ptr,
    _: *mut f64,
) -> i32 {
    match selector {
        1 => matches!(value, 2..=6) as i32,
        2 => 2,
        3 => 1,
        5 | 6 => {
            NOTICES.fetch_or(1 << selector, Ordering::Release);
            1
        }
        4 => {
            RESET.store(4, Ordering::Release);
            1
        }
        _ => 0,
    }
}
/// Keep the old control channel alive until the replacement invitation is visible.
/// The DAW can then re-create its driver immediately from the reset callback.
pub struct DawReset(Vec<multi::Peer>, Option<(u32, u32)>);
impl DawReset {
    /// The primary has already acknowledged the reset. Wake its control
    /// thread only after the new invitation is readable, without a second reset.
    pub fn release_primary(&mut self) {
        self.0.retain(|p| !p.primary);
    }
    pub fn replacement(&mut self, hz: u32, frames: u32) {
        self.1 = Some((hz, frames));
        for p in &self.0 {
            p.replaced(hz, frames)
        }
    }
    pub fn retry(&self) {
        for p in &self.0 {
            if p.primary && p.state() == 1 {
                p.notify(1 << 3);
            }
        }
    }
    pub fn to_input(&self, key: multi::Key) -> bool {
        self.0.iter().any(|p| p.key == key && p.to_input)
    }
}
impl Drop for DawReset {
    fn drop(&mut self) {
        for p in &self.0 {
            if self.1.is_none() {
                p.notify(1 << 3)
            }
        }
    }
}
impl Standalone {
    /// # Safety
    /// The bridge must own a fresh IASIO object on the calling thread.
    /// Keep COM and the parent window alive until drop. No driver rate changes.
    pub unsafe fn open(bridge: Bridge, window: Ptr) -> Result<Self> {
        let config = ToolConfig {
            inputs: bridge.count,
            outputs: bridge.count,
            ..Default::default()
        };
        let mut stream = Self::prepare(bridge, window, config)?;
        stream.begin()?;
        Ok(stream)
    }
    /// # Safety
    /// As for open. The caller must explicitly begin after configuration.
    pub unsafe fn prepare(bridge: Bridge, window: Ptr, config: ToolConfig) -> Result<Self> {
        if config.inputs.max(config.outputs) != bridge.count || bridge.count > 64 {
            return Err(Error::InvalidConfig);
        }
        let p = bridge.object;
        if IN_USE.load(Ordering::Acquire) {
            return Err(Error::Busy);
        }
        if call!(p,3,i32,Ptr=>window) == 0 {
            return Err(Error::Init);
        }
        let mut current = 0.;
        check(13, call!(p,13,i32,*mut f64=>&mut current))?;
        let requested = config.hz as f64;
        if requested > 0. && requested != current {
            check(12, call!(p,12,i32,f64=>requested))?;
            check(14, call!(p,14,i32,f64=>requested))?;
            check(13, call!(p,13,i32,*mut f64=>&mut current))?;
            if current != requested {
                return Err(Error::InvalidConfig);
            }
        }
        let (mut min, mut max, mut frames, mut step) = (0, 0, 0, 0);
        check(
            11,
            call!(p,11,i32,*mut i32=>&mut min,*mut i32=>&mut max,*mut i32=>&mut frames,*mut i32=>&mut step),
        )?;
        frames = config.buffer(min, max, frames, current)?;
        let plan = media::Plan::new(&bridge.settings.lock().map_err(|_| Error::Init)?.profile)?;
        let ports = media::Ports::new(plan, frames as usize, bridge.count)?;
        let mut buffers: Vec<_> = (0..config.inputs + config.outputs)
            .map(|i| Buffer {
                input: (i < config.inputs) as i32,
                index: if i < config.inputs {
                    i
                } else {
                    i - config.inputs
                } as i32,
                halves: [null_mut(); 2],
            })
            .collect();
        let callbacks = ClientCallbacks {
            plain: Some(silent_client),
            timed: None,
            rate: None,
            message: Some(standalone_message),
        };
        bridge.create(
            buffers.as_mut_ptr(),
            buffers.len() as i32,
            frames,
            &callbacks,
        )?;
        let session = (*bridge.session.get()).as_ref().ok_or(Error::Init)?;
        let rate = session.sample_rate();
        let physical = session.physical_channels();
        let pcm_bits;
        let (mut input, mut output) = (0, 0);
        let latency = (call!(p,10,i32,*mut i32=>&mut input,*mut i32=>&mut output) == 0)
            .then_some([input, output]);
        {
            let mut graph = GRAPH.lock().map_err(|_| Error::Init)?;
            let client = graph
                .as_mut()
                .and_then(|g| g.client.as_mut())
                .ok_or(Error::Init)?;
            pcm_bits = client
                .channels
                .iter()
                .map(|l| match l.codec.format {
                    Format::I16 => 16,
                    Format::I24 => 24,
                    _ if config.allow32 => 32,
                    _ => 24,
                })
                .max()
                .unwrap_or(24);
            if let Some(e) = &mut client.endpoint {
                e.bus.strict_clock = config.strict
            }
            client.period = Some(
                Duration::try_from_secs_f64(frames as f64 / rate)
                    .map_err(|_| Error::InvalidConfig)?,
            );
            client.ports = Some(ports);
            client.tool = Some(ToolSignal {
                config,
                rate,
                tone: false,
                through: false,
            });
            client.activity = Some(Box::default());
        }
        Ok(Self {
            pcm_bits,
            bridge,
            buffers,
            rate,
            frames,
            physical,
            latency: std::cell::Cell::new(latency),
        })
    }
    pub fn begin(&mut self) -> Result<()> {
        unsafe { self.bridge.start() }
    }
    pub fn test_signal(&self, tone: bool, through: bool) -> Result<()> {
        let mut graph = GRAPH.lock().map_err(|_| Error::Init)?;
        let tool = graph
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .and_then(|c| c.tool.as_mut())
            .ok_or(Error::Init)?;
        tool.tone = tone;
        tool.through = through;
        Ok(())
    }
    fn with_peer<T>(
        &self,
        key: multi::Key,
        f: impl FnOnce(&mut multi::Peer) -> Result<T>,
    ) -> Result<T> {
        let mut graph = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let peer = graph
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .and_then(|c| c.peers.iter_mut().find(|p| p.key == key))
            .ok_or(Error::InvalidConfig)?;
        f(peer)
    }
    pub fn peer_input(&self, key: multi::Key, value: Option<bool>) -> Result<bool> {
        self.with_peer(key, |p| {
            if p.primary {
                return Err(Error::InvalidConfig);
            }
            if let Some(on) = value {
                p.to_input = on;
            }
            Ok(p.to_input)
        })
    }
    pub fn ask_driver(&self, key: multi::Key) -> Result<()> {
        self.with_peer(key, |p| p.ask_driver())
    }
    pub fn driver_reply(
        &self,
        key: multi::Key,
        expired: bool,
    ) -> Result<(multi::DriverReply, Option<DawReset>)> {
        let mut graph = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let client = graph
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .ok_or(Error::Init)?;
        let peer = client
            .peers
            .iter()
            .find(|p| p.primary && p.key == key)
            .ok_or(Error::Init)?;
        let reply = peer.driver_reply(expired);
        let held = (reply == multi::DriverReply::Released)
            .then(|| DawReset(std::mem::take(&mut client.peers), None));
        Ok((reply, held))
    }
    pub fn request_daw_reset(&self, key: multi::Key) -> Result<()> {
        self.with_peer(key, |p| {
            if !p.primary || p.state() != 1 {
                return Err(Error::Init);
            }
            p.notify(1 << 3);
            Ok(())
        })
    }
    pub fn peer_status(&self, key: multi::Key) -> Option<u64> {
        let graph = GRAPH.try_lock().ok()?;
        Some(
            graph
                .as_ref()?
                .client
                .as_ref()?
                .peers
                .iter()
                .find(|p| p.key == key)?
                .state(),
        )
    }
    /// # Safety
    /// Call on the IASIO owner thread with no concurrent control calls.
    pub unsafe fn panel(&self) -> Result<()> {
        check(21, call!(self.bridge.object, 21, i32))
    }
    pub fn width(&self) -> usize {
        self.bridge.count
    }
    pub fn add_daw(&self, timeout: u32) -> Result<multi::Key> {
        self.add_daw_configured(timeout, false, false)
    }
    pub fn add_daw_configured(
        &self,
        timeout: u32,
        auto_rate: bool,
        auto_size: bool,
    ) -> Result<multi::Key> {
        self.join_daw(Some(timeout), auto_rate, auto_size)
    }
    pub fn add_realtime_peer(&self) -> Result<multi::Key> {
        self.bridge.join_peer(None, false)
    }
    pub fn add_realtime_daw(&self, auto_rate: bool, auto_size: bool) -> Result<multi::Key> {
        self.join_daw(None, auto_rate, auto_size)
    }
    fn join_daw(
        &self,
        timeout: Option<u32>,
        auto_rate: bool,
        auto_size: bool,
    ) -> Result<multi::Key> {
        let [min, max, step] = if auto_size {
            let (mut min, mut max, mut preferred, mut step) = (0, 0, 0, 0);
            let p = self.bridge.object;
            if unsafe {
                call!(p,11,i32,*mut i32=>&mut min,*mut i32=>&mut max,*mut i32=>&mut preferred,*mut i32=>&mut step)
            } == 0
                && min > 0
                && max >= min
            {
                [min, max, step]
            } else {
                [self.frames, self.frames, 0]
            }
        } else {
            [self.frames, self.frames, 0]
        };
        let mut rates = 0;
        if auto_rate {
            for (i, &rate) in multi::RATES.iter().enumerate() {
                if unsafe { call!(self.bridge.object,12,i32,f64=>rate as f64) } == 0 {
                    rates |= 1 << i
                }
            }
        }
        let key = self.bridge.join_peer(timeout, true)?;
        // Publish capabilities before the ticket can be read by the client.
        let mut guard = GRAPH.lock().map_err(|_| Error::Init)?;
        let peer = guard
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .and_then(|c| c.peers.iter().find(|p| p.key == key))
            .ok_or(Error::Init)?;
        peer.capabilities(multi::Capabilities {
            min,
            max,
            step,
            rates,
        });
        Ok(key)
    }
    pub fn change_request(&self, key: multi::Key, allowed: bool) -> Option<(u32, i32)> {
        self.with_peer(key, |p| Ok(p.change(allowed)))
            .ok()
            .flatten()
    }
    pub fn add_peer(&self, timeout: u32) -> Result<multi::Key> {
        self.bridge.add_peer(timeout)
    }
    pub fn remove_peer(&self, key: multi::Key) -> Result<()> {
        self.bridge.remove_peer(key)
    }
    pub fn rate(&self) -> f64 {
        self.rate
    }
    pub fn frames(&self) -> i32 {
        self.frames
    }
    pub fn physical(&self) -> [i32; 2] {
        self.physical
    }
    pub fn latency(&self) -> Option<[i32; 2]> {
        self.latency.get()
    }
    pub fn update(&self, p: Profile) -> Result<()> {
        self.bridge.update_profile(p)
    }
    pub fn poll(&self) -> Result<Activity> {
        self.poll_inner(false, None).map(|(activity, _)| activity)
    }
    pub fn poll_for_restart(&self, stalled: Option<u64>) -> Result<(Activity, Option<DawReset>)> {
        self.poll_inner(true, stalled)
    }
    fn poll_inner(
        &self,
        defer: bool,
        stalled: Option<u64>,
    ) -> Result<(Activity, Option<DawReset>)> {
        // Driver methods may re-enter ASIO callbacks. Query before taking GRAPH.
        let notices = NOTICES.swap(0, Ordering::AcqRel);
        if notices & (1 << 6) != 0 {
            let (mut li, mut lo) = (0, 0);
            let p = self.bridge.object;
            if unsafe { call!(p,10,i32,*mut i32=>&mut li,*mut i32=>&mut lo) } == 0 {
                self.latency.set(Some([li, lo]));
            }
        }
        let mut guard = GRAPH.try_lock().map_err(|_| {
            NOTICES.fetch_or(notices, Ordering::Release);
            Error::Busy
        })?;
        let g = guard.as_mut().ok_or(Error::Init)?;
        let wdm = g
            .client
            .as_ref()
            .and_then(|c| c.endpoint.as_ref())
            .map(|e| e.bus.monitor());
        let timing = g.client.as_ref().ok_or(Error::Init)?.timing;
        let client = g.client.as_mut().ok_or(Error::Init)?;
        let daw_progress = client
            .peers
            .iter()
            .find(|p| p.primary)
            .map(|p| (p.state(), p.completed()));
        let mut reset = RESET.load(Ordering::Acquire);
        if client
            .endpoint
            .as_mut()
            .is_some_and(|e| e.bus.take_clock_reset())
            && reset == 0
        {
            reset = CLOCK_RESET;
        }
        // Recheck the counter under GRAPH. A block may have arrived after the UI timeout.
        let fault = if stalled == Some(g.processed) && !matches!(daw_progress, Some((0 | 2 | 3, _)))
        {
            Some(ResetReason::Stalled)
        } else if client
            .endpoint
            .as_ref()
            .is_some_and(|e| e.bus.disconnected())
        {
            Some(ResetReason::Wdm)
        } else {
            None
        };
        let deferred = if defer && (reset != 0 || fault.is_some()) && !client.peers.is_empty() {
            Some(DawReset(std::mem::take(&mut client.peers), None))
        } else {
            None
        };
        let bits = notices
            | if reset != 0 || fault.is_some() {
                1 << 3
            } else {
                0
            };
        if bits != 0 {
            for peer in &g.client.as_ref().ok_or(Error::Init)?.peers {
                if notices & (1 << 6) != 0 {
                    if let Some([li, lo]) = self.latency.get() {
                        peer.latency(li, lo)
                    }
                }
                peer.notify(bits);
            }
        }
        let aux_peaks = g
            .client
            .as_mut()
            .and_then(|c| c.ports.as_mut())
            .map(|p| std::mem::take(&mut p.aux_peaks))
            .unwrap_or_default();
        let rows = g
            .client
            .as_mut()
            .and_then(|c| c.activity.as_mut())
            .ok_or(Error::Init)?;
        let reset_reason = match reset {
            0 => fault,
            CLOCK_RESET => Some(ResetReason::Clock),
            RATE_CHANGED => Some(ResetReason::Rate),
            4 => Some(ResetReason::Buffer),
            _ => Some(ResetReason::Driver),
        };
        Ok((
            Activity {
                timing,
                wdm,
                rows: rows.each_ref().map(|meter| {
                    meter
                        .0
                        .iter()
                        .enumerate()
                        .fold(0, |bits, (i, x)| bits | (u64::from(*x > 0.) << i))
                }),
                peaks: std::mem::take(rows.as_mut()),
                aux_peaks,
                blocks: g.processed,
                reset: reset_reason.is_some(),
                reset_reason,
                daw_progress,
            },
            deferred,
        ))
    }
}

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
        assert_eq!(c.buffer(64, 1024, 256, 48000.), Ok(256));
        assert_eq!(c.buffer(64, 1024, 0, 44100.), Ok(441));
        c.frames = 4;
        assert_eq!(c.buffer(64, 1024, 256, 48000.), Ok(64));
        c.frames = 2048;
        assert_eq!(c.buffer(64, 1024, 256, 48000.), Ok(1024));
        assert!(c.buffer(512, 64, 256, 48000.).is_err());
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
fn callback_clock_rollovers_and_source_changes() {
    let now = Instant::now();
    let mut clock = CallbackClock::Windows(0);
    let stamp = clock.update(None, now, || u32::MAX - 1);
    assert_eq!(clock.update(None, now, || 1), (stamp.0 + 3_000_000, false));
    // The device epoch can be much smaller than the Windows uptime.
    assert_eq!(
        clock.update(Some(2_000_000_000), now, || unreachable!()),
        (2_000_000_000, false)
    );
    assert_eq!(
        clock.update(None, now + Duration::from_secs(3), || unreachable!()),
        (5_000_000_000, false)
    );
    assert_eq!(
        clock.update(
            Some(1_000_000_000),
            now + Duration::from_secs(4),
            || unreachable!()
        ),
        (1_000_000_000, false)
    );
    let mut clock = CallbackClock::Driver {
        stamp: u64::MAX - 100,
        at: now,
    };
    assert_eq!(clock.update(Some(25), now, || unreachable!()), (25, false));
    assert_eq!(clock.update(Some(0), now, || unreachable!()), (0, false));
}
