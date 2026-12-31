//! Transfer a single audio block. Only FINISHED makes a complete return
//! visible to the host, regardless of which buffer layout the client uses.
use super::*;

// Wake periodically even if the request event never arrives.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(500);

/// A routed client needs the full mix. An identity client can transfer just
/// the ASIO channels requested by the DAW, without staging two planar copies.
pub enum ClientAudio<'a> {
    Mixed(&'a [f64], &'a mut [f64]),
    Direct(DirectInput<'a>, DirectOutput<'a>),
}

/// Read-only access to the current ASIO input bank.
pub struct DirectInput<'a>(&'a Pipe);

/// Records which output channels the DAW wrote in this callback.
pub struct DirectOutput<'a> {
    pipe: &'a Pipe,
    written: &'a mut u64,
}

impl DirectInput<'_> {
    /// Read one zero-based channel. Panics if the channel or block length
    /// does not match the ASIO descriptors validated at buffer creation.
    #[inline]
    pub fn read(&self, channel: usize, samples: &mut [f64]) {
        let pipe = self.0;
        assert!(channel < pipe.channels && samples.len() == pipe.frames);
        pipe.read_direct(channel * pipe.frames, samples);
    }
}

impl DirectOutput<'_> {
    /// Write one zero-based channel. Panics for an invalid index or frame count.
    #[inline]
    pub fn write(&mut self, channel: usize, samples: &[f64]) {
        let pipe = self.pipe;
        assert!(channel < pipe.channels && samples.len() == pipe.frames);
        pipe.write_direct(channel * pipe.frames, samples);
        *self.written |= 1 << channel;
    }
}

impl Pipe {
    fn supports_direct_access(&self) -> bool {
        // The dirty mask tracks one bit per channel. A lingering loop request
        // after an owner change also needs a fresh (possibly silent) return.
        self.channels <= u64::BITS as usize && self.get(LOOP_ACTIVE) != 1
    }

    // Both direct paths fold in the silent mix contribution. Adding +0.0
    // keeps signed zero identical to the full routing path.
    pub(super) fn read_direct(&self, offset: usize, samples: &mut [f64]) {
        let words = self.bank(BASE + offset, samples.len());
        for (sample, word) in samples.iter_mut().zip(words) {
            *sample = f64::from_bits(word.load(Relaxed)) + 0.;
        }
    }

    pub(super) fn write_direct(&self, offset: usize, samples: &[f64]) {
        let words = self.bank(self.output_offset() + offset, samples.len());
        for (word, sample) in words.iter().zip(samples) {
            word.store((sample + 0.).to_bits(), Relaxed);
        }
    }

    fn silence_unused(&self, mut mask: u64) {
        // The host reads a full bank even when the DAW opened only a stereo pair.
        while mask != 0 {
            let channel = mask.trailing_zeros() as usize;
            let start = self.output_offset() + channel * self.frames;
            self.clear_bank(start, self.frames);
            mask &= mask - 1;
        }
    }
}

impl Remote {
    // The host queues the final reset before closing the pipe. After observing
    // CLOSED, check again for a notice that arrived during the DAW callback.
    // Ok(false) gives the worker one more turn to deliver it without audio.
    fn check_connection(&self) -> Result<bool> {
        if !self.is_closed() {
            Ok(true)
        } else if self.pipe.get(NOTICES) != 0 {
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
        let Some(block) = self.next_block(stopped)? else {
            return Ok(false);
        };
        self.process_planar(block, process)
    }

    /// The ASIO descriptors stay private to the client. No mapped pointer is
    /// exposed to the DAW, and FINISHED still commits the entire return at once.
    pub fn process_asio_until(
        &mut self,
        stopped: impl Fn() -> bool,
        process: impl FnOnce(Block, ClientAudio<'_>),
    ) -> Result<bool> {
        let Some(block) = self.next_block(stopped)? else {
            return Ok(false);
        };
        let pipe = &self.pipe;
        if !self.mix.passthrough || !pipe.supports_direct_access() {
            return self.process_planar(block, |block, input, output| {
                process(block, ClientAudio::Mixed(input, output))
            });
        }
        // Only this client writes the output bank. Once a silent plane is
        // cleared it stays silent until a callback explicitly writes to it.
        let channel_mask = u64::MAX >> (u64::BITS as usize - pipe.channels);
        // Mark all channels dirty until the callback has returned successfully.
        let previous = std::mem::replace(&mut self.dirty_outputs, channel_mask);
        let mut written = 0;
        let output = DirectOutput {
            pipe,
            written: &mut written,
        };
        process(block, ClientAudio::Direct(DirectInput(pipe), output));
        if !self.check_connection()? {
            return Ok(false);
        }
        pipe.silence_unused(previous & channel_mask & !written);
        self.dirty_outputs = written;
        self.publish_return(block.sequence);
        Ok(true)
    }

    fn next_block(&self, stopped: impl Fn() -> bool) -> Result<Option<Block>> {
        let pipe = &self.pipe;
        let until = Instant::now() + REQUEST_TIMEOUT;
        let sequence = loop {
            if stopped() || pipe.get(NOTICES) != 0 || !self.check_connection()? {
                return Ok(None);
            }
            let request = pipe.get(REQUEST);
            if request != pipe.get(FINISHED) {
                break request;
            }
            if !wait(&pipe.request, until) {
                return Ok(None);
            }
        };
        let half = pipe.get(HALF);
        Ok(Some(Block {
            sequence,
            half: half as i32,
            // Older hosts used the high half as a reset indicator.
            reset: half >> 32 == 1,
            direct: pipe.get(DIRECT) as i32,
            timestamp: pipe.get(STAMP),
            position: pipe.get(POSITION),
        }))
    }

    fn process_planar(
        &mut self,
        block: Block,
        process: impl FnOnce(Block, &[f64], &mut [f64]),
    ) -> Result<bool> {
        self.dirty_outputs = u64::MAX;
        let looping = self.mix.prepare_inputs(&self.pipe)?;
        process(block, &self.mix.host_input, &mut self.mix.host_output);
        if !self.check_connection()? {
            return Ok(false);
        }
        self.mix.write_outputs(&self.pipe, looping)?;
        self.publish_return(block.sequence);
        Ok(true)
    }

    fn publish_return(&mut self, sequence: u64) {
        let flags = self.capability_flags() | self.mix.publish_capture(&self.pipe);
        self.pipe.put(CLIENT_FLAGS, flags);
        self.pipe.put(FINISHED, sequence);
        signal(&self.pipe.done);
    }
}
