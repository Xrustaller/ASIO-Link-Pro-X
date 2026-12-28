//! One producer, one consumer. A frame always crosses the thread boundary
//! as one word, including for mono devices (the right lane is zero).
use super::PortEvents;
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

pub(super) struct Queue {
    data: Box<[AtomicU64]>,
    write: AtomicUsize,
    // The low bit belongs to the reader. Advancing its cursor on overflow
    // also revokes priming, so a late reader cannot restore the old state.
    read: AtomicUsize,
    large_packet: AtomicUsize,
    pub base: usize,
    extra: AtomicUsize,
    starved: AtomicBool,
    underruns: AtomicU64,
    overflows: AtomicU64,
    trims: AtomicU64,
    discontinuities: AtomicU64,
}

impl Queue {
    pub fn reserve_frames(rate: usize) -> usize {
        rate / 50 // 20 ms of device audio at the ASIO rate
    }

    pub fn new(rate: u32, frames: usize) -> Self {
        // Leave one complete ASIO block and 20 ms of device audio in reserve.
        let target = frames + Self::reserve_frames(rate as usize);
        // Keep at least 150 ms for bursts. Power-of-two capacity lets both
        // threads wrap the index with a mask, even after cursor overflow.
        let capacity = (target * 4)
            .max((rate as usize * 150).div_ceil(1000))
            .next_power_of_two();
        Self {
            data: (0..capacity).map(|_| AtomicU64::new(0)).collect(),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            large_packet: AtomicUsize::new(0),
            base: target,
            extra: AtomicUsize::new(0),
            starved: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            overflows: AtomicU64::new(0),
            trims: AtomicU64::new(0),
            discontinuities: AtomicU64::new(0),
        }
    }

    // Sum on the monitoring side. Each incident still costs one atomic increment.
    pub fn events(&self) -> PortEvents {
        PortEvents {
            underruns: self.underruns.load(Relaxed),
            overflows: self.overflows.load(Relaxed),
            trims: self.trims.load(Relaxed),
            discontinuities: self.discontinuities.load(Relaxed),
        }
    }

    pub fn discontinuity(&self) {
        self.discontinuities.fetch_add(1, Relaxed);
        self.discard();
    }

    pub fn reset(&self) {
        self.extra.store(0, Relaxed);
        self.starved.store(false, Relaxed);
        self.discard();
    }

    /// Invalidate outstanding reservations without waiting for a callback.
    /// A gap in the same session preserves the target and starvation signal.
    fn discard(&self) {
        let skip = 2 * self.data.len();
        let base = self.write.fetch_add(skip, AcqRel).wrapping_add(skip);
        self.large_packet.store(0, Relaxed);
        self.read.store(base << 1, Release);
    }

    pub fn target(&self) -> usize {
        self.base + self.extra.load(Relaxed)
    }

    // Only the endpoint thread adjusts the reserve. An active reader keeps
    // its cursor and acquires the new depth gradually via clock correction.
    pub fn set_extra(&self, frames: usize) {
        self.extra
            .store(frames.min(self.capacity() / 2 - self.base), Relaxed);
    }

    pub fn take_starvation(&self) -> bool {
        self.starved.load(Relaxed) && self.starved.swap(false, AcqRel)
    }

    pub fn capacity(&self) -> usize {
        self.data.len()
    }

    fn distance(write: usize, read: usize) -> usize {
        // The reader has one fewer position bit than the writer.
        write.wrapping_sub(read >> 1) & (usize::MAX >> 1)
    }

    pub fn fill(&self) -> usize {
        let read = self.read.load(Acquire);
        let available = Self::distance(self.write.load(Acquire), read);
        if available <= self.capacity() {
            available
        } else {
            0
        }
    }

    pub fn primed(&self) -> bool {
        self.read.load(Acquire) & 1 != 0
    }

    pub fn push(&self, frames: usize, frame: impl FnMut(usize) -> [f32; 2]) -> bool {
        self.push_at(self.writer(), frames, frame)
    }

    pub fn writer(&self) -> usize {
        self.write.load(Acquire)
    }

    pub fn push_at(
        &self,
        start: usize,
        frames: usize,
        mut frame: impl FnMut(usize) -> [f32; 2],
    ) -> bool {
        let read = self.read.load(Acquire);
        let used = Self::distance(start, read);
        if used > self.capacity() {
            return false; // Endpoint is resetting.
        }
        if frames > self.capacity() {
            self.overflows.fetch_add(1, Relaxed);
            return false;
        }
        if used > self.capacity() - frames {
            // Restart from the newest packet rather than replaying audio from
            // before a stall. A concurrent reset or successful read wins.
            match self
                .read
                .compare_exchange(read, start << 1, AcqRel, Acquire)
            {
                Ok(_) => {
                    self.overflows.fetch_add(1, Relaxed);
                }
                Err(current) if Self::distance(start, current) > self.capacity() - frames => {
                    self.overflows.fetch_add(1, Relaxed);
                    return false;
                }
                Err(_) => {}
            }
        }
        if frames > self.base {
            self.large_packet.fetch_max(frames, Relaxed);
        }
        let mask = self.data.len() - 1;
        for i in 0..frames {
            let [left, right] = frame(i);
            let bits = u64::from(left.to_bits()) | (u64::from(right.to_bits()) << 32);
            self.data[start.wrapping_add(i) & mask].store(bits, Relaxed);
        }
        self.write
            .compare_exchange(start, start.wrapping_add(frames), Release, Relaxed)
            .is_ok()
    }

    // A long device period is not a stall. Never trim a single burst
    // just because the other side uses a much smaller ASIO block.
    fn skip(&self, available: usize, target: usize) -> usize {
        let target = target.max(self.large_packet.load(Relaxed));
        if available > 3 * target {
            available - target
        } else {
            0
        }
    }

    // Decide once per render packet, before playing any converter tail.
    // Revoke priming on a trim just as the producer does on overflow.
    pub fn trim_render(&self, frames: usize) {
        let start = self.read.load(Acquire);
        let end = self.write.load(Acquire);
        let available = Self::distance(end, start);
        if available > self.capacity() {
            return;
        }
        let skip = self.skip(available, self.target().max(frames));
        if skip == 0 {
            return;
        }
        let next = (start >> 1).wrapping_add(skip) << 1;
        if self
            .read
            .compare_exchange(start, next, AcqRel, Acquire)
            .is_ok()
        {
            self.trims.fetch_add(1, Relaxed);
        }
    }

    pub fn pop(&self, frames: usize, take: impl FnMut(usize, [f32; 2])) -> bool {
        self.read_frames(frames, true, take)
    }

    pub fn pop_render(&self, frames: usize, take: impl FnMut(usize, [f32; 2])) -> bool {
        self.read_frames(frames, false, take)
    }

    fn read_frames(
        &self,
        frames: usize,
        trim: bool,
        mut take: impl FnMut(usize, [f32; 2]),
    ) -> bool {
        let start = self.read.load(Acquire);
        let end = self.write.load(Acquire);
        let available = Self::distance(end, start);
        if available > self.data.len() {
            return false; // Endpoint is resetting.
        }
        let target = self.target().max(frames);
        if start & 1 == 0 && available < target {
            return false;
        }
        if available < frames {
            // Drop only the incomplete tail observed before the gap. A newer
            // write may already be filling the next uninterrupted block.
            if self
                .read
                .compare_exchange(start, end << 1, Release, Relaxed)
                .is_ok()
            {
                self.underruns.fetch_add(1, Relaxed);
                self.starved.store(true, Release);
            }
            return false;
        }
        let skip = if trim {
            self.skip(available, target)
        } else {
            0
        };
        let first = (start >> 1).wrapping_add(skip);
        let mask = self.data.len() - 1;
        for i in 0..frames {
            let bits = self.data[first.wrapping_add(i) & mask].load(Relaxed);
            take(
                i,
                [
                    f32::from_bits(bits as u32),
                    f32::from_bits((bits >> 32) as u32),
                ],
            );
        }
        let next = (first.wrapping_add(frames) << 1) | 1;
        let committed = self
            .read
            .compare_exchange(start, next, Release, Relaxed)
            .is_ok();
        if committed && skip != 0 {
            self.trims.fetch_add(1, Relaxed);
        }
        committed
    }
}
