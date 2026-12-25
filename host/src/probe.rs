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
const F: usize = 256;
const MIN_FRAMES: usize = 32;
const N: usize = 32;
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
unsafe extern "system" fn channels(_: Ptr, i: *mut i32, o: *mut i32) -> i32 {
    *i = N as i32;
    *o = N as i32;
    0
}
unsafe extern "system" fn latency(p: Ptr, i: *mut i32, o: *mut i32) -> i32 {
    [*i, *o] = (*p.cast::<Device>()).latency;
    0
}
unsafe extern "system" fn rate(p: Ptr, r: *mut f64) -> i32 {
    *r = (*p.cast::<Device>()).hz as f64;
    0
}
unsafe extern "system" fn info(_: Ptr, i: *mut Info) -> i32 {
    (*i).kind = 19;
    0
}
unsafe extern "system" fn create(p: Ptr, b: *mut Buffer, n: i32, f: i32, c: *mut Callbacks) -> i32 {
    if !(1..=64).contains(&n) || f != (*p.cast::<Device>()).frames as i32 {
        return -998;
    }
    let d = &mut *p.cast::<Device>();
    d.callback = c;
    for desc in std::slice::from_raw_parts_mut(b, n as usize) {
        let index = desc.index as usize + if desc.input == 1 { 0 } else { N };
        desc.halves = d.samples[index]
            .each_ref()
            .map(|v| (*v.get()).as_mut_ptr().cast());
    }
    0
}
unsafe extern "system" fn init(_: Ptr, _: Ptr) -> i32 {
    1
}
unsafe extern "system" fn sizes(
    p: Ptr,
    min: *mut i32,
    max: *mut i32,
    preferred: *mut i32,
    step: *mut i32,
) -> i32 {
    #[cfg(test)]
    SIZE_QUERIES.set(SIZE_QUERIES.get() + 1);
    *min = MIN_FRAMES as i32;
    *max = 1024;
    *preferred = (*p.cast::<Device>()).frames as i32;
    *step = -1;
    0
}
thread_local! {
    #[cfg(test)]
    static SIZE_QUERIES: Cell<usize> = const { Cell::new(0) };
    #[cfg(test)]
    static RATE_QUERIES: Cell<usize> = const { Cell::new(0) };
    #[cfg(test)]
    static WDM_STAMP: Cell<Option<u64>> = const { Cell::new(None) };
    #[cfg(test)]
    static FAILED_TRANSFER: Cell<Option<u8>> = const { Cell::new(None) };
    static INPUT:Cell<Option<[i16;F]>>=const{Cell::new(None)};
    static PAUSED:Cell<bool>=const{Cell::new(false)};
    static SPEAKER:Cell<usize>=const{Cell::new(N)};
    static CAPTURE:Cell<Option<[f32;N]>>=const{Cell::new(None)};
}
// Model the kernel's returned byte counts, including status-only queries.
struct MemoryPort(u32, usize);
impl vad::Port for MemoryPort {
    fn invoke(
        &mut self,
        code: u32,
        b: &mut [u8],
        _output: bool,
    ) -> std::result::Result<usize, vad::Fault> {
        match code {
            vad::ATTACH => return Ok(12),
            vad::START | vad::STOP | vad::DETACH => return Ok(0),
            vad::TRANSFER if b.len() == HEADER + N * self.1 * 4 => (),
            _ => return Err(vad::Fault::Packet),
        }
        #[cfg(test)]
        WDM_STAMP.set(Some(u64::from_le_bytes(b[20..28].try_into().unwrap())));
        #[cfg(test)]
        if FAILED_TRANSFER.get() == Some(b[16]) {
            b[0x1c8..0x1cc].copy_from_slice(&1u32.to_le_bytes());
        }
        let offset = |ch: usize| HEADER + ch / 2 * self.1 * 8 + ch % 2 * 2;
        // ASIOVADPRO returns stream status and both format tables on writes too.
        for i in 0..16 {
            b[0x188 + 4 * i..0x18c + 4 * i].copy_from_slice(&1u32.to_le_bytes());
            for (base, active) in [(0x24c, 0x48c), (0x36c, 0x4cc)] {
                b[active + i * 4] = 1;
                let start = base + i * 18;
                b[start..start + 18].copy_from_slice(&[
                    1, 0, 2, 0, 128, 187, 0, 0, 0, 238, 2, 0, 4, 0, 16, 0, 0, 0,
                ]);
                b[start + 4..start + 8].copy_from_slice(&self.0.to_le_bytes());
                b[start + 8..start + 12].copy_from_slice(&(self.0 * 4).to_le_bytes());
            }
        }
        if matches!(b[16], 0 | 2) {
            if PAUSED.get() {
                b[0x188..0x18c].copy_from_slice(&5u32.to_le_bytes());
            }
            if let Some(data) = INPUT.take() {
                for (i, sample) in data.into_iter().take(self.1).enumerate() {
                    let at = HEADER + i * 4;
                    b[at..at + 2].copy_from_slice(&sample.to_le_bytes());
                }
            }
            let ch = SPEAKER.get();
            if ch < N && b[16] == 0 {
                b[offset(ch)..offset(ch) + 2].copy_from_slice(&32767i16.to_le_bytes())
            }
        } else {
            CAPTURE.set(Some(std::array::from_fn(|i| {
                let p = offset(i);
                i16::from_le_bytes([b[p], b[p + 1]]) as f32 / 32767.
            })));
        }
        Ok(if b[16] == 0 { b.len() } else { HEADER })
    }
}

#[test]
fn short_wdm_block_stays_in_first_stereo_pair() {
    for frames in [32, 64, 128, 256, 512] {
        let mut port = MemoryPort(48000, frames);
        let mut packet = vec![0; HEADER + N * frames * 4];
        INPUT.set(Some([1234; F]));
        vad::Port::invoke(&mut port, vad::TRANSFER, &mut packet, false).unwrap();
        let (signal, silence) = packet[HEADER..].split_at(frames.min(F) * 4);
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
        Self::configured(profile, 48000, F)
    }
    pub(crate) fn configured(profile: Profile, hz: u32, frames: usize) -> Result<Self> {
        if !(8000..=384000).contains(&hz) {
            return Err(Error::InvalidConfig);
        }
        let (table, device) = simulated_device(hz, frames);
        unsafe {
            let mut bridge = Bridge::new(device.get().cast(), profile, N)?;
            bridge.bind_link(
                LegacyDeviceLayout::SixteenStereo,
                vad::Link::attach(Box::new(MemoryPort(hz, frames))).map_err(|_| Error::Init)?,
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
    pub fn update(&self, p: Profile) -> Result<()> {
        self.stream.update(p)
    }
    pub fn change_latency(&mut self, values: [i32; 2]) -> i32 {
        unsafe { (*self.device.get()).latency = values }
        self.notify(6)
    }
    pub fn notify(&mut self, selector: i32) -> i32 {
        unsafe {
            let cb = (*self.device.get()).callback;
            ((*cb).message)(selector, 0, null_mut(), null_mut())
        }
    }
    /// Simulate a device requesting a reset, without restarting anything.
    pub fn request_reset(&mut self) -> bool {
        unsafe {
            let cb = (*self.device.get()).callback;
            ((*cb).message)(3, 0, null_mut(), null_mut()) == 1
        }
    }
    pub fn reopen(self, profile: Profile) -> Result<Self> {
        let (hz, frames) = self.next;
        drop(self);
        Self::configured(profile, hz, frames)
    }
    pub fn request_rate(&mut self, hz: u32) {
        self.next.0 = hz;
        unsafe {
            let cb = (*self.device.get()).callback;
            ((*cb).rate)(hz as f64);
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
        unsafe {
            let cb = (*self.device.get()).callback;
            ((*cb).message)(4, frames as i32, null_mut(), null_mut()) == 1
        }
    }
    /// One block on the first stereo device, left channel. None models SYS state 0.
    pub fn wdm_block(&mut self, pcm: Option<[i16; 256]>) -> Result<[f32; 96]> {
        PAUSED.set(pcm.is_none());
        INPUT.set(pcm);
        let r = self.block(96);
        INPUT.set(None);
        PAUSED.set(false);
        r
    }
    pub fn silence(&mut self) -> Result<[f32; 96]> {
        self.block(96)
    }
    /// Sources are ASIO inputs, WDM speakers, DAW returns, in groups of 32.
    /// Returned samples are host inputs, driver outputs, WDM captures.
    pub fn measure(&mut self, source: usize) -> Result<[f32; 96]> {
        if source >= 96 {
            return Err(Error::InvalidConfig);
        }
        self.block(source)
    }
    fn block(&mut self, source: usize) -> Result<[f32; 96]> {
        let h = self.half;
        self.half ^= 1;
        SPEAKER.set(source.checked_sub(N).unwrap_or(N));
        CAPTURE.set(None);
        unsafe {
            // All callbacks are synchronous on this thread. Buffer storage
            // remains pinned by the owner throughout the bridge lifetime.
            let device = &*self.device.get();
            for i in 0..N {
                (&mut *device.samples[i][h].get())[0] = if source == i { 1. } else { 0. };
                *self.stream.buffers[N + i].halves[h].cast::<f32>() =
                    if source == 2 * N + i { 1. } else { 0. };
            }
            ((*device.callback).switch)(h as i32, 1);
            let capture = CAPTURE.take().unwrap_or([0.; N]);
            let mut result = [0.; 96];
            for i in 0..N {
                result[i] = *self.stream.buffers[i].halves[h].cast::<f32>();
                result[N + i] = (&*device.samples[N + i][h].get())[0];
                result[2 * N + i] = capture[i];
            }
            Ok(result)
        }
    }
}

fn simulated_device(hz: u32, frames: usize) -> (Rc<[Ptr; 24]>, Rc<UnsafeCell<Device>>) {
    let mut table = Box::new([null_mut(); 24]);
    for (i, p) in [
        (1, reference as Ptr),
        (2, reference as Ptr),
        (3, init as Ptr),
        (11, sizes as Ptr),
        (7, ok as Ptr),
        (8, ok as Ptr),
        (9, channels as Ptr),
        (10, latency as Ptr),
        (12, can_rate as Ptr),
        (13, rate as Ptr),
        (14, set_rate as Ptr),
        (18, info as Ptr),
        (19, create as Ptr),
        (20, ok as Ptr),
    ] {
        table[i] = p
    }
    let table = Rc::new(*table);
    let device = Rc::new(UnsafeCell::new(Device {
        table: table.as_ptr(),
        hz,
        frames,
        latency: [0; 2],
        callback: null_mut(),
        samples: (0..N * 2)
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
        -995
    }
}
unsafe extern "system" fn set_rate(p: Ptr, hz: f64) -> i32 {
    (*p.cast::<Device>()).hz = hz as u32;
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
    let remote = multi::Remote::reserve(key, N, F, 48000., &Profile::empty()).unwrap();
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
fn check_disconnected_clients() {
    let mut probe = Probe::new(Profile::empty()).unwrap();
    for paused in [false, true] {
        let key = probe.stream().add_peer(0).unwrap();
        let mut client = multi::Remote::open(key, N, F, 48000., &Profile::empty()).unwrap();
        if paused {
            client.pause();
        }
        client.simulate_crash();
        probe.silence().unwrap();
        let misses = probe.stream().poll().unwrap().timing.missed;
        assert_eq!(probe.stream().peer_status(key), Some(2));
        probe.silence().unwrap();
        assert_eq!(probe.stream().poll().unwrap().timing.missed, misses);
        let replacement = multi::Remote::open(key, N, F, 48000., &Profile::empty()).unwrap();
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
    fixed_table[11] = fixed as Ptr;
    // Both the replacement vtable and the device outlive the stream.
    unsafe {
        (*device.get()).table = fixed_table.as_ptr();
        let bridge = Bridge::new(device.get().cast(), Profile::empty(), N).unwrap();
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
        let (_table, device) = simulated_device(48000, F);
        let cfg = ToolConfig {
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
            Standalone::prepare(bridge, null_mut(), cfg).unwrap()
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
        assert_eq!(info & 0xfffffffff, F as u64);
        // The fixed-block frame must carry the same channels as STREAMINFO.
        assert_eq!(usize::from(data[45] >> 4) + 1, channels);
        for ch in 0..channels {
            let start = 50 + ch * (1 + F * 3);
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
        let (_table, d) = simulated_device(48000, 256);
        let cfg = ToolConfig {
            inputs,
            outputs,
            hz,
            frames: 256,
            strict: true,
            allow32: true,
        };
        unsafe {
            let bridge = Bridge::new(
                d.get().cast(),
                Profile::parse(bytes.clone()).unwrap(),
                inputs.max(outputs),
            )
            .unwrap();
            let result = Standalone::prepare(bridge, null_mut(), cfg);
            if hz == 96000 {
                assert!(matches!(result, Err(Error::Driver(12, -995))));
                continue;
            }
            let mut stream = result.unwrap();
            assert_eq!(stream.rate(), 44100.);
            assert_eq!(stream.pcm_bits, 32);
            assert_eq!(stream.buffers.len(), inputs + outputs);
            assert_eq!(stream.poll().unwrap().blocks, 0);
            stream.begin().unwrap();
            stream.test_signal(true, false).unwrap();
            ((*(*d.get()).callback).switch)(0, 1);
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
                ((*(*d.get()).callback).switch)(1, 1);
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
                assert!((&*(&(*d.get()).samples)[N][0].get())[1] > 0.);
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
    let remote = super::multi::Remote::open(key, N, F, 48000., &profile).unwrap();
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
    let copy = || profile.clone();
    probe.update(copy()).unwrap();
    for direction in [0, 1] {
        FAILED_TRANSFER.set(Some(direction));
        for _ in 1..96_000 / F {
            probe.silence().unwrap();
        }
        assert!(!probe.stream().poll_for_restart(None).unwrap().0.reset);
        probe.silence().unwrap();
        let activity = probe.stream().poll_for_restart(None).unwrap().0;
        assert_eq!(activity.reset_reason, Some(ResetReason::Wdm));
        FAILED_TRANSFER.set(None);
        probe = probe.reopen(copy()).unwrap();
        assert_eq!(probe.measure(32).unwrap()[0], 1.);
        assert!(probe.measure(64).unwrap()[64] > 0.99);
        assert!(!probe.stream().poll().unwrap().reset);
    }
}

#[cfg(test)]
fn check_callback_clock(profile: &Profile) {
    let probe = Probe::new(profile.clone()).unwrap();
    let key = probe.stream().add_peer(0).unwrap();
    let mut remote = super::multi::Remote::open(key, N, F, 48000., profile).unwrap();
    let cb = unsafe { (*probe.device.get()).callback };
    let mut block = |info: Option<(u32, u64, u64)>| {
        WDM_STAMP.set(None);
        unsafe {
            if let Some((flags, ns, pos)) = info {
                let mut time = [0u64; 20];
                time[3] = ns.rotate_left(32);
                time[4] = pos.rotate_left(32);
                time[6] = flags as u64;
                let ptr = time.as_mut_ptr().cast();
                assert_eq!(((*cb).time)(ptr, 0, 1), ptr);
            } else {
                ((*cb).switch)(1, 1);
            }
        }
        let mut received = None;
        assert!(remote
            .process(|b, _, _| received = Some((b.timestamp, b.position)))
            .unwrap());
        let (ns, pos) = received.unwrap();
        assert_eq!(WDM_STAMP.take(), Some(ns));
        (ns, pos, probe.stream().poll().unwrap().reset_reason)
    };
    let initial = block(Some((0, u64::MAX, u64::MAX)));
    assert_eq!((initial.1, initial.2), (0, None));
    assert_ne!(initial.0, u64::MAX);
    let start = 12_000_000_000;
    let pos = (1u64 << 32) + 123;
    assert_eq!(block(Some((3, start, pos))), (start, pos, None));
    let invalid = block(Some((4, 0, u64::MAX)));
    assert_eq!(invalid.2, None);
    assert_eq!(invalid.1, pos + 256);
    assert!(invalid.0 >= start);
    let plain = block(None);
    assert_eq!((plain.1, plain.2), (pos + 512, None));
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
