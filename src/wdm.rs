//! WDM routing and stream monitoring. The packet module owns the ASIOVADPRO wire layout.
mod packet;
use crate::{matrix::Matrix, oas::Profile, LegacyDeviceLayout};
use packet::{mismatch, DeviceFormat, FORMAT_BYTES};
pub use packet::{Direction, Outcome, Packet, Request, HEADER, RESPONSE};
/// Relative to the first complete running read, not to the start of a Windows sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Onset {
    pub running: bool,
    pub starts: u64,
    pub frames: u64,
    pub first: Option<u64>,
    pub silent_runs: u64,
}
impl Onset {
    fn observe(&mut self, active: bool, channels: &[f64], frames: usize) {
        if !active {
            if self.running && self.first.is_none() {
                self.silent_runs += 1
            }
            self.running = false;
            return;
        }
        if !self.running {
            self.starts += 1;
            self.frames = 0;
            self.first = None;
            self.running = true
        }
        if self.first.is_none() {
            self.first = channels
                .chunks_exact(frames)
                .filter_map(|ch| ch.iter().position(|&x| x != 0.))
                .min()
                .map(|pos| self.frames + pos as u64)
        }
        self.frames += frames as u64;
    }
}
/// Original 2.4.4.2 reports a signed frame correction per completed transfer.
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamStatus {
    pub code: u32,
    mean_frames: f64,
    count: u64,
}
impl StreamStatus {
    fn observe(&mut self, code: u32, correction: i32) {
        self.code = code;
        if code == 1 {
            self.count += 1;
            self.mean_frames += (correction as f64 - self.mean_frames) / self.count as f64;
        } else {
            self.count = 0;
            self.mean_frames = 0.;
        }
    }
    pub fn latency_ms(&self, rate: f64, offset_ms: f64) -> Option<f64> {
        (self.count > 0 && rate > 0. && offset_ms.is_finite())
            .then(|| offset_ms + self.mean_frames * 1000. / rate)
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Monitor {
    pub streams: [[StreamStatus; 16]; 2],
    pub devices: usize,
    pub runs: [Onset; 16],
    pub failed_reads: u64,
    pub failed_writes: u64,
    pub mix_mismatched_hz: [Option<u32>; 16],
    pub invalid_formats: u64,
    /// Rate mismatch on the current SPEAKERS block, indexed by speaker group.
    pub mismatched_hz: [Option<u32>; 16],
}
pub struct Bus {
    monitor: Monitor,
    clock_reset: bool,
    failed_frames: [u64; 2],
    native: bool,
    // SYS returns the MIX format on either operation. Keep only the negotiated
    // descriptors, never audio, across a deferred or failed SPEAKERS read.
    mix_formats: [[u8; FORMAT_BYTES]; 16],
    negotiated: bool,
    pub strict_clock: bool,
    shared: bool,
    packet: Packet,
    frames: usize,
    rate: u32,
    speakers: Vec<f64>,
    capture: Vec<f64>,
    capture_peaks: [f32; 32],
    scratch: Vec<f64>,
    routing: Routing,
}

/// Check all negotiated PCM bytes, excluding the packet's alignment padding.
fn silent_pcm(data: &[u8]) -> bool {
    let (words, tail) = data.as_chunks::<8>();
    if let (Some(first), Some(last)) = (words.first(), words.last()) {
        if *first != [0; 8] || *last != [0; 8] {
            return false;
        }
    }
    words
        .iter()
        .fold(0u64, |bits, &w| bits | u64::from_ne_bytes(w))
        == 0
        && tail.iter().all(|&b| b == 0)
}

fn samples(n: usize) -> Result<Vec<f64>, &'static str> {
    let mut data = Vec::new();
    data.try_reserve_exact(n).map_err(|_| "Allocation failed")?;
    data.resize(n, 0.);
    Ok(data)
}
/// Validate both directions before locking the live graph.
pub struct Delays {
    rate: u32,
    read_offsets: [i32; 16],
    write_offsets: [i32; 16],
}
impl Delays {
    pub fn prepare(profile: &Profile, rate: u32) -> Result<Self, &'static str> {
        Ok(Self {
            rate,
            read_offsets: profile
                .wdm_offsets(2, rate)
                .ok_or("Invalid speaker delay")?,
            write_offsets: profile
                .wdm_offsets(3, rate)
                .ok_or("Invalid capture delay")?,
        })
    }
}
/// Compiled without touching the live packet or its negotiated formats.
pub struct Routing {
    delays: Delays,
    to_host: Matrix,
    to_driver: Matrix,
    from_host: Matrix,
    from_driver: Matrix,
    mix_mask: u32,
}
impl Routing {
    pub fn prepare(profile: &Profile, rate: u32) -> Result<Self, &'static str> {
        let from_host = Matrix::from_profile(profile, 3, 0, true)?;
        let from_driver = Matrix::from_profile(profile, 3, 1, true)?;
        Ok(Self {
            delays: Delays::prepare(profile, rate)?,
            to_host: Matrix::from_profile(profile, 2, 0, false)?,
            to_driver: Matrix::from_profile(profile, 2, 1, false)?,
            mix_mask: from_host.destination_mask32() | from_driver.destination_mask32(),
            from_host,
            from_driver,
        })
    }
}
impl Bus {
    pub fn set_delays(&mut self, delays: Delays) -> Result<(), &'static str> {
        if self.rate != delays.rate {
            return Err("Sample rate changed");
        }
        self.routing.delays = delays;
        Ok(())
    }

    pub fn swap_routing(&mut self, next: &mut Routing) -> Result<(), &'static str> {
        if self.rate != next.delays.rate {
            return Err("Sample rate changed");
        }
        std::mem::swap(&mut self.routing, next);
        Ok(())
    }

    pub fn new(
        layout: LegacyDeviceLayout,
        profile: &Profile,
        frames: usize,
        rate: u32,
        channels: usize,
    ) -> Result<Self, &'static str> {
        if frames == 0 || rate == 0 || channels == 0 {
            return Err("Invalid format");
        }
        let size = frames.checked_mul(128).ok_or("Packet overflow")?;
        let scratch = frames
            .checked_mul(channels.max(32))
            .ok_or("Channel overflow")?;
        Ok(Self {
            clock_reset: false,
            failed_frames: [0; 2],
            monitor: Monitor {
                devices: layout.settings().0 as usize,
                ..Default::default()
            },
            native: false,
            mix_formats: [[0; FORMAT_BYTES]; 16],
            negotiated: false,
            strict_clock: false,
            shared: false,
            packet: Packet::new(layout, size)?,
            frames,
            rate,
            speakers: samples(frames * 32)?,
            capture: samples(frames * 32)?,
            capture_peaks: [0.; 32],
            scratch: samples(scratch)?,
            routing: Routing::prepare(profile, rate)?,
        })
    }
    /// ASIOVADPRO.SYS distinguishes format queries (2) from PCM reads (0).
    /// The external test callback retains its existing packet contract.
    pub fn use_native_packets(&mut self) {
        self.native = true;
    }
    pub fn shared_speakers(&mut self, enabled: bool) {
        self.shared = enabled;
    }
    fn request(
        &mut self,
        write: bool,
        timestamp: u64,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        let offsets = if write {
            &self.routing.delays.write_offsets
        } else {
            &self.routing.delays.read_offsets
        };
        let speakers = self.native
            && (self.shared
                || !self.routing.to_host.is_empty()
                || !self.routing.to_driver.is_empty());
        let mix = self.native
            && (self.shared
                || !self.routing.from_host.is_empty()
                || !self.routing.from_driver.is_empty());
        let outcome = self.packet.exchange(
            Request {
                direction: if write {
                    Direction::Write
                } else {
                    Direction::Read
                },
                frames: self.frames as u32,
                rate: self.rate,
                timestamp,
                // Both flags describe the whole session. Toggling MIX on
                // alternating IOCTLs resets the driver's stream counter.
                // For MIX alone, query formats once before the first block.
                // Subsequent writes return the next block's format.
                flag: u32::from(mix && (speakers || self.negotiated)),
                mode: u32::from(speakers),
                strict: self.strict_clock,
                offsets: &offsets[..self.packet.devices],
            },
            true,
            send,
        )?;
        let failed = &mut self.failed_frames[usize::from(write)];
        match outcome {
            Outcome::Complete => {
                *failed = 0;
                self.clock_reset |= self.packet.changed();
                self.negotiated = true;
            }
            Outcome::Deferred => *failed = 0,
            Outcome::Missing | Outcome::Failed | Outcome::Short | Outcome::Reported(_) => {
                *failed = failed.saturating_add(self.frames as u64);
            }
        }
        for i in 0..self.packet.devices {
            if outcome == Outcome::Complete && (!write || self.native) {
                let format = self.packet.format_bytes(i, true);
                self.monitor.mix_mismatched_hz[i] = format.and_then(|b| mismatch(b, self.rate));
                if let Some(b) = format {
                    self.mix_formats[i].copy_from_slice(b);
                } else {
                    self.mix_formats[i].fill(0);
                }
            }
            let code = match outcome {
                Outcome::Complete => self.packet.status(i).unwrap(),
                Outcome::Deferred => 3,
                Outcome::Short => 0x80000065,
                _ => self.packet.status(i).unwrap(),
            };
            // A stopped or interrupted MIX write has its own status. Retain
            // the negotiated format for recovery, not an earlier rate warning.
            if write && !matches!(code, 1 | 0x80000000) {
                self.monitor.mix_mismatched_hz[i] = None;
            }
            self.monitor.streams[write as usize][i].observe(code, self.packet.correction(i));
        }
        Ok(outcome)
    }
    pub fn read(
        &mut self,
        host: &mut [f64],
        driver: &mut [f64],
        timestamp: u64,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        self.packet.audio().fill(0);
        let outcome = self
            .request(false, timestamp, send)
            .inspect_err(|_| self.speakers.fill(0.))?;
        if outcome != Outcome::Complete {
            self.speakers.fill(0.);
            // A skipped or failed read ends the current SPEAKERS run. MIX can
            // still write this block using its last negotiated formats.
            self.monitor.mismatched_hz.fill(None);
            for run in &mut self.monitor.runs[..self.packet.devices] {
                run.observe(false, &[], self.frames);
            }
            if outcome != Outcome::Deferred {
                self.monitor.failed_reads += 1;
            }
            return Ok(outcome);
        }
        let count = self.packet.devices;
        let per = 32 / count;
        let f = self.frames;
        self.monitor.devices = count;
        let mut decoded_end = 0;
        for i in 0..count {
            let format = self.packet.format_bytes(i, false);
            self.monitor.mismatched_hz[i] = self.packet.speaker_mismatch(i, self.rate);
            let begin = i * per * f;
            if self.packet.status(i) != Some(1) {
                self.monitor.runs[i].observe(false, &[], f);
                continue;
            }
            let Some(d) = format.and_then(|b| DeviceFormat::parse(b, self.rate, count)) else {
                self.monitor.invalid_formats += 1;
                self.monitor.runs[i].observe(false, &[], f);
                continue;
            };
            let audio = &self.packet.audio()[begin * 4..(i + 1) * per * f * 4];
            // A silent running stream still advances the onset counter.
            if silent_pcm(&audio[..d.codec.stride * f]) {
                self.monitor.runs[i].observe(true, &[], f);
                continue;
            }
            // The decoder overwrites every sample in an active channel.
            // Clear gaps together, including unused lanes of partial groups.
            self.speakers[decoded_end..begin].fill(0.);
            decoded_end = begin + d.channels * f;
            let samples = &mut self.speakers[begin..decoded_end];
            if d.channels == 2 {
                let (left, right) = samples.split_at_mut(f);
                d.codec.decode_stereo(audio, left, right)?;
            } else {
                for (c, dst) in samples.chunks_exact_mut(f).enumerate() {
                    d.codec
                        .decode(&audio[c * d.codec.format.width()..], dst, 256, false, None)?;
                }
            }
            self.monitor.runs[i].observe(true, samples, f);
        }
        self.speakers[decoded_end..].fill(0.);
        for (plan, dst) in [
            (&self.routing.to_host, host),
            (&self.routing.to_driver, driver),
        ] {
            let tmp = self
                .scratch
                .get_mut(..dst.len())
                .ok_or("Invalid channel count")?;
            if !dst.len().is_multiple_of(f) {
                return Err("Partial channel");
            }
            // Only the prefix containing routes needs a temporary mix.
            // Preserve the addition of positive zero, including for -0.0.
            let prefix = plan.destination_count().min(dst.len() / f) * f;
            let (routed, rest) = dst.split_at_mut(prefix);
            if !routed.is_empty() {
                let tmp = &mut tmp[..prefix];
                plan.render(f, &self.speakers, tmp)?;
                for (x, y) in routed.iter_mut().zip(tmp) {
                    *x += *y;
                }
            }
            for x in rest {
                *x += 0.;
            }
        }
        Ok(outcome)
    }
    /// A stopped endpoint or a sample-rate mismatch is not a broken transport.
    pub fn disconnected(&self) -> bool {
        self.failed_frames
            .iter()
            .any(|&n| n >= 2 * u64::from(self.rate))
    }
    pub fn take_clock_reset(&mut self) -> bool {
        std::mem::take(&mut self.clock_reset)
    }
    pub fn monitor(&self) -> Monitor {
        self.monitor
    }
    /// Planar speaker samples from the most recent read, before routing.
    pub fn speaker_samples(&self) -> &[f64] {
        &self.speakers
    }
    /// Pre-clamp peaks of channels actually delivered by the last successful write.
    pub fn capture_peaks(&self) -> &[f32; 32] {
        &self.capture_peaks
    }
    /// Planar capture mix, valid after a completed write.
    pub fn capture_samples(&self) -> &[f64] {
        &self.capture
    }
    pub fn write(
        &mut self,
        host: &[f64],
        driver: &[f64],
        timestamp: u64,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        self.write_shared(host, driver, None, timestamp, send)
    }
    pub fn write_shared(
        &mut self,
        host: &[f64],
        driver: &[f64],
        shared: Option<&[f64]>,
        timestamp: u64,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        let f = self.frames;
        let count = self.packet.devices;
        let per = 32 / count;
        self.capture_peaks.fill(0.);
        if shared.is_some_and(|s| s.len() != 32 * f) {
            return Err("Invalid shared capture size");
        }
        // A shared session must keep negotiating MIX formats even if every
        // return in this particular block is known to have no capture routes.
        if self.native
            && !self.shared
            && shared.is_none()
            && self.routing.from_host.is_empty()
            && self.routing.from_driver.is_empty()
        {
            // Idle queries do not establish the format of a future MIX
            // session. Query again before its first write, as on startup.
            self.negotiated = false;
            self.failed_frames[1] = 0;
            self.monitor.streams[1].fill(StreamStatus::default());
            self.monitor.mix_mismatched_hz.fill(None);
            return Ok(Outcome::Deferred);
        }
        self.routing.from_host.render(f, host, &mut self.capture)?;
        self.routing
            .from_driver
            .render(f, driver, &mut self.scratch[..32 * f])?;
        // Both matrices clear holes. A peer can still supply any of the 32
        // lanes, independently of this profile's local routes.
        let routed = if shared.is_some() {
            u32::MAX
        } else {
            self.routing.mix_mask
        };
        // The native driver can only consume channels with a negotiated format.
        // Keep sending packets even when every endpoint is idle.
        let mut prepared = [0; 16];
        self.packet.audio().fill(0);
        for (i, channels) in prepared[..count].iter_mut().enumerate() {
            let format = self.mix_formats[i];
            let device = DeviceFormat::parse(&format, self.rate, count);
            *channels = if self.native {
                device.as_ref().map_or(0, |d| d.channels)
            } else {
                per
            };
            let first = i * per;
            self.mix_capture(first..first + *channels, shared, routed);
            let Some(d) = device else {
                self.packet.set_mix_format(i, &[0; FORMAT_BYTES]);
                if DeviceFormat::rate(&format) != 0 {
                    self.monitor.invalid_formats += 1;
                }
                continue;
            };
            self.packet.set_mix_format(i, &format);
            if d.channels == 2 && (routed >> first) & 3 == 3 {
                let (left, right) = self.capture[first * f..(first + 2) * f].split_at(f);
                let bytes = &mut self.packet.audio()[first * f * 4..(i + 1) * per * f * 4];
                d.codec.encode_stereo(left, right, bytes)?;
                continue;
            }
            for c in 0..d.channels {
                if routed & (1 << (first + c)) == 0 {
                    continue;
                }
                let src = (first + c) * f;
                let start = first * f * 4 + c * d.codec.format.width();
                d.codec.encode(
                    &self.capture[src..src + f],
                    &mut self.packet.audio()[start..(i + 1) * per * f * 4],
                    256,
                    None,
                )?;
            }
        }
        let outcome = self.request(true, timestamp, send)?;
        if outcome != Outcome::Complete {
            // On errors the API still exposes this block's full mix, with no peaks.
            for (i, &channels) in prepared[..count].iter().enumerate() {
                self.mix_capture(i * per + channels..(i + 1) * per, shared, routed);
            }
            self.capture_peaks.fill(0.);
            self.monitor.failed_writes += 1;
        } else if self.native {
            for (i, &channels) in prepared[..count].iter().enumerate() {
                let delivered = self
                    .packet
                    .delivered_channels(i, &self.mix_formats[i], self.rate);
                if delivered > channels {
                    self.mix_capture(i * per + channels..i * per + delivered, shared, routed);
                }
                self.capture_peaks[i * per + delivered..(i + 1) * per].fill(0.);
                self.capture[(i * per + delivered) * f..(i + 1) * per * f].fill(0.);
            }
        }
        Ok(outcome)
    }

    fn mix_capture(
        &mut self,
        channels: std::ops::Range<usize>,
        shared: Option<&[f64]>,
        routed: u32,
    ) {
        let f = self.frames;
        for ch in channels {
            if routed & (1 << ch) == 0 {
                continue;
            }
            let start = ch * f;
            let lane = &mut self.capture[start..start + f];
            let mut peak = 0.0_f64;
            for (i, (x, y)) in lane.iter_mut().zip(&self.scratch[start..]).enumerate() {
                let mixed = *x + *y;
                let sample = match shared {
                    Some(s) => mixed + s[start + i],
                    None if self.shared => mixed + 0., // preserve the sign of a formerly silent sum
                    None => mixed,
                };
                peak = peak.max(sample.abs());
                *x = crate::pcm::limit(sample);
            }
            self.capture_peaks[ch] = peak as f32;
        }
    }
}

#[cfg(test)]
mod onset_tests {
    use super::*;
    #[test]
    fn signed_latency_and_pause() {
        let mut s = StreamStatus::default();
        assert_eq!(s.latency_ms(48000., 25.), None);
        s.observe(1, 480);
        s.observe(1, -96);
        assert_eq!(s.latency_ms(48000., 25.), Some(29.));
        s.observe(4, 0);
        assert_eq!(s.latency_ms(48000., 25.), None);
        s.observe(1, -48);
        assert_eq!(s.latency_ms(48000., 25.), Some(24.));
    }
    #[test]
    fn first_after_pause() {
        let mut x = Onset::default();
        for _ in 0..10 {
            x.observe(true, &[0.; 512], 256)
        }
        x.observe(false, &[], 256);
        assert_eq!(x.silent_runs, 1);
        for _ in 0..24 {
            x.observe(true, &[0.; 512], 256)
        }
        let mut b = [0.; 512];
        b[256] = -0.5;
        b[72] = 0.5;
        x.observe(true, &b, 256);
        assert_eq!(x.first, Some(6144));
        x.observe(false, &[], 256);
        x.observe(true, &b, 256);
        assert_eq!(x.first, Some(0));
        assert_eq!(x.starts, 3);
    }
}
