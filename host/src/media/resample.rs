use super::net::bad;
use std::{ffi::c_void, io, ptr::NonNull};

extern "C" {
    fn network_new(bits: i32, from: f64, to: f64, frames: i32, fixed: bool) -> *mut c_void;
    fn network_delete(p: *mut c_void);
    fn network_clear(p: *mut c_void);
    fn network_delay(p: *mut c_void) -> i32;
    fn network_tune(p: *mut c_void, rate: f64) -> bool;
    fn network_process(p: *mut c_void, data: *mut f64, n: i32, out: *mut *mut f64) -> i32;
}
struct Lane(NonNull<c_void>);
impl Drop for Lane {
    fn drop(&mut self) {
        unsafe { network_delete(self.0.as_ptr()) }
    }
}
pub(crate) struct Bank {
    lanes: Vec<Lane>,
    work: Vec<f64>,
    nominal: f64,
    current: f64,
    pub delay_ms: u32,
}
impl Bank {
    pub fn new(
        from: u32,
        to: u32,
        bits: u16,
        frames: usize,
        receive: bool,
        sync: bool,
    ) -> io::Result<Self> {
        Self::with_channels(from, to, bits, frames, receive, sync, 16)
    }

    // The negotiated channel count is fixed for the life of the connection.
    // Never use a packet's sparse mask here: quiet lanes still have phase and tail.
    pub fn with_channels(
        from: u32,
        to: u32,
        bits: u16,
        frames: usize,
        receive: bool,
        sync: bool,
        channels: usize,
    ) -> io::Result<Self> {
        if !(1..=655350).contains(&from)
            || !(1..=655350).contains(&to)
            || from.max(to) > 128 * from.min(to)
            || frames == 0
            || !(1..=16).contains(&channels)
        {
            return Err(bad());
        }
        let mut b = Self {
            lanes: vec![],
            work: vec![0.; frames.min(1024)],
            nominal: to as f64,
            current: to as f64,
            delay_ms: 0,
        };
        if from == to && !sync {
            return Ok(b);
        }
        if receive {
            b.current = (b.nominal * 1.004).floor().max(b.nominal * 1.002);
            // Equal constructor rates suppress the interpolator entirely.
            if b.current == from as f64 {
                b.current += 1.;
            }
        }
        for _ in 0..channels {
            let p = unsafe {
                network_new(
                    bits as i32,
                    from as f64,
                    b.current,
                    b.work.len() as i32,
                    !receive,
                )
            };
            b.lanes.push(Lane(NonNull::new(p).ok_or_else(bad)?));
        }
        b.delay_ms = unsafe { network_delay(b.lanes[0].0.as_ptr()) } as u32 * 1000 / from;
        b.tune(b.nominal)?;
        Ok(b)
    }
    pub(crate) fn clear(&mut self) -> io::Result<()> {
        for lane in &self.lanes {
            unsafe { network_clear(lane.0.as_ptr()) };
        }
        self.tune(self.nominal)
    }

    pub fn tune(&mut self, rate: f64) -> io::Result<()> {
        if !(self.nominal * 0.998..=self.nominal * 1.002).contains(&rate) {
            return Err(bad());
        }
        if rate != self.current {
            for lane in &self.lanes {
                if !unsafe { network_tune(lane.0.as_ptr(), rate) } {
                    return Err(bad());
                }
            }
            self.current = rate;
        }
        Ok(())
    }
    pub fn bypass(&self) -> bool {
        self.lanes.is_empty()
    }
    pub fn process(&mut self, input: &[f64], out: &mut Vec<f64>) -> io::Result<()> {
        // NETWORK always exchanges complete 16-channel racks.
        self.process_planar(input, out, 16)
    }
    pub(crate) fn process_planar(
        &mut self,
        input: &[f64],
        out: &mut Vec<f64>,
        width: usize,
    ) -> io::Result<()> {
        if !(1..=16).contains(&width) || width < self.lanes.len() {
            return Err(bad());
        }
        let frames = input.len() / width;
        if frames == 0 || frames * width != input.len() {
            return Err(bad());
        }
        out.clear();
        if self.lanes.is_empty() {
            out.extend_from_slice(input);
            return Ok(());
        }
        let mut expected = None;
        for (lane, samples) in self.lanes.iter().zip(input.chunks_exact(frames)) {
            let start = out.len();
            for part in samples.chunks(self.work.len()) {
                self.work[..part.len()].copy_from_slice(part);
                let mut ptr = std::ptr::null_mut();
                // The filter can overwrite its input or return internal storage.
                // Copy before touching either buffer again.
                let n = unsafe {
                    network_process(
                        lane.0.as_ptr(),
                        self.work.as_mut_ptr(),
                        part.len() as i32,
                        &mut ptr,
                    )
                };
                if n == 0 {
                    continue;
                }
                if n < 0 || ptr.is_null() || out.len() - start + n as usize > 65535 {
                    return Err(bad());
                }
                out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, n as usize) });
            }
            let count = out.len() - start;
            if expected.replace(count).is_some_and(|n| n != count) {
                return Err(bad());
            }
        }
        if self.lanes.len() < width {
            out.resize(expected.unwrap_or(0) * width, 0.);
        }
        Ok(())
    }
}

// Local time comes from completed ASIO blocks, including silence during underruns.
pub(super) struct SyncClock {
    hz: f64,
    base: Option<u64>,
    start: u64,
    converted: u64,
    sum: f64,
    count: u64,
    previous: Option<f64>,
    mean: f64,
    weight: u32,
    window: f64,
    current: f64,
}
impl SyncClock {
    pub fn new(rate: u32) -> Self {
        let hz = rate as f64;
        Self {
            hz,
            base: None,
            start: 0,
            converted: 0,
            sum: 0.,
            count: 0,
            previous: None,
            mean: hz,
            weight: 3,
            window: 1.,
            current: hz,
        }
    }
    pub fn observe(&mut self, local: u64, frames: usize) -> f64 {
        if frames == 0 {
            return self.current;
        }
        let origin = *self.base.get_or_insert(local);
        let elapsed = local - origin;
        self.sum += self.converted as f64 - elapsed as f64;
        self.converted += frames as u64;
        self.count += 1;
        let seconds = (elapsed - self.start) as f64 / self.hz;
        if seconds < self.window {
            return self.current;
        }
        let skew = self.sum / self.count as f64;
        let ms = self.hz / 1000.;
        if skew.abs() > 10. * ms {
            *self = Self::new(self.hz as u32);
            return self.current;
        }
        let prev = self.previous.unwrap_or(f64::INFINITY);
        let diff = (skew - prev).abs();
        let stable = diff < ms && prev.abs() < ms && skew.abs() < ms;
        let damping = if skew.abs() > 2. * ms {
            2.
        } else if !stable {
            3.
        } else if diff < ms * 0.25 {
            5.
        } else {
            4.
        };
        if stable && diff < ms * 0.5 {
            self.mean += (self.current - self.mean) / (self.weight + 1) as f64;
            self.weight += 1;
            if self.weight > 5 {
                self.weight = 2
            }
        }
        self.current =
            (self.mean - skew / (damping * seconds)).clamp(self.hz * 0.998, self.hz * 1.002);
        self.window = if stable {
            (self.window + if damping == 5. { 1. } else { 0.5 }).min(6.66)
        } else {
            1.
        };
        self.previous = Some(skew);
        self.sum = 0.;
        self.count = 0;
        self.start = elapsed;
        self.current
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
                let n = output.len() / 16;
                for (i, present) in seen.iter_mut().enumerate() {
                    *present |= output[i * n..(i + 1) * n].iter().any(|s| s.abs() > 0.05);
                }
            }
            assert_eq!(seen, [true, true]);
        }
        for n in [0, 17] {
            assert!(Bank::with_channels(44100, 48000, 24, 128, true, true, n).is_err());
        }
    }
    #[test]
    fn planar_rate_and_phase() {
        for bits in [16, 24, 32] {
            for (from, to, rx, sync) in [
                (48000, 44100, false, false),
                (44100, 48000, true, false),
                (48000, 48000, true, true),
                (48000, 96000, false, false),
                (96000, 48000, false, false),
                (96000, 44100, true, true),
                (48192, 48000, true, true),
            ] {
                let mut b = Bank::new(from, to, bits, 256, rx, sync).unwrap();
                let mut data = vec![];
                let mut out = vec![];
                let mut n = 0;
                let wave = |i: usize, rate: u32| {
                    (std::f64::consts::TAU * 1000. * i as f64 / rate as f64).sin() * 0.5
                };
                for len in [17, 500, 256, 2000, 511, 1024, 5000] {
                    let mut input = vec![0.; len * 16];
                    for i in 0..len {
                        input[i + 15 * len] = wave(i + n, from)
                    }
                    b.process(&input, &mut data).unwrap();
                    n += len;
                    let f = data.len() / 16;
                    assert!(data[..f * 15].iter().all(|v| *v == 0.));
                    out.extend_from_slice(&data[f * 15..]);
                }
                let expected = n * to as usize / from as usize;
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
        let mut b = Bank::new(48000, 48000, 16, 128, true, false).unwrap();
        let mut out = vec![];
        b.process(&[0.123; 16], &mut out).unwrap();
        assert_eq!(out, [0.123; 16]);
        assert!(Bank::new(1, 48000, 16, 1024, true, true).is_err());
        assert!(Bank::new(0, 48000, 16, 1024, true, true).is_err());
    }
    #[test]
    fn retune_in_flight() {
        for bits in [16, 24, 32] {
            let mut b = Bank::new(48000, 48000, bits, 256, true, true).unwrap();
            let input = vec![0.25; 16 * 256];
            let mut out = vec![];
            for _ in 0..8 {
                b.process(&input, &mut out).unwrap();
            }
            for rate in [48096., 47904., 48000.] {
                b.tune(rate).unwrap();
                let mut frames = 0;
                for _ in 0..188 {
                    b.process(&input, &mut out).unwrap();
                    assert!(out.iter().all(|v| (*v - 0.25).abs() < 0.00001));
                    frames += out.len() / 16;
                }
                assert!((frames as f64 - 188. * 256. * rate / 48000.).abs() < 2.);
            }
            assert!(b.tune(48100.).is_err());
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
        for i in 0..12_020 {
            if i == 12_000 {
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
            let n = output.len() / 16;
            detected |= output[n..2 * n].iter().any(|x| x.abs() > 0.25);
            assert!(!detected || i >= 12_000);
            let local = i * 240 * 10005 / 10000;
            let hz = tracker.observe(local, n);
            narrow.tune(hz).unwrap();
            reference.tune(hz).unwrap();
            converted += n as u64;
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
