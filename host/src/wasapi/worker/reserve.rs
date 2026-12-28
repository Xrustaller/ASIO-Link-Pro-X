//! Per-endpoint control, driven by audio frames rather than wall time.
//! All history belongs to the Windows worker, never the ASIO callback.
use super::Queue;

#[derive(Default)]
pub(super) struct Reserve {
    last_period: Option<usize>,
    margin: usize,
    quiet: usize,
}

impl Reserve {
    // At 20 ms per transfer, the old 20 ms target left only one ASIO
    // block for jitter. Keep another 4 ms for clock drift and scheduling.
    pub(super) const HEADROOM_MS: usize = 4;
    const MAX_EXTRA_MS: usize = 60;

    pub fn observe(
        &mut self,
        queue: &Queue,
        rate: usize,
        packet_frames: usize,
        starved: bool,
    ) -> bool {
        let frames_per_ms = rate.div_ceil(1000);
        let previous = self
            .last_period
            .replace(packet_frames)
            .unwrap_or(packet_frames);
        // Ignore an isolated double packet (a delayed Windows notification).
        // On startup the very first packet must already be safe to consume.
        let regular = previous.min(packet_frames);
        let limit = (Self::MAX_EXTRA_MS * frames_per_ms).min(queue.capacity() / 2 - queue.base);
        let floor = (regular + Self::HEADROOM_MS * frames_per_ms)
            .saturating_sub(Queue::reserve_frames(rate));
        let current = queue.target() - queue.base;
        let mut next = current;
        if starved {
            self.margin = (self.margin + Self::HEADROOM_MS * frames_per_ms).min(limit);
            self.quiet = 0;
        }
        let desired = (floor + self.margin).min(limit);
        if desired > current {
            next = desired;
            self.quiet = 0;
        } else if (current > desired || self.margin != 0) && !starved {
            self.quiet += packet_frames;
            // Lower the target, never discard audio to get there. Release a
            // temporary large period faster than a genuine starvation margin.
            // Remove 1 ms every two quiet seconds after a period change.
            // After starvation require 30 quiet seconds per step instead.
            if desired < current && self.quiet >= rate * 2 {
                next = current.saturating_sub(frames_per_ms).max(desired);
                self.quiet = 0;
            } else if self.margin != 0 && self.quiet >= rate * 30 {
                self.margin = self.margin.saturating_sub(frames_per_ms);
                next = (floor + self.margin).min(limit);
                self.quiet = 0;
            }
        }
        if next == current {
            return false;
        }
        queue.set_extra(next);
        true
    }
}
