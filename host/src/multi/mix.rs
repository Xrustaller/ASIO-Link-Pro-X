//! Profile routing and reusable planar buffers for one DAW client.
use super::*;

// OAS stores two matrices per group. The first bank is HOST IN, the second
// is HOST OUT. The MIX group is transposed relative to the input groups.
const DRIVER_IN: u32 = 1;
const SPEAKERS_IN: u32 = 2;
const MIX_OUT: u32 = 3;

pub(super) struct ClientMix {
    pub(super) passthrough: bool,
    pub(super) host_input: Vec<f64>,
    pub(super) host_output: Vec<f64>,
    inputs: [Matrix; 2],
    speakers: [Matrix; 2],
    capture: [Matrix; 2],
    capture_mask: u32,
    capture_initialized: bool,
    looper: Option<Loop>,
    physical: Vec<f64>,
    direct_output: Vec<f64>,
    // SPEAKERS samples are consumed before HOST IN is rendered to MIX.
    wdm_scratch: Vec<f64>,
    // Holds one ASIO contribution on input, then the HOST OUT contribution to MIX.
    scratch: Vec<f64>,
}

impl ClientMix {
    pub(super) fn new(pipe: &Pipe, profile: &Profile) -> Result<Self> {
        let input =
            |bank| Matrix::shared_input(profile, DRIVER_IN, bank).map_err(|_| Error::InvalidConfig);
        let speaker = |bank| {
            Matrix::from_profile(profile, SPEAKERS_IN, bank, false)
                .map_err(|_| Error::InvalidConfig)
        };
        let mix = |bank| {
            Matrix::from_profile(profile, MIX_OUT, bank, true).map_err(|_| Error::InvalidConfig)
        };
        let inputs = [input(0)?, input(1)?];
        let speakers = [speaker(0)?, speaker(1)?];
        let capture = [mix(0)?, mix(1)?];

        // A routed client can still have no active MIX destinations.
        let capture_mask = capture[0].destination_mask32() | capture[1].destination_mask32();
        let passthrough = capture.iter().all(Matrix::is_empty)
            && inputs[0].is_identity(pipe.channels)
            && inputs[1].is_empty()
            && speakers.iter().all(Matrix::is_empty);

        let asio_samples = pipe.asio_samples();
        let wdm_samples = WDM_CHANNELS * pipe.frames;
        Ok(Self {
            passthrough,
            inputs,
            speakers,
            capture,
            capture_mask,
            capture_initialized: false,
            physical: zeros(asio_samples)?,
            wdm_scratch: zeros(wdm_samples)?,
            scratch: zeros(asio_samples.max(wdm_samples))?,
            host_input: zeros(asio_samples)?,
            host_output: zeros(asio_samples)?,
            direct_output: zeros(asio_samples)?,
            looper: None,
        })
    }

    pub(super) fn set_looper(&mut self, profile: &Profile, frames: usize) -> Result<()> {
        self.looper = Some(Loop::new(profile, frames)?);
        self.passthrough = false;
        Ok(())
    }

    pub(super) fn has_looper(&self) -> bool {
        self.looper.is_some()
    }

    /// Keep the host's loop request for the matching return, even if a
    /// previous slot owner was the last client to use the loop.
    pub(super) fn prepare_inputs(&mut self, pipe: &Pipe) -> Result<bool> {
        if self.passthrough {
            pipe.read_direct(0, &mut self.host_input);
        } else {
            self.route_inputs(pipe)?;
        }
        let looping = pipe.get(LOOP_ACTIVE) == 1;
        if let Some(looper) = self.looper.as_mut().filter(|_| looping) {
            pipe.receive(pipe.loop_in_offset(), &mut looper.last, false);
            looper.mix(pipe.frames, &mut self.host_input, &mut self.direct_output);
        }
        self.host_output.fill(0.);
        Ok(looping)
    }

    fn route_inputs(&mut self, pipe: &Pipe) -> Result<()> {
        pipe.receive(BASE, &mut self.physical, false);
        pipe.receive(pipe.speakers_offset(), &mut self.wdm_scratch, false);
        let contribution = &mut self.scratch[..pipe.asio_samples()];
        for (bank, destination) in [&mut self.host_input, &mut self.direct_output]
            .into_iter()
            .enumerate()
        {
            self.inputs[bank]
                .render(pipe.frames, &self.physical, destination)
                .map_err(|_| Error::BadBuffers)?;
            self.speakers[bank]
                .render(pipe.frames, &self.wdm_scratch, contribution)
                .map_err(|_| Error::BadBuffers)?;
            for (sample, speaker) in destination.iter_mut().zip(contribution.iter()) {
                *sample += *speaker;
            }
        }
        Ok(())
    }

    pub(super) fn write_outputs(&mut self, pipe: &Pipe, looping: bool) -> Result<()> {
        if self.passthrough {
            pipe.write_direct(0, &self.host_output);
        } else {
            for (sample, direct) in self.host_output.iter_mut().zip(&self.direct_output) {
                *sample += *direct;
            }
            if self.capture_mask != 0 {
                self.render_capture(pipe.frames)?;
            }
            pipe.send(pipe.output_offset(), &self.host_output);
        }
        if looping {
            if let Some(looper) = &mut self.looper {
                looper.render(pipe.frames, &self.host_input, &self.host_output);
                pipe.send(pipe.loop_out_offset(), &looper.last);
            } else {
                // A stale request must never replay the previous owner's feedback.
                pipe.clear_bank(pipe.loop_out_offset(), LOOP_CHANNELS * pipe.frames);
            }
        }
        Ok(())
    }

    fn render_capture(&mut self, frames: usize) -> Result<()> {
        self.capture[0]
            .render(frames, &self.host_input, &mut self.wdm_scratch)
            .map_err(|_| Error::BadBuffers)?;
        self.capture[1]
            .render(
                frames,
                &self.host_output,
                &mut self.scratch[..WDM_CHANNELS * frames],
            )
            .map_err(|_| Error::BadBuffers)
    }

    /// Initialize every channel once for legacy hosts. Routes are fixed for
    /// this owner, so later returns only need the channels in the mask.
    pub(super) fn publish_capture(&mut self, pipe: &Pipe) -> u64 {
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
            pipe.clear_bank(pipe.mix_offset(), self.wdm_scratch.len());
        }
        self.capture_initialized = true;
        capture_flags(self.capture_mask)
    }
}
