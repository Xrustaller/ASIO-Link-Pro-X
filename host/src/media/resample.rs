use super::{net::invalid_format, MAX_BLOCK_FRAMES, MAX_RATE_HZ, NETWORK_CHANNELS};
use std::{ffi::c_void, io, ptr::NonNull};

const MAX_RATE_RATIO: u32 = 128;
const MAX_CHUNK_FRAMES: usize = 1024;
// Limit drift compensation to ±2000 ppm. Leave extra headroom when constructing the filter.
const MIN_RATE_FACTOR: f64 = 0.998;
const MAX_RATE_FACTOR: f64 = 1.002;
const INITIAL_RATE_FACTOR: f64 = 1.004;

extern "C" {
    fn network_new(bits: i32, from: f64, to: f64, frames: i32, fixed: bool) -> *mut c_void;
    fn network_delete(filter: *mut c_void);
    fn network_clear(filter: *mut c_void);
    fn network_delay(filter: *mut c_void) -> i32;
    fn network_tune(filter: *mut c_void, rate: f64) -> bool;
    fn network_process(filter: *mut c_void, data: *mut f64, frames: i32, out: *mut *mut f64)
        -> i32;
}

// Each lane owns one filter until Drop. Its output pointer is borrowed for one call.
struct Lane(NonNull<c_void>);
impl Drop for Lane {
    fn drop(&mut self) {
        unsafe { network_delete(self.0.as_ptr()) }
    }
}

pub(crate) struct Bank {
    lanes: Vec<Lane>,
    work: Vec<f64>,
    nominal_hz: f64,
    current_hz: f64,
    pub delay_ms: u32,
}

impl Bank {
    pub fn new(
        input_hz: u32,
        output_hz: u32,
        bits: u16,
        frames: usize,
        receive: bool,
        sync: bool,
    ) -> io::Result<Self> {
        Self::with_channels(
            input_hz,
            output_hz,
            bits,
            frames,
            receive,
            sync,
            NETWORK_CHANNELS,
        )
    }

    // The negotiated channel count is fixed for the life of the connection.
    // Never use a packet's sparse mask here: quiet lanes still have phase and tail.
    pub fn with_channels(
        input_hz: u32,
        output_hz: u32,
        bits: u16,
        frames: usize,
        receive: bool,
        sync: bool,
        channels: usize,
    ) -> io::Result<Self> {
        if !(1..=MAX_RATE_HZ).contains(&input_hz)
            || !(1..=MAX_RATE_HZ).contains(&output_hz)
            || input_hz.max(output_hz) > MAX_RATE_RATIO * input_hz.min(output_hz)
            || frames == 0
            || !(1..=NETWORK_CHANNELS).contains(&channels)
        {
            return Err(invalid_format());
        }
        let mut bank = Self {
            lanes: vec![],
            work: vec![0.; frames.min(MAX_CHUNK_FRAMES)],
            nominal_hz: output_hz as f64,
            current_hz: output_hz as f64,
            delay_ms: 0,
        };
        if input_hz == output_hz && !sync {
            return Ok(bank);
        }
        if receive {
            bank.current_hz = (bank.nominal_hz * INITIAL_RATE_FACTOR)
                .floor()
                .max(bank.nominal_hz * MAX_RATE_FACTOR);
            // Equal constructor rates suppress the interpolator entirely.
            if bank.current_hz == input_hz as f64 {
                bank.current_hz += 1.;
            }
        }
        for _ in 0..channels {
            let filter = unsafe {
                network_new(
                    bits as i32,
                    input_hz as f64,
                    bank.current_hz,
                    bank.work.len() as i32,
                    !receive,
                )
            };
            bank.lanes
                .push(Lane(NonNull::new(filter).ok_or_else(invalid_format)?));
        }
        // network_delay returns input frames. The NETWORK greeting carries whole milliseconds.
        bank.delay_ms = unsafe { network_delay(bank.lanes[0].0.as_ptr()) } as u32 * 1000 / input_hz;
        bank.tune(bank.nominal_hz)?;
        Ok(bank)
    }

    pub(crate) fn clear(&mut self) -> io::Result<()> {
        for lane in &self.lanes {
            unsafe { network_clear(lane.0.as_ptr()) };
        }
        self.tune(self.nominal_hz)
    }

    pub fn tune(&mut self, rate: f64) -> io::Result<()> {
        if !(self.nominal_hz * MIN_RATE_FACTOR..=self.nominal_hz * MAX_RATE_FACTOR).contains(&rate)
        {
            return Err(invalid_format());
        }
        if rate != self.current_hz {
            for lane in &self.lanes {
                if !unsafe { network_tune(lane.0.as_ptr(), rate) } {
                    return Err(invalid_format());
                }
            }
            self.current_hz = rate;
        }
        Ok(())
    }

    pub fn bypass(&self) -> bool {
        self.lanes.is_empty()
    }

    pub fn process(&mut self, input: &[f64], out: &mut Vec<f64>) -> io::Result<()> {
        // NETWORK always exchanges complete 16-channel racks.
        self.process_planar(input, out, NETWORK_CHANNELS)
    }

    pub(crate) fn process_planar(
        &mut self,
        input: &[f64],
        out: &mut Vec<f64>,
        width: usize,
    ) -> io::Result<()> {
        if !(1..=NETWORK_CHANNELS).contains(&width) || width < self.lanes.len() {
            return Err(invalid_format());
        }
        let frames = input.len() / width;
        if frames == 0 || frames * width != input.len() {
            return Err(invalid_format());
        }
        out.clear();
        if self.lanes.is_empty() {
            out.extend_from_slice(input);
            return Ok(());
        }
        let mut frames_per_lane = None;
        for (lane, samples) in self.lanes.iter().zip(input.chunks_exact(frames)) {
            let start = out.len();
            for part in samples.chunks(self.work.len()) {
                self.work[..part.len()].copy_from_slice(part);
                let mut output_ptr = std::ptr::null_mut();
                // The filter can overwrite its input or return internal storage.
                // Copy before touching either buffer again.
                let produced = unsafe {
                    network_process(
                        lane.0.as_ptr(),
                        self.work.as_mut_ptr(),
                        part.len() as i32,
                        &mut output_ptr,
                    )
                };
                if produced == 0 {
                    continue;
                }
                if produced < 0
                    || output_ptr.is_null()
                    || out.len() - start + produced as usize > MAX_BLOCK_FRAMES
                {
                    return Err(invalid_format());
                }
                out.extend_from_slice(unsafe {
                    std::slice::from_raw_parts(output_ptr, produced as usize)
                });
            }
            let count = out.len() - start;
            if frames_per_lane
                .replace(count)
                .is_some_and(|produced| produced != count)
            {
                return Err(invalid_format());
            }
        }
        if self.lanes.len() < width {
            out.resize(frames_per_lane.unwrap_or(0) * width, 0.);
        }
        Ok(())
    }
}

// Local time comes from completed ASIO blocks, including silence during underruns.
pub(super) struct SyncClock {
    hz: f64,
    first_local_frame: Option<u64>,
    window_start_frame: u64,
    converted_frames: u64,
    skew_sum: f64,
    observations: u64,
    previous_skew: Option<f64>,
    mean_hz: f64,
    weight: u32,
    window_seconds: f64,
    current_hz: f64,
}

impl SyncClock {
    pub fn new(rate: u32) -> Self {
        let hz = rate as f64;
        Self {
            hz,
            first_local_frame: None,
            window_start_frame: 0,
            converted_frames: 0,
            skew_sum: 0.,
            observations: 0,
            previous_skew: None,
            mean_hz: hz,
            weight: 3,
            window_seconds: 1.,
            current_hz: hz,
        }
    }

    pub fn observe(&mut self, asio_frames: u64, packet_frames: usize) -> f64 {
        if packet_frames == 0 {
            return self.current_hz;
        }
        let origin = *self.first_local_frame.get_or_insert(asio_frames);
        let elapsed = asio_frames - origin;
        self.skew_sum += self.converted_frames as f64 - elapsed as f64;
        self.converted_frames += packet_frames as u64;
        self.observations += 1;
        let seconds = (elapsed - self.window_start_frame) as f64 / self.hz;
        if seconds < self.window_seconds {
            return self.current_hz;
        }
        // A positive skew means converted samples are arriving ahead of the ASIO clock.
        let skew = self.skew_sum / self.observations as f64;
        let frames_per_ms = self.hz / 1000.;
        // A discontinuity over 10 ms resets the estimator instead of driving it to a limit.
        if skew.abs() > 10. * frames_per_ms {
            *self = Self::new(self.hz as u32);
            return self.current_hz;
        }
        let previous_skew = self.previous_skew.unwrap_or(f64::INFINITY);
        let skew_change = (skew - previous_skew).abs();
        let stable = skew_change < frames_per_ms
            && previous_skew.abs() < frames_per_ms
            && skew.abs() < frames_per_ms;
        // Damping is in observation windows. Correct large errors faster than small jitter.
        let damping = if skew.abs() > 2. * frames_per_ms {
            2.
        } else if !stable {
            3.
        } else if skew_change < frames_per_ms * 0.25 {
            5.
        } else {
            4.
        };
        // Refresh the baseline only during quiet drift. Cycle the averaging weight
        // so old observations cannot freeze the estimate.
        if stable && skew_change < frames_per_ms * 0.5 {
            self.mean_hz += (self.current_hz - self.mean_hz) / (self.weight + 1) as f64;
            self.weight += 1;
            if self.weight > 5 {
                self.weight = 2
            }
        }
        self.current_hz = (self.mean_hz - skew / (damping * seconds))
            .clamp(self.hz * MIN_RATE_FACTOR, self.hz * MAX_RATE_FACTOR);
        // Stable clocks can be sampled over longer windows (up to 6.66 s).
        self.window_seconds = if stable {
            (self.window_seconds + if damping == 5. { 1. } else { 0.5 }).min(6.66)
        } else {
            1.
        };
        self.previous_skew = Some(skew);
        self.skew_sum = 0.;
        self.observations = 0;
        self.window_start_frame = elapsed;
        self.current_hz
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn narrow_stream_keeps_filter_history_through_silence_and_retuning() {
        for from in [44100, 48000] {
            let mut stereo = Bank::with_channels(from, 48000, 24, 128, true, true, 2).unwrap();
            let mut reference = Bank::new(from, 48000, 24, 128, true, true).unwrap();
            assert_eq!(stereo.lanes.len(), 2);
            assert_eq!(stereo.delay_ms, reference.delay_ms);
            let (mut output, mut expected) = (vec![], vec![]);
            let mut seen = [false; 2];
            for block in 0..180 {
                let frames = [17, 64, 256, 257][block % 4];
                let mut samples = vec![0.; 16 * frames];
                if block == 2 {
                    samples[frames - 1] = 0.5;
                }
                if block == 145 {
                    samples[frames] = 0.5;
                }
                let rate = [48096., 47904., 48000.][block / 60];
                for bank in [&mut stereo, &mut reference] {
                    bank.tune(rate).unwrap();
                }
                stereo.process(&samples, &mut output).unwrap();
                reference.process(&samples, &mut expected).unwrap();
                assert_eq!(output.len(), expected.len());
                assert!(output
                    .iter()
                    .zip(&expected)
                    .all(|(a, b)| a.to_bits() == b.to_bits()));
                let output_frames = output.len() / 16;
                for (channel, present) in seen.iter_mut().enumerate() {
                    *present |= output[channel * output_frames..(channel + 1) * output_frames]
                        .iter()
                        .any(|s| s.abs() > 0.05);
                }
            }
            assert_eq!(seen, [true, true]);
        }
        for invalid_channels in [0, 17] {
            assert!(
                Bank::with_channels(44100, 48000, 24, 128, true, true, invalid_channels).is_err()
            );
        }
    }

    #[test]
    fn planar_rate_and_phase() {
        for bits in [16, 24, 32] {
            for (from, to, receive, sync) in [
                (48000, 44100, false, false),
                (44100, 48000, true, false),
                (48000, 48000, true, true),
                (48000, 96000, false, false),
                (96000, 48000, false, false),
                (96000, 44100, true, true),
                (48192, 48000, true, true),
            ] {
                let mut bank = Bank::new(from, to, bits, 256, receive, sync).unwrap();
                let mut data = vec![];
                let mut out = vec![];
                let mut input_frames = 0;
                let wave = |i: usize, rate: u32| {
                    (std::f64::consts::TAU * 1000. * i as f64 / rate as f64).sin() * 0.5
                };
                for len in [17, 500, 256, 2000, 511, 1024, 5000] {
                    let mut input = vec![0.; len * 16];
                    for i in 0..len {
                        input[i + 15 * len] = wave(i + input_frames, from)
                    }
                    bank.process(&input, &mut data).unwrap();
                    input_frames += len;
                    let output_frames = data.len() / 16;
                    assert!(data[..output_frames * 15].iter().all(|v| *v == 0.));
                    out.extend_from_slice(&data[output_frames * 15..]);
                }
                let expected = input_frames * to as usize / from as usize;
                assert!(
                    (expected.saturating_sub(1024)..=expected + 1).contains(&out.len()),
                    "{from} {to}: {}",
                    out.len()
                );
                let error = out
                    .iter()
                    .enumerate()
                    .skip(256)
                    .map(|(i, x)| (x - wave(i, to)).abs())
                    .fold(0., f64::max);
                assert!(error < 0.0001, "{from} {to} {bits}: {error}");
            }
        }
    }

    #[test]
    fn bypass_and_bounds() {
        let mut bank = Bank::new(48000, 48000, 16, 128, true, false).unwrap();
        let mut out = vec![];
        bank.process(&[0.123; 16], &mut out).unwrap();
        assert_eq!(out, [0.123; 16]);
        assert!(Bank::new(1, 48000, 16, 1024, true, true).is_err());
        assert!(Bank::new(0, 48000, 16, 1024, true, true).is_err());
    }

    #[test]
    fn retune_in_flight() {
        for bits in [16, 24, 32] {
            let mut bank = Bank::new(48000, 48000, bits, 256, true, true).unwrap();
            let input = vec![0.25; 16 * 256];
            let mut out = vec![];
            for _ in 0..8 {
                bank.process(&input, &mut out).unwrap();
            }
            for rate in [48096., 47904., 48000.] {
                bank.tune(rate).unwrap();
                let mut frames = 0;
                for _ in 0..188 {
                    bank.process(&input, &mut out).unwrap();
                    assert!(out.iter().all(|v| (*v - 0.25).abs() < 0.00001));
                    frames += out.len() / 16;
                }
                assert!((frames as f64 - 188. * 256. * rate / 48000.).abs() < 2.);
            }
            assert!(bank.tune(48100.).is_err());
        }
    }

    #[test]
    #[ignore = "one minute of simulated drift with both resampler widths"]
    fn drift_and_first_impulse() {
        let mut reference = Bank::new(48000, 48000, 24, 240, true, true).unwrap();
        let mut narrow = Bank::with_channels(48000, 48000, 24, 240, true, true, 2).unwrap();
        let mut tracker = SyncClock::new(48000);
        let mut data = vec![0.; 16 * 240];
        let (mut output, mut expected) = (Vec::new(), Vec::new());
        let mut converted = 0;
        let mut detected = false;
        for block in 0..12_020 {
            if block == 12_000 {
                data[240] = 0.9;
            }
            narrow.process(&data, &mut output).unwrap();
            reference.process(&data, &mut expected).unwrap();
            data[240] = 0.;
            assert_eq!(output.len(), expected.len());
            assert!(output
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits()));
            let output_frames = output.len() / 16;
            detected |= output[output_frames..2 * output_frames]
                .iter()
                .any(|x| x.abs() > 0.25);
            assert!(!detected || block >= 12_000);
            // 240 samples per 5 ms block with a +500 ppm local clock error.
            let local = block * 240 * 10005 / 10000;
            let hz = tracker.observe(local, output_frames);
            narrow.tune(hz).unwrap();
            reference.tune(hz).unwrap();
            converted += output_frames as u64;
        }
        assert!(detected);
        assert!(converted.abs_diff(12_020 * 240 * 10005 / 10000) < 480);
    }

    #[test]
    fn clock_drift() {
        for ppm in [-500., 500.] {
            let mut clock = SyncClock::new(48000);
            let mut source = 0.0_f64;
            let mut hz = 48000.;
            for i in 0..12000 {
                let last = source.round();
                source += 240. * (1. + ppm / 1e6) * hz / 48000.;
                hz = clock.observe(i * 240, (source.round() - last) as usize);
                assert!((47904.0..=48096.0).contains(&hz))
            }
            assert!((hz - 48000. + ppm * 0.048).abs() < 4., "{ppm} {hz}");
            assert!((source - 12000. * 240.).abs() < 100.);
        }
    }
}
