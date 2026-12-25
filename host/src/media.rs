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
pub struct Sender {
    free: Receiver<Vec<f64>>,
    ready: SyncSender<Vec<f64>>,
    pub lost: Arc<AtomicU64>,
}
pub struct Reader {
    ready: Receiver<Vec<f64>>,
    free: SyncSender<Vec<f64>>,
}
fn pool(size: usize, count: usize) -> (Sender, Reader) {
    let (a, b) = sync_channel(count);
    let (c, d) = sync_channel(count);
    for _ in 0..count {
        a.send(vec![0.; size]).unwrap()
    }
    (
        Sender {
            free: b,
            ready: c,
            lost: Arc::default(),
        },
        Reader { ready: d, free: a },
    )
}
impl Sender {
    fn push(&self, s: &[f64]) {
        use std::sync::mpsc::{TryRecvError, TrySendError};
        match self.free.try_recv() {
            Ok(mut buf) => {
                let n = s.len().min(buf.len());
                buf[..n].copy_from_slice(&s[..n]);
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
        let state = Arc::new(AtomicU8::new(0));
        let stop = Arc::new(Stop::default());
        let disconnected = Arc::new(OnceLock::new());
        let lost_at = disconnected.clone();
        let (s, t) = (state.clone(), stop.clone());
        let worker = thread::Builder::new()
            .name("asio-media".into())
            .spawn(move || {
                let result = work(&t, &s);
                if let Err(e) = &result {
                    // Only established streams are eligible for recovery. A
                    // failed handshake or invalid packet stays failed.
                    if s.load(Ordering::Acquire) == 1
                        && matches!(
                            e.kind(),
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
                    s.store(3, Ordering::Release)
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
        if let Some(w) = self.worker.take() {
            w.join().map_err(|_| io::Error::other("media worker"))??
        }
        Ok(())
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}
pub(crate) struct Plan([Matrix; 4]);
impl Plan {
    pub fn new(p: &Profile) -> Result<Self> {
        let m = |g, k| Matrix::from_profile(p, g, k, g == 5).map_err(|_| Error::InvalidConfig);
        Ok(Self([m(4, 0)?, m(4, 1)?, m(5, 0)?, m(5, 1)?]))
    }
}
pub(crate) struct Ports {
    pub plan: Plan,
    pub(crate) aux_peaks: [bridge::Meter; 4],
    secondary: Option<Box<Ports>>,
    looping: Option<Loop>,
    delay: usize,
    wait: usize,
    first: Option<Vec<f64>>,
    record: Option<Sender>,
    clock: Arc<AtomicU64>,
    input: Option<Reader>,
    rebuffer: Option<Weak<net::Rebuffer>>,
    output: Option<Sender>,
    scratch: Vec<f64>,
    out: Vec<f64>,
    f: usize,
}
impl Ports {
    pub fn new(plan: Plan, f: usize, n: usize) -> Result<Self> {
        Ok(Self {
            plan,
            aux_peaks: Default::default(),
            secondary: None,
            looping: None,
            delay: 0,
            wait: 0,
            first: None,
            record: None,
            clock: Arc::default(),
            input: None,
            rebuffer: None,
            output: None,
            scratch: zeros(f * n.max(16))?,
            out: zeros(f * 16)?,
            f,
        })
    }
    pub(crate) fn loop_samples(&mut self) -> Option<&mut [f64]> {
        self.looping.as_mut().map(|l| l.last.as_mut_slice())
    }
    pub fn receive(
        &mut self,
        host: &mut [f64],
        driver: &mut [f64],
        meter: Option<&mut bridge::Meter>,
    ) {
        if let Some(l) = &mut self.looping {
            self.aux_peaks[0].record(&l.last, self.f);
            l.mix(self.f, host, driver);
        }
        if let Some(net) = &mut self.secondary {
            net.receive(host, driver, Some(&mut self.aux_peaks[2]));
        }
        let Some(r) = &self.input else { return };
        self.clock.fetch_add(self.f as u64, Ordering::Relaxed);
        if self.first.is_none() {
            if let Ok(b) = r.ready.try_recv() {
                self.first = Some(b);
                self.wait = self.delay;
            } else {
                return;
            }
        }
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        self.delay = 0;
        let buf = self.first.take().unwrap();
        self.plan.mix(self.f, &buf, host, driver, &mut self.scratch);
        if let Some(m) = meter {
            m.record(&buf, self.f);
        }
        let _ = r.free.try_send(buf);
    }
    pub fn send(&mut self, host: &[f64], driver: &[f64], meter: Option<&mut bridge::Meter>) {
        if let Some(l) = &mut self.looping {
            // The previous block has already been consumed. Add this host's
            // contribution to this block's completed client returns (x64 18001aeae).
            let n = l.plan.output_len(self.f, l.local.len());
            if n > 0 {
                l.plan
                    .combine(self.f, host, driver, &mut l.scratch, &mut l.local[..n]);
            }
            for (dst, x) in l.last[..n].iter_mut().zip(&l.local) {
                *dst += *x;
            }
            add_silence(&mut l.last[n..]);
            self.aux_peaks[1].record(&l.last, self.f);
        }
        if let Some(net) = &mut self.secondary {
            net.send(host, driver, Some(&mut self.aux_peaks[3]));
        }
        if let Some(rec) = &self.record {
            rec.push(driver)
        }
        let Some(o) = &self.output else { return };
        self.plan
            .combine(self.f, host, driver, &mut self.scratch, &mut self.out);
        // Preserve overloads for the meter, but send only full-scale PCM.
        if let Some(m) = meter {
            m.record(&self.out, self.f);
        }
        for x in &mut self.out {
            *x = asio_link_core::pcm::limit(*x);
        }
        o.push(&self.out);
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
    pub(crate) fn new(p: &Profile, f: usize) -> Result<Self> {
        let size = LOOP_CHANNELS.checked_mul(f).ok_or(Error::Allocation)?;
        Ok(Self {
            plan: Plan::new(p)?,
            last: zeros(size)?,
            scratch: zeros(size)?,
            local: zeros(size)?,
        })
    }
    pub(crate) fn mix(&mut self, f: usize, host: &mut [f64], driver: &mut [f64]) {
        self.plan
            .mix(f, &self.last, host, driver, &mut self.scratch)
    }
    pub(crate) fn render(&mut self, f: usize, host: &[f64], driver: &[f64]) {
        let n = self.plan.output_len(f, self.last.len());
        if n > 0 {
            self.plan
                .combine(f, host, driver, &mut self.scratch, &mut self.last[..n]);
        }
        self.last[n..].fill(0.);
    }
}
// An empty bank still adds positive zero. Preserve the sign change for -0.0.
fn add_silence(dst: &mut [f64]) {
    for x in dst {
        *x += 0.;
    }
}
impl Plan {
    fn output_len(&self, f: usize, limit: usize) -> usize {
        self.0[2]
            .destination_count()
            .max(self.0[3].destination_count())
            .min(limit / f)
            * f
    }
    fn mix(&self, f: usize, b: &[f64], host: &mut [f64], driver: &mut [f64], scratch: &mut [f64]) {
        for (m, dst) in self.0[..2].iter().zip([host, driver]) {
            let n = m.destination_count().min(dst.len() / f) * f;
            let tmp = &mut scratch[..n];
            if n > 0 && m.render(f, b, tmp).is_ok() {
                for (x, y) in dst[..n].iter_mut().zip(tmp) {
                    *x += *y
                }
            }
            add_silence(&mut dst[n..]);
        }
    }
    fn combine(
        &self,
        f: usize,
        host: &[f64],
        driver: &[f64],
        scratch: &mut [f64],
        out: &mut [f64],
    ) {
        if self.0[2].is_empty() || self.0[3].is_empty() {
            let (m, src) = if self.0[2].is_empty() {
                (&self.0[3], driver)
            } else {
                (&self.0[2], host)
            };
            if m.is_empty() || m.render(f, src, out).is_err() {
                out.fill(0.);
            } else {
                add_silence(out);
            }
            return;
        }
        let tmp = &mut scratch[..out.len()];
        if self.0[2].render(f, host, out).is_err() || self.0[3].render(f, driver, tmp).is_err() {
            out.fill(0.);
            return;
        }
        for (x, y) in out.iter_mut().zip(tmp) {
            *x += *y
        }
    }
}
impl Standalone {
    /// Current LOOPER OUT is the next LOOPER IN. Read on the control thread.
    pub fn looper_signal(&self) -> u64 {
        self.port(|p| {
            p.looping
                .as_ref()
                .map_or(0, |l| bridge::active(&l.last, p.f))
        })
    }
    pub fn looper(&self, profile: Option<&Profile>) -> Result<()> {
        let next = if let Some(p) = profile {
            Some(Loop::new(p, self.frames() as usize)?)
        } else {
            None
        };
        drop(self.port(|p| std::mem::replace(&mut p.looping, next)));
        Ok(())
    }
    pub fn secondary(&self, profile: Option<&Profile>) -> Result<()> {
        let next = if let Some(p) = profile {
            Some(Box::new(Ports::new(
                Plan::new(p)?,
                self.frames() as usize,
                self.width(),
            )?))
        } else {
            None
        };
        drop(self.port(|p| std::mem::replace(&mut p.secondary, next)));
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
        let f = self.frames() as usize;
        // The graph width also includes HOST IN. Only the configured HOST
        // OUT channels belong in the file, regardless of hardware routing.
        let n = self.buffers.iter().filter(|b| b.input == 0).count().min(8);
        if n == 0 {
            return Err(io::Error::other(crate::tr!(NO_HOST_OUTPUTS_TO_RECORD)));
        }
        let rate = self.rate() as u32;
        if !(16..=65535).contains(&f) || rate == 0 || rate > 655350 {
            return Err(io::Error::other(crate::tr!(INVALID_FLAC_FORMAT)));
        }
        let mut file = flac::File::create(path, n, rate, f)?;
        let (tx, rx) = pool(f * n, (rate as usize / f).clamp(4, 256));
        let job = Job::spawn(tx.lost.clone(), move |stop, state| {
            state.store(1, Ordering::Release);
            loop {
                // Detach the producer before requesting stop. Drain queued
                // frames through the same write path as normal recording.
                let b = if stop.requested() {
                    match rx.ready.try_recv() {
                        Ok(b) => b,
                        Err(_) => break,
                    }
                } else {
                    match rx.ready.recv_timeout(Duration::from_millis(20)) {
                        Ok(b) => b,
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    }
                };
                before(probe::RecordingIo::Write)?;
                file.write(&b)?;
                let _ = rx.free.try_send(b);
            }
            file.finish(|| before(probe::RecordingIo::Sync))
        })?;
        drop(self.port(|p| p.record.replace(tx)));
        Ok(job)
    }
    pub fn stop_record(&self) {
        drop(self.port(|p| p.record.take()));
    }
    pub fn stop_net(&self, input: bool) {
        if input {
            drop(self.port(|p| (p.input.take(), p.first.take(), p.rebuffer.take())))
        } else {
            drop(self.port(|p| p.output.take()))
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
                state.store(1, Ordering::Release);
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
                level: 256,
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
