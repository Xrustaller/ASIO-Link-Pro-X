//! Session ownership, driver negotiation and DAW notifications. Block transfer
//! and profile mixing live in the audio and mix modules.
use super::*;

// A format change waits for the UI to accept the request. Releasing a driver
// can also require the old hardware session to shut down.
const FORMAT_CHANGE_TIMEOUT: Duration = Duration::from_millis(500);
const DRIVER_RELEASE_TIMEOUT: Duration = Duration::from_secs(3);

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
        // Acquire the slot only after all fallible profile work and allocations.
        let mix = ClientMix::new(&pipe, profile)?;
        let mut remote = Self {
            key,
            embedded: false,
            owner: None,
            pipe,
            mix,
            dirty_outputs: u64::MAX,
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
        let deadline = Instant::now() + FORMAT_CHANGE_TIMEOUT;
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
        let deadline = Instant::now() + DRIVER_RELEASE_TIMEOUT;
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
        // Most wakes are audio blocks. Avoid writing to shared memory when
        // there is nothing to drain. next_block checks again before sleeping.
        if self.pipe.get(NOTICES) == 0 {
            return (0, 0, 0);
        }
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
        if self.embedded || self.pipe.get(CLAIM) != CLAIM_PAUSED {
            return Err(Error::Busy);
        }
        self.mix.set_looper(profile, self.pipe.frames)
    }

    pub fn wake_handle(&self) -> Wake {
        Wake(self.pipe.request.clone())
    }

    pub(super) fn capability_flags(&self) -> u64 {
        OWNER_EVENT | if self.mix.has_looper() { HAS_LOOPER } else { 0 }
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
        if !self.mix.passthrough || self.embedded || self.pipe.get(CLAIM) != CLAIM_PAUSED {
            return false;
        }
        self.embedded = self.swap_render(Some(Box::new(render)));
        self.embedded
    }

    fn detach(&mut self) {
        if self.embedded {
            self.swap_render(None);
            self.embedded = false;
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
