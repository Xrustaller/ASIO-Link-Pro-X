//! Session-private multiclient exchange. All names are unique to this port.
//! A mapping has one server writer and one client writer, each publishing
//! its generation only after finishing its own planar samples.
use super::{
    media::{Loop, LOOP_CHANNELS},
    zeros, Error, Result,
};
use asio_link_core::{matrix::Matrix, oas::Profile};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
    time::{Duration, Instant},
};
use windows::{
    core::{GUID, HSTRING},
    Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
        System::{Memory::*, Threading::*},
    },
};

const MAGIC: u64 = 0x41534c4d554c5404;
const FORMAT: usize = 0;
const CHANNELS: usize = 1;
const FRAMES: usize = 2;
const RATE: usize = 3;
const CLAIM: usize = 4;
const CLOSED: usize = 5;
const REQUEST: usize = 6;
const FINISHED: usize = 7;
const HALF: usize = 8;
const DIRECT: usize = 9;
const STAMP: usize = 10;
const POSITION: usize = 11;
const LATENCY: usize = 12;
// The client publishes the return status before releasing the slot via FINISHED.
const CLIENT_FLAGS: usize = 14;
const HAS_LOOPER: u64 = 1;
const CANCELLED: u64 = 2;
const LOOP_ACTIVE: usize = 15;
const NOTICES: usize = 16;
const WIDTHS: usize = 17;
const LIMITS: usize = 18;
const OPTIONS: usize = 19;
const CHANGE: usize = 20;
const BASE: usize = 21;
// Driver selection and DAW format negotiation share one mutually exclusive
// control slot. Format requests use the high bits. A generation prevents
// a late callback from accepting a newer driver selection.
pub const DRIVER_NOTICE: u32 = 1 << 12;
const ASK: u64 = 1;
const ACCEPTED: u64 = 2;
const RELEASED: u64 = 3;
const REFUSED: u64 = 4;
const OPENING: u64 = 5;
static SERIAL: AtomicU64 = AtomicU64::new(1);
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DriverReply {
    Waiting,
    Refused,
    Timeout,
    Released,
}

const PENDING: u64 = 1 << 63;
const BUSY: u64 = 1 << 62;
const DECLINED: u64 = 1 << 61;
pub const RATES: [u32; 15] = [
    8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 88200, 96000, 176400, 192000,
    352800, 384000,
];
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capabilities {
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub rates: u32,
}
impl Capabilities {
    pub fn supports(&self, rate: f64) -> bool {
        RATES
            .iter()
            .enumerate()
            .any(|(i, &r)| r as f64 == rate && self.rates & (1 << i) != 0)
    }
    pub fn accepts(&self, n: i32) -> bool {
        n > 0
            && n >= self.min
            && n <= self.max
            && match self.step {
                -1 => (n as u32).is_power_of_two(),
                1..=i32::MAX => (n - self.min) % self.step == 0,
                _ => self.min == self.max,
            }
    }
}

pub type Key = [u8; 16];

fn handle(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}
fn own(h: windows::core::Result<HANDLE>) -> Result<OwnedHandle> {
    h.map(|h| unsafe { OwnedHandle::from_raw_handle(h.0) })
        .map_err(|_| Error::Init)
}
fn signal(h: &OwnedHandle) {
    unsafe {
        let _ = SetEvent(handle(h));
    }
}
fn wait(h: &OwnedHandle, until: Instant) -> bool {
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return false;
    }
    let ms = remaining.as_nanos().div_ceil(1_000_000) as u32;
    unsafe { WaitForSingleObject(handle(h), ms) == WAIT_OBJECT_0 }
}
// Leave time for WDM, mixing and device encoding after the last return.
// Short periods also need room for Windows to wake the callback thread.
fn return_budget(frames: usize, rate: f64) -> Duration {
    let period = Duration::from_secs_f64((frames as f64 / rate).min(1.));
    let reserve = (period / 5).max(Duration::from_micros(650)).min(period / 2);
    period - reserve
}

enum ReturnWait {
    Fixed(Duration),
    Realtime {
        budget: Duration,
        timer: Option<OwnedHandle>,
    },
}
impl ReturnWait {
    fn wait(&self, pipe: &Pipe, seq: u64, started: Instant) -> bool {
        match self {
            Self::Fixed(timeout) => wait(&pipe.done, started + *timeout),
            Self::Realtime { budget, timer } => {
                wait_return(pipe, seq, timer.as_ref(), started + *budget)
            }
        }
    }
}

// Reserve up to 300 us for Windows to dispatch the timer on short blocks.
// Below 500 us advancing it would leave very little time for an event wait.
// Longer waits already have enough margin and need no active polling.
fn timer_delay(remaining: Duration) -> Duration {
    if remaining > Duration::from_micros(500) && remaining < Duration::from_millis(3) {
        remaining - Duration::from_micros(300)
    } else {
        remaining
    }
}

fn wait_return(pipe: &Pipe, seq: u64, timer: Option<&OwnedHandle>, until: Instant) -> bool {
    let remaining = until.saturating_duration_since(Instant::now());
    let done = &pipe.done;
    let delay = timer_delay(remaining);
    let ticks = (delay.as_nanos() / 100) as i64;
    if ticks == 0 {
        return false;
    }
    unsafe {
        if let Some(timer) = timer {
            let timer = handle(timer);
            // Negative 100 ns units select a relative one-shot timer. Rearming
            // also clears a previous timeout when the event won the last wait.
            if SetWaitableTimer(timer, &-ticks, 0, None, None, false).is_ok() {
                let handles = [handle(done), timer];
                let result =
                    WaitForMultipleObjects(&handles, false, remaining.as_millis() as u32 + 1);
                if delay < remaining && result.0 == WAIT_OBJECT_0.0 + 1 {
                    // Only the timer won. A normal event return never spins.
                    while Instant::now() < until && pipe.get(CLAIM) == 1 {
                        if pipe.get(FINISHED) == seq {
                            return true;
                        }
                        std::hint::spin_loop();
                    }
                }
                return result == WAIT_OBJECT_0;
            }
        }
        // Older Windows without high-resolution timers: never round up.
        WaitForSingleObject(handle(done), remaining.as_millis() as u32) == WAIT_OBJECT_0
    }
}

pub struct Wake(std::sync::Arc<OwnedHandle>);
impl Wake {
    pub fn signal(&self) {
        signal(&self.0);
    }
}
struct Pipe {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    _mapping: OwnedHandle,
    request: std::sync::Arc<OwnedHandle>,
    done: OwnedHandle,
    channels: usize,
    frames: usize,
    words: usize,
}
// The view stays mapped through Drop. All shared words are aligned atomics;
// no Rust slices or pointers are received from the other process.
unsafe impl Send for Pipe {}
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
        }
    }
}
impl Pipe {
    fn open(key: Key, channels: usize, frames: usize, rate: f64, create: bool) -> Result<Self> {
        if channels == 0 || frames == 0 || !rate.is_finite() || rate <= 0. {
            return Err(Error::InvalidConfig);
        }
        let words = channels
            .checked_mul(2)
            .and_then(|n| n.checked_add(64 + 2 * LOOP_CHANNELS))
            .and_then(|n| n.checked_mul(frames))
            .and_then(|n| n.checked_add(BASE))
            .ok_or(Error::InvalidConfig)?;
        let bytes = words
            .checked_mul(8)
            .filter(|n| *n <= u32::MAX as usize)
            .ok_or(Error::InvalidConfig)?;
        let name = |suffix: &str| {
            HSTRING::from(format!(
                "Local\\AsioRust-{:032x}-{suffix}",
                u128::from_le_bytes(key)
            ))
        };
        let flags = FILE_MAP_READ | FILE_MAP_WRITE;
        unsafe {
            let mapping = own(if create {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    bytes as u32,
                    &name("data"),
                )
            } else {
                OpenFileMappingW(flags.0, false, &name("data"))
            })?;
            let event = |s: &str| {
                own(if create {
                    CreateEventW(None, false, false, &name(s))
                } else {
                    OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(0x100002), false, &name(s))
                })
            };
            let request = event("start")?;
            let done = event("done")?;
            let view = MapViewOfFile(handle(&mapping), flags, 0, 0, bytes);
            if view.Value.is_null() {
                return Err(Error::Init);
            }
            let p = Self {
                view,
                _mapping: mapping,
                request: std::sync::Arc::new(request),
                done,
                channels,
                frames,
                words,
            };
            if create {
                p.put(CHANNELS, channels as u64);
                p.put(FRAMES, frames as u64);
                p.put(RATE, rate.to_bits());
                p.put(FORMAT, MAGIC);
            } else if p.get(FORMAT) != MAGIC
                || p.get(CHANNELS) != channels as u64
                || p.get(FRAMES) != frames as u64
                || p.get(RATE) != rate.to_bits()
                || p.get(CLOSED) != 0
            {
                return Err(Error::InvalidConfig);
            }
            Ok(p)
        }
    }
    fn word(&self, index: usize) -> &AtomicU64 {
        assert!(index < self.words);
        unsafe { &*self.view.Value.cast::<AtomicU64>().add(index) }
    }
    fn get(&self, i: usize) -> u64 {
        self.word(i).load(Acquire)
    }
    fn put(&self, i: usize, v: u64) {
        self.word(i).store(v, Release)
    }
    fn capabilities(&self) -> Capabilities {
        let l = self.get(LIMITS);
        let o = self.get(OPTIONS);
        let f = self.frames as i32;
        if l == 0 {
            return Capabilities {
                min: f,
                max: f,
                step: -1,
                rates: 0,
            };
        }
        Capabilities {
            min: (l >> 32) as i32,
            max: l as i32,
            step: o as i32,
            rates: (o >> 32) as u32,
        }
    }
    fn n(&self) -> usize {
        self.channels * self.frames
    }
    fn output(&self) -> usize {
        BASE + self.n() + 32 * self.frames
    }
    fn loop_in(&self) -> usize {
        self.output() + self.n() + 32 * self.frames
    }
    fn loop_out(&self) -> usize {
        self.loop_in() + LOOP_CHANNELS * self.frames
    }
    fn send(&self, start: usize, data: &[f64]) {
        for (i, x) in data.iter().enumerate() {
            self.word(start + i).store(x.to_bits(), Relaxed)
        }
    }
    fn receive(&self, start: usize, data: &mut [f64], add: bool) {
        for (i, x) in data.iter_mut().enumerate() {
            let v = f64::from_bits(self.word(start + i).load(Relaxed));
            if add {
                *x += v
            } else {
                *x = v
            }
        }
    }
}

pub(crate) struct Peer {
    pub primary: bool,
    pub to_input: bool,
    pub key: Key,
    pipe: Pipe,
    seq: u64,
    last_completed: u64,
    pending: bool,
    skipped: bool,
    speakers_silent: bool,
    return_wait: ReturnWait,
}
impl Peer {
    pub fn new(channels: usize, frames: usize, rate: f64, timeout_ms: Option<u32>) -> Result<Self> {
        if timeout_ms.is_some_and(|ms| ms > 1000) {
            return Err(Error::InvalidConfig);
        }
        let key = GUID::new()
            .map_err(|_| Error::Init)?
            .to_u128()
            .to_le_bytes();
        Ok(Self {
            key,
            primary: false,
            to_input: false,
            pipe: Pipe::open(key, channels, frames, rate, true)?,
            seq: 0,
            last_completed: 0,
            pending: false,
            skipped: false,
            speakers_silent: false,
            return_wait: match timeout_ms {
                Some(ms) => ReturnWait::Fixed(Duration::from_millis(ms as u64)),
                None => ReturnWait::Realtime {
                    budget: return_budget(frames, rate),
                    timer: own(unsafe {
                        CreateWaitableTimerExW(
                            None,
                            None,
                            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                            TIMER_ALL_ACCESS.0,
                        )
                    })
                    .ok(),
                },
            },
        })
    }
    pub fn state(&self) -> u64 {
        self.pipe.get(CLAIM)
    }
    pub fn capabilities(&self, c: Capabilities) {
        self.pipe
            .put(LIMITS, (c.min as u64) << 32 | c.max as u32 as u64);
        self.pipe
            .put(OPTIONS, (c.rates as u64) << 32 | c.step as u32 as u64);
    }
    pub fn ask_driver(&self) -> Result<()> {
        if !self.primary || !matches!(self.state(), 1 | 3) {
            return Err(Error::Init);
        }
        let generation = (SERIAL.fetch_add(1, Relaxed) & 0xffff_ffff) << 3;
        self.pipe
            .word(CHANGE)
            .try_update(std::sync::atomic::Ordering::AcqRel, Acquire, |v| {
                matches!(v, 0 | DECLINED).then_some(generation | ASK)
            })
            .map_err(|_| Error::Busy)?;
        self.notify(DRIVER_NOTICE);
        Ok(())
    }
    pub fn driver_reply(&self, expired: bool) -> DriverReply {
        let slot = self.pipe.word(CHANGE);
        loop {
            let v = slot.load(Acquire);
            if v >= DECLINED {
                return DriverReply::Timeout;
            }
            let result = match v & 7 {
                RELEASED => DriverReply::Released,
                REFUSED => DriverReply::Refused,
                ASK | ACCEPTED if !expired => return DriverReply::Waiting,
                _ => DriverReply::Timeout,
            };
            // Claim the handoff before dropping the graph lock. A timeout on
            // the DAW side must not revive the old session once opening begins.
            let next = if result == DriverReply::Released {
                (v & !7) | OPENING
            } else {
                0
            };
            if slot
                .compare_exchange(v, next, std::sync::atomic::Ordering::AcqRel, Acquire)
                .is_ok()
            {
                return result;
            }
        }
    }
    pub fn change(&self, allowed: bool) -> Option<(u32, i32)> {
        let word = self.pipe.word(CHANGE);
        let v = word.load(Acquire);
        if v & PENDING == 0 {
            return None;
        }
        let rate = ((v >> 32) & 0x7fff_ffff) as u32;
        let size = v as i32;
        let caps = self.pipe.capabilities();
        let accept = allowed
            && self.primary
            && self.state() == 3
            && ((size == self.pipe.frames as i32 && caps.supports(rate as f64))
                || (rate as f64 == f64::from_bits(self.pipe.get(RATE)) && caps.accepts(size)));
        word.compare_exchange(
            v,
            if accept { BUSY } else { DECLINED },
            std::sync::atomic::Ordering::AcqRel,
            Acquire,
        )
        .ok()?;
        accept.then_some((rate, size))
    }
    pub fn widths(&self, input: usize, output: usize) {
        self.pipe
            .put(WIDTHS, ((input as u64) << 32) | output as u64);
    }
    pub fn completed(&self) -> u64 {
        if self.has_return() {
            self.seq
        } else {
            self.last_completed
        }
    }
    fn has_return(&self) -> bool {
        self.pipe.get(FINISHED) == self.seq && self.pipe.get(CLIENT_FLAGS) & CANCELLED == 0
    }
    // A replacement is published only once per pipe. Retain the reset bit for
    // older clients and pack the new format into unused high bits atomically.
    pub fn replaced(&self, rate: u32, frames: u32) {
        let hz = if rate as f64 != f64::from_bits(self.pipe.get(RATE)) {
            rate
        } else {
            0
        };
        let size = if frames as usize != self.pipe.frames {
            frames
        } else {
            0
        };
        let payload = if hz <= 0xff_ffff && size <= 0xff_ffff {
            (u64::from(hz) << 40) | (u64::from(size) << 16)
        } else {
            0
        };
        self.pipe
            .word(NOTICES)
            .fetch_or(payload | (1 << 3), Release);
        signal(&self.pipe.request);
    }
    pub fn notify(&self, bits: u32) {
        self.pipe.word(NOTICES).fetch_or(bits as u64, Release);
        signal(&self.pipe.request);
    }
    pub fn latency(&self, input: i32, output: i32) {
        self.pipe.put(LATENCY, input as u64);
        self.pipe.put(LATENCY + 1, output as u64);
    }
    pub fn publish(
        &mut self,
        physical: &[f64],
        speakers: Option<&[f64]>,
        half: usize,
        direct: i32,
        stamp: u64,
        position: u64,
        looper: Option<&[f64]>,
    ) {
        let p = &self.pipe;
        self.pending = false;
        self.skipped = false;
        if p.get(CLAIM) != 1 {
            return;
        }
        if p.get(FINISHED) != self.seq {
            self.skipped = true;
            return;
        }
        let flags = p.get(CLIENT_FLAGS);
        if flags & CANCELLED == 0 {
            self.last_completed = self.seq;
        }
        p.send(BASE, physical);
        if let Some(data) = speakers {
            p.send(BASE + p.n(), data);
            self.speakers_silent = false;
        } else if !self.speakers_silent {
            // Only the server writes this bank. Clear once on transition to silence.
            for i in BASE + p.n()..p.output() {
                p.word(i).store(0, Relaxed)
            }
            self.speakers_silent = true;
        }
        if let Some(data) = looper.filter(|_| flags & HAS_LOOPER != 0) {
            p.send(p.loop_in(), data);
            p.put(LOOP_ACTIVE, 1);
        } else {
            p.put(LOOP_ACTIVE, 0);
        }
        // The lower 32 bits remain the ASIO buffer index, including for older readers.
        p.put(HALF, half as u64);
        p.put(DIRECT, direct as u64);
        p.put(STAMP, stamp);
        p.put(POSITION, position);
        self.seq = self.seq.wrapping_add(1);
        p.put(REQUEST, self.seq);
        self.pending = true;
        signal(&p.request)
    }
    pub fn collect(
        &mut self,
        started: Instant,
        output: &mut [f64],
        capture: Option<&mut [f64]>,
        looper: Option<&mut [f64]>,
    ) -> bool {
        if !self.pending {
            return std::mem::take(&mut self.skipped);
        }
        self.pending = false;
        let p = &self.pipe;
        while p.get(FINISHED) != self.seq {
            if p.get(CLAIM) != 1 || !self.return_wait.wait(p, self.seq, started) {
                break;
            }
        }
        // A late block is discarded. Its slot cannot be reused until the
        // client has finished, so an old signal never enters a newer block.
        if self.has_return() {
            p.receive(p.output(), output, true);
            if let Some(dst) = looper.filter(|_| p.get(LOOP_ACTIVE) == 1) {
                p.receive(p.loop_out(), dst, true);
            }
            if let Some(dst) = capture {
                p.receive(p.output() + p.n(), dst, true)
            }
            false
        } else {
            p.get(CLAIM) == 1
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.pipe.put(CLOSED, 1);
        signal(&self.pipe.request)
    }
}

pub struct Remote {
    claimed: bool,
    pipe: Pipe,
    passthrough: bool,
    inputs: [Matrix; 2],
    speakers: [Matrix; 2],
    capture: [Matrix; 2],
    physical: Vec<f64>,
    wdm: Vec<f64>,
    scratch: Vec<f64>,
    mix: Vec<f64>,
    output: Vec<f64>,
    direct: Vec<f64>,
    looper: Option<Loop>,
}
#[derive(Clone, Copy)]
pub struct Block {
    pub reset: bool,
    pub sequence: u64,
    pub half: i32,
    pub direct: i32,
    pub timestamp: u64,
    pub position: u64,
}
impl Remote {
    pub fn open(
        key: Key,
        channels: usize,
        frames: usize,
        rate: f64,
        profile: &Profile,
    ) -> Result<Self> {
        let mut r = Self::reserve(key, channels, frames, rate, profile)?;
        r.enable()?;
        Ok(r)
    }
    pub fn reserve(
        key: Key,
        channels: usize,
        frames: usize,
        rate: f64,
        profile: &Profile,
    ) -> Result<Self> {
        let pipe = Pipe::open(key, channels, frames, rate, false)?;
        let n = pipe.n();
        let input = |k| Matrix::shared_input(profile, 1, k).map_err(|_| Error::InvalidConfig);
        let speaker =
            |k| Matrix::from_profile(profile, 2, k, false).map_err(|_| Error::InvalidConfig);
        let inputs = [input(0)?, input(1)?];
        let speakers = [speaker(0)?, speaker(1)?];
        let capture = [
            Matrix::from_profile(profile, 3, 0, true).map_err(|_| Error::InvalidConfig)?,
            Matrix::from_profile(profile, 3, 1, true).map_err(|_| Error::InvalidConfig)?,
        ];
        let passthrough = inputs[0].is_identity(channels)
            && inputs[1].is_empty()
            && speakers.iter().chain(&capture).all(Matrix::is_empty);
        let mut remote = Self {
            claimed: false,
            pipe,
            passthrough,
            inputs,
            speakers,
            capture,
            physical: zeros(n)?,
            wdm: zeros(32 * frames)?,
            scratch: zeros(n.max(32 * frames))?,
            mix: zeros(n)?,
            output: zeros(n)?,
            direct: zeros(n)?,
            looper: None,
        };
        remote
            .pipe
            .word(CLAIM)
            .try_update(std::sync::atomic::Ordering::AcqRel, Acquire, |v| {
                matches!(v, 0 | 2).then_some(3)
            })
            .map_err(|_| Error::Busy)?;
        remote.claimed = true;
        remote.pipe.put(NOTICES, 0);
        Ok(remote)
    }
    pub fn capabilities(&self) -> Capabilities {
        self.pipe.capabilities()
    }
    // Called only during serialized IASIO setup, never from a render callback.
    pub fn request_change(&self, hz: u32, n: i32) -> bool {
        if self.pipe.get(CLAIM) != 3 || self.pipe.get(CLOSED) != 0 {
            return false;
        }
        let word = self.pipe.word(CHANGE);
        let v = PENDING | ((hz as u64) << 32) | n as u32 as u64;
        if word
            .try_update(std::sync::atomic::Ordering::AcqRel, Acquire, |old| {
                matches!(old, 0 | DECLINED).then_some(v)
            })
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && word.load(Acquire) == v {
            std::thread::sleep(Duration::from_millis(3));
        }
        // Withdraw an unclaimed request so a delayed UI cannot reset a later session.
        matches!(
            word.compare_exchange(v, 0, std::sync::atomic::Ordering::AcqRel, Acquire),
            Err(BUSY)
        )
    }
    pub fn widths(&self) -> [i32; 2] {
        let v = self.pipe.get(WIDTHS);
        let counts = [v >> 32, v & 0xffffffff];
        if v == 0 || counts.iter().any(|&n| n > self.pipe.channels as u64) {
            return [self.pipe.channels as i32; 2];
        }
        counts.map(|n| n as i32)
    }
    pub fn answer_driver(&self, reset: impl FnOnce() -> bool) {
        let slot = self.pipe.word(CHANGE);
        let v = slot.load(Acquire);
        if v >= DECLINED || v & 7 != ASK {
            return;
        }
        let reply = if reset() { ACCEPTED } else { REFUSED };
        let _ = slot.compare_exchange(
            v,
            (v & !7) | reply,
            std::sync::atomic::Ordering::AcqRel,
            Acquire,
        );
    }
    // Only on the IASIO control thread after halting and releasing the buffers.
    // A DAW may query the new format immediately when disposeBuffers returns.
    pub fn release_driver(&self) -> bool {
        let slot = self.pipe.word(CHANGE);
        let v = slot.load(Acquire);
        if v >= DECLINED || v & 7 != ACCEPTED {
            return false;
        }
        let released = (v & !7) | RELEASED;
        if slot
            .compare_exchange(v, released, std::sync::atomic::Ordering::AcqRel, Acquire)
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.pipe.get(CLOSED) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Cancel only an unclaimed release. Once the host owns it, the old
        // format is invalid even if the new driver is still opening.
        slot.compare_exchange(released, 0, std::sync::atomic::Ordering::AcqRel, Acquire)
            .is_err()
            || self.pipe.get(CLOSED) != 0
    }
    pub fn take_notices(&self) -> u32 {
        self.take_events().0
    }
    pub fn take_events(&self) -> (u32, u32, i32) {
        let flags = self.pipe.word(NOTICES).swap(0, Acquire);
        (
            (flags & 0xffff) as u32,
            (flags >> 40) as u32,
            ((flags >> 16) & 0xff_ffff) as i32,
        )
    }
    pub fn latency(&self) -> [i32; 2] {
        [
            self.pipe.get(LATENCY) as i32,
            self.pipe.get(LATENCY + 1) as i32,
        ]
    }
    pub fn set_looper(&mut self, profile: &Profile) -> Result<()> {
        if self.pipe.get(CLAIM) != 3 {
            return Err(Error::Busy);
        }
        self.looper = Some(Loop::new(profile, self.pipe.frames)?);
        self.passthrough = false;
        Ok(())
    }
    pub fn wake_handle(&self) -> Wake {
        Wake(self.pipe.request.clone())
    }
    fn capability_flags(&self) -> u64 {
        if self.looper.is_some() {
            HAS_LOOPER
        } else {
            0
        }
    }
    pub fn enable(&mut self) -> Result<()> {
        if self.pipe.get(CLOSED) != 0 {
            return Err(Error::Init);
        }
        let p = &self.pipe;
        let request = p.get(REQUEST);
        // Resuming can release an unprocessed request. Keep its cancellation
        // across repeated pauses until a real return replaces it. LOOP_ACTIVE
        // belongs to the host and may still describe a completed return.
        let mut flags = self.capability_flags();
        if request != p.get(FINISHED) || p.get(CLIENT_FLAGS) & CANCELLED != 0 {
            flags |= CANCELLED;
        }
        p.put(CLIENT_FLAGS, flags);
        p.put(FINISHED, request);
        p.put(CLAIM, 1);
        Ok(())
    }
    pub fn pause(&mut self) {
        self.pipe.put(CLAIM, 3);
        signal(&self.pipe.done)
    }
    pub fn process(&mut self, process: impl FnOnce(Block, &[f64], &mut [f64])) -> Result<bool> {
        self.process_until(|| false, process)
    }
    pub fn process_until(
        &mut self,
        stopped: impl Fn() -> bool,
        process: impl FnOnce(Block, &[f64], &mut [f64]),
    ) -> Result<bool> {
        let p = &self.pipe;
        let until = Instant::now() + Duration::from_millis(500);
        let seq = loop {
            if stopped() || p.get(NOTICES) != 0 {
                return Ok(false);
            }
            if p.get(CLOSED) != 0 {
                // A reset may have arrived between the notices and closed loads.
                if p.get(NOTICES) != 0 {
                    return Ok(false);
                }
                return Err(Error::Init);
            }
            let s = p.get(REQUEST);
            if s != p.get(FINISHED) {
                break s;
            }
            if !wait(&p.request, until) {
                return Ok(false);
            }
        };
        if self.passthrough {
            p.receive(BASE, &mut self.mix, false);
            // Preserve the routed path's addition of positive zero, including -0.0.
            for sample in &mut self.mix {
                *sample += 0.;
            }
        } else {
            p.receive(BASE, &mut self.physical, false);
            p.receive(BASE + p.n(), &mut self.wdm, false);
            for (k, dst) in [&mut self.mix, &mut self.direct].into_iter().enumerate() {
                self.inputs[k]
                    .render(p.frames, &self.physical, dst)
                    .map_err(|_| Error::BadBuffers)?;
                self.speakers[k]
                    .render(p.frames, &self.wdm, &mut self.scratch[..p.n()])
                    .map_err(|_| Error::BadBuffers)?;
                for (x, y) in dst.iter_mut().zip(&self.scratch) {
                    *x += *y
                }
            }
        }
        let looping = p.get(LOOP_ACTIVE) == 1;
        if let Some(l) = self.looper.as_mut().filter(|_| looping) {
            p.receive(p.loop_in(), &mut l.last, false);
            l.mix(p.frames, &mut self.mix, &mut self.direct);
        }
        self.output.fill(0.);
        process(
            Block {
                sequence: seq,
                half: p.get(HALF) as i32,
                reset: p.get(HALF) >> 32 == 1,
                direct: p.get(DIRECT) as i32,
                timestamp: p.get(STAMP),
                position: p.get(POSITION),
            },
            &self.mix,
            &mut self.output,
        );
        if p.get(CLOSED) != 0 {
            return Err(Error::Init);
        }
        if self.passthrough {
            // The zero-initialized WDM return still goes to the host on every block.
            for sample in &mut self.output {
                *sample += 0.;
            }
        } else {
            for (x, y) in self.output.iter_mut().zip(&self.direct) {
                *x += *y
            }
            self.capture[0]
                .render(p.frames, &self.mix, &mut self.wdm)
                .map_err(|_| Error::BadBuffers)?;
            self.capture[1]
                .render(p.frames, &self.output, &mut self.scratch[..32 * p.frames])
                .map_err(|_| Error::BadBuffers)?;
            for (x, y) in self.wdm.iter_mut().zip(&self.scratch) {
                *x += *y
            }
        }
        if let Some(l) = self.looper.as_mut().filter(|_| looping) {
            l.render(p.frames, &self.mix, &self.output);
            p.send(p.loop_out(), &l.last);
        }
        p.send(p.output(), &self.output);
        p.send(p.output() + p.n(), &self.wdm);
        p.put(CLIENT_FLAGS, self.capability_flags());
        p.put(FINISHED, seq);
        signal(&p.done);
        Ok(true)
    }
}
impl Drop for Remote {
    fn drop(&mut self) {
        if self.claimed {
            self.pipe.put(CLAIM, 2);
            signal(&self.pipe.done)
        }
    }
}

#[cfg(test)]
mod configuration_tests {
    use super::*;
    fn empty_profile() -> Profile {
        let mut raw = vec![0xff; 5 * 0x8128];
        for (i, b) in raw.chunks_exact_mut(0x8128).enumerate() {
            for (dst, val) in b
                .chunks_exact_mut(4)
                .zip([0x404a7f_u32, 0x8128, i as u32 + 1, 256])
            {
                dst.copy_from_slice(&val.to_le_bytes());
            }
        }
        Profile::parse(raw).unwrap()
    }
    fn return_profile() -> Profile {
        let mut profile = empty_profile();
        for group in [3, 5] {
            profile
                .set(asio_link_core::oas::Route {
                    group,
                    bank: 1,
                    row: 0,
                    column: 0,
                    level: 256,
                })
                .unwrap();
        }
        profile
    }

    fn direct_profile(channels: usize) -> Profile {
        use asio_link_core::oas::Route;
        let mut profile = empty_profile();
        for i in 0..channels as u8 {
            profile
                .set(Route {
                    group: 1,
                    bank: 0,
                    row: i,
                    column: i,
                    level: 256,
                })
                .unwrap();
        }
        profile
    }

    #[test]
    #[ignore = "local timing, no audio devices"]
    fn measure_direct_roundtrip() {
        for (channels, frames) in [(32, 64), (32, 256), (64, 256)] {
            let mut peer = Peer::new(channels, frames, 48000., Some(0)).unwrap();
            peer.primary = true;
            let mut remote = Remote::open(
                peer.key,
                channels,
                frames,
                48000.,
                &direct_profile(channels),
            )
            .unwrap();
            let input = vec![0.25; channels * frames];
            let mut output = vec![0.; input.len()];
            let mut capture = vec![0.; 32 * frames];
            let mut times = [0; 9];
            let mut split = [[0u128; 9]; 3];
            for (j, time) in times.iter_mut().enumerate() {
                let start = Instant::now();
                for i in 0..512 {
                    let t0 = Instant::now();
                    peer.publish(&input, None, i % 2, 1, 0, 0, None);
                    let t1 = Instant::now();
                    assert!(remote
                        .process(|_, src, dst| dst.copy_from_slice(src))
                        .unwrap());
                    let t2 = Instant::now();
                    assert!(!peer.collect(start, &mut output, Some(&mut capture), None));
                    let t3 = Instant::now();
                    split[0][j] += (t1 - t0).as_nanos();
                    split[1][j] += (t2 - t1).as_nanos();
                    split[2][j] += (t3 - t2).as_nanos();
                }
                *time = start.elapsed().as_nanos() / 512;
            }
            assert!(output.iter().all(|&x| x == 0.25 * 512. * 9.));
            assert!(capture.iter().all(|&x| x == 0.));
            times.sort_unstable();
            println!(
                "{channels} channels x {frames}: {} ns/block [publish, process, collect] {:?}",
                times[4],
                split.map(|mut a| {
                    a.sort();
                    a[4] / 512
                })
            );
        }
    }

    #[test]
    fn passthrough_requires_exact_routes_and_no_looper() {
        use asio_link_core::oas::Route;
        let peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
        let reserve = |p: &Profile| Remote::reserve(peer.key, 2, 64, 48000., p).unwrap();
        for (group, bank, level) in [
            (1, 0, 128),
            (1, 0, -1),
            (1, 1, 256),
            (2, 0, 256),
            (2, 1, 256),
            (3, 0, 256),
            (3, 1, 256),
        ] {
            let mut profile = direct_profile(2);
            profile
                .set(Route {
                    group,
                    bank,
                    row: 0,
                    column: 0,
                    level,
                })
                .unwrap();
            assert!(!reserve(&profile).passthrough);
        }
        let mut remote = reserve(&direct_profile(2));
        assert!(remote.passthrough);
        remote.set_looper(&return_profile()).unwrap();
        assert!(!remote.passthrough);
    }

    #[test]
    fn passthrough_matches_full_mix_bit_for_bit() {
        for channels in [2, 32, 64] {
            let frames = 64;
            let input: Vec<_> = (0..channels * frames)
                .map(|i| {
                    [
                        -0.,
                        0.,
                        -1.5,
                        0.125,
                        f64::from_bits(1),
                        f64::INFINITY,
                        f64::NAN,
                    ][i % 7]
                })
                .collect();
            let run = |fast| {
                let mut peer = Peer::new(channels, frames, 48000., Some(0)).unwrap();
                let mut remote = Remote::open(
                    peer.key,
                    channels,
                    frames,
                    48000.,
                    &direct_profile(channels),
                )
                .unwrap();
                assert!(remote.passthrough);
                remote.passthrough = fast;
                let mut bits = Vec::new();
                let speakers = vec![0.75; 32 * frames];
                for half in 0..2 {
                    peer.publish(&input, Some(&speakers), half, 1, 0, 0, None);
                    assert!(remote
                        .process(|_, src, dst| {
                            bits.extend(src.iter().map(|x| x.to_bits()));
                            dst.copy_from_slice(&input);
                        })
                        .unwrap());
                    let p = &peer.pipe;
                    bits.extend((p.output()..p.loop_in()).map(|i| p.get(i)));
                }
                bits
            };
            assert_eq!(run(true), run(false));
        }
    }

    #[test]
    fn direct_and_routed_returns_share_no_stale_audio() {
        use asio_link_core::oas::Route;
        const F: usize = 64;
        let mut peer = Peer::new(32, F, 48000., Some(0)).unwrap();
        let input: Vec<_> = (0..32 * F)
            .map(|i| [-0., 0.125, -0.75, 1.5][i % 4])
            .collect();
        let speakers = vec![0.25; 32 * F];
        let loop_in = vec![0.5; LOOP_CHANNELS * F];
        let bits = |xs: &[f64]| xs.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        for routed in [true, false, true] {
            let mut profile = direct_profile(32);
            let mut route = |group, bank| {
                profile
                    .set(Route {
                        group,
                        bank,
                        row: 0,
                        column: 0,
                        level: 256,
                    })
                    .unwrap()
            };
            if routed {
                route(2, 0);
                route(3, 1);
                route(4, 0);
                route(5, 1);
            }
            let mut remote = Remote::reserve(peer.key, 32, F, 48000., &profile).unwrap();
            if routed {
                remote.set_looper(&profile).unwrap();
            }
            remote.enable().unwrap();
            for half in 0..2 {
                let wdm = (routed && half == 0).then_some(speakers.as_slice());
                peer.publish(&input, wdm, half, 1, 0, 0, Some(&loop_in));
                let mut expected = input.clone();
                for (i, x) in expected.iter_mut().enumerate() {
                    *x += if i < F && wdm.is_some() { 0.25 } else { 0. };
                    if routed && i < F {
                        *x += 0.5;
                    }
                }
                assert!(remote
                    .process(|_, src, dst| {
                        assert_eq!(bits(src), bits(&expected));
                        dst.copy_from_slice(src);
                        dst[1] = -0.;
                    })
                    .unwrap());
                expected[1] = 0.;
                let mut output = vec![0.; 32 * F];
                peer.pipe.receive(peer.pipe.output(), &mut output, false);
                assert_eq!(bits(&output), bits(&expected));
                output.fill(0.125);
                let mut capture = vec![0.125; 32 * F];
                let mut feedback = vec![0.; LOOP_CHANNELS * F];
                assert!(!peer.collect(
                    Instant::now(),
                    &mut output,
                    Some(&mut capture),
                    Some(&mut feedback)
                ));
                for i in 0..32 * F {
                    assert_eq!(output[i].to_bits(), (0.125 + expected[i]).to_bits());
                    let sample = if routed && i < F { expected[i] } else { 0. };
                    assert_eq!(capture[i].to_bits(), (0.125 + sample).to_bits());
                    assert_eq!(feedback[i].to_bits(), sample.to_bits());
                }
            }
        }
    }

    #[test]
    fn only_short_realtime_waits_get_a_bounded_wake_margin() {
        for (remaining, delay) in [
            (0, 0),
            (500, 500),
            (501, 201),
            (2000, 1700),
            (2999, 2699),
            (3000, 3000),
            (5000, 5000),
        ] {
            assert_eq!(
                timer_delay(Duration::from_micros(remaining)),
                Duration::from_micros(delay)
            );
        }
    }

    #[test]
    fn realtime_peers_share_the_callback_budget() {
        for rate in [44100., 48000., 96000.] {
            for frames in [64, 128, 256, 512] {
                let period = Duration::from_secs_f64(frames as f64 / rate);
                let budget = return_budget(frames, rate);
                assert!(budget >= period / 2 && budget <= period - period / 5);
                let mut peer = Peer::new(2, frames, rate, None).unwrap();
                let mut audio = vec![0.; 2 * frames];
                peer.pipe.put(CLAIM, 1);
                peer.publish(&audio, None, 0, 0, 0, 0, None);
                // Even a signalled event must not renew an exhausted deadline.
                signal(&peer.pipe.done);
                assert!(peer.collect(Instant::now() - period, &mut audio, None, None));
                assert_eq!(
                    unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
                    WAIT_OBJECT_0
                );
            }
        }
    }

    #[test]
    #[ignore = "local timing with simulated microphone, DAW and WDM"]
    fn measure_daw_margin() {
        use crate::probe::Probe;
        for (rate, frames) in [
            (96000, 64),
            (48000, 64),
            (96000, 128),
            (48000, 128),
            (44100, 128),
            (96000, 256),
            (48000, 256),
        ] {
            let period = Duration::from_secs_f64(frames as f64 / rate as f64);
            for stalled in [true, false] {
                let mut bytes = direct_profile(32).bytes().to_vec();
                for b in bytes.chunks_exact_mut(0x8128) {
                    b[0x8010..].fill(0);
                }
                let probe =
                    Probe::configured(Profile::parse(bytes).unwrap(), rate, frames).unwrap();
                let key = probe.stream().add_realtime_daw(false, false).unwrap();
                let remote =
                    Remote::open(key, 32, frames, rate as f64, &direct_profile(32)).unwrap();
                let samples = std::env::var("ASIO_BENCH_BLOCKS")
                    .ok()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(100)
                    .clamp(100, 10000);
                let mut metrics = Vec::with_capacity(samples);
                let mut lost = 0;
                let mut before = probe.stream().poll().unwrap().timing;
                std::thread::scope(|scope| {
                    let mut probe = probe;
                    let mut late = Some(remote);
                    if !stalled {
                        let mut client = late.take().unwrap();
                        scope.spawn(move || {
                            while client
                                .process(|_, input, out| {
                                    let start = Instant::now();
                                    while start.elapsed() < period * 2 / 5 {
                                        std::hint::spin_loop();
                                    }
                                    out[0] = input[0] * 0.5;
                                })
                                .is_ok()
                            {}
                        });
                    }
                    for i in 0..samples + 5 {
                        let start = Instant::now();
                        let result = probe.measure(0).unwrap();
                        let t = probe.stream().poll().unwrap().timing;
                        if i >= 5 {
                            if !stalled && result[32] != 0.5 {
                                lost += 1;
                                assert!(
                                    t.missed > before.missed,
                                    "unexpected mic return {}",
                                    result[32]
                                );
                            }
                            let tail = t.wdm_write + t.output;
                            metrics.push((
                                t.processing,
                                tail,
                                t.missed - before.missed,
                                t.overruns - before.overruns,
                            ));
                        }
                        before = t;
                        if let Some(client) = &mut late {
                            // Acknowledge only after the callback, so each block waits.
                            assert!(client.process(|_, _, _| {}).unwrap());
                        } else {
                            std::thread::sleep(period.saturating_sub(start.elapsed()));
                        }
                    }
                    probe.stream().remove_peer(key).unwrap();
                });
                metrics.sort_unstable();
                // Spare microseconds after the whole callback at p95.
                let mut tails: Vec<_> = metrics.iter().map(|t| t.1).collect();
                tails.sort_unstable();
                let p95 = (samples * 95).div_ceil(100) - 1;
                let tail = tails[p95];
                let margin = period.as_micros() as i64 - metrics[p95].0 as i64;
                let missed: u64 = metrics.iter().map(|t| t.2).sum();
                let over: u64 = metrics.iter().map(|t| t.3).sum();
                if stalled {
                    assert_eq!(missed, samples as u64);
                } else {
                    assert_eq!(lost, missed);
                }
                println!("MARGIN {rate} {frames} {stalled} {margin} {tail} {missed} {over}");
            }
        }
    }

    #[test]
    #[ignore = "local timing, no audio devices"]
    fn measure_peer_deadlines() {
        let profile = return_profile();
        for rate in [44100., 48000., 96000.] {
            for frames in [64, 128, 256, 512] {
                let period = Duration::from_secs_f64(frames as f64 / rate);
                for count in [1, 3] {
                    let mut peers = Vec::new();
                    let mut workers = Vec::new();
                    let new_peer = |index| {
                        let timeout = std::env::var_os("ASIO_BENCH_LEGACY").map(|_| {
                            let ms = period.as_secs_f64() * 1000.;
                            if index == 0 {
                                ms.ceil() as u32
                            } else {
                                ms.floor().max(1.) as u32
                            }
                        });
                        Peer::new(32, frames, rate, timeout).unwrap()
                    };
                    for index in 0..count {
                        let peer = new_peer(index);
                        let mut remote =
                            Remote::open(peer.key, 32, frames, rate, &profile).unwrap();
                        workers.push(std::thread::spawn(move || {
                            while remote.process(|_, _, out| out[0] = 0.125).is_ok() {}
                        }));
                        peers.push(peer);
                    }
                    let src = vec![0.; 32 * frames];
                    let mut dst = src.clone();
                    let mut misses = 0;
                    for i in 0..105 {
                        let start = Instant::now();
                        for peer in &mut peers {
                            peer.publish(&src, None, 0, 0, 0, 0, None);
                        }
                        for peer in &mut peers {
                            if peer.collect(start, &mut dst, None, None) && i >= 5 {
                                misses += 1;
                            }
                        }
                        std::thread::sleep(period.saturating_sub(start.elapsed()));
                    }
                    // Stop responding, releasing each slot only after the deadline.
                    drop(peers);
                    for worker in workers {
                        worker.join().unwrap();
                    }
                    let mut peers = Vec::new();
                    for index in 0..count {
                        let peer = new_peer(index);
                        peer.pipe.put(CLAIM, 1);
                        peers.push(peer);
                    }
                    let mut times = Vec::new();
                    for _ in 0..21 {
                        let start = Instant::now();
                        for peer in &mut peers {
                            peer.publish(&src, None, 0, 0, 0, 0, None);
                        }
                        for peer in &mut peers {
                            assert!(peer.collect(start, &mut dst, None, None));
                            peer.pipe.put(FINISHED, peer.seq);
                        }
                        times.push(start.elapsed());
                    }
                    times.sort();
                    println!(
                        "BENCH {rate} {frames} {count} {} {} {} {} {misses}",
                        period.as_micros(),
                        times[10].as_micros(),
                        times[19].as_micros(),
                        times.iter().filter(|&&t| t >= period).count()
                    );
                }
            }
        }
    }

    #[test]
    fn pause_discards_only_unprocessed_returns() {
        let profile = return_profile();
        for frames in [64, 128, 256] {
            let mut peer = Peer::new(32, frames, 48000., Some(0)).unwrap();
            let key = peer.key;
            let connect = || {
                let mut r = Remote::reserve(key, 32, frames, 48000., &profile).unwrap();
                r.set_looper(&profile).unwrap();
                r.enable().unwrap();
                r
            };
            let mut daw = connect();
            let input = vec![0.; 32 * frames];
            let loop_in = vec![0.; 64 * frames];
            for (seq, sample, completed) in [
                (1, Some(0.75), 1),
                (2, None, 1),
                (3, None, 1),
                (4, Some(0.25), 4),
                (5, Some(0.5), 5),
            ] {
                peer.publish(&input, None, 0, 0, 0, 0, Some(&loop_in));
                if let Some(value) = sample {
                    assert!(daw
                        .process(|block, _, out| {
                            assert_eq!(block.sequence, seq);
                            out[0] = value
                        })
                        .unwrap());
                }
                match seq {
                    2 | 4 => {
                        for _ in 0..2 {
                            daw.pause();
                            daw.enable().unwrap();
                        }
                    }
                    3 => {
                        drop(daw);
                        daw = connect();
                    }
                    _ => {}
                }
                // The destination already contains another client's contribution.
                let mut out = vec![0.125; input.len()];
                let mut mix = out.clone();
                let mut looping = vec![0.125; loop_in.len()];
                let missed =
                    peer.collect(Instant::now(), &mut out, Some(&mut mix), Some(&mut looping));
                assert_eq!(
                    [out[0], mix[0], looping[0]],
                    [0.125 + sample.unwrap_or(0.); 3],
                    "block {seq}"
                );
                assert_eq!(missed, sample.is_none());
                assert_eq!(peer.completed(), completed);
            }
        }
    }

    #[test]
    fn supported_sizes_and_rates() {
        let mut c = Capabilities {
            min: 64,
            max: 1024,
            step: -1,
            rates: 1 << RATES.iter().position(|&r| r == 48000).unwrap(),
        };
        assert!(c.supports(48000.) && !c.supports(44100.) && !c.supports(f64::NAN));
        assert!(c.accepts(256) && !c.accepts(257) && !c.accepts(2048));
        c.step = 16;
        assert!(c.accepts(80) && !c.accepts(81));
    }
    #[test]
    fn missed_returns_exclude_paused_and_reject_stale_audio() {
        let mut peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
        let mut out = [0.; 128];
        for (claim, finish, miss) in [
            (0, false, false),
            (1, false, true),
            (1, true, true),
            (1, true, false),
            (2, false, false),
        ] {
            peer.pipe.put(CLAIM, claim);
            peer.publish(&[0.; 128], None, 0, 0, 0, 0, None);
            if finish {
                peer.pipe.send(peer.pipe.output(), &[0.5; 128]);
                peer.pipe.put(FINISHED, peer.seq);
            }
            assert_eq!(peer.collect(Instant::now(), &mut out, None, None), miss);
        }
        assert_eq!(out, [0.5; 128]);
    }
    #[test]
    fn separate_counts_and_rejected_change() {
        let mut peer = Peer::new(16, 64, 48000., Some(20)).unwrap();
        peer.primary = true;
        peer.widths(8, 16);
        peer.capabilities(Capabilities {
            min: 64,
            max: 512,
            step: -1,
            rates: 0,
        });
        let p = Pipe::open(peer.key, 16, 64, 48000., false).unwrap();
        assert_eq!(p.get(WIDTHS), 8 << 32 | 16);
        p.put(CLAIM, 3);
        for (size, allowed, ok) in [(128, false, false), (123, true, false), (128, true, true)] {
            p.put(CHANGE, PENDING | (48000 << 32) | size);
            assert_eq!(peer.change(allowed), ok.then_some((48000, size as i32)));
            assert_eq!(p.get(CHANGE), if ok { BUSY } else { DECLINED });
        }
    }
}
