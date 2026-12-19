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

const MAGIC: u64 = 0x41534c4d554c5403;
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
const LOOP_CAPABLE: usize = 14;
const LOOP_ACTIVE: usize = 15;
const BASE: usize = 16;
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
struct Pipe {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    _mapping: OwnedHandle,
    request: OwnedHandle,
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
                request,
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
    pub reset: bool,
    pub key: Key,
    pipe: Pipe,
    seq: u64,
    pending: bool,
    timeout: Duration,
}
impl Peer {
    pub fn new(channels: usize, frames: usize, rate: f64, timeout_ms: u32) -> Result<Self> {
        if timeout_ms > 1000 {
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
            reset: false,
            pipe: Pipe::open(key, channels, frames, rate, true)?,
            seq: 0,
            pending: false,
            timeout: Duration::from_millis(timeout_ms as u64),
        })
    }
    pub fn state(&self) -> u64 {
        self.pipe.get(CLAIM)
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
        if p.get(CLAIM) != 1 || p.get(FINISHED) != self.seq {
            return;
        }
        p.send(BASE, physical);
        if let Some(data) = speakers {
            p.send(BASE + p.n(), data)
        } else {
            for i in BASE + p.n()..p.output() {
                p.word(i).store(0, Relaxed)
            }
        }
        if let Some(data) = looper.filter(|_| p.get(LOOP_CAPABLE) == 1) {
            p.send(p.loop_in(), data);
            p.put(LOOP_ACTIVE, 1);
        } else {
            p.put(LOOP_ACTIVE, 0);
        }
        // The lower 32 bits remain the ASIO buffer index, including for older readers.
        let flags = u64::from(std::mem::take(&mut self.reset)) << 32;
        p.put(HALF, half as u64 | flags);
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
    ) {
        if !self.pending {
            return;
        }
        self.pending = false;
        let p = &self.pipe;
        while p.get(FINISHED) != self.seq {
            if p.get(CLAIM) != 1 || !wait(&p.done, started + self.timeout) {
                break;
            }
        }
        // A late block is discarded. Its slot cannot be reused until the
        // client has finished, so an old signal never enters a newer block.
        if p.get(FINISHED) == self.seq {
            p.receive(p.output(), output, true);
            if let Some(dst) = looper.filter(|_| p.get(LOOP_ACTIVE) == 1) {
                p.receive(p.loop_out(), dst, true);
            }
            if let Some(dst) = capture {
                p.receive(p.output() + p.n(), dst, true)
            }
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
        let mut remote = Self {
            claimed: false,
            pipe,
            inputs: [input(0)?, input(1)?],
            speakers: [speaker(0)?, speaker(1)?],
            capture: [
                Matrix::from_profile(profile, 3, 0, true).map_err(|_| Error::InvalidConfig)?,
                Matrix::from_profile(profile, 3, 1, true).map_err(|_| Error::InvalidConfig)?,
            ],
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
        Ok(remote)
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
        Ok(())
    }
    pub fn enable(&mut self) -> Result<()> {
        if self.pipe.get(CLOSED) != 0 {
            return Err(Error::Init);
        }
        self.pipe
            .put(LOOP_CAPABLE, u64::from(self.looper.is_some()));
        self.pipe.put(LOOP_ACTIVE, 0);
        self.pipe.put(FINISHED, self.pipe.get(REQUEST));
        self.pipe.put(CLAIM, 1);
        Ok(())
    }
    pub fn pause(&mut self) {
        self.pipe.put(CLAIM, 3);
        signal(&self.pipe.done)
    }
    pub fn process(&mut self, process: impl FnOnce(Block, &[f64], &mut [f64])) -> Result<bool> {
        let p = &self.pipe;
        let until = Instant::now() + Duration::from_millis(500);
        let seq = loop {
            if p.get(CLOSED) != 0 {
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
        if let Some(l) = self.looper.as_mut().filter(|_| looping) {
            l.render(p.frames, &self.mix, &self.output);
            p.send(p.loop_out(), &l.last);
        }
        p.send(p.output(), &self.output);
        p.send(p.output() + p.n(), &self.wdm);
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
