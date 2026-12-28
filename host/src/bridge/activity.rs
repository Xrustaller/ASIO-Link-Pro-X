use std::time::Duration;

// Stable row order shared with Activity and the desktop meter display.
pub(super) mod row {
    pub const DRIVER_OUT: usize = 0;
    pub const DRIVER_IN: usize = 1;
    pub const SPEAKERS: usize = 2;
    pub const MIX: usize = 3;
    pub const NETWORK_IN: usize = 4;
    pub const NETWORK_OUT: usize = 5;
    pub const HOST_IN: usize = 6;
    pub const HOST_OUT: usize = 7;
}

#[derive(Debug, Clone, Copy)]
pub struct Meter(pub [f32; 64]);
impl Default for Meter {
    fn default() -> Self {
        Self([0.; 64])
    }
}

impl Meter {
    pub(super) fn active_channels(&self) -> u64 {
        self.0.iter().enumerate().fold(0, |bits, (channel, peak)| {
            bits | (u64::from(*peak > 0.) << channel)
        })
    }

    pub(crate) fn record(&mut self, samples: &[f64], frames: usize) {
        for (peak, channel) in self.0.iter_mut().zip(samples.chunks_exact(frames)) {
            Self::record_channel(peak, channel);
        }
    }

    pub(super) fn record_speakers(&mut self, samples: &[f64], frames: usize, mut decoded: u32) {
        if decoded == u32::MAX {
            return self.record(samples, frames);
        }
        // Peaks accumulate until the UI polls. A silent block leaves them intact.
        while decoded != 0 {
            let channel = decoded.trailing_zeros() as usize;
            let start = channel * frames;
            Self::record_channel(&mut self.0[channel], &samples[start..start + frames]);
            decoded &= decoded - 1;
        }
    }

    fn record_channel(peak: &mut f32, channel: &[f64]) {
        // Shift away only the sign bit. Both +0 and -0 count as silence,
        // while subnormal samples still take the regular peak path.
        // Gate the full scan on the first sample, so active channels keep
        // the single-pass peak loop below.
        if channel[0].to_bits() << 1 == 0
            && channel
                .iter()
                .fold(0_u64, |bits, sample| bits | sample.to_bits())
                << 1
                == 0
        {
            *peak = peak.max(0.);
            return;
        }
        // Independent maxima avoid a sample-by-sample dependency chain.
        // An unordered comparison leaves the previous maximum intact.
        let (groups, tail) = channel.as_chunks::<4>();
        let mut maxima = [0.0_f64; 4];
        for group in groups {
            for i in 0..4 {
                let sample = group[i].abs();
                if sample > maxima[i] {
                    maxima[i] = sample;
                }
            }
        }
        let value = maxima.into_iter().fold(0.0_f64, f64::max);
        let value = tail
            .iter()
            .fold(value, |maximum, sample| maximum.max(sample.abs()));
        *peak = peak.max(value as f32);
    }
}

pub(crate) fn active(samples: &[f64], frames: usize) -> u64 {
    samples
        .chunks_exact(frames)
        .take(64)
        .enumerate()
        .fold(0, |bits, (index, channel)| {
            bits | ((channel.iter().any(|&sample| sample != 0.) as u64) << index)
        })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// Durations in microseconds for the last callback, including graph contention.
    pub processing: u64,
    pub graph_wait: u64,
    pub wdm_read: u64,
    pub wdm_write: u64,
    pub max_wdm_read: u64,
    pub max_wdm_write: u64,
    pub output: u64,
    pub overruns: u64,
    pub clients: u64,
    pub max_processing: u64,
    pub max_clients: u64,
    pub missed: u64,
    pub overloads: u64,
}

impl Timing {
    pub(crate) fn begin(&mut self, graph_wait: Duration) {
        self.graph_wait = graph_wait.as_micros() as u64;
        self.wdm_read = 0;
        self.wdm_write = 0;
        self.clients = 0;
        self.output = 0;
    }

    pub(crate) fn finish(&mut self, elapsed: Duration, period: Duration) {
        self.processing = elapsed.as_micros() as u64;
        self.max_processing = self.max_processing.max(self.processing);
        self.max_wdm_read = self.max_wdm_read.max(self.wdm_read);
        self.max_wdm_write = self.max_wdm_write.max(self.wdm_write);
        if elapsed > period {
            self.overruns = self.overruns.saturating_add(1);
        }
    }
}

/// Activity since the last successful poll, including single-sample transients.
#[derive(Default, Debug)]
pub struct Activity {
    pub timing: Timing,
    pub wdm: Option<asio_link_core::wdm::Monitor>,
    pub wdm_waits: Option<crate::vad::TransferWaits>,
    pub wdm_recovery: Option<crate::vad::RecoveryStatus>,
    /// One bit per channel. Row order is DRIVER OUT, DRIVER IN, SPEAKERS,
    /// MIX, NETWORK IN/OUT and HOST IN/OUT.
    pub rows: [u64; 8],
    pub peaks: [Meter; 8],
    pub aux_peaks: [Meter; 4],
    pub blocks: u64,
    pub reset: bool,
    pub reset_reason: Option<ResetReason>,
    pub daw_progress: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetReason {
    Stalled,
    Wdm,
    Clock,
    Driver,
    Rate,
    Buffer,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_speakers_match_full_scan_until_poll() {
        for frames in [1, 7, 64, 255, 512] {
            let mut reference = Meter::default();
            let mut meter = Meter::default();
            let mut samples = vec![0.; 32 * frames];
            for decoded in [0_u32, 0x8000_0001, 0x00ff_0000, 0, u32::MAX, 3, 0] {
                samples.fill(0.);
                for (i, channel) in samples.chunks_exact_mut(frames).enumerate() {
                    if decoded & (1 << i) != 0 {
                        channel[frames - 1] = -((i + 1) as f64) / 16.;
                    }
                }
                reference.record(&samples, frames);
                meter.record_speakers(&samples, frames, decoded);
                assert_eq!(meter.0.map(f32::to_bits), reference.0.map(f32::to_bits));
            }
        }
    }

    #[test]
    fn activity_mask_tracks_short_peaks_at_both_ends_of_the_bus() {
        let mut meter = Meter::default();
        let mut block = [0.; 64 * 3];
        block[0] = -0.5;
        block[3] = -0.;
        block[6] = f64::NAN;
        block[191] = 1.25;
        meter.record(&block, 3);
        meter.record(&[0.; 64 * 3], 3);
        assert_eq!(meter.active_channels(), 1 | (1 << 63));
        assert_eq!(Meter::default().active_channels(), 0);
    }

    #[test]
    fn signed_silence_holds_the_peak_and_a_late_transient_replaces_it() {
        for frames in [1, 3, 64, 255, 512, 1024] {
            let mut meter = Meter::default();
            let mut samples = vec![-0.; 2 * frames];
            samples[0] = 0.25;
            meter.record(&samples, frames);
            samples[0] = 0.;
            meter.record(&samples, frames);
            assert_eq!(&meter.0[..2], &[0.25, 0.]);
            samples[frames - 1] = -1.25;
            samples[2 * frames - 1] = f64::from(f32::MIN_POSITIVE);
            meter.record(&samples, frames);
            assert_eq!(&meter.0[..2], &[1.25, f32::MIN_POSITIVE]);
        }
    }

    #[test]
    fn peaks_match_scalar_across_blocks_and_channel_boundaries() {
        for frames in [1, 3, 4, 7, 8, 15, 63, 64, 127, 256, 511] {
            let mut meter = Meter::default();
            let mut expected = [0.0_f32; 64];
            for block in 0..4 {
                let mut samples = vec![0.; 64 * frames];
                for (i, channel) in samples.chunks_exact_mut(frames).enumerate() {
                    channel[(i + block) % frames] = match (i + block) % 9 {
                        0 => f64::NAN,
                        1 => f64::NEG_INFINITY,
                        2 => -0.,
                        3 => f64::from_bits(1),
                        4 => 1.25,
                        _ => -(i as f64) / 64.,
                    };
                    let peak = channel
                        .iter()
                        .fold(0.0_f64, |maximum, sample| maximum.max(sample.abs()));
                    expected[i] = expected[i].max(peak as f32);
                }
                meter.record(&samples, frames);
                assert_eq!(meter.0.map(f32::to_bits), expected.map(f32::to_bits));
            }
        }
    }

    #[test]
    #[ignore = "local timing without audio devices"]
    fn measure_meters() {
        use std::{hint::black_box, time::Instant};
        for frames in [64, 256, 511] {
            let mut meter = Meter::default();
            let samples: Vec<_> = (0..64 * frames)
                .map(|i| (i % 113) as f64 / 55. - 1.)
                .collect();
            let mut times = [0; 9];
            for elapsed_ns in &mut times {
                let start = Instant::now();
                for _ in 0..512 {
                    meter.record(black_box(&samples), frames);
                    black_box(&meter);
                }
                *elapsed_ns = start.elapsed().as_nanos() / 512;
            }
            times.sort_unstable();
            println!("METER 64 {frames} {}", times[4]);
        }
    }
}
