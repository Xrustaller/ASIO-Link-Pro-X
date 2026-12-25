//! One producer, one consumer. A frame always crosses the thread boundary
//! as one word, including for mono devices (the right lane is zero).
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

pub(super) struct Queue {
    data: Box<[AtomicU64]>,
    write: AtomicUsize,
    // The low bit belongs to the reader. Advancing its cursor on overflow
    // also revokes priming, so a late reader cannot restore the old state.
    read: AtomicUsize,
    large_packet: AtomicUsize,
    pub target: usize,
    pub drops: AtomicU64,
}

impl Queue {
    pub fn new(rate: u32, frames: usize) -> Self {
        // Leave one complete ASIO block and two shared-mode periods in reserve.
        let target = frames + rate as usize / 50;
        let capacity = (target * 4)
            .max((rate as usize * 150).div_ceil(1000))
            .next_power_of_two();
        Self {
            data: (0..capacity).map(|_| AtomicU64::new(0)).collect(),
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            large_packet: AtomicUsize::new(0),
            target,
            drops: AtomicU64::new(0),
        }
    }

    /// The worker is either the producer or consumer. Invalidate reservations
    /// held by the other side without waiting for a callback to complete.
    pub fn reset(&self) {
        let skip = 2 * self.data.len();
        let base = self.write.fetch_add(skip, AcqRel).wrapping_add(skip);
        self.large_packet.store(0, Relaxed);
        self.read.store(base << 1, Release);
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
        let n = Self::distance(self.write.load(Acquire), read);
        if n <= self.capacity() {
            n
        } else {
            0
        }
    }

    pub fn primed(&self) -> bool {
        self.read.load(Acquire) & 1 != 0
    }

    pub fn push(&self, n: usize, mut frame: impl FnMut(usize) -> [f32; 2]) -> bool {
        let start = self.write.load(Relaxed);
        let read = self.read.load(Acquire);
        let used = Self::distance(start, read);
        if used > self.capacity() {
            return false; // Endpoint is resetting.
        }
        if n > self.capacity() {
            self.drops.fetch_add(1, Relaxed);
            return false;
        }
        if used > self.capacity() - n {
            // Restart from the newest packet rather than replaying audio from
            // before a stall. A concurrent reset or successful read wins.
            match self
                .read
                .compare_exchange(read, start << 1, AcqRel, Acquire)
            {
                Ok(_) => {
                    self.drops.fetch_add(1, Relaxed);
                }
                Err(current) if Self::distance(start, current) > self.capacity() - n => {
                    self.drops.fetch_add(1, Relaxed);
                    return false;
                }
                Err(_) => {}
            }
        }
        if n > self.target {
            self.large_packet.fetch_max(n, Relaxed);
        }
        let mask = self.data.len() - 1;
        for i in 0..n {
            let [l, r] = frame(i);
            let bits = u64::from(l.to_bits()) | (u64::from(r.to_bits()) << 32);
            self.data[start.wrapping_add(i) & mask].store(bits, Relaxed);
        }
        self.write
            .compare_exchange(start, start.wrapping_add(n), Release, Relaxed)
            .is_ok()
    }

    pub fn pop(&self, n: usize, mut take: impl FnMut(usize, [f32; 2])) -> bool {
        let start = self.read.load(Acquire);
        let available = Self::distance(self.write.load(Acquire), start);
        if available > self.data.len() {
            return false; // Endpoint is resetting.
        }
        if start & 1 == 0 && available < self.target.max(n) {
            return false;
        }
        if available < n {
            if self
                .read
                .compare_exchange(start, start & !1, Release, Relaxed)
                .is_ok()
            {
                self.drops.fetch_add(1, Relaxed);
            }
            return false;
        }
        // A long device period is not a stall. Never trim a single burst
        // just because the other side uses a much smaller ASIO block.
        let target = self.target.max(n).max(self.large_packet.load(Relaxed));
        let skip = if available > 3 * target {
            available - target
        } else {
            0
        };
        let first = (start >> 1).wrapping_add(skip);
        let mask = self.data.len() - 1;
        for i in 0..n {
            let bits = self.data[first.wrapping_add(i) & mask].load(Relaxed);
            take(
                i,
                [
                    f32::from_bits(bits as u32),
                    f32::from_bits((bits >> 32) as u32),
                ],
            );
        }
        let next = (first.wrapping_add(n) << 1) | 1;
        let committed = self
            .read
            .compare_exchange(start, next, Release, Relaxed)
            .is_ok();
        if committed && skip != 0 {
            self.drops.fetch_add(1, Relaxed);
        }
        committed
    }
}
