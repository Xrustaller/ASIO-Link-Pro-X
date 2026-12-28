//! WDM routing and stream monitoring. The packet module owns the ASIOVADPRO wire layout.
mod packet;

use crate::{matrix::Matrix, oas::Profile, LegacyDeviceLayout};
use packet::{mismatch, DeviceFormat, FORMAT_BYTES};
pub use packet::{Direction, Outcome, Packet, Request, HEADER, RESPONSE};

/// The driver reserves 32 channels of 32 bits even for packed 16-bit streams.
pub const TRANSFER_FRAME_BYTES: usize = 32 * size_of::<i32>();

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

/// Planar sum of completed client returns. Only marked channels are valid.
#[derive(Clone, Copy)]
pub struct SharedCapture<'a> {
    pub samples: &'a [f64],
    pub channel_mask: u32,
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
    decoded_speakers: u32,
    capture: Vec<f64>,
    capture_peaks: [f32; 32],
    scratch: Vec<f64>,
    routing: Routing,
}

/// Check all negotiated PCM bytes, excluding the packet's alignment padding.
fn is_silent_pcm(data: &[u8]) -> bool {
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

fn samples(sample_count: usize) -> Result<Vec<f64>, &'static str> {
    let mut data = Vec::new();
    data.try_reserve_exact(sample_count)
        .map_err(|_| "Allocation failed")?;
    data.resize(sample_count, 0.);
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

/// With both banks active HOST IN goes into MIX first. HOST OUT can be
/// borrowed directly unless it needs gain or a separate ordered sum.
enum CapturePlan {
    HostInOnly,
    HostOutOnly,
    DirectOutputs([Option<u8>; 32]),
    RenderedOutputs(usize),
}

/// Compiled without touching the live packet or its negotiated formats.
pub struct Routing {
    delays: Delays,
    to_host: Matrix,
    to_driver: Matrix,
    from_host: Matrix,
    from_driver: Matrix,
    mix_mask: u32,
    capture_plan: CapturePlan,
}

impl Routing {
    pub fn prepare(profile: &Profile, rate: u32) -> Result<Self, &'static str> {
        let from_host = Matrix::from_profile(profile, 3, 0, true)?;
        let from_driver = Matrix::from_profile(profile, 3, 1, true)?;
        let capture_plan = if from_host.is_empty() {
            CapturePlan::HostOutOnly
        } else if from_driver.is_empty() {
            CapturePlan::HostInOnly
        } else if let Some(sources) = from_driver.direct_sources32() {
            CapturePlan::DirectOutputs(sources)
        } else {
            CapturePlan::RenderedOutputs(from_driver.destination_count().min(32))
        };
        Ok(Self {
            capture_plan,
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
        let size = frames
            .checked_mul(TRANSFER_FRAME_BYTES)
            .ok_or("Packet overflow")?;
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
            decoded_speakers: 0,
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

    /// Ask for current formats on the next block, including in MIX-only mode.
    /// A Windows endpoint changing format does not reset the ASIO clock.
    pub fn refresh_formats(&mut self) {
        self.negotiated = false;
    }

    /// Begin a fresh WDM connection with the same layout and ASIO format.
    /// Keep routes, delays and session totals. Even MIX-only needs a new
    /// format query before it can encode the first block for this driver.
    pub fn reset_transport(&mut self) {
        self.negotiated = false;
        self.clock_reset = false;
        self.failed_frames = [0; 2];
        self.mix_formats.fill([0; FORMAT_BYTES]);
        self.packet.clear();
        self.speakers.fill(0.);
        self.decoded_speakers = 0;
        self.capture.fill(0.);
        self.capture_peaks.fill(0.);
        self.scratch.fill(0.);

        self.monitor.streams.fill([StreamStatus::default(); 16]);
        self.monitor.mismatched_hz.fill(None);
        self.monitor.mix_mismatched_hz.fill(None);
        for run in &mut self.monitor.runs[..self.monitor.devices] {
            run.observe(false, &[], self.frames);
            run.frames = 0;
            run.first = None;
        }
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
        self.decoded_speakers = 0;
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
        let devices = self.packet.devices;
        let channels_per_device = 32 / devices;
        let frames = self.frames;
        self.monitor.devices = devices;
        let mut decoded_end = 0;
        for i in 0..devices {
            let format = self.packet.format_bytes(i, false);
            self.monitor.mismatched_hz[i] = self.packet.speaker_mismatch(i, self.rate);
            let begin = i * channels_per_device * frames;
            if self.packet.status(i) != Some(1) {
                self.monitor.runs[i].observe(false, &[], frames);
                continue;
            }
            let Some(stream_format) =
                format.and_then(|b| DeviceFormat::parse(b, self.rate, devices))
            else {
                self.monitor.invalid_formats += 1;
                self.monitor.runs[i].observe(false, &[], frames);
                continue;
            };
            // Every driver slot reserves four bytes per sample, even for packed PCM.
            let audio = &self.packet.audio()[begin * 4..(i + 1) * channels_per_device * frames * 4];
            // A silent running stream still advances the onset counter.
            if is_silent_pcm(&audio[..stream_format.codec.stride * frames]) {
                self.monitor.runs[i].observe(true, &[], frames);
                continue;
            }
            // The decoder overwrites every sample in an active channel.
            // Clear gaps together, including unused lanes of partial groups.
            self.speakers[decoded_end..begin].fill(0.);
            decoded_end = begin + stream_format.channels * frames;
            let samples = &mut self.speakers[begin..decoded_end];
            if stream_format.channels == 2 {
                let (left, right) = samples.split_at_mut(frames);
                stream_format.codec.decode_stereo(audio, left, right)?;
            } else {
                for (channel, destination) in samples.chunks_exact_mut(frames).enumerate() {
                    stream_format.codec.decode(
                        &audio[channel * stream_format.codec.format.width()..],
                        destination,
                        256,
                        false,
                        None,
                    )?;
                }
            }
            // Silence was checked for the whole device, not each lane.
            // Include even unrouted inputs, excluding unused format padding.
            let lanes = (1_u32 << stream_format.channels) - 1;
            self.decoded_speakers |= lanes << (i * channels_per_device);
            self.monitor.runs[i].observe(true, samples, frames);
        }
        self.speakers[decoded_end..].fill(0.);
        for (plan, destination) in [
            (&self.routing.to_host, host),
            (&self.routing.to_driver, driver),
        ] {
            let scratch_mix = self
                .scratch
                .get_mut(..destination.len())
                .ok_or("Invalid channel count")?;
            if !destination.len().is_multiple_of(frames) {
                return Err("Partial channel");
            }
            // Only the prefix containing routes needs a temporary mix.
            // Preserve the addition of positive zero, including for -0.0.
            let prefix = plan.destination_count().min(destination.len() / frames) * frames;
            let (routed, rest) = destination.split_at_mut(prefix);
            if !routed.is_empty() {
                let scratch_mix = &mut scratch_mix[..prefix];
                plan.render(frames, &self.speakers, scratch_mix)?;
                for (x, y) in routed.iter_mut().zip(scratch_mix) {
                    *x += *y;
                }
            }
            for x in rest {
                *x += 0.;
            }
        }
        Ok(outcome)
    }

    /// Either direction has an unresolved transfer failure, even a transient one.
    pub fn has_transfer_errors(&self) -> bool {
        self.failed_frames != [0, 0]
    }

    /// A stopped endpoint or a sample-rate mismatch is not a broken transport.
    pub fn disconnected(&self) -> bool {
        // Count failed frames per direction. Two seconds of continuous failure triggers recovery.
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

    /// Channels that may contain audio in the most recent SPEAKERS block.
    pub fn decoded_speakers(&self) -> u32 {
        self.decoded_speakers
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
        let shared = shared.map(|samples| SharedCapture {
            samples,
            channel_mask: u32::MAX,
        });
        self.write_masked(host, driver, shared, timestamp, send)
    }

    pub fn write_masked(
        &mut self,
        host: &[f64],
        driver: &[f64],
        shared: Option<SharedCapture<'_>>,
        timestamp: u64,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        let frames = self.frames;
        let devices = self.packet.devices;
        let channels_per_device = 32 / devices;
        self.capture_peaks.fill(0.);
        if shared.is_some_and(|s| s.samples.len() != 32 * frames) {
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
        self.render_capture(host, driver)?;
        let routed = self.routing.mix_mask | shared.map_or(0, |s| s.channel_mask);
        // The native driver can only consume channels with a negotiated format.
        // Keep sending packets even when every endpoint is idle.
        let mut prepared = [0; 16];
        self.packet.audio().fill(0);
        for (i, channels) in prepared[..devices].iter_mut().enumerate() {
            let format = self.mix_formats[i];
            let device = DeviceFormat::parse(&format, self.rate, devices);
            *channels = if self.native {
                device
                    .as_ref()
                    .map_or(0, |stream_format| stream_format.channels)
            } else {
                channels_per_device
            };
            let first_channel = i * channels_per_device;
            self.mix_capture(
                first_channel..first_channel + *channels,
                shared,
                routed,
                driver,
            );
            let Some(stream_format) = device else {
                self.packet.set_mix_format(i, &[0; FORMAT_BYTES]);
                if DeviceFormat::rate(&format) != 0 {
                    self.monitor.invalid_formats += 1;
                }
                continue;
            };
            self.packet.set_mix_format(i, &format);
            // The low two bits after shifting represent this device’s left and right lanes.
            const STEREO_MASK: u32 = 0b11;
            if stream_format.channels == 2 && (routed >> first_channel) & STEREO_MASK == STEREO_MASK
            {
                let (left, right) = self.capture
                    [first_channel * frames..(first_channel + 2) * frames]
                    .split_at(frames);
                let bytes = &mut self.packet.audio()
                    [first_channel * frames * 4..(i + 1) * channels_per_device * frames * 4];
                stream_format.codec.encode_stereo(left, right, bytes)?;
                continue;
            }
            for channel in 0..stream_format.channels {
                if routed & (1 << (first_channel + channel)) == 0 {
                    continue;
                }
                let sample_offset = (first_channel + channel) * frames;
                let start =
                    first_channel * frames * 4 + channel * stream_format.codec.format.width();
                stream_format.codec.encode(
                    &self.capture[sample_offset..sample_offset + frames],
                    &mut self.packet.audio()[start..(i + 1) * channels_per_device * frames * 4],
                    256,
                    None,
                )?;
            }
        }
        let outcome = self.request(true, timestamp, send)?;
        if outcome != Outcome::Complete {
            // On errors the API still exposes this block's full mix, with no peaks.
            for (i, &channels) in prepared[..devices].iter().enumerate() {
                self.mix_capture(
                    i * channels_per_device + channels..(i + 1) * channels_per_device,
                    shared,
                    routed,
                    driver,
                );
            }
            self.capture_peaks.fill(0.);
            self.monitor.failed_writes += 1;
        } else if self.native {
            for (i, &channels) in prepared[..devices].iter().enumerate() {
                let delivered = self
                    .packet
                    .delivered_channels(i, &self.mix_formats[i], self.rate);
                if delivered > channels {
                    self.mix_capture(
                        i * channels_per_device + channels..i * channels_per_device + delivered,
                        shared,
                        routed,
                        driver,
                    );
                }
                self.capture_peaks
                    [i * channels_per_device + delivered..(i + 1) * channels_per_device]
                    .fill(0.);
                self.capture[(i * channels_per_device + delivered) * frames
                    ..(i + 1) * channels_per_device * frames]
                    .fill(0.);
            }
        }
        Ok(outcome)
    }

    fn render_capture(&mut self, host: &[f64], driver: &[f64]) -> Result<(), &'static str> {
        let frames = self.frames;
        let routing = &self.routing;
        // Validate even the unused bank, preserving the original error order.
        if !host.len().is_multiple_of(frames) || !driver.len().is_multiple_of(frames) {
            routing.from_host.render(frames, host, &mut self.capture)?;
            return Err("Partial channel");
        }
        let (matrix, samples) = match routing.capture_plan {
            CapturePlan::HostOutOnly => (&routing.from_driver, driver),
            _ => (&routing.from_host, host),
        };
        // Clear all channels after the last route in one pass.
        let len = matrix.destination_count().min(32) * frames;
        let (routed, silence) = self.capture.split_at_mut(len);
        matrix.render(frames, samples, routed)?;
        silence.fill(0.);
        if let CapturePlan::RenderedOutputs(channels) = routing.capture_plan {
            routing
                .from_driver
                .render(frames, driver, &mut self.scratch[..channels * frames])?;
        }
        Ok(())
    }

    fn mix_capture(
        &mut self,
        channels: std::ops::Range<usize>,
        shared: Option<SharedCapture<'_>>,
        routed: u32,
        driver: &[f64],
    ) {
        let frames = self.frames;
        let add_silence = self.shared || shared.is_some();
        for channel in channels {
            if routed & (1 << channel) == 0 {
                continue;
            }
            let start = channel * frames;
            let lane = &mut self.capture[start..start + frames];
            let extra = match &self.routing.capture_plan {
                CapturePlan::HostInOnly | CapturePlan::HostOutOnly => None,
                CapturePlan::DirectOutputs(sources) => sources[channel].and_then(|src| {
                    let offset = usize::from(src) * frames;
                    driver.get(offset..offset + frames)
                }),
                // Past the rendered prefix, scratch may still hold SPEAKERS.
                CapturePlan::RenderedOutputs(count) => {
                    (channel < *count).then(|| &self.scratch[start..start + frames])
                }
            };
            let peer = shared
                .filter(|s| s.channel_mask & (1 << channel) != 0)
                .map(|s| &s.samples[start..start + frames]);
            // Select the source planes once per channel. Adding an empty
            // bank's +0.0 still matters for signed zero.
            self.capture_peaks[channel] = match (extra, peer) {
                (Some(b), Some(p)) => mix_lane(lane, |i, a| a + b[i] + p[i]),
                (Some(b), None) if add_silence => mix_lane(lane, |i, a| a + b[i] + 0.),
                (Some(b), None) => mix_lane(lane, |i, a| a + b[i]),
                (None, Some(p)) => mix_lane(lane, |i, a| a + 0. + p[i]),
                (None, None) => mix_lane(lane, |_, a| a + 0.),
            };
        }
    }
}

#[inline]
fn mix_lane(lane: &mut [f64], sum: impl Fn(usize, f64) -> f64) -> f32 {
    let mut peak = 0.0_f64;
    for (i, x) in lane.iter_mut().enumerate() {
        let sample = sum(i, *x);
        peak = peak.max(sample.abs());
        *x = crate::pcm::limit(sample);
    }
    peak as f32
}

#[cfg(test)]
mod onset_tests {
    use super::*;
    #[test]
    fn signed_latency_and_pause() {
        let mut status = StreamStatus::default();
        assert_eq!(status.latency_ms(48000., 25.), None);
        status.observe(1, 480);
        status.observe(1, -96);
        assert_eq!(status.latency_ms(48000., 25.), Some(29.));
        status.observe(4, 0);
        assert_eq!(status.latency_ms(48000., 25.), None);
        status.observe(1, -48);
        assert_eq!(status.latency_ms(48000., 25.), Some(24.));
    }

    #[test]
    fn first_after_pause() {
        let mut onset = Onset::default();
        for _ in 0..10 {
            onset.observe(true, &[0.; 512], 256)
        }
        onset.observe(false, &[], 256);
        assert_eq!(onset.silent_runs, 1);
        for _ in 0..24 {
            onset.observe(true, &[0.; 512], 256)
        }
        let mut samples = [0.; 512];
        samples[256] = -0.5;
        samples[72] = 0.5;
        onset.observe(true, &samples, 256);
        assert_eq!(onset.first, Some(6144));
        onset.observe(false, &[], 256);
        onset.observe(true, &samples, 256);
        assert_eq!(onset.first, Some(0));
        assert_eq!(onset.starts, 3);
    }
}
