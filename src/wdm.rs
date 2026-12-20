//! ASIOVADPRO 2.4.4.2 packet layout. No device handle is opened here.
//! 0x180028410, 0x1800285a0 and 0x1800286f0.
use crate::LegacyDeviceLayout;
pub const HEADER: usize = 0x54c;
pub const RESPONSE: usize = 0x3c4;
const STATUS: usize = 0x188;
// The SYS response reserves 16 status words even with the 4x8 layout.
// The following word belongs to the whole transfer, not to an endpoint.
const PACKET_ERROR: usize = STATUS + 16 * 4;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Read,
    Write,
}
pub struct Request<'a> {
    pub direction: Direction,
    pub frames: u32,
    pub rate: u32,
    pub timestamp: u64,
    pub flag: u32,
    pub mode: u32,
    pub strict: bool,
    pub offsets: &'a [i32],
}
pub struct Packet {
    bytes: Vec<u8>,
    devices: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Missing,
    Deferred,
    Failed,
    Short,
    Reported(u32),
    Complete,
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
impl Packet {
    pub fn new(layout: LegacyDeviceLayout, payload: usize) -> Result<Self, &'static str> {
        let len = HEADER
            .checked_add(payload)
            .filter(|n| *n <= u32::MAX as usize)
            .ok_or("Transfer too large")?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| "Allocation failed")?;
        bytes.resize(len, 0);
        Ok(Self {
            bytes,
            devices: layout.settings().0 as usize,
        })
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn audio(&mut self) -> &mut [u8] {
        &mut self.bytes[HEADER..]
    }
    fn put(&mut self, offset: usize, v: u32) {
        self.bytes[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn status(&self, device: usize) -> Option<u32> {
        (device < self.devices).then(|| word(&self.bytes, STATUS + 4 * device))
    }
    pub fn changed(&self) -> bool {
        (0..self.devices).any(|i| word(&self.bytes, STATUS + 4 * (0xe1 + i)) == 1)
    }
    fn statuses(&mut self, value: u32) {
        for i in 0..self.devices {
            self.put(STATUS + i * 4, value)
        }
    }
    pub fn exchange(
        &mut self,
        req: Request<'_>,
        connected: bool,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        if req.offsets.len() != self.devices {
            return Err("Offset count mismatch");
        }
        for index in [0x11, 0x21, 0xc1, 0xd1, 0xe1] {
            self.bytes[STATUS + 4 * index..STATUS + 4 * (index + self.devices)].fill(0);
        }
        if !connected {
            self.bytes[STATUS..HEADER].fill(0);
            self.statuses(0x80000069);
            return Ok(Outcome::Missing);
        }
        let write = req.direction == Direction::Write;
        self.statuses(if write { 2 } else { 3 });
        self.put(0, req.frames);
        self.put(4, (self.bytes.len() - HEADER) as u32);
        self.put(8, if write { 1 } else { req.flag });
        self.put(12, req.mode);
        self.put(
            16,
            if write {
                1
            } else if req.mode != 0 {
                0
            } else {
                2
            },
        );
        self.bytes[20..28].copy_from_slice(&req.timestamp.to_le_bytes());
        self.put(28, req.rate);
        for (i, &off) in req.offsets.iter().enumerate() {
            self.put(32 + i * 4, off as u32)
        }
        self.put(0x60, req.strict as u32);
        self.put(0x184, 0);
        if !write && req.mode == 0 && req.flag != 0 {
            return Ok(Outcome::Deferred);
        }
        // The same buffer serves both directions. Never inherit a previous error.
        self.put(PACKET_ERROR, 0);
        let Some(len) = send(&mut self.bytes) else {
            self.statuses(0x80000064);
            return Ok(Outcome::Failed);
        };
        let err = word(&self.bytes, PACKET_ERROR);
        if err != 0 {
            self.statuses(0x80000066);
            return Ok(Outcome::Reported(err));
        }
        Ok(if len == RESPONSE {
            Outcome::Complete
        } else {
            Outcome::Short
        })
    }
}

// Device-specific audio areas follow the header in equal-sized slots.
// Each slot has room for 32-bit samples, even if Windows reports 16/24-bit PCM.
use crate::{
    matrix::Matrix,
    oas::Profile,
    pcm::{Channel, Format},
};
fn short(b: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([b[offset], b[offset + 1]])
}
struct DeviceFormat {
    codec: Channel,
    channels: usize,
}
impl Packet {
    fn speaker_mismatch(&self, i: usize, rate: u32) -> Option<u32> {
        match self.status(i)? {
            1 | 0x80000000 => mismatch(self.format_bytes(i, false)?, rate),
            _ => None,
        }
    }
    fn format_bytes(&self, i: usize, write: bool) -> Option<&[u8]> {
        let (active, base) = if write {
            (0x4cc, 0x36c)
        } else {
            (0x48c, 0x24c)
        };
        if i >= self.devices || word(&self.bytes, active + 4 * i) == 0 {
            return None;
        }
        Some(&self.bytes[base + 18 * i..base + 18 * (i + 1)])
    }
}
fn mismatch(b: &[u8], rate: u32) -> Option<u32> {
    let hz = word(b, 4);
    (hz != 0 && hz != rate).then_some(hz)
}
impl DeviceFormat {
    fn parse(b: &[u8], rate: u32, devices: usize) -> Option<Self> {
        let channels = short(b, 2) as usize;
        let stride = short(b, 12) as usize;
        let format = match short(b, 14) {
            16 => Format::I16,
            24 => Format::I24,
            32 => Format::I32,
            _ => return None,
        };
        if channels == 0
            || channels > 32 / devices
            || word(b, 4) != rate
            || stride != channels * format.width()
        {
            return None;
        }
        Some(DeviceFormat {
            codec: Channel { format, stride },
            channels,
        })
    }
}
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
    /// Rate mismatch on the last completed read, indexed by speaker group.
    pub mismatched_hz: [Option<u32>; 16],
}
pub struct Bus {
    monitor: Monitor,
    clock_reset: bool,
    failed_frames: [u64; 2],
    native: bool,
    // SYS returns the MIX format on either operation. Keep only the negotiated
    // descriptors, never audio, across a deferred or failed SPEAKERS read.
    mix_formats: [[u8; 18]; 16],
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
}
impl Routing {
    pub fn prepare(profile: &Profile, rate: u32) -> Result<Self, &'static str> {
        Ok(Self {
            delays: Delays::prepare(profile, rate)?,
            to_host: Matrix::from_profile(profile, 2, 0, false)?,
            to_driver: Matrix::from_profile(profile, 2, 1, false)?,
            from_host: Matrix::from_profile(profile, 3, 0, true)?,
            from_driver: Matrix::from_profile(profile, 3, 1, true)?,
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
            mix_formats: [[0; 18]; 16],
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
            self.monitor.streams[write as usize][i]
                .observe(code, word(&self.packet.bytes, 0x1cc + 4 * i) as i32);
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
        self.speakers.fill(0.);
        self.packet.audio().fill(0);
        let outcome = self.request(false, timestamp, send)?;
        if outcome != Outcome::Complete {
            if outcome != Outcome::Deferred {
                self.monitor.failed_reads += 1;
            }
            return Ok(outcome);
        }
        let count = self.packet.devices;
        let per = 32 / count;
        let f = self.frames;
        self.monitor.devices = count;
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
            for c in 0..d.channels {
                let dst = (i * per + c) * f;
                let start = i * per * f * 4 + c * d.codec.format.width();
                d.codec.decode(
                    &self.packet.audio()[start..(i + 1) * per * f * 4],
                    &mut self.speakers[dst..dst + f],
                    256,
                    false,
                    None,
                )?;
            }
            self.monitor.runs[i].observe(true, &self.speakers[begin..begin + d.channels * f], f);
        }
        for (plan, dst) in [
            (&self.routing.to_host, host),
            (&self.routing.to_driver, driver),
        ] {
            let tmp = self
                .scratch
                .get_mut(..dst.len())
                .ok_or("Invalid channel count")?;
            plan.render(f, &self.speakers, tmp)?;
            for (x, y) in dst.iter_mut().zip(tmp) {
                *x += *y;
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
    /// Planar capture mix, valid after a completed write.
    /// Pre-clamp peaks of channels actually delivered by the last successful write.
    pub fn capture_peaks(&self) -> &[f32; 32] {
        &self.capture_peaks
    }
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
        if self.native
            && shared.is_none()
            && self.routing.from_host.is_empty()
            && self.routing.from_driver.is_empty()
        {
            self.failed_frames[1] = 0;
            self.monitor.streams[1].fill(StreamStatus::default());
            return Ok(Outcome::Deferred);
        }
        self.routing.from_host.render(f, host, &mut self.capture)?;
        self.routing
            .from_driver
            .render(f, driver, &mut self.scratch[..32 * f])?;
        for (ch, lane) in self.capture.chunks_exact_mut(f).enumerate() {
            let start = ch * f;
            let mut peak = 0.0_f64;
            for (i, (x, y)) in lane.iter_mut().zip(&self.scratch[start..]).enumerate() {
                let mixed = *x + *y;
                let sample = shared.map_or(mixed, |s| mixed + s[start + i]);
                peak = peak.max(sample.abs());
                *x = sample.clamp(-1., 1.);
            }
            self.capture_peaks[ch] = peak as f32;
        }
        self.packet.audio().fill(0);
        for i in 0..count {
            let pos = 0x64 + 18 * i;
            self.packet.bytes[pos..pos + 18].fill(0);
            let format = &self.mix_formats[i];
            let Some(d) = DeviceFormat::parse(format, self.rate, count) else {
                if word(format, 4) != 0 {
                    self.monitor.invalid_formats += 1;
                }
                continue;
            };
            self.packet.bytes[pos..pos + 18].copy_from_slice(format);
            for c in 0..d.channels {
                let src = (i * per + c) * f;
                let start = i * per * f * 4 + c * d.codec.format.width();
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
            self.capture_peaks.fill(0.);
            self.monitor.failed_writes += 1;
        } else if self.native {
            // SYS accepts a packet but substitutes silence if the 18-byte
            // format changed during the block. Meter only delivered channels.
            for i in 0..count {
                let pos = 0x64 + 18 * i;
                let fmt = &self.mix_formats[i];
                let delivered = if self.packet.status(i) == Some(1)
                    && self.packet.bytes[pos..pos + 18] == fmt[..]
                {
                    DeviceFormat::parse(fmt, self.rate, count).map_or(0, |d| d.channels)
                } else {
                    0
                };
                self.capture_peaks[i * per + delivered..(i + 1) * per].fill(0.);
                self.capture[(i * per + delivered) * f..(i + 1) * per * f].fill(0.);
            }
        }
        Ok(outcome)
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
    fn mismatch_only_on_active_speaker() {
        let mut p = Packet::new(LegacyDeviceLayout::SixteenStereo, 0).unwrap();
        let i = 15;
        p.put(0x24c + 18 * i + 4, 44100);
        p.put(STATUS + i * 4, 1);
        assert_eq!(p.speaker_mismatch(i, 48000), None);
        p.put(0x48c + i * 4, 1);
        assert_eq!(p.speaker_mismatch(i, 48000), Some(44100));
        assert_eq!(p.speaker_mismatch(i, 44100), None);
        p.put(STATUS + i * 4, 0x80000000);
        assert_eq!(p.speaker_mismatch(i, 48000), Some(44100));
        p.put(STATUS + i * 4, 5);
        assert_eq!(p.speaker_mismatch(i, 48000), None);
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
