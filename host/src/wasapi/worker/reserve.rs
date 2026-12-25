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
    const HEADROOM_MS: usize = 4;
    const MAX_EXTRA_MS: usize = 60;

    pub fn observe(&mut self, q: &Queue, rate: usize, packet: usize, starved: bool) -> bool {
        let ms = rate.div_ceil(1000);
        let previous = self.last_period.replace(packet).unwrap_or(packet);
        // Ignore an isolated double packet (a delayed Windows notification).
        // On startup the very first packet must already be safe to consume.
        let regular = previous.min(packet);
        let limit = (Self::MAX_EXTRA_MS * ms).min(q.capacity() / 2 - q.base);
        let floor = (regular + Self::HEADROOM_MS * ms).saturating_sub(rate / 50);
        let current = q.target() - q.base;
        let mut next = current;
        if starved {
            self.margin = (self.margin + Self::HEADROOM_MS * ms).min(limit);
            self.quiet = 0;
        }
        let desired = (floor + self.margin).min(limit);
        if desired > current {
            next = desired;
            self.quiet = 0;
        } else if (current > desired || self.margin != 0) && !starved {
            self.quiet += packet;
            // Lower the target, never discard audio to get there. Release a
            // temporary large period faster than a genuine starvation margin.
            if desired < current && self.quiet >= rate * 2 {
                next = current.saturating_sub(ms).max(desired);
                self.quiet = 0;
            } else if self.margin != 0 && self.quiet >= rate * 30 {
                self.margin = self.margin.saturating_sub(ms);
                next = (floor + self.margin).min(limit);
                self.quiet = 0;
            }
        }
        if next == current {
            return false;
        }
        q.set_extra(next);
        true
    }
}
