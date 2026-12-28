use super::activity::row;
use super::*;
use asio_link_core::wdm::SharedCapture;

/// All participants share one deadline, including work done before publishing
/// the first request. The MIX accumulator is valid only after the first sum.
struct Cycle {
    meta: multi::Callback,
    started: Instant,
    clients_started: Option<Instant>,
    wdm: WdmAccess,
    capture_mask: u32,
}

#[derive(PartialEq, Eq)]
enum WdmAccess {
    Offline,
    WriteOnly,
    Duplex,
}

impl Cycle {
    fn capture<'a>(&'a mut self, endpoint: &'a mut Option<Endpoint>) -> Option<multi::Capture<'a>> {
        if self.wdm == WdmAccess::Offline {
            return None;
        }
        Some(multi::Capture {
            samples: &mut endpoint.as_mut()?.capture,
            channel_mask: &mut self.capture_mask,
        })
    }
}

impl ClientChannel {
    fn pcm(&mut self, half: usize, frames: usize) -> Result<&mut [u8]> {
        let bytes = frames
            .checked_mul(self.codec.stride)
            .ok_or(Error::BadBuffers)?;
        let words = self.data.get_mut(half).ok_or(Error::BadBuffers)?;
        // SAFETY: u64 has no padding, and every bit pattern is valid in both
        // types. The byte view borrows the actual allocation, excluding padding
        // at the end of the last word. Mixer-only lanes have no PCM storage.
        let (_, raw, _) = unsafe { words.align_to_mut::<u8>() };
        raw.get_mut(..bytes).ok_or(Error::BadBuffers)
    }
}

impl Client {
    pub(crate) unsafe fn process(
        &mut self,
        half: usize,
        time_info: Ptr,
        direct: i32,
        source: &[f64],
        output: &mut [f64],
        callback_start: Instant,
    ) {
        let frames = self.frames;
        if self
            .input_routes
            .render(frames, source, &mut self.host_input)
            .is_err()
        {
            return;
        }
        let meta = self.callback_meta(half, time_info, direct, callback_start);
        let mut cycle = Cycle {
            meta,
            started: callback_start,
            wdm: self.receive_inputs(meta.stamp, output, callback_start),
            clients_started: None,
            capture_mask: 0,
        };
        self.publish_inputs(&mut cycle, source);
        match self.buffer_use {
            BufferUse::Mixer => self.render_tool(meta.position, output),
            BufferUse::Client => {
                if self.process_pcm(meta, time_info, output).is_err() {
                    return;
                }
            }
        }
        // Meter only final inputs, in parallel with the external DAW.
        if let Some(rows) = &mut self.activity {
            rows[row::DRIVER_IN].record(&source[..self.input_meter_samples], frames);
            rows[row::HOST_IN].record(&self.host_input, frames);
        }
        self.collect_returns(&mut cycle, output);
        self.send_outputs(&cycle, output);
    }

    unsafe fn callback_meta(
        &mut self,
        half: usize,
        time_info: Ptr,
        direct: i32,
        callback_start: Instant,
    ) -> multi::Callback {
        let peers = !self.peers.is_empty();
        // ASIOTime starts with four reserved DWORDs. In ASIOTimeInfo,
        // speed occupies two more, then come the timestamp, sample position,
        // sample rate (two DWORDs each) and validity flags.
        const SYSTEM_TIME_WORD: usize = 6;
        const SAMPLE_POSITION_WORD: usize = 8;
        const FLAGS_WORD: usize = 12;
        let words = time_info.cast::<u32>();
        let flags = if !time_info.is_null()
            && (peers
                || self
                    .endpoint
                    .as_ref()
                    .is_some_and(|endpoint| matches!(endpoint.send, Transport::Native(_))))
        {
            words.add(FLAGS_WORD).read_unaligned()
        } else {
            0
        };
        let stamp = if peers || self.endpoint.is_some() {
            let driver =
                (flags & SYSTEM_TIME_VALID != 0).then(|| asio_counter(words, SYSTEM_TIME_WORD));
            let (stamp, reset) = self.clock.update(driver, callback_start);
            if reset {
                let _ = RESET.compare_exchange(0, CLOCK_RESET, Ordering::AcqRel, Ordering::Acquire);
            }
            stamp
        } else {
            0
        };
        let position = if peers && flags & SAMPLE_POSITION_VALID != 0 {
            asio_counter(words, SAMPLE_POSITION_WORD)
        } else {
            self.sample_position
        };
        self.sample_position = position.wrapping_add(self.frames as u64);
        multi::Callback {
            half,
            direct,
            stamp,
            position,
        }
    }

    unsafe fn receive_inputs(
        &mut self,
        stamp: u64,
        output: &mut [f64],
        block_start: Instant,
    ) -> WdmAccess {
        let speakers_ready = self.endpoint.as_mut().is_some_and(|endpoint| {
            let send = &endpoint.send;
            let start = self.period.map(|_| Instant::now());
            let complete = matches!(
                endpoint
                    .bus
                    .read(&mut self.host_input, output, stamp, |packet| send
                        .exchange(packet, block_start)),
                Ok(Outcome::Complete)
            );
            if let Some(start) = start {
                self.timing.wdm_read = start.elapsed().as_micros() as u64;
            }
            complete
        });
        if let Some(ports) = &mut self.ports {
            ports.receive(
                &mut self.host_input,
                output,
                self.activity
                    .as_mut()
                    .map(|meters| &mut meters[row::NETWORK_IN]),
            );
        }
        if let (Some(windows), Some(tool)) = (&mut self.windows, &self.tool) {
            windows.receive(
                &mut self.host_input[..tool.config.inputs * self.frames],
                &mut output[..tool.config.outputs * self.frames],
            );
        }
        // Native MIX writes negotiate their own formats and can continue
        // after a failed or deferred SPEAKERS transaction.
        if speakers_ready {
            WdmAccess::Duplex
        } else if self
            .endpoint
            .as_ref()
            .is_some_and(|endpoint| matches!(endpoint.send, Transport::Native(_)))
        {
            WdmAccess::WriteOnly
        } else {
            WdmAccess::Offline
        }
    }

    fn publish_inputs(&mut self, cycle: &mut Cycle, source: &[f64]) {
        let callback = cycle.meta;
        // The deadline includes earlier work. Client timing begins only here.
        cycle.clients_started = (!self.peers.is_empty()).then(Instant::now);
        let speakers = self
            .endpoint
            .as_ref()
            .filter(|_| cycle.wdm == WdmAccess::Duplex)
            .map(|endpoint| endpoint.bus.speaker_samples());
        // Every participant reads the same previous block before it is
        // cleared for accumulation, even if a client later misses its deadline.
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        for peer in self.peers.iter_mut().filter(|peer| !peer.primary) {
            peer.publish(source, speakers, callback, looper.as_deref());
        }
        if let Some(data) = looper.as_deref_mut() {
            data.fill(0.)
        }
        if cycle.clients_started.is_none() {
            return;
        }
        // Route selected clients into this block before publishing HOST IN.
        // All participants share the original block deadline.
        let primary_active = self.peers.len() > 1
            && self
                .peers
                .iter()
                .any(|peer| peer.primary && peer.state() == multi::CLAIM_ACTIVE);
        for peer in self.peers.iter_mut().filter(|peer| peer.to_input) {
            if peer.collect_input(
                cycle.started,
                &mut self.host_input,
                cycle.capture(&mut self.endpoint),
                looper.as_deref_mut(),
                primary_active,
            ) {
                self.timing.missed = self.timing.missed.saturating_add(1);
            }
        }
        for peer in self
            .peers
            .iter_mut()
            .filter(|peer| peer.primary && !peer.is_local())
        {
            peer.publish(&self.host_input, None, callback, None);
        }
    }

    fn render_tool(&self, position: u64, output: &mut [f64]) {
        let frames = self.frames;
        if let Some(tool) = &self.tool {
            tool.add(position, frames, &self.host_input, output);
            // A zero-filled PCM return used to add positive zero to these
            // channels. Keep signed-zero semantics for downstream sends.
            for sample in &mut output[..tool.config.outputs * frames] {
                *sample += 0.;
            }
        }
    }

    unsafe fn process_pcm(
        &mut self,
        meta: multi::Callback,
        time_info: Ptr,
        output: &mut [f64],
    ) -> Result<()> {
        let multi::Callback {
            half,
            direct,
            position,
            ..
        } = meta;
        let frames = self.frames;
        for lane in self.channels.iter_mut().filter(|channel| channel.input) {
            let start = lane.index * frames;
            lane.codec
                .encode(
                    &self.host_input[start..start + frames],
                    lane.pcm(half, frames)?,
                    UNITY_GAIN,
                    None,
                )
                .map_err(|_| Error::BadBuffers)?;
        }
        if let Some(callback) = self
            .callbacks
            .timed
            .filter(|_| !time_info.is_null() || self.callbacks.plain.is_none())
        {
            callback(time_info, half as i32, direct);
        } else if let Some(callback) = self.callbacks.plain {
            callback(half as i32, direct)
        }
        if let Some(tool) = &self.tool {
            tool.add(position, frames, &self.host_input, output);
        }
        for lane in self.channels.iter_mut().filter(|channel| !channel.input) {
            let start = lane.index * frames;
            lane.codec
                .decode(
                    lane.pcm(half, frames)?,
                    &mut self.decoded_channel,
                    UNITY_GAIN,
                    false,
                    None,
                )
                .map_err(|_| Error::BadBuffers)?;
            for (destination, sample) in output[start..start + frames]
                .iter_mut()
                .zip(&self.decoded_channel)
            {
                *destination += sample;
            }
        }
        Ok(())
    }

    fn collect_returns(&mut self, cycle: &mut Cycle, output: &mut [f64]) {
        let Some(start) = cycle.clients_started else {
            return;
        };
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        for peer in self.peers.iter_mut().filter(|peer| !peer.to_input) {
            let missed = if peer.is_local() {
                peer.render_local(cycle.meta, &self.host_input, output)
            } else {
                peer.retry_primary(cycle.started, &self.host_input, cycle.meta);
                peer.collect(
                    cycle.started,
                    output,
                    cycle.capture(&mut self.endpoint),
                    looper.as_deref_mut(),
                )
            };
            if missed {
                self.timing.missed = self.timing.missed.saturating_add(1);
            }
        }
        for peer in self.peers.iter_mut().filter(|peer| peer.to_input) {
            peer.check_input_recovery(cycle.started);
        }
        self.timing.clients = start.elapsed().as_micros() as u64;
        self.timing.max_clients = self.timing.max_clients.max(self.timing.clients);
    }

    unsafe fn send_outputs(&mut self, cycle: &Cycle, output: &[f64]) {
        let frames = self.frames;
        if let Some(ports) = &mut self.ports {
            ports.send(
                &self.host_input,
                output,
                self.activity
                    .as_mut()
                    .map(|meters| &mut meters[row::NETWORK_OUT]),
            );
        }
        if let (Some(windows), Some(tool)) = (&mut self.windows, &self.tool) {
            windows.send(
                &self.host_input[..tool.config.inputs * frames],
                &output[..tool.config.outputs * frames],
            );
        }
        if let Some(rows) = &mut self.activity {
            rows[row::HOST_OUT].record(output, frames);
        }
        let Some(endpoint) = self
            .endpoint
            .as_mut()
            .filter(|_| cycle.wdm != WdmAccess::Offline)
        else {
            return;
        };
        let send = &endpoint.send;
        let start = self.period.map(|_| Instant::now());
        let shared = (cycle.capture_mask != 0).then_some(SharedCapture {
            samples: &endpoint.capture,
            channel_mask: cycle.capture_mask,
        });
        let written = endpoint.bus.write_masked(
            &self.host_input,
            output,
            shared,
            cycle.meta.stamp,
            |packet| send.exchange(packet, cycle.started),
        );
        if let Some(start) = start {
            self.timing.wdm_write = start.elapsed().as_micros() as u64;
        }
        if let Some(rows) = &mut self.activity {
            rows[row::SPEAKERS].record_speakers(
                endpoint.bus.speaker_samples(),
                frames,
                endpoint.bus.decoded_speakers(),
            );
            if matches!(written, Ok(Outcome::Complete)) {
                for (destination, peak) in rows[row::MIX]
                    .0
                    .iter_mut()
                    .zip(endpoint.bus.capture_peaks())
                {
                    *destination = destination.max(*peak);
                }
            }
        }
    }
}

#[test]
fn pcm_views_respect_the_allocated_halves_and_exclude_word_padding() {
    let mut lane = ClientChannel {
        input: true,
        index: 0,
        codec: Channel {
            format: Format::I24,
            stride: 3,
        },
        data: [vec![0; 2], vec![]],
    };
    // Five packed samples occupy 15 bytes in two 64-bit words.
    lane.pcm(0, 5).unwrap().fill(0xff);
    assert_eq!(lane.data[0][1].to_ne_bytes()[7], 0);
    for (half, frames) in [(0, 6), (0, usize::MAX), (1, 1), (2, 1)] {
        assert!(matches!(lane.pcm(half, frames), Err(Error::BadBuffers)));
    }
}
