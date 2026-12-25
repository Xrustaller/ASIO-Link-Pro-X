use super::{io, queue::Queue, Endpoint, PortStatus};
use crate::media::resample::Bank;
#[cfg(test)]
pub(super) mod tests;
use std::{
    sync::{
        atomic::{
            AtomicBool, AtomicU32, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

struct Shared {
    rate: u32,
    queue: Queue,
    stop: AtomicBool,
    online: AtomicBool,
    channels: AtomicUsize,
    device_rate: AtomicU32,
    latency_ms: AtomicU32,
    // Shared only by the endpoint thread and the on-demand diagnostics UI.
    failure: Mutex<Option<String>>,
}

pub(super) struct Port {
    pub id: String,
    peaks: [AtomicU32; 2],
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for Port {
    fn drop(&mut self) {
        self.shared.stop.store(true, Release);
        if let Some(worker) = &self.worker {
            // Interrupt a reconnect delay. Don't join over a blocking COM call.
            // The thread owns its buffers and never references the graph.
            worker.thread().unpark();
        }
    }
}

impl Port {
    fn new(endpoint: &Endpoint, rate: u32, frames: usize) -> Self {
        Self {
            id: endpoint.id.clone(),
            peaks: Default::default(),
            shared: Arc::new(Shared {
                rate,
                queue: Queue::new(rate, frames),
                stop: AtomicBool::new(false),
                online: AtomicBool::new(false),
                channels: AtomicUsize::new(endpoint.channels),
                device_rate: AtomicU32::new(endpoint.rate),
                latency_ms: AtomicU32::new(0),
                failure: Mutex::new(None),
            }),
            worker: None,
        }
    }

    pub fn connect(
        endpoint: &Endpoint,
        input: bool,
        rate: u32,
        frames: usize,
    ) -> Result<Arc<Self>, String> {
        let mut port = Self::new(endpoint, rate, frames);
        let id = port.id.clone();
        let shared = Arc::clone(&port.shared);
        let name = if input { "wasapi-in" } else { "wasapi-out" };
        let worker = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while !shared.stop.load(Acquire) {
                    let mut stream = Stream::new(&shared, input);
                    let result = io::run(&id, input, &shared.stop, &mut stream);
                    drop(stream);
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

    pub fn receive(&self, lane: &mut [f64], peaks: &mut [f32; 2]) {
        let shared = &self.shared;
        let f = lane.len() / 2;
        let mut peak = *peaks;
        if shared.online.load(Acquire)
            && shared.queue.pop(f, |i, [l, r]| {
                lane[i] = f64::from(l);
                lane[f + i] = f64::from(r);
                peak[0] = peak[0].max(l.abs());
                peak[1] = peak[1].max(r.abs());
            })
        {
            *peaks = peak;
        } else {
            lane.fill(0.);
        }
    }

    pub fn send(&self, lane: &[f64], peaks: &mut [f32; 2]) {
        let shared = &self.shared;
        if !shared.online.load(Acquire) {
            return;
        }
        let stereo = shared.channels.load(Relaxed) == 2;
        let f = lane.len() / 2;
        shared.queue.push(f, |i| {
            let l = finite(lane[i] as f32);
            let r = if stereo {
                finite(lane[f + i] as f32)
            } else {
                0.
            };
            peaks[0] = peaks[0].max(l.abs());
            peaks[1] = peaks[1].max(r.abs());
            [l, r]
        });
    }

    pub fn failure(&self) -> Option<String> {
        self.shared.failure.lock().ok()?.clone()
    }

    // Same single-producer rule as meter_feed. The display can only reset
    // nonnegative peaks to zero, so the callback needs no retry loop.
    pub fn publish(&self, peaks: [f32; 2]) {
        for (slot, peak) in self.peaks.iter().zip(peaks) {
            if peak.to_bits() > slot.load(Relaxed) {
                slot.store(peak.to_bits(), Relaxed);
            }
        }
    }

    pub fn take_status(&self) -> PortStatus {
        self.status(
            self.peaks
                .each_ref()
                .map(|p| f32::from_bits(p.swap(0, Relaxed))),
        )
    }

    fn status(&self, peaks: [f32; 2]) -> PortStatus {
        let s = &self.shared;
        let online = s.online.load(Acquire);
        PortStatus {
            online,
            rate: s.device_rate.load(Relaxed),
            channels: s.channels.load(Relaxed),
            latency_ms: if online {
                s.latency_ms.load(Relaxed)
            } else {
                0
            },
            drops: s.queue.drops.load(Relaxed),
            peaks: if online { peaks } else { [0.; 2] },
        }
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
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        self.shared.online.store(false, Release);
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

    fn tune(&mut self, frames: usize) -> Result<(), String> {
        let q = &self.shared.queue;
        if !q.primed() {
            self.error = 0.;
            return Ok(());
        }
        // Sample queue depth on the full side of each device transfer. Smooth
        // packet jitter over half a second. Reducing the destination rate puts
        // fewer frames into a capture queue or pulls more from a render queue.
        let skew = (q.fill() as f64 - q.target as f64) / self.shared.rate as f64;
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
        s.online.store(false, Release);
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
        let reserve = (s.queue.target as u64 * 1000).div_ceil(s.rate as u64);
        let latency = latency_ms
            .saturating_add(bank.delay_ms)
            .saturating_add(reserve as u32);
        self.bank = Some(bank);
        s.queue.reset();
        s.channels.store(channels, Relaxed);
        s.device_rate.store(rate, Relaxed);
        s.latency_ms.store(latency, Relaxed);
        if let Ok(mut failure) = s.failure.lock() {
            *failure = None;
        }
        s.online.store(true, Release);
        Ok(())
    }

    fn discontinuity(&mut self) -> Result<(), String> {
        // Drop queued samples and converter history together. Keep the WASAPI
        // session and all other slots running.
        self.shared.queue.drops.fetch_add(1, Relaxed);
        self.opened(self.rate, self.channels, self.device_latency_ms)
    }

    fn capture(&mut self, data: &[f32]) -> Result<(), String> {
        let c = self.channels;
        let frames = data.len() / c;
        if frames == 0 {
            return Ok(());
        }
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
        let frames = data.len() / c;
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
                if !self.shared.queue.pop(needed, |i, [l, r]| {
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
