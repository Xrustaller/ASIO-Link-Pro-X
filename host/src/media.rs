//! Desktop audio ports. Disk and socket calls run only on worker threads.
use super::*;
use asio_link_core::oas::Profile;
use std::sync::{
    atomic::{AtomicU64, AtomicU8},
    mpsc::{sync_channel, Receiver, SyncSender},
    Arc, OnceLock, Weak,
};
use std::{
    io, thread,
    time::{Duration, Instant},
};
mod flac;
#[cfg(test)]
mod looper_tests;
pub mod net;
pub(crate) mod resample;
const NETWORK_CHANNELS: usize = 16;
const MAX_RATE_HZ: u32 = 655_350;
const MAX_BLOCK_FRAMES: usize = 65_535;
const JOB_STARTING: u8 = 0;
const JOB_ACTIVE: u8 = 1;
const JOB_FAILED: u8 = 3;

pub struct Sender {
    free: Receiver<Vec<f64>>,
    ready: SyncSender<Vec<f64>>,
    pub lost: Arc<AtomicU64>,
}

pub struct Reader {
    ready: Receiver<Vec<f64>>,
    free: SyncSender<Vec<f64>>,
}

// Recycle a fixed set of blocks. The audio callback never waits for disk or TCP.
fn pool(block_samples: usize, blocks: usize) -> (Sender, Reader) {
    let (free_tx, free_rx) = sync_channel(blocks);
    let (ready_tx, ready_rx) = sync_channel(blocks);
    for _ in 0..blocks {
        free_tx.send(vec![0.; block_samples]).unwrap()
    }
    (
        Sender {
            free: free_rx,
            ready: ready_tx,
            lost: Arc::default(),
        },
        Reader {
            ready: ready_rx,
            free: free_tx,
        },
    )
}

impl Sender {
    fn push(&self, samples: &[f64]) {
        use std::sync::mpsc::{TryRecvError, TrySendError};
        match self.free.try_recv() {
            Ok(mut buf) => {
                let length = samples.len().min(buf.len());
                buf[..length].copy_from_slice(&samples[..length]);
                match self.ready.try_send(buf) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => return,
                    Err(TrySendError::Full(_)) => (),
                }
            }
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => (),
        }
        self.lost.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Stop {
    requested: AtomicBool,
    socket: std::sync::Mutex<std::sync::Weak<std::net::TcpStream>>,
}

impl Stop {
    fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    fn request(&self) {
        if self.requested.swap(true, Ordering::AcqRel) {
            return;
        }
        // Interrupt read_exact/write_all before joining the network worker.
        // A weak reference lets failed connections close without waiting for UI cleanup.
        let socket = self.socket.lock().unwrap().upgrade();
        if let Some(socket) = socket {
            use std::os::windows::io::AsRawSocket;
            use windows::Win32::{Foundation::HANDLE, System::IO::CancelIoEx};
            let _ = socket.shutdown(std::net::Shutdown::Both);
            // Winsock shutdown rejects future operations but an already pending
            // receive can still wait for the next byte. Cancel only this socket.
            unsafe {
                let _ = CancelIoEx(HANDLE(socket.as_raw_socket() as *mut _), None);
            }
        }
    }

    fn register(&self, stream: std::net::TcpStream) -> Option<Arc<std::net::TcpStream>> {
        let stream = Arc::new(stream);
        let mut slot = self.socket.lock().unwrap();
        if self.requested() {
            return None;
        }
        *slot = Arc::downgrade(&stream);
        Some(stream)
    }
}

pub struct Job {
    disconnected: Arc<OnceLock<Instant>>,
    state: Arc<AtomicU8>,
    stop: Arc<Stop>,
    worker: Option<thread::JoinHandle<io::Result<()>>>,
    lost: Arc<AtomicU64>,
}

impl Job {
    fn spawn(
        lost: Arc<AtomicU64>,
        work: impl FnOnce(&Stop, &AtomicU8) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let state = Arc::new(AtomicU8::new(JOB_STARTING));
        let stop = Arc::new(Stop::default());
        let disconnected = Arc::new(OnceLock::new());
        let lost_at = disconnected.clone();
        let (worker_state, worker_stop) = (state.clone(), stop.clone());
        let worker = thread::Builder::new()
            .name("asio-media".into())
            .spawn(move || {
                let result = work(&worker_stop, &worker_state);
                if let Err(error) = &result {
                    // Only established streams are eligible for recovery. A
                    // failed handshake or invalid packet stays failed.
                    if worker_state.load(Ordering::Acquire) == JOB_ACTIVE
                        && matches!(
                            error.kind(),
                            io::ErrorKind::TimedOut
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::ConnectionAborted
                                | io::ErrorKind::BrokenPipe
                                | io::ErrorKind::UnexpectedEof
                        )
                    {
                        let _ = lost_at.set(Instant::now());
                    }
                    worker_state.store(JOB_FAILED, Ordering::Release)
                }
                result
            })?;
        Ok(Self {
            state,
            stop,
            worker: Some(worker),
            disconnected,
            lost,
        })
    }

    pub fn disconnected_since(&self, since: Instant) -> bool {
        self.disconnected.get().is_some_and(|at| *at >= since)
    }

    pub fn status(&self) -> u8 {
        self.state.load(Ordering::Acquire)
    }

    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }

    pub fn request_stop(&self) {
        self.stop.request()
    }

    pub fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }

    pub fn finish(&mut self) -> io::Result<()> {
        self.stop.request();
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| io::Error::other("media worker"))??
        }
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

// OAS groups 4 and 5 describe the rack input and output. Both use
// bank 0 for HOST IN and bank 1 for HOST OUT. Output matrices are transposed.
pub(crate) struct Plan {
    inputs: [Matrix; 2],
    from_host_in: Matrix,
    from_host_out: Matrix,
}

impl Plan {
    pub fn new(profile: &Profile) -> Result<Self> {
        let matrix = |group, bank| {
            Matrix::from_profile(profile, group, bank, group == 5).map_err(|_| Error::InvalidConfig)
        };
        Ok(Self {
            inputs: [matrix(4, 0)?, matrix(4, 1)?],
            from_host_in: matrix(5, 0)?,
            from_host_out: matrix(5, 1)?,
        })
    }
}

pub(crate) struct Ports {
    pub plan: Plan,
    // LOOPER IN/OUT followed by NETWORK 2 IN/OUT.
    pub(crate) aux_peaks: [bridge::Meter; 4],
    secondary: Option<Box<Ports>>,
    looping: Option<Loop>,
    delay_blocks: usize,
    remaining_delay: usize,
    pending_input: Option<Vec<f64>>,
    record: Option<Sender>,
    clock: Arc<AtomicU64>,
    input: Option<Reader>,
    rebuffer: Option<Weak<net::Rebuffer>>,
    output: Option<Sender>,
    scratch: Vec<f64>,
    network_output: Vec<f64>,
    frames: usize,
}

impl Ports {
    pub fn new(plan: Plan, frames: usize, channels: usize) -> Result<Self> {
        Ok(Self {
            plan,
            aux_peaks: Default::default(),
            secondary: None,
            looping: None,
            delay_blocks: 0,
            remaining_delay: 0,
            pending_input: None,
            record: None,
            clock: Arc::default(),
            input: None,
            rebuffer: None,
            output: None,
            scratch: zeros(frames * channels.max(NETWORK_CHANNELS))?,
            network_output: zeros(frames * NETWORK_CHANNELS)?,
            frames,
        })
    }

    pub(crate) fn loop_samples(&mut self) -> Option<&mut [f64]> {
        self.looping
            .as_mut()
            .map(|looper| looper.last.as_mut_slice())
    }

    pub fn receive(
        &mut self,
        host_in: &mut [f64],
        host_out: &mut [f64],
        meter: Option<&mut bridge::Meter>,
    ) {
        if let Some(looper) = &mut self.looping {
            self.aux_peaks[0].record(&looper.last, self.frames);
            looper.mix(self.frames, host_in, host_out);
        }
        if let Some(secondary) = &mut self.secondary {
            secondary.receive(host_in, host_out, Some(&mut self.aux_peaks[2]));
        }
        let Some(reader) = &self.input else { return };
        self.clock.fetch_add(self.frames as u64, Ordering::Relaxed);
        if self.pending_input.is_none() {
            if let Ok(block) = reader.ready.try_recv() {
                self.pending_input = Some(block);
                self.remaining_delay = self.delay_blocks;
            } else {
                return;
            }
        }
        if self.remaining_delay > 0 {
            self.remaining_delay -= 1;
            return;
        }
        self.delay_blocks = 0;
        let block = self.pending_input.take().unwrap();
        self.plan
            .mix(self.frames, &block, host_in, host_out, &mut self.scratch);
        if let Some(meter) = meter {
            meter.record(&block, self.frames);
        }
        let _ = reader.free.try_send(block);
    }

    pub fn send(&mut self, host_in: &[f64], host_out: &[f64], meter: Option<&mut bridge::Meter>) {
        if let Some(looper) = &mut self.looping {
            // The previous block has already been consumed. Add this host's
            // contribution to this block's completed client returns (x64 18001aeae).
            let active_samples = looper.plan.output_len(self.frames, looper.local.len());
            if active_samples > 0 {
                looper.plan.combine(
                    self.frames,
                    host_in,
                    host_out,
                    &mut looper.scratch,
                    &mut looper.local[..active_samples],
                );
            }
            for (return_sample, sample) in
                looper.last[..active_samples].iter_mut().zip(&looper.local)
            {
                *return_sample += *sample;
            }
            add_silence(&mut looper.last[active_samples..]);
            self.aux_peaks[1].record(&looper.last, self.frames);
        }
        if let Some(secondary) = &mut self.secondary {
            secondary.send(host_in, host_out, Some(&mut self.aux_peaks[3]));
        }
        if let Some(recorder) = &self.record {
            recorder.push(host_out)
        }
        let Some(sender) = &self.output else { return };
        self.plan.combine(
            self.frames,
            host_in,
            host_out,
            &mut self.scratch,
            &mut self.network_output,
        );
        // Preserve overloads for the meter, but send only full-scale PCM.
        if let Some(meter) = meter {
            meter.record(&self.network_output, self.frames);
        }
        for sample in &mut self.network_output {
            *sample = asio_link_core::pcm::limit(*sample);
        }
        sender.push(&self.network_output);
    }
}

pub(crate) const LOOP_CHANNELS: usize = 64;
pub(crate) struct Loop {
    plan: Plan,
    pub(crate) last: Vec<f64>,
    scratch: Vec<f64>,
    local: Vec<f64>,
}

impl Loop {
    pub(crate) fn new(profile: &Profile, frames: usize) -> Result<Self> {
        let size = LOOP_CHANNELS.checked_mul(frames).ok_or(Error::Allocation)?;
        Ok(Self {
            plan: Plan::new(profile)?,
            last: zeros(size)?,
            scratch: zeros(size)?,
            local: zeros(size)?,
        })
    }

    pub(crate) fn mix(&mut self, frames: usize, host_in: &mut [f64], host_out: &mut [f64]) {
        self.plan
            .mix(frames, &self.last, host_in, host_out, &mut self.scratch)
    }

    pub(crate) fn render(&mut self, frames: usize, host_in: &[f64], host_out: &[f64]) {
        let active_samples = self.plan.output_len(frames, self.last.len());
        if active_samples > 0 {
            self.plan.combine(
                frames,
                host_in,
                host_out,
                &mut self.scratch,
                &mut self.last[..active_samples],
            );
        }
        self.last[active_samples..].fill(0.);
    }
}

// An empty bank still adds positive zero. Preserve the sign change for -0.0.
fn add_silence(dst: &mut [f64]) {
    for sample in dst {
        *sample += 0.;
    }
}

impl Plan {
    fn output_len(&self, frames: usize, limit: usize) -> usize {
        self.from_host_in
            .destination_count()
            .max(self.from_host_out.destination_count())
            .min(limit / frames)
            * frames
    }

    fn mix(
        &self,
        frames: usize,
        samples: &[f64],
        host_in: &mut [f64],
        host_out: &mut [f64],
        scratch: &mut [f64],
    ) {
        for (matrix, dst) in self.inputs.iter().zip([host_in, host_out]) {
            let active_samples = matrix.destination_count().min(dst.len() / frames) * frames;
            let rendered = &mut scratch[..active_samples];
            if active_samples > 0 && matrix.render(frames, samples, rendered).is_ok() {
                for (target, sample) in dst[..active_samples].iter_mut().zip(rendered) {
                    *target += *sample
                }
            }
            add_silence(&mut dst[active_samples..]);
        }
    }

    fn combine(
        &self,
        frames: usize,
        host_in: &[f64],
        host_out: &[f64],
        scratch: &mut [f64],
        out: &mut [f64],
    ) {
        if self.from_host_in.is_empty() || self.from_host_out.is_empty() {
            let (matrix, src) = if self.from_host_in.is_empty() {
                (&self.from_host_out, host_out)
            } else {
                (&self.from_host_in, host_in)
            };
            if matrix.is_empty() || matrix.render(frames, src, out).is_err() {
                out.fill(0.);
            } else {
                add_silence(out);
            }
            return;
        }
        let rendered = &mut scratch[..out.len()];
        if self.from_host_in.render(frames, host_in, out).is_err()
            || self
                .from_host_out
                .render(frames, host_out, rendered)
                .is_err()
        {
            out.fill(0.);
            return;
        }
        for (target, sample) in out.iter_mut().zip(rendered) {
            *target += *sample
        }
    }
}

impl Standalone {
    /// Current LOOPER OUT is the next LOOPER IN. Read on the control thread.
    pub fn looper_signal(&self) -> u64 {
        self.port(|ports| {
            ports
                .looping
                .as_ref()
                .map_or(0, |looper| bridge::active(&looper.last, ports.frames))
        })
    }

    pub fn looper(&self, profile: Option<&Profile>) -> Result<()> {
        let next = if let Some(profile) = profile {
            Some(Loop::new(profile, self.frames() as usize)?)
        } else {
            None
        };
        drop(self.port(|ports| std::mem::replace(&mut ports.looping, next)));
        Ok(())
    }

    pub fn secondary(&self, profile: Option<&Profile>) -> Result<()> {
        let next = if let Some(profile) = profile {
            Some(Box::new(Ports::new(
                Plan::new(profile)?,
                self.frames() as usize,
                self.width(),
            )?))
        } else {
            None
        };
        drop(self.port(|ports| std::mem::replace(&mut ports.secondary, next)));
        Ok(())
    }

    fn port<T>(&self, change: impl FnOnce(&mut Ports) -> T) -> T {
        let mut graph = GRAPH.lock().unwrap_or_else(|e| e.into_inner());
        change(
            graph
                .as_mut()
                .unwrap()
                .client
                .as_mut()
                .unwrap()
                .ports
                .as_mut()
                .unwrap(),
        )
    }

    pub fn record(&self, path: &std::path::Path) -> io::Result<Job> {
        self.record_with(path, |_| Ok(()))
    }

    pub(crate) fn record_with(
        &self,
        path: &std::path::Path,
        mut before: impl FnMut(probe::RecordingIo) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Job> {
        let frames = self.frames() as usize;
        // The graph width also includes HOST IN. Only the configured HOST
        // OUT channels belong in the file, regardless of hardware routing.
        // FLAC independent subframes support up to eight channels.
        let channels = self
            .buffers
            .iter()
            .filter(|buffer| buffer.input == 0)
            .count()
            .min(8);
        if channels == 0 {
            return Err(io::Error::other(crate::tr!(NO_HOST_OUTPUTS_TO_RECORD)));
        }
        let rate = self.rate() as u32;
        if !(16..=MAX_BLOCK_FRAMES).contains(&frames) || rate == 0 || rate > MAX_RATE_HZ {
            return Err(io::Error::other(crate::tr!(INVALID_FLAC_FORMAT)));
        }
        let mut file = flac::File::create(path, channels, rate, frames)?;
        // Buffer about a second of audio, bounded for extreme block sizes.
        let (tx, rx) = pool(frames * channels, (rate as usize / frames).clamp(4, 256));
        let job = Job::spawn(tx.lost.clone(), move |stop, state| {
            state.store(JOB_ACTIVE, Ordering::Release);
            loop {
                // Detach the producer before requesting stop. Drain queued
                // frames through the same write path as normal recording.
                let block = if stop.requested() {
                    match rx.ready.try_recv() {
                        Ok(block) => block,
                        Err(_) => break,
                    }
                } else {
                    match rx.ready.recv_timeout(Duration::from_millis(20)) {
                        Ok(block) => block,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    }
                };
                before(probe::RecordingIo::Write)?;
                file.write(&block)?;
                let _ = rx.free.try_send(block);
            }
            file.finish(|| before(probe::RecordingIo::Sync))
        })?;
        drop(self.port(|ports| ports.record.replace(tx)));
        Ok(job)
    }

    pub fn stop_record(&self) {
        drop(self.port(|ports| ports.record.take()));
    }

    pub fn stop_net(&self, input: bool) {
        if input {
            drop(self.port(|ports| {
                (
                    ports.input.take(),
                    ports.pending_input.take(),
                    ports.rebuffer.take(),
                )
            }))
        } else {
            drop(self.port(|ports| ports.output.take()))
        }
    }
}

#[test]
fn retry_only_established_connections_lost_during_the_stall() {
    use io::ErrorKind::{InvalidData, TimedOut};
    for (connected, kind, retry) in [
        (false, TimedOut, false),
        (true, InvalidData, false),
        (true, TimedOut, true),
    ] {
        let before = Instant::now();
        let mut job = Job::spawn(Arc::default(), move |_, state| {
            if connected {
                state.store(JOB_ACTIVE, Ordering::Release);
            }
            Err(kind.into())
        })
        .unwrap();
        assert_eq!(job.finish().unwrap_err().kind(), kind);
        assert_eq!(job.status(), 3);
        assert_eq!(job.disconnected_since(before), retry);
        assert!(!job.disconnected_since(Instant::now() + Duration::from_secs(1)));
    }
}

#[test]
fn network_peaks_before_clipping() {
    let mut profile = Profile::parse(crate::tests::profile_fixture(0xff)).unwrap();
    for column in 0..2 {
        profile
            .set(asio_link_core::oas::Route {
                group: 5,
                bank: 1,
                row: 0,
                column,
                level: UNITY_GAIN,
            })
            .unwrap();
    }
    let make = || Ports::new(Plan::new(&profile).unwrap(), 64, 32).unwrap();
    let mut ports = make();
    let mut second = make();
    let (tx, rx) = pool(16 * 64, 2);
    let (tx2, rx2) = pool(16 * 64, 2);
    ports.output = Some(tx);
    second.output = Some(tx2);
    ports.secondary = Some(Box::new(second));
    for level in [0.5, 0.75] {
        let mut meter = bridge::Meter::default();
        let mut driver = [level; 2048];
        driver[1] = f64::NAN;
        ports.send(&[0.; 2048], &driver, Some(&mut meter));
        for reader in [&rx, &rx2] {
            assert_eq!(&reader.ready.try_recv().unwrap()[..3], &[1., 0., 1.]);
        }
        assert_eq!(
            [meter.0[0], ports.aux_peaks[3].0[0]],
            [(level * 2.) as f32; 2]
        );
    }
}
