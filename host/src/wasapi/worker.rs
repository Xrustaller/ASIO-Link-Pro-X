use super::{io, queue::Queue, Access, Endpoint, PortStatus};
use crate::media::resample::Bank;
mod reserve;
use reserve::Reserve;
#[cfg(test)]
pub(super) mod tests;
use std::{
    sync::{
        atomic::{
            AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

struct Shared {
    rate: u32,
    queue: Queue,
    ready: OnceLock<()>,
    stop: AtomicBool,
    // Zero while offline. Each successful open gets a new identity, even
    // when the endpoint, channel count and sample rate have not changed.
    session: AtomicU32,
    channels: AtomicUsize,
    device_rate: AtomicU32,
    latency_ms: AtomicU32,
    // Shared only by the endpoint thread and the on-demand diagnostics UI.
    failure: Mutex<Option<String>>,
}

impl Shared {
    fn set_online(&self, online: bool) {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = if online {
            loop {
                let id = NEXT.fetch_add(1, Relaxed);
                if id != 0 {
                    break id;
                }
            }
        } else {
            0
        };
        self.session.store(id, Release);
    }
}

pub(super) struct Port {
    pub id: String,
    pub access: Access,
    peaks: [AtomicU64; 2],
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for Port {
    fn drop(&mut self) {
        self.shared.stop.store(true, Release);
        self.activate();
        if let Some(worker) = &self.worker {
            // Interrupt a reconnect delay. Don't join over a blocking COM call.
            // The thread owns its buffers and never references the graph.
            worker.thread().unpark();
        }
    }
}

impl Port {
    fn new(endpoint: &Endpoint, access: Access, rate: u32, frames: usize) -> Self {
        Self {
            id: endpoint.id.clone(),
            access,
            peaks: Default::default(),
            shared: Arc::new(Shared {
                rate,
                queue: Queue::new(rate, frames),
                ready: OnceLock::new(),
                stop: AtomicBool::new(false),
                session: AtomicU32::new(0),
                channels: AtomicUsize::new(endpoint.channels),
                device_rate: AtomicU32::new(endpoint.rate),
                latency_ms: AtomicU32::new(0),
                failure: Mutex::new(None),
            }),
            worker: None,
        }
    }

    pub fn activate(&self) {
        let _ = self.shared.ready.set(());
    }

    pub fn connect(
        endpoint: &Endpoint,
        access: Access,
        rate: u32,
        frames: usize,
    ) -> Result<Arc<Self>, String> {
        let mut port = Self::new(endpoint, access, rate, frames);
        let input = access == Access::Capture;
        let id = port.id.clone();
        let shared = Arc::clone(&port.shared);
        let name = if input { "wasapi-in" } else { "wasapi-out" };
        let worker = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                // Preparing a graph can fail. Don't take an endpoint away from
                // another application until the new graph has been committed.
                shared.ready.wait();
                while !shared.stop.load(Acquire) {
                    let result = run_session(&shared, input, |stream| {
                        io::run(&id, access, &shared.stop, stream)
                    });
                    if shared.stop.load(Acquire) {
                        break;
                    }
                    if let Ok(mut failure) = shared.failure.lock() {
                        *failure = result.err();
                    }
                    thread::park_timeout(Duration::from_secs(1));
                }
            })
            .map_err(|e| e.to_string())?;
        port.worker = Some(worker);
        Ok(Arc::new(port))
    }

    pub fn session(&self) -> u32 {
        self.shared.session.load(Acquire)
    }

    pub fn receive(&self, lane: &mut [f64], peaks: &mut [f32; 2]) -> u32 {
        let shared = &self.shared;
        let f = lane.len() / 2;
        let mut peak = *peaks;
        let session = self.session();
        if session != 0
            && shared.queue.pop(f, |i, [l, r]| {
                lane[i] = f64::from(l);
                lane[f + i] = f64::from(r);
                include(&mut peak, l, r);
            })
        {
            *peaks = peak;
        } else {
            lane.fill(0.);
        }
        session
    }

    pub fn send(&self, lane: &[f64], peaks: &mut [f32; 2]) -> u32 {
        let shared = &self.shared;
        // Reserve the writer generation before reading the session flags.
        // A reconnect cannot accept samples prepared for an older session.
        let start = shared.queue.writer();
        let session = self.session();
        if session == 0 {
            return 0;
        }
        let stereo = shared.channels.load(Relaxed) == 2;
        let f = lane.len() / 2;
        let mut peak = *peaks;
        if shared.queue.push_at(start, f, |i| {
            let l = finite(lane[i] as f32);
            let r = if stereo {
                finite(lane[f + i] as f32)
            } else {
                0.
            };
            include(&mut peak, l, r);
            [l, r]
        }) {
            *peaks = peak;
        }
        session
    }

    pub fn failure(&self) -> Option<String> {
        self.shared.failure.lock().ok()?.clone()
    }

    // Each peak and its originating session share one atomic word. Even a
    // callback finishing after a reconnect cannot label old audio as new.
    // As in meter_feed, only the display drains the single producer's peaks.
    pub fn publish(&self, session: u32, peaks: [f32; 2]) {
        for (slot, peak) in self.peaks.iter().zip(peaks) {
            if peak == 0. {
                continue;
            }
            let held = slot.load(Relaxed);
            if (held >> 32) as u32 != session || peak.to_bits() > held as u32 {
                slot.store(
                    (u64::from(session) << 32) | u64::from(peak.to_bits()),
                    Relaxed,
                );
            }
        }
    }

    #[cfg(test)]
    pub fn take_status(&self) -> PortStatus {
        self.take_reading().1
    }

    pub fn take_reading(&self) -> (u32, PortStatus) {
        let words = self.peaks.each_ref().map(|p| p.swap(0, Relaxed));
        let session = self.session();
        let s = &self.shared;
        let online = session != 0;
        let status = PortStatus {
            online,
            rate: s.device_rate.load(Relaxed),
            channels: s.channels.load(Relaxed),
            latency_ms: if online {
                s.latency_ms.load(Relaxed)
            } else {
                0
            },
            drops: s.queue.drops.load(Relaxed),
            peaks: words.map(|word| {
                if online && (word >> 32) as u32 == session {
                    f32::from_bits(word as u32)
                } else {
                    0.
                }
            }),
        };
        // Never attach a partly read format to a different stream.
        if self.session() != session {
            return (0, PortStatus::default());
        }
        (session, status)
    }
}

// Isolate a Rust worker failure to one endpoint. Dropping the stream
// marks it offline before the reconnect delay. No graph lock or ASIO reset.
fn run_session(
    shared: &Shared,
    input: bool,
    run: impl FnOnce(&mut Stream<'_>) -> Result<(), String>,
) -> Result<(), String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut stream = Stream::new(shared, input);
        run(&mut stream)
    }))
    .unwrap_or_else(|_| Err("Windows audio worker stopped unexpectedly".into()))
}

// Queue samples are finite and peaks start at zero. An ordered comparison
// lets the compiler reduce both peaks in the copy loop.
fn include(peak: &mut [f32; 2], l: f32, r: f32) {
    if l.abs() > peak[0] {
        peak[0] = l.abs();
    }
    if r.abs() > peak[1] {
        peak[1] = r.abs();
    }
}

fn finite(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.
    }
}

// The converter and its C++ state never leave the endpoint thread.
struct Stream<'a> {
    shared: &'a Shared,
    input: bool,
    channels: usize,
    rate: u32,
    device_latency_ms: u32,
    bank: Option<Bank>,
    source: Vec<f64>,
    converted: Vec<f64>,
    offset: usize,
    error: f64,
    reserve: Reserve,
    cold: bool,
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        self.shared.set_online(false);
    }
}

impl<'a> Stream<'a> {
    fn new(shared: &'a Shared, input: bool) -> Self {
        Self {
            shared,
            input,
            channels: 0,
            rate: 0,
            device_latency_ms: 0,
            bank: None,
            source: Vec::new(),
            converted: Vec::new(),
            offset: 0,
            error: 0.,
            reserve: Reserve::default(),
            cold: true,
        }
    }

    fn convert(&mut self) -> Result<(), String> {
        self.offset = 0;
        self.bank
            .as_mut()
            .ok_or("Windows audio not initialized")?
            .process_planar(&self.source, &mut self.converted, self.channels)
            .map_err(|e| e.to_string())
    }

    fn publish_latency(&self) {
        let s = self.shared;
        let reserve = (s.queue.target() as u64 * 1000).div_ceil(s.rate as u64);
        let filter = self.bank.as_ref().map_or(0, |b| b.delay_ms);
        let ms = self
            .device_latency_ms
            .saturating_add(filter)
            .saturating_add(reserve as u32);
        s.latency_ms.store(ms, Relaxed);
    }

    fn clear_filter(&mut self) -> Result<(), String> {
        self.source.clear();
        self.converted.clear();
        self.offset = 0;
        self.error = 0.;
        self.cold = true;
        self.bank
            .as_mut()
            .ok_or("Windows audio not initialized")?
            .clear()
            .map_err(|e| e.to_string())
    }

    fn observe_packet(&mut self, frames: usize) -> Result<usize, String> {
        let q = &self.shared.queue;
        let hz = self.shared.rate as usize;
        let n = (frames * hz).div_ceil(self.rate as usize);
        if n > q.capacity() {
            return Err("WASAPI packet exceeds the audio buffer".into());
        }
        let starved = q.take_starvation();
        // A stall can trim old audio here or replace the queue on overflow.
        // In either case the old converter tail is no longer valid.
        if !self.input {
            q.trim_render(n);
        }
        let replaced = !self.input && !self.cold && !q.primed();
        if (starved || replaced) && !self.source.is_empty() {
            self.clear_filter()?;
        }
        if self.reserve.observe(q, hz, n, starved) {
            self.publish_latency();
        }
        Ok(n)
    }

    fn tune(&mut self, frames: usize) -> Result<(), String> {
        let q = &self.shared.queue;
        if !q.primed() {
            self.error = 0.;
            return Ok(());
        }
        // Sample queue depth on the full side of each device transfer. Smooth
        // packet jitter over half a second. Reducing the destination rate puts
        // fewer frames into a capture queue or pulls more from a render queue.
        let skew = (q.fill() as f64 - q.target() as f64) / self.shared.rate as f64;
        let weight = (2. * frames as f64 / self.rate as f64).min(1.);
        self.error += weight * (skew - self.error);
        let nominal = if self.input {
            self.shared.rate
        } else {
            self.rate
        };
        let correction = (self.error * 0.5).clamp(-0.002, 0.002);
        self.bank
            .as_mut()
            .ok_or("Windows audio not initialized")?
            .tune(nominal as f64 * (1. - correction))
            .map_err(|e| e.to_string())
    }
}

impl io::Stream for Stream<'_> {
    fn opened(&mut self, rate: u32, channels: usize, latency_ms: u32) -> Result<(), String> {
        let s = self.shared;
        s.set_online(false);
        if !(1..=2).contains(&channels) {
            return Err("Invalid Windows channel count".into());
        }
        let (from, to) = if self.input {
            (rate, s.rate)
        } else {
            (s.rate, rate)
        };
        let bank = Bank::with_channels(from, to, 24, 1024, true, true, channels)
            .map_err(|e| e.to_string())?;
        self.source.clear();
        self.converted.clear();
        self.source.reserve((from as usize / 10 + 1024) * channels);
        self.converted.reserve((to as usize / 10 + 1024) * channels);
        self.channels = channels;
        self.rate = rate;
        self.device_latency_ms = latency_ms;
        self.offset = 0;
        self.error = 0.;
        self.cold = true;
        self.reserve = Reserve::default();
        self.bank = Some(bank);
        s.queue.reset();
        s.channels.store(channels, Relaxed);
        s.device_rate.store(rate, Relaxed);
        self.publish_latency();
        if let Ok(mut failure) = s.failure.lock() {
            *failure = None;
        }
        s.set_online(true);
        Ok(())
    }

    fn discontinuity(&mut self) -> Result<(), String> {
        // Drop queued samples and converter history together. Keep the WASAPI
        // session and all other slots running.
        self.shared.queue.drops.fetch_add(1, Relaxed);
        self.shared.queue.discard();
        self.clear_filter()
    }

    fn capture(&mut self, data: &[f32]) -> Result<(), String> {
        let c = self.channels;
        if c == 0 || !data.len().is_multiple_of(c) {
            return Err("Invalid Windows capture buffer".into());
        }
        let frames = data.len() / c;
        if frames == 0 {
            return Ok(());
        }
        self.observe_packet(frames)?;
        self.source.resize(frames * c, 0.);
        for (i, frame) in data.chunks_exact(c).enumerate() {
            self.source[i] = f64::from(finite(frame[0]));
            if c == 2 {
                self.source[frames + i] = f64::from(finite(frame[1]));
            }
        }
        self.convert()?;
        let n = self.converted.len() / c;
        if n > self.shared.queue.capacity() {
            return Err("WASAPI capture packet exceeds the audio buffer".into());
        }
        self.shared.queue.push(n, |i| {
            let l = finite(self.converted[i] as f32);
            let r = if c == 2 {
                finite(self.converted[n + i] as f32)
            } else {
                0.
            };
            [l, r]
        });
        self.tune(frames)
    }

    fn render(&mut self, data: &mut [f32]) -> Result<(), String> {
        let c = self.channels;
        if c == 0 || !data.len().is_multiple_of(c) {
            return Err("Invalid Windows render buffer".into());
        }
        let frames = data.len() / c;
        if frames == 0 {
            return Ok(());
        }
        let packet = self.observe_packet(frames)?;
        if self.cold {
            // The very first resampling pass consumes extra input. Never
            // begin with part of a packet followed by a hole in the audio.
            let q = &self.shared.queue;
            let rate = self.shared.rate as usize;
            let delay = self
                .bank
                .as_ref()
                .ok_or("Windows audio not initialized")?
                .delay_ms;
            let startup = (delay as usize + 1) * rate.div_ceil(1000);
            let block = q.base - rate / 50;
            let minimum = packet + startup + block + 4 * rate.div_ceil(1000);
            if q.fill() < minimum.max(q.target()).min(q.capacity() - block) {
                data.fill(0.);
                return Ok(());
            }
            self.cold = false;
        }
        self.tune(frames)?;
        let mut done = 0;
        // A variable-rate filter can return zero or more than one device
        // packet. Keep its tail and bound input consumed by this event.
        let mut budget = self.shared.queue.fill();
        while done < frames {
            let n = self.converted.len() / c;
            if self.offset == n {
                let needed =
                    ((frames - done) * self.shared.rate as usize).div_ceil(self.rate as usize);
                if needed > self.shared.queue.capacity() {
                    return Err("WASAPI render packet exceeds the audio buffer".into());
                }
                self.source.resize(needed * c, 0.);
                if !self.shared.queue.pop_render(needed, |i, [l, r]| {
                    self.source[i] = f64::from(l);
                    if c == 2 {
                        self.source[needed + i] = f64::from(r);
                    }
                }) {
                    break;
                }
                self.convert()?;
                budget = budget.saturating_sub(needed);
                if budget == 0 && self.converted.is_empty() {
                    break;
                }
                continue;
            }
            let count = (n - self.offset).min(frames - done);
            for i in 0..count {
                let pos = self.offset + i;
                data[(done + i) * c] = finite(self.converted[pos] as f32);
                if c == 2 {
                    data[(done + i) * c + 1] = finite(self.converted[n + pos] as f32);
                }
            }
            self.offset += count;
            done += count;
        }
        data[done * c..].fill(0.);
        Ok(())
    }
}
