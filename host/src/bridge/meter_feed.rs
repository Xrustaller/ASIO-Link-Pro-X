use super::{Client, Meter};
use crate::MAX_ROUTED_CHANNELS;
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

const MAIN_ROWS: usize = 8;
const AUX_ROWS: usize = 4; // LOOPER and NETWORK 2, input and output each.
type PeakSlots = [AtomicU32; MAX_ROUTED_CHANNELS];

// One producer (the serialized ASIO callback), one consumer (the UI).
// Peaks are independent. A callback concurrent with a drain can straddle two
// display frames. The block count is a progress hint, not a snapshot barrier.
pub(super) struct Feed {
    peaks: [PeakSlots; MAIN_ROWS + AUX_ROWS],
    blocks: AtomicU64,
}

impl Default for Feed {
    fn default() -> Self {
        Self {
            peaks: [const { [const { AtomicU32::new(0) }; MAX_ROUTED_CHANNELS] };
                MAIN_ROWS + AUX_ROWS],
            blocks: AtomicU64::new(0),
        }
    }
}

impl Feed {
    fn publish(&self, blocks: u64, main: &mut [Meter; MAIN_ROWS], aux: &mut [Meter; AUX_ROWS]) {
        for (row, slots) in main.iter_mut().chain(aux).zip(&self.peaks) {
            Self::publish_row(row, slots);
        }
        self.blocks.store(blocks, Release);
    }

    fn publish_row(row: &mut Meter, slots: &PeakSlots) {
        // A row always has 64 slots, even for a stereo device or a disabled
        // rack. Skip 16 zeros (64 bytes) without touching undrained UI peaks.
        const PEAKS_PER_GROUP: usize = 16;
        const _: () = assert!(MAX_ROUTED_CHANNELS.is_multiple_of(PEAKS_PER_GROUP));
        let (groups, _) = row.0.as_chunks_mut::<PEAKS_PER_GROUP>();
        let (slot_groups, _) = slots.as_chunks::<PEAKS_PER_GROUP>();
        for (peaks, slots) in groups.iter_mut().zip(slot_groups) {
            if peaks.iter().fold(0_u32, |bits, peak| bits | peak.to_bits()) == 0 {
                continue;
            }
            for (peak, slot) in peaks.iter_mut().zip(slots) {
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
    }

    pub(super) fn blocks(&self) -> u64 {
        self.blocks.load(Acquire)
    }

    pub(super) fn take(&self) -> (u64, [Meter; MAIN_ROWS], [Meter; AUX_ROWS]) {
        let blocks = self.blocks();
        let mut main = [Meter::default(); MAIN_ROWS];
        let mut aux = [Meter::default(); AUX_ROWS];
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
    fn silent_groups_keep_pending_peaks_and_advance_the_block_counter() {
        let feed = Feed::default();
        let mut main = [Meter::default(); 8];
        let mut aux = [Meter::default(); 4];
        for channel in 0..64 {
            let peak = (channel + 1) as f32 / 32.;
            main[1].0[channel] = peak;
            aux[3].0[63 - channel] = peak;
            feed.publish(channel as u64 + 1, &mut main, &mut aux);
            assert_eq!(main[1].0[channel], 0.);
            assert_eq!(aux[3].0[63 - channel], 0.);
        }
        feed.publish(65, &mut main, &mut aux);
        let (blocks, main, aux) = feed.take();
        assert_eq!(blocks, 65);
        for channel in 0..64 {
            let peak = (channel + 1) as f32 / 32.;
            assert_eq!(main[1].0[channel], peak);
            assert_eq!(aux[3].0[63 - channel], peak);
        }
    }

    #[test]
    fn publishing_a_dense_row_keeps_only_positive_peaks() {
        let feed = Feed::default();
        let mut main = [Meter::default(); 8];
        let mut aux = [Meter::default(); 4];
        let values = [
            0.,
            -0.,
            f32::NAN,
            f32::from_bits(1),
            0.5,
            1.25,
            f32::INFINITY,
            -1.,
        ];
        for row in main.iter_mut().chain(&mut aux) {
            row.0 = std::array::from_fn(|i| values[i % values.len()]);
        }
        feed.publish(1, &mut main, &mut aux);
        let (_, peaks, extra) = feed.take();
        for (row, published) in main.iter().chain(&aux).zip(peaks.iter().chain(&extra)) {
            for (i, &peak) in published.0.iter().enumerate() {
                let value = values[i % values.len()];
                let (sent, retained) = if value > 0. { (value, 0.) } else { (0., value) };
                assert_eq!(peak.to_bits(), sent.to_bits());
                assert_eq!(row.0[i].to_bits(), retained.to_bits());
            }
        }
    }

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
