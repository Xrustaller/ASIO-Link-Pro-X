use super::*;

impl Remote {
    #[cfg(test)]
    pub(crate) fn simulate_crash(mut self) {
        // Close the OS handle without publishing the normal disconnect.
        self.owner = None;
    }

    pub fn open(
        key: Key,
        channels: usize,
        frames: usize,
        rate: f64,
        profile: &Profile,
    ) -> Result<Self> {
        let mut remote = Self::reserve(key, channels, frames, rate, profile)?;
        remote.enable()?;
        Ok(remote)
    }

    pub fn reserve(
        key: Key,
        channels: usize,
        frames: usize,
        rate: f64,
        profile: &Profile,
    ) -> Result<Self> {
        let pipe = Pipe::open(key, channels, frames, rate, false)?;
        let asio_samples = pipe.asio_samples();
        // OAS groups 1, 2 and 3 cover physical inputs, SPEAKERS and MIX.
        // Each pair of matrices uses HOST IN first, HOST OUT second.
        let input = |bank| Matrix::shared_input(profile, 1, bank).map_err(|_| Error::InvalidConfig);
        let speaker =
            |bank| Matrix::from_profile(profile, 2, bank, false).map_err(|_| Error::InvalidConfig);
        let inputs = [input(0)?, input(1)?];
        let speakers = [speaker(0)?, speaker(1)?];
        let capture = [
            Matrix::from_profile(profile, 3, 0, true).map_err(|_| Error::InvalidConfig)?,
            Matrix::from_profile(profile, 3, 1, true).map_err(|_| Error::InvalidConfig)?,
        ];
        // Output routing is independent of the client's input and LOOPER plans.
        // A routed client can still have no connections to the MIX bank.
        let capture_mask = capture[0].destination_mask32() | capture[1].destination_mask32();
        let passthrough = capture.iter().all(Matrix::is_empty)
            && inputs[0].is_identity(channels)
            && inputs[1].is_empty()
            && speakers.iter().all(Matrix::is_empty);
        let mut remote = Self {
            key,
            local: false,
            owner: None,
            pipe,
            passthrough,
            capture_mask,
            capture_initialized: false,
            inputs,
            speakers,
            capture,
            physical: zeros(asio_samples)?,
            wdm_scratch: zeros(WDM_CHANNELS * frames)?,
            scratch: zeros(asio_samples.max(WDM_CHANNELS * frames))?,
            host_input: zeros(asio_samples)?,
            host_output: zeros(asio_samples)?,
            direct_output: zeros(asio_samples)?,
            looper: None,
        };
        remote.owner = Some(ClientOwner::claim(&remote.pipe, key)?);
        remote.pipe.put(NOTICES, 0);
        Ok(remote)
    }

    pub fn capabilities(&self) -> Capabilities {
        self.pipe.capabilities()
    }

    pub fn is_closed(&self) -> bool {
        self.pipe.get(CLOSED) != 0
    }

    // Called only during serialized IASIO setup, never from a render callback.
    pub fn request_change(&self, hz: u32, frames: i32) -> bool {
        if self.pipe.get(CLAIM) != CLAIM_PAUSED || self.is_closed() {
            return false;
        }
        let word = self.pipe.word(CHANGE);
        let request = PENDING | ((hz as u64) << 32) | frames as u32 as u64;
        if word
            .try_update(std::sync::atomic::Ordering::AcqRel, Acquire, |old| {
                matches!(old, 0 | DECLINED).then_some(request)
            })
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && word.load(Acquire) == request {
            std::thread::sleep(Duration::from_millis(3));
        }
        // Withdraw an unclaimed request so a delayed UI cannot reset a later session.
        matches!(
            word.compare_exchange(request, 0, std::sync::atomic::Ordering::AcqRel, Acquire),
            Err(BUSY)
        )
    }

    pub fn widths(&self) -> [i32; 2] {
        let widths = self.pipe.get(WIDTHS);
        let counts = [widths >> 32, widths & 0xffffffff];
        if widths == 0
            || counts
                .iter()
                .any(|&channels| channels > self.pipe.channels as u64)
        {
            return [self.pipe.channels as i32; 2];
        }
        counts.map(|channels| channels as i32)
    }

    pub fn answer_driver(&self, reset: impl FnOnce() -> bool) {
        let slot = self.pipe.word(CHANGE);
        let request = slot.load(Acquire);
        if request >= DECLINED || request & DRIVER_STATE_MASK != ASK {
            return;
        }
        let reply = if reset() { ACCEPTED } else { REFUSED };
        let _ = slot.compare_exchange(
            request,
            (request & !DRIVER_STATE_MASK) | reply,
            std::sync::atomic::Ordering::AcqRel,
            Acquire,
        );
    }

    // Only on the IASIO control thread after halting and releasing the buffers.
    // A DAW may query the new format immediately when disposeBuffers returns.
    pub fn release_driver(&self) -> bool {
        let slot = self.pipe.word(CHANGE);
        let request = slot.load(Acquire);
        if request >= DECLINED || request & DRIVER_STATE_MASK != ACCEPTED {
            return false;
        }
        let released = (request & !DRIVER_STATE_MASK) | RELEASED;
        if slot
            .compare_exchange(
                request,
                released,
                std::sync::atomic::Ordering::AcqRel,
                Acquire,
            )
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while !self.is_closed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Cancel only an unclaimed release. Once the host owns it, the old
        // format is invalid even if the new driver is still opening.
        slot.compare_exchange(released, 0, std::sync::atomic::Ordering::AcqRel, Acquire)
            .is_err()
            || self.is_closed()
    }

    pub fn take_notices(&self) -> u32 {
        self.take_events().0
    }

    pub fn take_events(&self) -> (u32, u32, i32) {
        let flags = self.pipe.word(NOTICES).swap(0, Acquire);
        (
            (flags & NOTICE_FLAGS) as u32,
            (flags >> NOTICE_RATE_SHIFT) as u32,
            ((flags >> NOTICE_FRAMES_SHIFT) & u64::from(NOTICE_FIELD_MAX)) as i32,
        )
    }

    pub fn latency(&self) -> [i32; 2] {
        [
            self.pipe.get(INPUT_LATENCY) as i32,
            self.pipe.get(OUTPUT_LATENCY) as i32,
        ]
    }

    pub fn set_looper(&mut self, profile: &Profile) -> Result<()> {
        if self.local || self.pipe.get(CLAIM) != CLAIM_PAUSED {
            return Err(Error::Busy);
        }
        self.looper = Some(Loop::new(profile, self.pipe.frames)?);
        self.passthrough = false;
        Ok(())
    }

    pub fn wake_handle(&self) -> Wake {
        Wake(self.pipe.request.clone())
    }

    fn capability_flags(&self) -> u64 {
        OWNER_EVENT | if self.looper.is_some() { HAS_LOOPER } else { 0 }
    }

    // A matching peer can only be found in the same loaded host library.
    // GRAPH serializes installation/removal against hardware callbacks.
    fn swap_render(&self, render: Option<LocalRender>) -> bool {
        let mut graph = crate::GRAPH.lock().unwrap_or_else(|e| e.into_inner());
        let Some(peer) = graph
            .as_mut()
            .and_then(|graph| graph.client.as_mut())
            .and_then(|client| {
                client
                    .peers
                    .iter_mut()
                    .find(|peer| peer.key == self.key && peer.primary && !peer.to_input)
            })
        else {
            return false;
        };
        peer.local = render;
        true
    }

    pub fn bind_embedded(
        &mut self,
        render: impl FnMut(Block, &[f64], &mut [f64]) -> bool + Send + 'static,
    ) -> bool {
        if !self.passthrough || self.local || self.pipe.get(CLAIM) != CLAIM_PAUSED {
            return false;
        }
        self.local = self.swap_render(Some(Box::new(render)));
        self.local
    }

    fn detach(&mut self) {
        if self.local {
            self.swap_render(None);
            self.local = false;
        }
    }

    pub fn enable(&mut self) -> Result<()> {
        if self.is_closed() {
            return Err(Error::Init);
        }
        let pipe = &self.pipe;
        let request = pipe.get(REQUEST);
        // Resuming can release an unprocessed request. Keep its cancellation
        // across repeated pauses until a real return replaces it. LOOP_ACTIVE
        // belongs to the host and may still describe a completed return.
        let mut flags = self.capability_flags();
        if request != pipe.get(FINISHED) || pipe.get(CLIENT_FLAGS) & CANCELLED != 0 {
            flags |= CANCELLED;
        }
        pipe.put(CLIENT_FLAGS, flags);
        pipe.put(FINISHED, request);
        pipe.put(CLAIM, CLAIM_ACTIVE);
        Ok(())
    }

    pub fn pause(&mut self) {
        self.pipe.put(CLAIM, CLAIM_PAUSED);
        self.detach();
        signal(&self.pipe.done)
    }

    // The host queues the last reset before closing the old pipe. Recheck
    // after observing CLOSED, even if it happened inside the DAW callback.
    // Give the worker one more turn to drain notices without returning audio.
    fn closed_result(&self) -> Result<bool> {
        if self.pipe.get(NOTICES) != 0 {
            Ok(false)
        } else {
            Err(Error::Init)
        }
    }

    pub fn process(&mut self, process: impl FnOnce(Block, &[f64], &mut [f64])) -> Result<bool> {
        self.process_until(|| false, process)
    }

    pub fn process_until(
        &mut self,
        stopped: impl Fn() -> bool,
        process: impl FnOnce(Block, &[f64], &mut [f64]),
    ) -> Result<bool> {
        let pipe = &self.pipe;
        let until = Instant::now() + Duration::from_millis(500);
        let sequence = loop {
            if stopped() || pipe.get(NOTICES) != 0 {
                return Ok(false);
            }
            if pipe.get(CLOSED) != 0 {
                return self.closed_result();
            }
            let request = pipe.get(REQUEST);
            if request != pipe.get(FINISHED) {
                break request;
            }
            if !wait(&pipe.request, until) {
                return Ok(false);
            }
        };
        if self.passthrough {
            // Preserve the empty SPEAKERS contribution, including signed zero.
            for (word, sample) in pipe
                .bank(BASE, self.host_input.len())
                .iter()
                .zip(&mut self.host_input)
            {
                *sample = f64::from_bits(word.load(Relaxed)) + 0.;
            }
        } else {
            pipe.receive(BASE, &mut self.physical, false);
            pipe.receive(pipe.speakers_offset(), &mut self.wdm_scratch, false);
            for (bank, dst) in [&mut self.host_input, &mut self.direct_output]
                .into_iter()
                .enumerate()
            {
                self.inputs[bank]
                    .render(pipe.frames, &self.physical, dst)
                    .map_err(|_| Error::BadBuffers)?;
                self.speakers[bank]
                    .render(
                        pipe.frames,
                        &self.wdm_scratch,
                        &mut self.scratch[..pipe.asio_samples()],
                    )
                    .map_err(|_| Error::BadBuffers)?;
                for (sample, contribution) in dst.iter_mut().zip(&self.scratch) {
                    *sample += *contribution
                }
            }
        }
        let looping = pipe.get(LOOP_ACTIVE) == 1;
        if let Some(looper) = self.looper.as_mut().filter(|_| looping) {
            pipe.receive(pipe.loop_in_offset(), &mut looper.last, false);
            looper.mix(pipe.frames, &mut self.host_input, &mut self.direct_output);
        }
        self.host_output.fill(0.);
        process(
            Block {
                sequence,
                half: pipe.get(HALF) as i32,
                // Older hosts used the high half as a reset indicator.
                reset: pipe.get(HALF) >> 32 == 1,
                direct: pipe.get(DIRECT) as i32,
                timestamp: pipe.get(STAMP),
                position: pipe.get(POSITION),
            },
            &self.host_input,
            &mut self.host_output,
        );
        if pipe.get(CLOSED) != 0 {
            return self.closed_result();
        }
        if self.passthrough {
            // Identity routes have no LOOPER or capture dependencies. Fold
            // the silent direct return into the existing atomic publication.
            for (word, sample) in pipe
                .bank(pipe.output_offset(), self.host_output.len())
                .iter()
                .zip(&self.host_output)
            {
                word.store((sample + 0.).to_bits(), Relaxed);
            }
        } else {
            for (sample, contribution) in self.host_output.iter_mut().zip(&self.direct_output) {
                *sample += *contribution
            }
            if self.capture_mask != 0 {
                self.capture[0]
                    .render(pipe.frames, &self.host_input, &mut self.wdm_scratch)
                    .map_err(|_| Error::BadBuffers)?;
                self.capture[1]
                    .render(
                        pipe.frames,
                        &self.host_output,
                        &mut self.scratch[..WDM_CHANNELS * pipe.frames],
                    )
                    .map_err(|_| Error::BadBuffers)?;
            }
            pipe.send(pipe.output_offset(), &self.host_output);
        }
        if looping {
            if let Some(looper) = self.looper.as_mut() {
                looper.render(pipe.frames, &self.host_input, &self.host_output);
                pipe.send(pipe.loop_out_offset(), &looper.last);
            } else {
                // The host may have sampled the previous owner's HAS_LOOPER
                // before this client enabled. It still expects a fresh return.
                for sample in pipe.bank(pipe.loop_out_offset(), LOOP_CHANNELS * pipe.frames) {
                    sample.store(0, Relaxed);
                }
            }
        }
        // Routes are fixed for the lifetime of this owner. Initialize every
        // plane once so legacy hosts can still read the entire bank.
        if self.capture_mask != 0 {
            let mask = if self.capture_initialized {
                self.capture_mask
            } else {
                u32::MAX
            };
            for range in mix_ranges(mask, pipe.frames) {
                let words = pipe.bank(pipe.mix_offset() + range.start, range.len());
                let inputs = &self.wdm_scratch[range.clone()];
                let outputs = &self.scratch[range];
                for ((word, input), output) in words.iter().zip(inputs).zip(outputs) {
                    word.store((input + output).to_bits(), Relaxed);
                }
            }
        } else if !self.capture_initialized {
            // Without MIX routes the scratch buffer can still hold SPEAKERS.
            for sample in pipe.bank(pipe.mix_offset(), self.wdm_scratch.len()) {
                sample.store(0, Relaxed);
            }
        }
        self.capture_initialized = true;
        // Publish the mask with its samples, never on enable or cancellation.
        let flags = self.capability_flags()
            | if self.capture_mask == 0 {
                SILENT_CAPTURE
            } else {
                HAS_CAPTURE_MASK | (u64::from(self.capture_mask) << CAPTURE_MASK_SHIFT)
            };
        pipe.put(CLIENT_FLAGS, flags);
        pipe.put(FINISHED, sequence);
        signal(&pipe.done);
        Ok(true)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.detach();
        if let Some(owner) = &self.owner {
            owner.release(&self.pipe);
            signal(&self.pipe.done)
        }
    }
}
