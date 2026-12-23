use super::*;

/// All participants share one deadline, including work done before publishing
/// the first request. The MIX accumulator is valid only after the first sum.
struct Cycle {
    meta: multi::Callback,
    started: Instant,
    clients_started: Option<Instant>,
    wdm: WdmAccess,
    capture_active: bool,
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
            active: &mut self.capture_active,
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
    /// Only the encoder consumes this mix. WDM, network, loopback and recording
    /// have already tapped the virtual buses, regardless of hardware wiring.
    pub(crate) fn device_output<'a>(&'a mut self, host: &'a [f64]) -> Result<&'a [f64]> {
        let f = self.frames;
        let (input, output) = match &self.tool {
            Some(t) => (
                &self.mix[..t.config.inputs * f],
                &host[..t.config.outputs * f],
            ),
            None => (&self.mix[..], host),
        };
        let samples = if let Some(routes) = &self.hardware_routes {
            routes
                .host_out
                .render(f, output, &mut self.hardware)
                .map_err(|_| Error::BadBuffers)?;
            routes
                .host_in
                .accumulate(f, input, &mut self.hardware)
                .map_err(|_| Error::BadBuffers)?;
            &self.hardware[..]
        } else if self.hardware.len() <= output.len() {
            // Legacy 1:1, no mix or copy in the common case.
            &output[..self.hardware.len()]
        } else {
            self.hardware[..output.len()].copy_from_slice(output);
            self.hardware[output.len()..].fill(0.);
            &self.hardware[..]
        };
        if let Some(rows) = &mut self.activity {
            rows[0].record(samples, f);
        }
        Ok(samples)
    }

    pub(crate) unsafe fn process(
        &mut self,
        half: usize,
        t: Ptr,
        direct: i32,
        source: &[f64],
        output: &mut [f64],
        callback_start: Instant,
    ) {
        let f = self.frames;
        if self.input.render(f, source, &mut self.mix).is_err() {
            return;
        }
        let meta = self.callback_meta(half, t, direct, callback_start);
        let mut cycle = Cycle {
            meta,
            started: callback_start,
            wdm: self.receive_inputs(meta.stamp, output),
            clients_started: None,
            capture_active: false,
        };
        self.publish_inputs(&mut cycle, source);
        match self.buffer_use {
            BufferUse::Mixer => self.render_tool(meta.position, output),
            BufferUse::Client => {
                if self.process_pcm(meta, t, output).is_err() {
                    return;
                }
            }
        }
        // Meter only final inputs, in parallel with the external DAW.
        if let Some(rows) = &mut self.activity {
            rows[1].record(&source[..self.input_meter_samples], f);
            rows[6].record(&self.mix, f);
        }
        self.collect_returns(&mut cycle, output);
        self.send_outputs(&cycle, output);
    }

    unsafe fn callback_meta(
        &mut self,
        half: usize,
        t: Ptr,
        direct: i32,
        callback_start: Instant,
    ) -> multi::Callback {
        let peers = !self.peers.is_empty();
        let words = t.cast::<u32>();
        let flags = if !t.is_null()
            && (peers
                || self
                    .endpoint
                    .as_ref()
                    .is_some_and(|e| matches!(e.send, Transport::Native(_))))
        {
            words.add(12).read_unaligned()
        } else {
            0
        };
        let stamp = if peers || self.endpoint.is_some() {
            let driver = (flags & SYSTEM_TIME_VALID != 0).then(|| asio_counter(words, 6));
            let (stamp, reset) = self.clock.update(driver, callback_start, || timeGetTime());
            if reset {
                let _ = RESET.compare_exchange(0, CLOCK_RESET, Ordering::AcqRel, Ordering::Acquire);
            }
            stamp
        } else {
            0
        };
        let position = if peers && flags & SAMPLE_POSITION_VALID != 0 {
            asio_counter(words, 8)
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

    unsafe fn receive_inputs(&mut self, stamp: u64, output: &mut [f64]) -> WdmAccess {
        let speakers_ready = self.endpoint.as_mut().is_some_and(|e| {
            let send = &e.send;
            let start = self.period.map(|_| Instant::now());
            let complete = matches!(
                e.bus
                    .read(&mut self.mix, output, stamp, |b| send.exchange(b)),
                Ok(Outcome::Complete)
            );
            if let Some(start) = start {
                self.timing.wdm_read = start.elapsed().as_micros() as u64;
            }
            complete
        });
        if let Some(ports) = &mut self.ports {
            ports.receive(
                &mut self.mix,
                output,
                self.activity.as_mut().map(|a| &mut a[4]),
            );
        }
        // Native MIX writes negotiate their own formats and can continue
        // after a failed or deferred SPEAKERS transaction.
        if speakers_ready {
            WdmAccess::Duplex
        } else if self
            .endpoint
            .as_ref()
            .is_some_and(|e| matches!(e.send, Transport::Native(_)))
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
            .map(|e| e.bus.speaker_samples());
        // Every participant reads the same previous block before it is
        // cleared for accumulation, even if a client later misses its deadline.
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        for peer in self.peers.iter_mut().filter(|p| !p.primary) {
            peer.publish(source, speakers, callback, looper.as_deref());
        }
        if let Some(data) = looper.as_deref_mut() {
            data.fill(0.)
        }
        if cycle.clients_started.is_none() {
            return;
        }
        // Route selected clients into this block before publishing HOST IN MIX.
        // All participants share the original block deadline.
        let primary_active =
            self.peers.len() > 1 && self.peers.iter().any(|p| p.primary && p.state() == 1);
        for peer in self.peers.iter_mut().filter(|p| p.to_input) {
            if peer.collect_input(
                cycle.started,
                &mut self.mix,
                cycle.capture(&mut self.endpoint),
                looper.as_deref_mut(),
                primary_active,
            ) {
                self.timing.missed = self.timing.missed.saturating_add(1);
            }
        }
        for peer in self.peers.iter_mut().filter(|p| p.primary && !p.is_local()) {
            peer.publish(&self.mix, None, callback, None);
        }
    }

    fn render_tool(&self, position: u64, output: &mut [f64]) {
        let f = self.frames;
        if let Some(tool) = &self.tool {
            tool.add(position, f, &self.mix, output);
            // A zero-filled PCM return used to add positive zero to these
            // channels. Keep signed-zero semantics for downstream sends.
            for x in &mut output[..tool.config.outputs * f] {
                *x += 0.;
            }
        }
    }

    unsafe fn process_pcm(
        &mut self,
        meta: multi::Callback,
        t: Ptr,
        output: &mut [f64],
    ) -> Result<()> {
        let multi::Callback {
            half,
            direct,
            position,
            ..
        } = meta;
        let f = self.frames;
        for lane in self.channels.iter_mut().filter(|l| l.input) {
            let start = lane.index * f;
            lane.codec
                .encode(&self.mix[start..start + f], lane.pcm(half, f)?, 256, None)
                .map_err(|_| Error::BadBuffers)?;
        }
        if let Some(cb) = self
            .callbacks
            .timed
            .filter(|_| !t.is_null() || self.callbacks.plain.is_none())
        {
            cb(t, half as i32, direct);
        } else if let Some(cb) = self.callbacks.plain {
            cb(half as i32, direct)
        }
        if let Some(tool) = &self.tool {
            tool.add(position, f, &self.mix, output);
        }
        for lane in self.channels.iter_mut().filter(|l| !l.input) {
            let start = lane.index * f;
            lane.codec
                .decode(lane.pcm(half, f)?, &mut self.tmp, 256, false, None)
                .map_err(|_| Error::BadBuffers)?;
            for (dst, sample) in output[start..start + f].iter_mut().zip(&self.tmp) {
                *dst += sample;
            }
        }
        Ok(())
    }

    fn collect_returns(&mut self, cycle: &mut Cycle, output: &mut [f64]) {
        let Some(start) = cycle.clients_started else {
            return;
        };
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        for peer in self.peers.iter_mut().filter(|p| !p.to_input) {
            let missed = if peer.is_local() {
                peer.render_local(cycle.meta, &self.mix, output)
            } else {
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
        for peer in self.peers.iter_mut().filter(|p| p.to_input) {
            peer.check_input_recovery(cycle.started);
        }
        self.timing.clients = start.elapsed().as_micros() as u64;
        self.timing.max_clients = self.timing.max_clients.max(self.timing.clients);
    }

    unsafe fn send_outputs(&mut self, cycle: &Cycle, output: &[f64]) {
        let f = self.frames;
        if let Some(ports) = &mut self.ports {
            ports.send(&self.mix, output, self.activity.as_mut().map(|a| &mut a[5]));
        }
        if let Some(rows) = &mut self.activity {
            rows[7].record(output, f);
        }
        let Some(e) = self
            .endpoint
            .as_mut()
            .filter(|_| cycle.wdm != WdmAccess::Offline)
        else {
            return;
        };
        let send = &e.send;
        let start = self.period.map(|_| Instant::now());
        let written = e.bus.write_shared(
            &self.mix,
            output,
            cycle.capture_active.then_some(e.capture.as_slice()),
            cycle.meta.stamp,
            |b| send.exchange(b),
        );
        if let Some(start) = start {
            self.timing.wdm_write = start.elapsed().as_micros() as u64;
        }
        if let Some(rows) = &mut self.activity {
            rows[2].record(e.bus.speaker_samples(), f);
            if matches!(written, Ok(Outcome::Complete)) {
                for (dst, peak) in rows[3].0.iter_mut().zip(e.bus.capture_peaks()) {
                    *dst = dst.max(*peak);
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
