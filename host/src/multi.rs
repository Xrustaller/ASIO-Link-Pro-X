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
// Transient state used only by clients holding the exclusive owner event.
// Legacy clients can still reserve only unclaimed (0) or released (2) slots.
const CLAIM_HANDOFF: u64 = 4;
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
// This completed return has no MIX routes. Older peers leave the bit clear.
const SILENT_CAPTURE: u64 = 4;
// A live owner keeps a named event open. Older clients leave this bit clear.
const OWNER_EVENT: u64 = 8;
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

fn pipe_name(key: Key, suffix: &str) -> HSTRING {
    HSTRING::from(format!(
        "Local\\AsioRust-{:032x}-{suffix}",
        u128::from_le_bytes(key)
    ))
}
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
mod deadline;
#[cfg(test)]
use deadline::timer_delay;
use deadline::{return_budget, wait, ReturnWait};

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
        let name = |suffix: &str| pipe_name(key, suffix);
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
    fn mapped(&self) -> &[AtomicU64] {
        // SAFETY: open maps exactly words * 8 bytes at Windows allocation
        // granularity. No borrowed view outlives the mapping. All participants
        // access these aligned words atomically, including the sample planes.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast(), self.words) }
    }
    fn word(&self, index: usize) -> &AtomicU64 {
        &self.mapped()[index]
    }
    fn bank(&self, start: usize, len: usize) -> &[AtomicU64] {
        // Check the whole range once without unchecked start + len arithmetic.
        &self.mapped()[start..][..len]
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
        for (dst, x) in self.bank(start, data.len()).iter().zip(data) {
            dst.store(x.to_bits(), Relaxed)
        }
    }
    fn receive(&self, start: usize, data: &mut [f64], add: bool) {
        for (src, x) in self.bank(start, data.len()).iter().zip(data) {
            let v = f64::from_bits(src.load(Relaxed));
            if add {
                *x += v
            } else {
                *x = v
            }
        }
    }
}

/// Shared callback metadata for every peer in a single buffer switch.
#[derive(Clone, Copy, Default)]
pub(crate) struct Callback {
    pub half: usize,
    pub direct: i32,
    pub stamp: u64,
    pub position: u64,
}

type LocalRender = Box<dyn FnMut(Block, &[f64], &mut [f64]) -> bool + Send>;

/// One shared MIX sum per block, covering both input and output peers.
/// Leave the previous contents untouched until a client actually contributes.
pub(crate) struct Capture<'a> {
    pub samples: &'a mut [f64],
    pub active: &'a mut bool,
}

pub(crate) struct Peer {
    local: Option<LocalRender>,
    local_blocks: u64,
    pub primary: bool,
    pub to_input: bool,
    pub key: Key,
    pipe: Pipe,
    seq: u64,
    last_completed: u64,
    pending: bool,
    skipped: bool,
    missed_last_return: bool,
    last_owner_check: Option<Instant>,
    busy_checks: u8,
    input_misses: u8,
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
            local: None,
            local_blocks: 0,
            primary: false,
            to_input: false,
            pipe: Pipe::open(key, channels, frames, rate, true)?,
            seq: 0,
            last_completed: 0,
            pending: false,
            skipped: false,
            missed_last_return: false,
            last_owner_check: None,
            busy_checks: 0,
            input_misses: 0,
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
        let ipc = if self.has_return() {
            self.seq
        } else {
            self.last_completed
        };
        ipc.wrapping_add(self.local_blocks)
    }
    fn has_return(&self) -> bool {
        self.return_flags().is_some()
    }
    fn return_flags(&self) -> Option<u64> {
        (self.pipe.get(FINISHED) == self.seq)
            .then(|| self.pipe.get(CLIENT_FLAGS))
            .filter(|flags| flags & CANCELLED == 0)
    }
    // Keep pending control flags, but replace both format fields together.
    // Multiple resets can arrive before the client consumes the first one.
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
            .update(Release, Relaxed, |old| (old & 0xffff) | payload | (1 << 3));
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
    pub fn is_local(&self) -> bool {
        self.local.is_some()
    }

    // Add at this peer's original position in the output sum. The primary
    // input mix is final here and includes any clients routed into the DAW.
    pub fn render_local(&mut self, meta: Callback, input: &[f64], output: &mut [f64]) -> bool {
        if self.state() != 1 {
            return false;
        }
        let Some(render) = self.local.as_mut() else {
            return false;
        };
        let block = Block {
            sequence: self.local_blocks.wrapping_add(1),
            half: meta.half as i32,
            direct: meta.direct,
            timestamp: meta.stamp,
            position: meta.position,
            reset: false,
        };
        if !render(block, input, output) {
            return true;
        }
        self.local_blocks = block.sequence;
        false
    }
    pub fn publish(
        &mut self,
        physical: &[f64],
        speakers: Option<&[f64]>,
        callback: Callback,
        looper: Option<&[f64]>,
    ) {
        let p = &self.pipe;
        let Callback {
            half,
            direct,
            stamp,
            position,
        } = callback;
        self.pending = false;
        self.skipped = false;
        if p.get(CLAIM) != 1 {
            return;
        }
        if p.get(FINISHED) != self.seq {
            self.skipped = true;
            return;
        }
        // A late auto-reset event can still be signalled. Drain it before
        // publishing the next request so it cannot rearm the next wait.
        // FINISHED remains authoritative if SetEvent races this check.
        if self.missed_last_return {
            unsafe {
                let _ = WaitForSingleObject(handle(&p.done), 0);
            }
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
        self.busy_checks = 0;
        signal(&p.request)
    }

    // A previous return can release the slot, but its samples are stale.
    pub(crate) fn retry_primary(&mut self, started: Instant, input: &[f64], meta: Callback) {
        if !self.skipped || !self.primary {
            return;
        }
        let ReturnWait::Realtime { budget, .. } = self.return_wait else {
            return;
        };
        // Keep at least 90% of the original budget for a fresh round trip.
        let cutoff = started + budget / 10;
        if self.pipe.get(FINISHED) != self.seq
            && !deadline::slot_released(&self.pipe, self.seq, budget, cutoff, &mut self.busy_checks)
        {
            return;
        }
        if self.has_return() && Instant::now() <= cutoff {
            self.publish(input, None, meta, None);
        }
    }

    // Only serial dependencies compete with the primary for the same deadline.
    // A single scheduling hiccup must not shorten a healthy client's next wait.
    pub fn collect_input(
        &mut self,
        started: Instant,
        output: &mut [f64],
        capture: Option<Capture<'_>>,
        looper: Option<&mut [f64]>,
        primary_active: bool,
    ) -> bool {
        if !primary_active {
            self.input_misses = 0;
        }
        let missed = self.collect(started, output, capture, looper);
        self.input_misses = if primary_active && missed {
            self.input_misses.saturating_add(1)
        } else {
            0
        };
        missed
    }

    // A client that caught up while the DAW rendered should get its normal
    // deadline back. Never mix that late return into a subsequent block.
    pub fn check_input_recovery(&mut self, started: Instant) {
        if self.input_misses < deadline::INPUT_BACKOFF {
            return;
        }
        // A previous block still owns the slot. Observe its completion, but
        // never spend this block's budget waiting for that stale response.
        if !self.skipped {
            self.return_wait
                .probe_recovery(&self.pipe, self.seq, started, &mut self.input_misses);
        }
        if self.has_return() {
            self.input_misses = 0;
        }
    }

    pub fn collect(
        &mut self,
        started: Instant,
        output: &mut [f64],
        capture: Option<Capture<'_>>,
        looper: Option<&mut [f64]>,
    ) -> bool {
        if !self.to_input {
            self.input_misses = 0;
        }
        if !self.pending {
            // A busy client can pause or disconnect between publish and
            // collect. Count a missed block only while it is still active.
            self.missed_last_return = self.skipped && self.pipe.get(CLAIM) == 1;
            return self.missed_last_return;
        }
        self.pending = false;
        let p = &self.pipe;
        while p.get(FINISHED) != self.seq {
            if p.get(CLAIM) != 1
                || !self.return_wait.wait(
                    p,
                    self.seq,
                    started,
                    self.missed_last_return,
                    self.input_misses,
                )
            {
                break;
            }
        }
        // A late block is discarded. Its slot cannot be reused until the
        // client has finished, so an old signal never enters a newer block.
        if let Some(flags) = self.return_flags() {
            self.missed_last_return = false;
            p.receive(p.output(), output, true);
            if let Some(dst) = looper.filter(|_| p.get(LOOP_ACTIVE) == 1) {
                p.receive(p.loop_out(), dst, true);
            }
            if let Some(dst) = capture.filter(|_| flags & SILENT_CAPTURE == 0) {
                if !*dst.active {
                    dst.samples.fill(0.);
                    *dst.active = true;
                }
                p.receive(p.output() + p.n(), dst.samples, true)
            }
            false
        } else {
            self.missed_last_return = p.get(CLAIM) == 1;
            self.missed_last_return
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
    key: Key,
    local: bool,
    owner: Option<ClientOwner>,
    pipe: Pipe,
    passthrough: bool,
    silent_capture: bool,
    silent_capture_sent: bool,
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
mod owner;
pub(crate) use owner::ClientOwner;
mod remote;

#[cfg(test)]
mod configuration_tests;
