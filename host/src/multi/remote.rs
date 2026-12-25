use super::*;
use windows::Win32::Foundation::{GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS};

// Only the client owns this event. Windows closes it on process exit even if
// Drop never runs. Never interpret a slow callback or a pause as a dead owner.
fn claim(pipe: &Pipe, key: Key) -> Result<OwnedHandle> {
    let name = pipe_name(key, "owner");
    let (event, existed) = unsafe {
        SetLastError(ERROR_SUCCESS);
        let event = CreateEventW(None, false, false, &name);
        (event, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    let owner = own(event)?;
    if existed {
        return Err(Error::Busy);
    }
    // Older clients have no owner event. Their live claims are protected by
    // the same CAS as before. HANDOFF covers exit between the two shared writes.
    pipe.word(CLAIM)
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            Acquire,
            |state| match state {
                0 | 2 | CLAIM_HANDOFF => Some(CLAIM_HANDOFF),
                1 | 3 if pipe.get(CLIENT_FLAGS) & OWNER_EVENT != 0 => Some(CLAIM_HANDOFF),
                _ => None,
            },
        )
        .map_err(|_| Error::Busy)?;
    pipe.word(CLIENT_FLAGS).fetch_or(OWNER_EVENT, Release);
    pipe.put(CLAIM, 3);
    Ok(owner)
}

impl Remote {
    pub fn open(
        key: Key,
        channels: usize,
        frames: usize,
        rate: f64,
        profile: &Profile,
    ) -> Result<Self> {
        let mut r = Self::reserve(key, channels, frames, rate, profile)?;
        r.enable()?;
        Ok(r)
    }
    pub fn reserve(
        key: Key,
        channels: usize,
        frames: usize,
        rate: f64,
        profile: &Profile,
    ) -> Result<Self> {
        let pipe = Pipe::open(key, channels, frames, rate, false)?;
        let n = pipe.n();
        let input = |k| Matrix::shared_input(profile, 1, k).map_err(|_| Error::InvalidConfig);
        let speaker =
            |k| Matrix::from_profile(profile, 2, k, false).map_err(|_| Error::InvalidConfig);
        let inputs = [input(0)?, input(1)?];
        let speakers = [speaker(0)?, speaker(1)?];
        let capture = [
            Matrix::from_profile(profile, 3, 0, true).map_err(|_| Error::InvalidConfig)?,
            Matrix::from_profile(profile, 3, 1, true).map_err(|_| Error::InvalidConfig)?,
        ];
        let passthrough = inputs[0].is_identity(channels)
            && inputs[1].is_empty()
            && speakers.iter().chain(&capture).all(Matrix::is_empty);
        let mut remote = Self {
            key,
            local: false,
            owner: None,
            pipe,
            passthrough,
            silent_capture_sent: false,
            inputs,
            speakers,
            capture,
            physical: zeros(n)?,
            wdm: zeros(32 * frames)?,
            scratch: zeros(n.max(32 * frames))?,
            mix: zeros(n)?,
            output: zeros(n)?,
            direct: zeros(n)?,
            looper: None,
        };
        remote.owner = Some(claim(&remote.pipe, key)?);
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
    pub fn request_change(&self, hz: u32, n: i32) -> bool {
        if self.pipe.get(CLAIM) != 3 || self.is_closed() {
            return false;
        }
        let word = self.pipe.word(CHANGE);
        let v = PENDING | ((hz as u64) << 32) | n as u32 as u64;
        if word
            .try_update(std::sync::atomic::Ordering::AcqRel, Acquire, |old| {
                matches!(old, 0 | DECLINED).then_some(v)
            })
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline && word.load(Acquire) == v {
            std::thread::sleep(Duration::from_millis(3));
        }
        // Withdraw an unclaimed request so a delayed UI cannot reset a later session.
        matches!(
            word.compare_exchange(v, 0, std::sync::atomic::Ordering::AcqRel, Acquire),
            Err(BUSY)
        )
    }
    pub fn widths(&self) -> [i32; 2] {
        let v = self.pipe.get(WIDTHS);
        let counts = [v >> 32, v & 0xffffffff];
        if v == 0 || counts.iter().any(|&n| n > self.pipe.channels as u64) {
            return [self.pipe.channels as i32; 2];
        }
        counts.map(|n| n as i32)
    }
    pub fn answer_driver(&self, reset: impl FnOnce() -> bool) {
        let slot = self.pipe.word(CHANGE);
        let v = slot.load(Acquire);
        if v >= DECLINED || v & 7 != ASK {
            return;
        }
        let reply = if reset() { ACCEPTED } else { REFUSED };
        let _ = slot.compare_exchange(
            v,
            (v & !7) | reply,
            std::sync::atomic::Ordering::AcqRel,
            Acquire,
        );
    }
    // Only on the IASIO control thread after halting and releasing the buffers.
    // A DAW may query the new format immediately when disposeBuffers returns.
    pub fn release_driver(&self) -> bool {
        let slot = self.pipe.word(CHANGE);
        let v = slot.load(Acquire);
        if v >= DECLINED || v & 7 != ACCEPTED {
            return false;
        }
        let released = (v & !7) | RELEASED;
        if slot
            .compare_exchange(v, released, std::sync::atomic::Ordering::AcqRel, Acquire)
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
            (flags & 0xffff) as u32,
            (flags >> 40) as u32,
            ((flags >> 16) & 0xff_ffff) as i32,
        )
    }
    pub fn latency(&self) -> [i32; 2] {
        [
            self.pipe.get(LATENCY) as i32,
            self.pipe.get(LATENCY + 1) as i32,
        ]
    }
    pub fn set_looper(&mut self, profile: &Profile) -> Result<()> {
        if self.local || self.pipe.get(CLAIM) != 3 {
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
            .and_then(|g| g.client.as_mut())
            .and_then(|c| {
                c.peers
                    .iter_mut()
                    .find(|p| p.key == self.key && p.primary && !p.to_input)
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
        if !self.passthrough || self.local || self.pipe.get(CLAIM) != 3 {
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
        let p = &self.pipe;
        let request = p.get(REQUEST);
        // Resuming can release an unprocessed request. Keep its cancellation
        // across repeated pauses until a real return replaces it. LOOP_ACTIVE
        // belongs to the host and may still describe a completed return.
        let mut flags = self.capability_flags();
        if request != p.get(FINISHED) || p.get(CLIENT_FLAGS) & CANCELLED != 0 {
            flags |= CANCELLED;
        }
        p.put(CLIENT_FLAGS, flags);
        p.put(FINISHED, request);
        p.put(CLAIM, 1);
        Ok(())
    }
    pub fn pause(&mut self) {
        self.pipe.put(CLAIM, 3);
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
        let p = &self.pipe;
        let until = Instant::now() + Duration::from_millis(500);
        let seq = loop {
            if stopped() || p.get(NOTICES) != 0 {
                return Ok(false);
            }
            if p.get(CLOSED) != 0 {
                return self.closed_result();
            }
            let s = p.get(REQUEST);
            if s != p.get(FINISHED) {
                break s;
            }
            if !wait(&p.request, until) {
                return Ok(false);
            }
        };
        if self.passthrough {
            // Preserve the empty SPEAKERS contribution, including signed zero.
            for (word, x) in p.bank(BASE, self.mix.len()).iter().zip(&mut self.mix) {
                *x = f64::from_bits(word.load(Relaxed)) + 0.;
            }
        } else {
            p.receive(BASE, &mut self.physical, false);
            p.receive(BASE + p.n(), &mut self.wdm, false);
            for (k, dst) in [&mut self.mix, &mut self.direct].into_iter().enumerate() {
                self.inputs[k]
                    .render(p.frames, &self.physical, dst)
                    .map_err(|_| Error::BadBuffers)?;
                self.speakers[k]
                    .render(p.frames, &self.wdm, &mut self.scratch[..p.n()])
                    .map_err(|_| Error::BadBuffers)?;
                for (x, y) in dst.iter_mut().zip(&self.scratch) {
                    *x += *y
                }
            }
        }
        let looping = p.get(LOOP_ACTIVE) == 1;
        if let Some(l) = self.looper.as_mut().filter(|_| looping) {
            p.receive(p.loop_in(), &mut l.last, false);
            l.mix(p.frames, &mut self.mix, &mut self.direct);
        }
        self.output.fill(0.);
        process(
            Block {
                sequence: seq,
                half: p.get(HALF) as i32,
                reset: p.get(HALF) >> 32 == 1,
                direct: p.get(DIRECT) as i32,
                timestamp: p.get(STAMP),
                position: p.get(POSITION),
            },
            &self.mix,
            &mut self.output,
        );
        if p.get(CLOSED) != 0 {
            return self.closed_result();
        }
        if self.passthrough {
            // Identity routes have no LOOPER or capture dependencies. Fold
            // the silent direct return into the existing atomic publication.
            for (word, x) in p
                .bank(p.output(), self.output.len())
                .iter()
                .zip(&self.output)
            {
                word.store((x + 0.).to_bits(), Relaxed);
            }
        } else {
            for (x, y) in self.output.iter_mut().zip(&self.direct) {
                *x += *y
            }
            self.capture[0]
                .render(p.frames, &self.mix, &mut self.wdm)
                .map_err(|_| Error::BadBuffers)?;
            self.capture[1]
                .render(p.frames, &self.output, &mut self.scratch[..32 * p.frames])
                .map_err(|_| Error::BadBuffers)?;
            for (x, y) in self.wdm.iter_mut().zip(&self.scratch) {
                *x += *y
            }
            p.send(p.output(), &self.output);
        }
        if looping {
            if let Some(l) = self.looper.as_mut() {
                l.render(p.frames, &self.mix, &self.output);
                p.send(p.loop_out(), &l.last);
            } else {
                // The host may have sampled the previous owner's HAS_LOOPER
                // before this client enabled. It still expects a fresh return.
                for sample in p.bank(p.loop_out(), LOOP_CHANNELS * p.frames) {
                    sample.store(0, Relaxed);
                }
            }
        }
        // This bank belongs to the current client. Replace any previous
        // client's return once, then leave silence in place for direct routes.
        if !self.silent_capture_sent || !self.passthrough {
            p.send(p.output() + p.n(), &self.wdm);
            self.silent_capture_sent = self.passthrough;
        }
        // Publish this hint only with a completed block, never on enable or
        // cancellation. Older hosts still receive the cleared MIX bank above.
        let flags = self.capability_flags() | if self.passthrough { SILENT_CAPTURE } else { 0 };
        p.put(CLIENT_FLAGS, flags);
        p.put(FINISHED, seq);
        signal(&p.done);
        Ok(true)
    }
}
impl Drop for Remote {
    fn drop(&mut self) {
        self.detach();
        if self.owner.is_some() {
            // Clear ownership before a legacy client can reserve the slot.
            // Preserve any completed audio and its cancellation/capture flags.
            self.pipe.put(CLAIM, CLAIM_HANDOFF);
            self.pipe
                .word(CLIENT_FLAGS)
                .fetch_and(!OWNER_EVENT, Release);
            self.pipe.put(CLAIM, 2);
            signal(&self.pipe.done)
        }
    }
}
