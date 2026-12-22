use super::*;
impl Client {
    pub(crate) unsafe fn process(
        &mut self,
        half: usize,
        t: Ptr,
        direct: i32,
        source: &[f64],
        output: &mut [f64],
        callback_start: std::time::Instant,
    ) {
        let f = self.frames;
        if self.input.render(f, source, &mut self.mix).is_err() {
            return;
        }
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
        self.sample_position = position.wrapping_add(f as u64);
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
        // MIX-only sessions defer reads. Native writes negotiate their own
        // formats and can continue through a failed SPEAKERS transaction.
        let ready = speakers_ready
            || self
                .endpoint
                .as_ref()
                .is_some_and(|e| matches!(e.send, Transport::Native(_)));
        if let Some(ports) = &mut self.ports {
            ports.receive(
                &mut self.mix,
                output,
                self.activity.as_mut().map(|a| &mut a[4]),
            );
        }
        // The deadline includes earlier work. Client timing begins only here.
        let clients_start = (!self.peers.is_empty()).then(Instant::now);
        let speakers = self
            .endpoint
            .as_ref()
            .filter(|_| speakers_ready)
            .map(|e| e.bus.speaker_samples());
        // Every participant reads the same previous block before it is
        // cleared for accumulation, even if a client later misses its deadline.
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        let callback = multi::Callback {
            half,
            direct,
            stamp,
            position,
        };
        for peer in self.peers.iter_mut().filter(|p| !p.primary) {
            peer.publish(source, speakers, callback, looper.as_deref());
        }
        if let Some(data) = looper.as_deref_mut() {
            data.fill(0.)
        }
        let mut capture_active = false;
        if clients_start.is_some() {
            let mut capture = self
                .endpoint
                .as_mut()
                .filter(|_| ready)
                .map(|e| e.capture.as_mut_slice());
            // Route selected clients into this block before publishing HOST IN MIX.
            // All participants share the original block deadline.
            let primary_active =
                self.peers.len() > 1 && self.peers.iter().any(|p| p.primary && p.state() == 1);
            for peer in self.peers.iter_mut().filter(|p| p.to_input) {
                if peer.collect_input(
                    callback_start,
                    &mut self.mix,
                    capture.as_deref_mut().map(|samples| multi::Capture {
                        samples,
                        active: &mut capture_active,
                    }),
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
        if self.buffer_use == BufferUse::Mixer {
            if let Some(tool) = &self.tool {
                tool.add(position, f, &self.mix, output);
                // A zero-filled PCM return used to add positive zero to these
                // channels. Keep signed-zero semantics for downstream sends.
                for x in &mut output[..tool.config.outputs * f] {
                    *x += 0.;
                }
            }
        } else if self.process_pcm(half, t, direct, position, output).is_err() {
            return;
        }
        // Input rows are final after the to_input peers. Measure them while
        // the primary DAW works, before waiting for its output.
        if let Some(rows) = &mut self.activity {
            rows[1].record(&source[..self.input_meter_samples], f);
            rows[6].record(&self.mix, f);
        }
        self.finish_returns(
            callback,
            callback_start,
            clients_start,
            ready,
            capture_active,
            output,
        );
    }

    unsafe fn process_pcm(
        &mut self,
        half: usize,
        t: Ptr,
        direct: i32,
        position: u64,
        output: &mut [f64],
    ) -> Result<()> {
        let f = self.frames;
        for lane in self.channels.iter_mut().filter(|l| l.input) {
            let start = lane.index * f;
            let raw = std::slice::from_raw_parts_mut(
                lane.data[half].as_mut_ptr().cast(),
                f * lane.codec.stride,
            );
            if lane
                .codec
                .encode(&self.mix[start..start + f], raw, 256, None)
                .is_err()
            {
                return Err(Error::BadBuffers);
            }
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
        for lane in self.channels.iter().filter(|l| !l.input) {
            let start = lane.index * f;
            let raw =
                std::slice::from_raw_parts(lane.data[half].as_ptr().cast(), f * lane.codec.stride);
            if lane
                .codec
                .decode(raw, &mut self.tmp, 256, false, None)
                .is_err()
            {
                return Err(Error::BadBuffers);
            }
            for (dst, sample) in output[start..start + f].iter_mut().zip(&self.tmp) {
                *dst += sample;
            }
        }
        Ok(())
    }
    unsafe fn finish_returns(
        &mut self,
        callback: multi::Callback,
        callback_start: Instant,
        clients_start: Option<Instant>,
        ready: bool,
        mut capture_active: bool,
        output: &mut [f64],
    ) {
        let stamp = callback.stamp;
        let f = self.frames;
        let mut looper = self.ports.as_mut().and_then(media::Ports::loop_samples);
        if let Some(start) = clients_start {
            let mut capture = self
                .endpoint
                .as_mut()
                .filter(|_| ready)
                .map(|e| e.capture.as_mut_slice());
            for peer in self.peers.iter_mut().filter(|p| !p.to_input) {
                let missed = if peer.is_local() {
                    peer.render_local(callback, &self.mix, output)
                } else {
                    peer.collect(
                        callback_start,
                        output,
                        capture.as_deref_mut().map(|samples| multi::Capture {
                            samples,
                            active: &mut capture_active,
                        }),
                        looper.as_deref_mut(),
                    )
                };
                if missed {
                    self.timing.missed = self.timing.missed.saturating_add(1);
                }
            }
            for peer in self.peers.iter_mut().filter(|p| p.to_input) {
                peer.check_input_recovery(callback_start);
            }
            self.timing.clients = start.elapsed().as_micros() as u64;
            self.timing.max_clients = self.timing.max_clients.max(self.timing.clients);
        }
        if let Some(ports) = &mut self.ports {
            ports.send(&self.mix, output, self.activity.as_mut().map(|a| &mut a[5]));
        }
        if let Some(rows) = &mut self.activity {
            rows[7].record(output, f);
        }
        if ready {
            if let Some(e) = &mut self.endpoint {
                let send = &e.send;
                let start = self.period.map(|_| Instant::now());
                let written = e.bus.write_shared(
                    &self.mix,
                    output,
                    capture_active.then_some(e.capture.as_slice()),
                    stamp,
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
    }
}
