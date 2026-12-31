//! One isolated ASIO host session. Only explicit calls to measure() advance
//! the double buffer. No device discovery, COM activation, timers or audio I/O.
use super::*;
#[cfg(test)]
mod mixer_tests;
use asio_link_core::{oas::Profile, wdm::HEADER, LegacyDeviceLayout};
use std::{
    cell::{Cell, UnsafeCell},
    rc::Rc,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingIo {
    Write,
    Sync,
}

const BLOCK_FRAMES: usize = 256;
const MIN_FRAMES: usize = 32;
const BUS_WIDTH: usize = 32;
const ASE_NO_CLOCK: i32 = asio_link_core::null_asio::Error::NoClock as i32;
// Each pass reads one sample from each of three 32-channel buses.
// Passing the first index past the last bus injects silence everywhere.
const PROBE_CHANNELS: usize = 3 * BUS_WIDTH;
#[repr(C)]
struct Device {
    table: *const Ptr,
    hz: u32,
    frames: usize,
    latency: [i32; 2],
    callback: *mut Callbacks,
    samples: Vec<[UnsafeCell<Vec<f32>>; 2]>,
}

unsafe extern "system" fn reference(_: Ptr) -> u32 {
    1
}

unsafe extern "system" fn ok(_: Ptr) -> i32 {
    0
}

unsafe extern "system" fn channels(_: Ptr, inputs: *mut i32, outputs: *mut i32) -> i32 {
    *inputs = BUS_WIDTH as i32;
    *outputs = BUS_WIDTH as i32;
    0
}

unsafe extern "system" fn latency(object: Ptr, inputs: *mut i32, outputs: *mut i32) -> i32 {
    #[cfg(test)]
    if FAIL_LATENCY_QUERY.take() {
        return ASE_NO_CLOCK;
    }
    [*inputs, *outputs] = (*object.cast::<Device>()).latency;
    0
}

unsafe extern "system" fn rate(object: Ptr, sample_rate: *mut f64) -> i32 {
    *sample_rate = (*object.cast::<Device>()).hz as f64;
    0
}

unsafe extern "system" fn info(_: Ptr, channel: *mut Info) -> i32 {
    (*channel).kind = 19; // ASIOSTFloat32LSB
    0
}

unsafe extern "system" fn create(
    object: Ptr,
    buffers: *mut Buffer,
    count: i32,
    frames: i32,
    callbacks: *mut Callbacks,
) -> i32 {
    if !(1..=64).contains(&count) || frames != (*object.cast::<Device>()).frames as i32 {
        return -998;
    }
    let device = &mut *object.cast::<Device>();
    device.callback = callbacks;
    for desc in std::slice::from_raw_parts_mut(buffers, count as usize) {
        let index = desc.index as usize + if desc.input == 1 { 0 } else { BUS_WIDTH };
        desc.halves = device.samples[index]
            .each_ref()
            .map(|v| (*v.get()).as_mut_ptr().cast());
    }
    0
}

unsafe extern "system" fn init(_: Ptr, _: Ptr) -> i32 {
    1
}

unsafe extern "system" fn sizes(
    object: Ptr,
    min: *mut i32,
    max: *mut i32,
    preferred: *mut i32,
    step: *mut i32,
) -> i32 {
    #[cfg(test)]
    SIZE_QUERIES.set(SIZE_QUERIES.get() + 1);
    *min = MIN_FRAMES as i32;
    *max = 1024;
    *preferred = (*object.cast::<Device>()).frames as i32;
    *step = -1;
    0
}

thread_local! {
    #[cfg(test)]
    static FAIL_LATENCY_QUERY: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static SIZE_QUERIES: Cell<usize> = const { Cell::new(0) };
    #[cfg(test)]
    static RATE_QUERIES: Cell<usize> = const { Cell::new(0) };
    #[cfg(test)]
    static WDM_STAMP: Cell<Option<u64>> = const { Cell::new(None) };
    #[cfg(test)]
    static FAILED_TRANSFER: Cell<Option<u8>> = const { Cell::new(None) };
    #[cfg(test)]
    static TRANSFER_PENDING: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static WDM_FORMAT_CHANGE: Cell<bool> = const { Cell::new(false) };
    static INPUT:Cell<Option<[i16;BLOCK_FRAMES]>>=const{Cell::new(None)};
    static PAUSED:Cell<bool>=const{Cell::new(false)};
    static SPEAKER:Cell<usize>=const{Cell::new(BUS_WIDTH)};
    static CAPTURE:Cell<Option<[f32;BUS_WIDTH]>>=const{Cell::new(None)};
}
// Model the kernel's returned byte counts, including status-only queries.
struct MemoryPort(u32, usize);
impl MemoryPort {
    fn link(rate: u32, frames: usize) -> std::result::Result<vad::Link, vad::Fault> {
        Ok(
            vad::Link::attach(Box::new(Self(rate, frames)))?.with_opener(|rate, frames| {
                Ok((
                    LegacyDeviceLayout::SixteenStereo,
                    Box::new(Self(rate, frames)),
                ))
            }),
        )
    }
}

impl vad::Port for MemoryPort {
    fn invoke(
        &mut self,
        code: u32,
        packet: &mut [u8],
        _block_start: Option<std::time::Instant>,
    ) -> std::result::Result<usize, vad::Fault> {
        #[cfg(test)]
        if code == vad::START && TRANSFER_PENDING.get() {
            return Err(vad::Fault::Busy);
        }
        match code {
            vad::ATTACH => return Ok(12),
            vad::START | vad::STOP | vad::DETACH => return Ok(0),
            vad::TRANSFER if packet.len() == HEADER + BUS_WIDTH * self.1 * 4 => (),
            _ => return Err(vad::Fault::Packet),
        }
        #[cfg(test)]
        if TRANSFER_PENDING.get() {
            return Err(vad::Fault::Busy);
        }
        #[cfg(test)]
        WDM_STAMP.set(Some(u64::from_le_bytes(packet[20..28].try_into().unwrap())));
        #[cfg(test)]
        if WDM_FORMAT_CHANGE.replace(false) {
            packet[0x50c..0x510].copy_from_slice(&1u32.to_le_bytes());
        }
        #[cfg(test)]
        if FAILED_TRANSFER.get() == Some(packet[16]) {
            packet[0x1c8..0x1cc].copy_from_slice(&1u32.to_le_bytes());
        }
        // Endpoints occupy separate stereo slabs sized for 32-bit samples.
        // Our test signal is interleaved PCM16 within each slab.
        let offset = |channel: usize| HEADER + channel / 2 * self.1 * 8 + channel % 2 * 2;
        // ASIOVADPRO returns stream status and both format tables on writes too.
        for i in 0..16 {
            packet[0x188 + 4 * i..0x18c + 4 * i].copy_from_slice(&1u32.to_le_bytes());
            // Keep the offset pairs independent of the decoder under test.
            // Each pair points to a WAVEFORMATEX table and its active flags.
            for (base, active) in [(0x24c, 0x48c), (0x36c, 0x4cc)] {
                packet[active + i * 4] = 1;
                let start = base + i * 18;
                packet[start..start + 18].copy_from_slice(&[
                    1, 0, 2, 0, 128, 187, 0, 0, 0, 238, 2, 0, 4, 0, 16, 0, 0, 0,
                ]);
                packet[start + 4..start + 8].copy_from_slice(&self.0.to_le_bytes());
                packet[start + 8..start + 12].copy_from_slice(&(self.0 * 4).to_le_bytes());
            }
        }
        if matches!(packet[16], 0 | 2) {
            if PAUSED.get() {
                packet[0x188..0x18c].copy_from_slice(&5u32.to_le_bytes());
            }
            if let Some(data) = INPUT.take() {
                for (i, sample) in data.into_iter().take(self.1).enumerate() {
                    let sample_start = HEADER + i * 4;
                    packet[sample_start..sample_start + 2].copy_from_slice(&sample.to_le_bytes());
                }
            }
            let channel = SPEAKER.get();
            if channel < BUS_WIDTH && packet[16] == 0 {
                packet[offset(channel)..offset(channel) + 2]
                    .copy_from_slice(&32767i16.to_le_bytes())
            }
        } else {
            CAPTURE.set(Some(std::array::from_fn(|i| {
                let sample_offset = offset(i);
                i16::from_le_bytes([packet[sample_offset], packet[sample_offset + 1]]) as f32
                    / 32767.
            })));
        }
        Ok(if packet[16] == 0 {
            packet.len()
        } else {
            HEADER
        })
    }
}

#[test]
fn short_wdm_block_stays_in_first_stereo_pair() {
    for frames in [32, 64, 128, 256, 512] {
        let mut port = MemoryPort(48000, frames);
        let mut packet = vec![0; HEADER + BUS_WIDTH * frames * 4];
        INPUT.set(Some([1234; BLOCK_FRAMES]));
        vad::Port::invoke(
            &mut port,
            vad::TRANSFER,
            &mut packet,
            Some(std::time::Instant::now()),
        )
        .unwrap();
        let (signal, silence) = packet[HEADER..].split_at(frames.min(BLOCK_FRAMES) * 4);
        let (stereo, remainder) = signal.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert!(stereo.iter().all(|&s| s == 1234u32.to_le_bytes()));
        assert!(silence.iter().all(|&b| b == 0), "{frames} frames");
    }
}

/// Bridge drops first, while device and vtable are still valid.
pub struct Probe {
    stream: Standalone,
    device: Rc<UnsafeCell<Device>>,
    _table: Rc<[Ptr; 24]>,

    next: (u32, usize),
    half: usize,
}

impl Probe {
    pub fn new(profile: Profile) -> Result<Self> {
        Self::configured(profile, 48000, BLOCK_FRAMES)
    }

    pub(crate) fn configured(profile: Profile, hz: u32, frames: usize) -> Result<Self> {
        if !(8000..=384000).contains(&hz) {
            return Err(Error::InvalidConfig);
        }
        let (table, device) = simulated_device(hz, frames);
        unsafe {
            let mut bridge = Bridge::new(device.get().cast(), profile, BUS_WIDTH)?;
            bridge.bind_link(
                LegacyDeviceLayout::SixteenStereo,
                MemoryPort::link(hz, frames).map_err(|_| Error::Init)?,
            );
            let stream = Standalone::open_with(bridge, null_mut(), bridge::BufferUse::Client)?;
            Ok(Self {
                stream,
                device,
                _table: table,
                next: (hz, frames),
                half: 0,
            })
        }
    }

    /// Inject delays and I/O errors on the recorder thread of an isolated probe.
    pub fn record_with(
        &self,
        path: &std::path::Path,
        before: impl FnMut(RecordingIo) -> std::io::Result<()> + Send + 'static,
    ) -> std::io::Result<media::Job> {
        self.stream.record_with(path, before)
    }

    pub fn stream(&self) -> &Standalone {
        &self.stream
    }

    pub fn update(&self, profile: Profile) -> Result<()> {
        self.stream.update(profile)
    }

    pub fn change_latency(&mut self, values: [i32; 2]) -> i32 {
        unsafe { (*self.device.get()).latency = values }
        self.notify(asio_message::LATENCIES_CHANGED)
    }

    pub fn notify(&mut self, selector: i32) -> i32 {
        self.message(selector, 0)
    }

    fn message(&mut self, selector: i32, value: i32) -> i32 {
        unsafe {
            let callbacks = (*self.device.get()).callback;
            ((*callbacks).message)(selector, value, null_mut(), null_mut())
        }
    }

    /// Simulate a device requesting a reset, without restarting anything.
    pub fn request_reset(&mut self) -> bool {
        self.notify(asio_message::RESET_REQUEST) == 1
    }

    pub fn reopen(self, profile: Profile) -> Result<Self> {
        let (hz, frames) = self.next;
        drop(self);
        Self::configured(profile, hz, frames)
    }

    pub fn request_rate(&mut self, hz: u32) {
        self.next.0 = hz;
        unsafe {
            let callbacks = (*self.device.get()).callback;
            ((*callbacks).rate)(hz as f64);
        }
    }

    pub fn request_buffer_change(&mut self) -> bool {
        self.request_buffer_size(512)
    }

    pub fn request_buffer_size(&mut self, frames: usize) -> bool {
        if !(MIN_FRAMES..=1024).contains(&frames) || !frames.is_power_of_two() {
            return false;
        }
        self.next.1 = frames;
        self.message(asio_message::BUFFER_SIZE_CHANGE, frames as i32) == 1
    }

    /// One block on the first stereo device, left channel. None models SYS state 0.
    pub fn wdm_block(&mut self, pcm: Option<[i16; 256]>) -> Result<[f32; PROBE_CHANNELS]> {
        PAUSED.set(pcm.is_none());
        INPUT.set(pcm);
        let result = self.block(PROBE_CHANNELS);
        INPUT.set(None);
        PAUSED.set(false);
        result
    }

    pub fn silence(&mut self) -> Result<[f32; PROBE_CHANNELS]> {
        self.block(PROBE_CHANNELS)
    }

    /// Sources are ASIO inputs, WDM speakers, DAW returns, in groups of 32.
    /// Returned samples are host inputs, driver outputs, WDM captures.
    pub fn measure(&mut self, source: usize) -> Result<[f32; PROBE_CHANNELS]> {
        if source >= PROBE_CHANNELS {
            return Err(Error::InvalidConfig);
        }
        self.block(source)
    }

    fn block(&mut self, source: usize) -> Result<[f32; PROBE_CHANNELS]> {
        let half = self.half;
        self.half ^= 1;
        SPEAKER.set(source.checked_sub(BUS_WIDTH).unwrap_or(BUS_WIDTH));
        CAPTURE.set(None);
        unsafe {
            // All callbacks are synchronous on this thread. Buffer storage
            // remains pinned by the owner throughout the bridge lifetime.
            let device = &*self.device.get();
            for i in 0..BUS_WIDTH {
                (&mut *device.samples[i][half].get())[0] = if source == i { 1. } else { 0. };
                *self.stream.buffers[BUS_WIDTH + i].halves[half].cast::<f32>() =
                    if source == 2 * BUS_WIDTH + i { 1. } else { 0. };
            }
            ((*device.callback).switch)(half as i32, 1);
            let capture = CAPTURE.take().unwrap_or([0.; BUS_WIDTH]);
            let mut result = [0.; PROBE_CHANNELS];
            for i in 0..BUS_WIDTH {
                result[i] = *self.stream.buffers[i].halves[half].cast::<f32>();
                result[BUS_WIDTH + i] = (&*device.samples[BUS_WIDTH + i][half].get())[0];
                result[2 * BUS_WIDTH + i] = capture[i];
            }
            Ok(result)
        }
    }
}

fn simulated_device(hz: u32, frames: usize) -> (Rc<[Ptr; 24]>, Rc<UnsafeCell<Device>>) {
    let mut table = Box::new([null_mut(); 24]);
    for (slot, method) in [
        (asio_slot::ADD_REF, reference as Ptr),
        (asio_slot::RELEASE, reference as Ptr),
        (asio_slot::INIT, init as Ptr),
        (asio_slot::GET_BUFFER_SIZE, sizes as Ptr),
        (asio_slot::START, ok as Ptr),
        (asio_slot::STOP, ok as Ptr),
        (asio_slot::GET_CHANNELS, channels as Ptr),
        (asio_slot::GET_LATENCIES, latency as Ptr),
        (asio_slot::CAN_SAMPLE_RATE, can_rate as Ptr),
        (asio_slot::GET_SAMPLE_RATE, rate as Ptr),
        (asio_slot::SET_SAMPLE_RATE, set_rate as Ptr),
        (asio_slot::GET_CHANNEL_INFO, info as Ptr),
        (asio_slot::CREATE_BUFFERS, create as Ptr),
        (asio_slot::DISPOSE_BUFFERS, ok as Ptr),
    ] {
        table[slot] = method
    }
    let table = Rc::new(*table);
    let device = Rc::new(UnsafeCell::new(Device {
        table: table.as_ptr(),
        hz,
        frames,
        latency: [0; 2],
        callback: null_mut(),
        samples: (0..BUS_WIDTH * 2)
            .map(|_| std::array::from_fn(|_| UnsafeCell::new(vec![0.; frames])))
            .collect(),
    }));

    (table, device)
}

unsafe extern "system" fn can_rate(_: Ptr, hz: f64) -> i32 {
    #[cfg(test)]
    RATE_QUERIES.set(RATE_QUERIES.get() + 1);
    if hz == 44100. || hz == 48000. {
        0
    } else {
        ASE_NO_CLOCK
    }
}

unsafe extern "system" fn set_rate(object: Ptr, hz: f64) -> i32 {
    (*object.cast::<Device>()).hz = hz as u32;
    0
}

#[cfg(test)]
fn check_daw_queries(stream: &Standalone) {
    let queries = || (SIZE_QUERIES.take(), RATE_QUERIES.take());
    queries();
    {
        let _guard = GRAPH.lock().unwrap();
        assert_eq!(
            stream.add_realtime_daw_with_retries(true, true, 20, std::time::Duration::ZERO),
            Err(Error::Busy)
        );
        assert_eq!(queries(), (1, multi::RATES.len()));
    }
    let key = stream.add_realtime_daw(true, true).unwrap();
    assert_eq!(queries(), (1, multi::RATES.len()));
    let remote =
        multi::Remote::reserve(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &Profile::empty()).unwrap();
    let caps = remote.capabilities();
    assert!(caps.supports(44100.) && !caps.supports(96000.));
    assert!(caps.accepts(32) && caps.accepts(512) && !caps.accepts(257));
    drop(remote);
    stream.remove_peer(key).unwrap();
    let key = stream.add_realtime_daw(false, false).unwrap();
    assert_eq!(queries(), (0, 0));
    stream.remove_peer(key).unwrap();
}

#[cfg(test)]
fn check_latency_notifications() {
    let profile = Profile::empty();
    let mut probe = Probe::new(profile.clone()).unwrap();
    let stream = probe.stream();
    let daw = stream.add_daw(0).unwrap();
    let secondary = stream.add_peer(0).unwrap();
    let clients = [daw, secondary]
        .map(|key| multi::Remote::open(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &profile).unwrap());

    assert_eq!(probe.notify(asio_message::RESYNC_REQUEST), 1);
    assert_eq!(probe.change_latency([13, 811]), 1);
    assert_eq!(probe.change_latency([743, 0]), 1);
    probe.stream().forward_latency_change();
    for client in &clients {
        assert_eq!(client.take_notices(), 1 << asio_message::LATENCIES_CHANGED);
        assert_eq!(client.latency(), [743, 0]);
    }
    // The timer still owes the clients a resync, but no second latency notice.
    assert!(!probe.stream().poll().unwrap().reset);
    for client in &clients {
        assert_eq!(client.take_notices(), 1 << asio_message::RESYNC_REQUEST);
    }

    // Model an audio callback outlasting the owner's retry budget.
    assert_eq!(probe.change_latency([327, 408]), 1);
    {
        let _busy = GRAPH.lock().unwrap();
        probe.stream().forward_latency_change();
    }
    for client in &clients {
        assert_eq!(client.take_notices(), 0);
    }
    assert!(!probe.stream().poll().unwrap().reset);
    for client in &clients {
        assert_eq!(client.take_notices(), 1 << asio_message::LATENCIES_CHANGED);
        assert_eq!(client.latency(), [327, 408]);
    }
    probe.stream().forward_latency_change();
    assert!(clients.iter().all(|client| client.take_notices() == 0));

    // An early query can fail while the driver finishes its update.
    FAIL_LATENCY_QUERY.set(true);
    assert_eq!(probe.change_latency([0, 29]), 1);
    probe.stream().forward_latency_change();
    assert!(clients.iter().all(|client| client.take_notices() == 0));
    assert_eq!(probe.stream().latency(), Some([327, 408]));
    assert!(!probe.stream().poll().unwrap().reset);
    for client in &clients {
        assert_eq!(client.take_notices(), 1 << asio_message::LATENCIES_CHANGED);
        assert_eq!(client.latency(), [0, 29]);
    }

    // A buffer request wins over a simultaneous stall. Neither client may
    // reopen the old session while the owner prepares the replacement.
    let stalled_at = probe.stream().completed_blocks();
    assert_eq!(probe.change_latency([16, 48]), 1);
    assert!(probe.request_buffer_size(128));
    let (activity, deferred) = probe.stream().poll_for_restart(Some(stalled_at)).unwrap();
    assert_eq!(activity.reset_reason, Some(ResetReason::Buffer));
    let deferred = deferred.unwrap();
    assert!(clients.iter().all(|client| client.take_notices() == 0));
    drop(deferred);
    for client in &clients {
        assert_eq!(client.take_notices(), 1 << asio_message::RESET_REQUEST);
    }
}

#[cfg(test)]
fn check_disconnected_clients() {
    let mut probe = Probe::new(Profile::empty()).unwrap();
    for paused in [false, true] {
        let key = probe.stream().add_peer(0).unwrap();
        let mut client =
            multi::Remote::open(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &Profile::empty()).unwrap();
        if paused {
            client.pause();
        }
        client.simulate_crash();
        probe.silence().unwrap();
        let misses = probe.stream().poll().unwrap().timing.missed;
        assert_eq!(probe.stream().peer_status(key), Some(2));
        probe.silence().unwrap();
        assert_eq!(probe.stream().poll().unwrap().timing.missed, misses);
        let replacement =
            multi::Remote::open(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &Profile::empty()).unwrap();
        assert_eq!(probe.stream().peer_status(key), Some(1));
        drop(replacement);
        probe.stream().remove_peer(key).unwrap();
    }
}

#[cfg(test)]
fn check_peer_routes_after_restart() {
    let mut probe = Probe::new(Profile::empty()).unwrap();
    let stream = probe.stream();
    {
        let _guard = GRAPH.lock().unwrap();
        assert_eq!(stream.add_realtime_peer_routed(true), Err(Error::Busy));
    }
    let primary = stream.add_realtime_daw(false, false).unwrap();
    let input = stream.add_realtime_peer_routed(true).unwrap();
    let output = stream.add_realtime_peer().unwrap();
    assert_eq!(stream.peer_input(primary, None), Err(Error::InvalidConfig));
    assert_eq!(stream.peer_input(input, None), Ok(true));
    assert_eq!(stream.peer_input(output, None), Ok(false));
    assert!(probe.request_buffer_change());
    let (_, held) = probe.stream().poll_for_restart(None).unwrap();
    let mut held = held.unwrap();
    held.release_primary();
    let reopened = probe.reopen(Profile::empty()).unwrap();
    let stream = reopened.stream();
    for (key, to_input) in [(input, true), (output, false)] {
        let restored = stream.add_realtime_peer_routed(held.to_input(key)).unwrap();
        assert_eq!(stream.peer_input(restored, None), Ok(to_input));
    }
}

#[cfg(test)]
fn check_fixed_buffer_without_preference() {
    unsafe extern "system" fn fixed(
        _: Ptr,
        min: *mut i32,
        max: *mut i32,
        preferred: *mut i32,
        step: *mut i32,
    ) -> i32 {
        [*min, *max, *preferred, *step] = [32, 32, 0, 0];
        0
    }

    let (table, device) = simulated_device(48000, 32);
    let mut fixed_table = *table;
    fixed_table[asio_slot::GET_BUFFER_SIZE] = fixed as Ptr;
    // Both the replacement vtable and the device outlive the stream.
    unsafe {
        (*device.get()).table = fixed_table.as_ptr();
        let bridge = Bridge::new(device.get().cast(), Profile::empty(), BUS_WIDTH).unwrap();
        let stream = Standalone::open(bridge, null_mut()).unwrap();
        assert_eq!(stream.frames(), 32);
        ((*(*device.get()).callback).switch)(0, 1);
        assert_eq!(stream.poll().unwrap().blocks, 1);
    }
}

#[cfg(test)]
fn check_network_resets(stream: &Standalone) {
    let addr = "127.0.0.1:0".parse().unwrap();
    stream.secondary(Some(&Profile::empty())).unwrap();
    let mut primary = stream.listen(false, addr, 0., false).unwrap();
    let mut secondary = stream.listen(true, addr, 0., false).unwrap();
    for delay in [25., 25., -10.] {
        stream.reset_network_input(false, delay).unwrap();
        stream.reset_network_input(true, -delay).unwrap();
    }
    primary.finish().unwrap();
    assert!(stream.reset_network_input(false, 0.).is_err());
    stream.reset_network_input(true, 0.).unwrap();
    secondary.finish().unwrap();
    assert!(stream.reset_network_input(true, 0.).is_err());
    stream.stop_net(true);
    stream.secondary(None).unwrap();
}

#[cfg(test)]
fn check_recording_output_count() {
    for (inputs, outputs) in [(8, 2), (0, 1), (2, 12), (64, 0)] {
        let (_table, device) = simulated_device(48000, BLOCK_FRAMES);
        let config = ToolConfig {
            inputs,
            outputs,
            ..Default::default()
        };
        let mut stream = unsafe {
            let bridge = Bridge::new(
                device.get().cast(),
                Profile::disconnected(),
                inputs.max(outputs),
            )
            .unwrap();
            Standalone::prepare(bridge, null_mut(), config).unwrap()
        };
        stream.begin().unwrap();
        stream.test_signal(true, false).unwrap();
        let path =
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
        let job = stream.record(&path);
        if outputs == 0 {
            assert!(job.is_err() && !path.exists(), "recording without HOST OUT");
            continue;
        }
        let mut job = job.unwrap();
        unsafe { ((*(*device.get()).callback).switch)(0, 1) };
        stream.stop_record();
        job.finish().unwrap();
        let data = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let info = u64::from_be_bytes(data[18..26].try_into().unwrap());
        let channels = outputs.min(8);
        assert_eq!(
            ((info >> 41) & 7) as usize + 1,
            channels,
            "IN {inputs} OUT {outputs}"
        );
        // The low 36 bits of STREAMINFO hold the total sample count.
        assert_eq!(info & 0xfffffffff, BLOCK_FRAMES as u64);
        // The fixed-block frame must carry the same channels as STREAMINFO.
        assert_eq!(usize::from(data[45] >> 4) + 1, channels);
        for ch in 0..channels {
            // 42 bytes of FLAC metadata and an 8-byte frame header precede
            // the subframes. Each has one header byte and packed 24-bit PCM.
            let start = 50 + ch * (1 + BLOCK_FRAMES * 3);
            assert_eq!(data[start], 2); // verbatim 24-bit tone
            assert_ne!(&data[start + 4..start + 7], &[0; 3]);
        }
    }
}

#[cfg(test)]
pub(crate) fn check_tool() {
    check_recording_output_count();
    mixer_tests::compare_paths();
    check_fixed_buffer_without_preference();
    check_latency_notifications();
    check_disconnected_clients();
    check_peer_routes_after_restart();
    {
        let mut probe = Probe::new(Profile::empty()).unwrap();
        assert!(!probe.request_buffer_size(16));
        assert!(probe.request_buffer_size(32));
        let mut reopened = probe.reopen(Profile::empty()).unwrap();
        assert_eq!(reopened.stream().frames(), 32);
        reopened.silence().unwrap();
        assert_eq!(reopened.stream().poll().unwrap().blocks, 1);
    }
    let bytes = crate::tests::profile_fixture(0);
    for (inputs, outputs, hz) in [(0, 2, 44100), (2, 0, 44100), (3, 7, 44100), (7, 3, 96000)] {
        let (_table, device) = simulated_device(48000, 256);
        let config = ToolConfig {
            inputs,
            outputs,
            hz,
            frames: 256,
            strict: true,
            allow32: true,
        };
        unsafe {
            let bridge = Bridge::new(
                device.get().cast(),
                Profile::parse(bytes.clone()).unwrap(),
                inputs.max(outputs),
            )
            .unwrap();
            let result = Standalone::prepare(bridge, null_mut(), config);
            if hz == 96000 {
                assert!(matches!(
                    result,
                    Err(Error::Driver(asio_slot::CAN_SAMPLE_RATE, ASE_NO_CLOCK))
                ));
                continue;
            }
            let mut stream = result.unwrap();
            assert_eq!(stream.rate(), 44100.);
            assert_eq!(stream.pcm_bits, 32);
            assert_eq!(stream.buffers.len(), inputs + outputs);
            assert_eq!(stream.poll().unwrap().blocks, 0);
            stream.begin().unwrap();
            stream.test_signal(true, false).unwrap();
            ((*(*device.get()).callback).switch)(0, 1);
            if inputs == 3 && outputs == 7 {
                // The UI can drain a completed block while the graph is busy.
                let _guard = super::GRAPH.lock().unwrap();
                assert_eq!(stream.completed_blocks(), 1);
                let (blocks, rows, _) = stream.take_meter_peaks();
                assert_eq!(blocks, 1);
                assert!(rows[7].0[0] > 0.);
                assert_eq!(stream.take_meter_peaks().1[7].0[0], 0.);
            }
            let first = stream.poll().unwrap();
            assert_eq!(first.blocks, 1);
            if inputs == 3 && outputs == 7 {
                let (tx, rx) = std::sync::mpsc::sync_channel(0);
                let holder = std::thread::spawn(move || {
                    let _graph = super::GRAPH.lock().unwrap();
                    tx.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(20));
                });
                rx.recv().unwrap();
                let start = std::time::Instant::now();
                ((*(*device.get()).callback).switch)(1, 1);
                let wall = start.elapsed().as_micros();
                holder.join().unwrap();
                let timing = stream.poll().unwrap().timing;
                println!("GRAPH contention: wall={wall} us, {timing:?}");
                assert!(timing.graph_wait >= 15_000);
                assert!(timing.processing >= timing.graph_wait);
                assert!(u128::from(timing.processing) <= wall);
                assert!(timing.max_processing >= timing.processing);
                assert_eq!(timing.overruns, first.timing.overruns + 1);
                assert_eq!(
                    (timing.wdm_read, timing.wdm_write, timing.clients),
                    (0, 0, 0)
                );
            }
            if outputs != 0 {
                assert!((&*(&(*device.get()).samples)[BUS_WIDTH][0].get())[1] > 0.);
            }
        }
    }

    let mut profile = Profile::parse(bytes).unwrap();
    profile
        .set(asio_link_core::oas::Route {
            group: 3,
            bank: 1,
            row: 0,
            column: 0,
            level: 256,
        })
        .unwrap();
    check_callback_clock(&profile);
    let mut probe = Probe::new(profile.clone()).unwrap();
    check_daw_queries(probe.stream());
    check_network_resets(probe.stream());
    probe.stream().check_borrowed_delays(&profile);
    let key = probe.stream().add_realtime_peer().unwrap();
    let remote =
        super::multi::Remote::open(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &profile).unwrap();
    probe.measure(64).unwrap();
    let timing = probe.stream().poll().unwrap().timing;
    println!("WDM with silent client: {timing:?}");
    assert_eq!(timing.missed, 1);
    assert!(timing.wdm_read > 0 && timing.wdm_write > 0 && timing.output > 0);
    assert!(timing.max_wdm_read >= timing.wdm_read);
    assert!(timing.max_wdm_write >= timing.wdm_write);
    assert!(timing.clients > 0);
    assert!(
        timing.processing
            >= timing.graph_wait
                + timing.wdm_read
                + timing.clients
                + timing.wdm_write
                + timing.output
    );
    drop(remote);
    probe.stream().remove_peer(key).unwrap();
    probe.silence().unwrap();
    let next = probe.stream().poll().unwrap().timing;
    assert!(next.max_wdm_read >= timing.max_wdm_read);
    assert!(next.max_wdm_write >= timing.max_wdm_write);
    assert_eq!(next.clients, 0);
    assert_eq!(next.max_clients, timing.clients);

    // Keep callbacks and the opposite direction healthy throughout the fault.
    profile
        .set(asio_link_core::oas::Route {
            group: 2,
            bank: 0,
            row: 0,
            column: 0,
            level: 256,
        })
        .unwrap();
    probe.update(profile.clone()).unwrap();
    for direction in [0, 1] {
        FAILED_TRANSFER.set(Some(direction));
        for _ in 1..96_000 / BLOCK_FRAMES {
            probe.silence().unwrap();
        }
        let before = probe.stream().poll_for_restart(None).unwrap().0;
        assert!(!before.reset && !before.wdm_recovery.unwrap().reconnecting);
        probe.silence().unwrap();
        let (activity, deferred) = probe.stream().poll_for_restart(None).unwrap();
        assert_eq!(activity.reset_reason, None);
        assert!(deferred.is_none() && activity.wdm_recovery.unwrap().offline);
        FAILED_TRANSFER.set(None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let report = probe.stream().poll().unwrap();
            assert!(!report.reset && report.wdm_recovery.unwrap().reconnecting);
            if !report.wdm_recovery.unwrap().offline {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        WDM_FORMAT_CHANGE.set(true);
        assert_eq!(probe.measure(32).unwrap()[0], 1.);
        assert!(probe.measure(64).unwrap()[64] > 0.99);
        let after = probe.stream().poll().unwrap();
        let status = after.wdm_recovery.unwrap();
        assert!(!after.reset && !status.reconnecting);
        assert_eq!(status.recovered, u64::from(direction) + 1);
        assert_eq!(after.blocks, activity.blocks + 2);
    }

    // A real ASIO buffer change still wins during WDM recovery. Only the
    // reopen recipe may move to the replacement stream, never the old worker.
    TRANSFER_PENDING.set(true);
    probe.silence().unwrap();
    // DAW negotiation can run before the service timer observes the outage.
    let before_detection = probe.stream().wdm_restart().unwrap();
    assert!(before_detection.was_online);
    for _ in 1..96_000 / BLOCK_FRAMES {
        probe.silence().unwrap();
    }
    let report = probe.stream().poll_for_restart(None).unwrap().0;
    assert!(report.wdm_recovery.unwrap().offline && !report.reset);
    assert!(probe.request_buffer_size(64));
    let report = probe.stream().poll_for_restart(None).unwrap().0;
    assert_eq!(report.reset_reason, Some(ResetReason::Buffer));
    let interrupted = probe.stream().wdm_restart().unwrap();
    assert!(!interrupted.was_online);
    drop(probe);
    TRANSFER_PENDING.set(false);
    check_replacement_format(profile.clone(), interrupted, false);
    check_replacement_format(profile.clone(), before_detection.clone(), true);
    check_replacement_format(profile, before_detection, false);
}

#[cfg(test)]
fn check_replacement_format(profile: Profile, restart: vad::WdmRestart, fail_start: bool) {
    let expect_recovery = !restart.was_online || fail_start;
    let (_table, device) = simulated_device(44100, 64);
    let config = ToolConfig {
        inputs: BUS_WIDTH,
        outputs: BUS_WIDTH,
        ..Default::default()
    };
    // The device, its callback buffers and vtable outlive the stream.
    unsafe {
        let bridge = Bridge::new(device.get().cast(), profile, BUS_WIDTH).unwrap();
        let mut stream = Standalone::prepare_restart(bridge, null_mut(), config, restart).unwrap();
        assert_eq!(stream.rate(), 44100.);
        assert_eq!(stream.frames(), 64);
        assert_eq!(stream.poll().unwrap().wdm_recovery.unwrap().attempts, 0);
        TRANSFER_PENDING.set(fail_start);
        stream.begin().unwrap();
        TRANSFER_PENDING.set(false);
        let callback = (*device.get()).callback;
        let initial = stream.poll().unwrap().wdm_recovery.unwrap();
        assert_eq!(initial.offline, expect_recovery);
        assert_eq!(initial.last_error, fail_start.then_some(vad::Fault::Busy));
        if expect_recovery {
            ((*callback).switch)(0, 1);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while stream.poll().unwrap().wdm_recovery.unwrap().offline {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        SPEAKER.set(0);
        ((*callback).switch)(i32::from(expect_recovery), 1);
        SPEAKER.set(BUS_WIDTH);
        let report = stream.poll().unwrap();
        assert!(!report.reset && report.wdm.unwrap().mismatched_hz[0].is_none());
        assert_eq!(
            report.wdm_recovery.unwrap().recovered,
            u64::from(expect_recovery)
        );
        assert_eq!(report.peaks[2].0[0], 1.);
        assert!(stream.wdm_restart().unwrap().was_online);
    }
}

#[cfg(test)]
fn check_callback_clock(profile: &Profile) {
    let probe = Probe::new(profile.clone()).unwrap();
    let key = probe.stream().add_peer(0).unwrap();
    let mut remote =
        super::multi::Remote::open(key, BUS_WIDTH, BLOCK_FRAMES, 48000., profile).unwrap();
    let callbacks = unsafe { (*probe.device.get()).callback };
    let mut block = |info: Option<(u32, u64, u64)>| {
        WDM_STAMP.set(None);
        unsafe {
            if let Some((flags, ns, position)) = info {
                let mut time = [0u64; 20];
                time[3] = ns.rotate_left(32);
                time[4] = position.rotate_left(32);
                time[6] = flags as u64;
                let time_ptr = time.as_mut_ptr().cast();
                assert_eq!(((*callbacks).time)(time_ptr, 0, 1), time_ptr);
            } else {
                ((*callbacks).switch)(1, 1);
            }
        }
        let mut received = None;
        assert!(remote
            .process(|b, _, _| received = Some((b.timestamp, b.position)))
            .unwrap());
        let (ns, position) = received.unwrap();
        assert_eq!(WDM_STAMP.take(), Some(ns));
        (ns, position, probe.stream().poll().unwrap().reset_reason)
    };
    let initial = block(Some((0, u64::MAX, u64::MAX)));
    assert_eq!((initial.1, initial.2), (0, None));
    assert_ne!(initial.0, u64::MAX);
    let start = 12_000_000_000;
    let position = (1u64 << 32) + 123;
    assert_eq!(block(Some((3, start, position))), (start, position, None));
    let invalid = block(Some((4, 0, u64::MAX)));
    assert_eq!(invalid.2, None);
    assert_eq!(invalid.1, position + 256);
    assert!(invalid.0 >= start);
    let plain = block(None);
    assert_eq!((plain.1, plain.2), (position + 512, None));
    assert!(plain.0 >= invalid.0);
    let position_only = block(Some((2, u64::MAX, u64::MAX - 127)));
    assert_eq!((position_only.1, position_only.2), (u64::MAX - 127, None));
    assert_eq!(
        block(Some((1, start + 100_000_000, 42))),
        (start + 100_000_000, 128, None)
    );
    assert_eq!(block(None).2, None);
    assert_eq!(
        block(Some((1, start - 2_000_000_000, 0))).2,
        Some(ResetReason::Clock)
    );
    drop(remote);
    let mut restarted = probe.reopen(profile.clone()).unwrap();
    assert!(restarted.measure(64).unwrap()[64] > 0.99);
    assert!(!restarted.stream().poll().unwrap().reset);
}
