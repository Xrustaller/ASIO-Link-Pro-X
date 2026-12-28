use super::{Client, Meter};
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

// One producer (the serialized ASIO callback), one consumer (the UI).
// Peaks are independent. A callback concurrent with a drain can straddle two
// display frames. The block count is a progress hint, not a snapshot barrier.
pub(super) struct Feed {
    // Eight main rows followed by the four LOOPER and NETWORK 2 rows.
    peaks: [[AtomicU32; 64]; 12],
    blocks: AtomicU64,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            peaks: [const { [const { AtomicU32::new(0) }; 64] }; 12],
            blocks: AtomicU64::new(0),
        }
    }
}

impl Feed {
    fn publish(&self, blocks: u64, main: &mut [Meter; 8], aux: &mut [Meter; 4]) {
        for (row, slots) in main.iter_mut().chain(aux).zip(&self.peaks) {
            for (peak, slot) in row.0.iter_mut().zip(slots) {
                if *peak > 0. {
                    // Only the producer raises the maximum. A concurrent reader
                    // can only reset it to zero. No CAS loop on the audio thread.
                    // Positive IEEE 754 values sort in the same order as their u32 bits.
                    let bits = peak.to_bits();
                    if bits > slot.load(Relaxed) {
                        slot.store(bits, Relaxed);
                    }
                    *peak = 0.;
                }
            }
        }
        self.blocks.store(blocks, Release);
    }

    pub(super) fn blocks(&self) -> u64 {
        self.blocks.load(Acquire)
    }

    pub(super) fn take(&self) -> (u64, [Meter; 8], [Meter; 4]) {
        let blocks = self.blocks();
        let mut main = [Meter::default(); 8];
        let mut aux = [Meter::default(); 4];
        for (row, slots) in main.iter_mut().chain(&mut aux).zip(&self.peaks) {
            for (dst, slot) in row.0.iter_mut().zip(slots) {
                if slot.load(Relaxed) != 0 {
                    *dst = f32::from_bits(slot.swap(0, Relaxed));
                }
            }
        }
        (blocks, main, aux)
    }
}

impl Client {
    pub(crate) fn publish_meters(&mut self, blocks: u64) {
        if let (Some(feed), Some(rows), Some(ports)) =
            (&self.meter_feed, &mut self.activity, &mut self.ports)
        {
            feed.publish(blocks, rows, &mut ports.aux_peaks);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn feed_keeps_short_peaks_until_drained() {
        let feed = Feed::default();
        let mut main = [Meter::default(); 8];
        let mut aux = [Meter::default(); 4];
        for block in 1..=512 {
            main[7].0[63] = if block == 2 { 1.75 } else { 0.25 };
            if block == 1 {
                aux[3].0[0] = 0.5;
            }
            feed.publish(block, &mut main, &mut aux);
        }
        let (blocks, rows, other) = feed.take();
        assert_eq!(blocks, 512);
        assert_eq!(rows[7].0[63], 1.75);
        assert_eq!(other[3].0[0], 0.5);
        feed.publish(513, &mut main, &mut aux);
        let (_, rows, other) = feed.take();
        assert_eq!(rows[7].0[63], 0.);
        assert_eq!(other[3].0[0], 0.);
    }

    #[test]
    fn concurrent_drains_preserve_every_channel_maximum() {
        let feed = Feed::default();
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let mut main = [Meter::default(); 8];
                let mut aux = [Meter::default(); 4];
                for block in 1..=4096 {
                    let channel = block % 64;
                    main[0].0[channel] = if block / 64 == 12 { 1.25 } else { 0.25 };
                    aux[2].0[channel] = if block / 64 == 41 { 1.5 } else { 0.5 };
                    feed.publish(block as u64, &mut main, &mut aux);
                }
            });
            let mut peaks = [0f32; 64];
            let mut extra = [0f32; 64];
            loop {
                let (blocks, main, aux) = feed.take();
                for channel in 0..64 {
                    peaks[channel] = peaks[channel].max(main[0].0[channel]);
                    extra[channel] = extra[channel].max(aux[2].0[channel]);
                }
                if blocks == 4096 || writer.is_finished() {
                    break;
                }
            }
            writer.join().unwrap();
            let (_, main, aux) = feed.take();
            for channel in 0..64 {
                assert_eq!(peaks[channel].max(main[0].0[channel]), 1.25);
                assert_eq!(extra[channel].max(aux[2].0[channel]), 1.5);
            }
        });
    }
}
