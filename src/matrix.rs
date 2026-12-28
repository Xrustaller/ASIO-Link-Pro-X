/// Planar float64 copy/add, x64 0x18000b410. The meter tracks the
/// positive contribution, before addition to the destination.
pub fn transfer(
    src: &[f64],
    dst: &mut [f64],
    gain: f64,
    add: bool,
    meter: Option<&mut i64>,
) -> Result<(), &'static str> {
    if src.len() != dst.len() {
        return Err("Channel lengths differ");
    }
    if meter.is_none() {
        // Keep the unmetered loop independent of the peak reduction.
        // Match the x64 operand order even for non-finite samples.
        #[allow(clippy::assign_op_pattern)]
        match (add, gain == 1.) {
            (false, true) => dst.copy_from_slice(src),
            (false, false) => {
                for (&sample, output) in src.iter().zip(dst) {
                    *output = gain * sample;
                }
            }
            (true, true) => {
                for (&sample, output) in src.iter().zip(dst) {
                    *output = sample + *output;
                }
            }
            (true, false) => {
                for (&sample, output) in src.iter().zip(dst) {
                    *output = gain * sample + *output;
                }
            }
        }
        return Ok(());
    }
    let mut peak = crate::pcm::Peak::new(meter);
    for (&sample, to) in src.iter().zip(dst) {
        let value = if gain == 1.0 { sample } else { gain * sample };
        peak.include(value);
        *to = if add { value + *to } else { value };
    }
    Ok(())
}

pub struct Matrix {
    idle_gain: f64,
    // All routes form a contiguous unity prefix, possibly empty.
    identity: bool,
    // Stable destination order preserves the original sum order, including duplicates.
    connections: Vec<(usize, usize, f64)>,
}

impl Matrix {
    pub fn new(connections: Vec<(usize, usize, f64)>) -> Result<Self, &'static str> {
        Self::with_idle_gain(connections, 1.)
    }

    pub(crate) fn with_idle_gain(
        mut connections: Vec<(usize, usize, f64)>,
        idle_gain: f64,
    ) -> Result<Self, &'static str> {
        if connections.iter().any(|r| !r.2.is_finite()) {
            return Err("Non-finite gain");
        }
        connections.sort_by_key(|&(_, dst, _)| dst);
        let identity = connections
            .iter()
            .enumerate()
            .all(|(i, &route)| route == (i, i, 1.));
        Ok(Self {
            connections,
            idle_gain,
            identity,
        })
    }

    /// Exactly one unity connection per channel, with no other routes.
    pub fn is_identity(&self, channels: usize) -> bool {
        self.identity && self.connections.len() == channels
    }

    pub fn is_empty(&self) -> bool {
        self.connections.is_empty()
    }

    /// Length of the destination prefix covering all routes (including holes).
    /// This does not bound the sources visited by render_metered for idle gain.
    pub fn destination_count(&self) -> usize {
        self.connections
            .last()
            .map_or(0, |&(_, dst, _)| dst.saturating_add(1))
    }

    /// Destinations connected within the 32-channel WDM bank. Build this
    /// when compiling a profile, never by scanning routes in the callback.
    pub fn destination_mask32(&self) -> u32 {
        let mut mask = 0;
        for &(_, dst, gain) in &self.connections {
            if dst >= 32 {
                break;
            }
            if gain != 0. {
                mask |= 1 << dst;
            }
        }
        mask
    }

    /// One unity source per destination can be borrowed directly by WDM.
    /// A gain or a second contribution needs the ordered matrix sum.
    pub(crate) fn direct_sources32(&self) -> Option<[Option<u8>; 32]> {
        let mut sources = [None; 32];
        for &(src, dst, gain) in &self.connections {
            if dst >= sources.len() {
                break;
            }
            if gain != 1. || sources[dst].is_some() {
                return None;
            }
            sources[dst] = Some(u8::try_from(src).ok()?);
        }
        Some(sources)
    }

    // OAS has 64 sources. Keep the public Matrix API valid for arbitrary
    // source indices without allocating scratch space on the audio thread.
    fn already_metered(&self, seen: u64, source_channel: usize, route_index: usize) -> bool {
        if source_channel < 64 {
            seen & (1u64 << source_channel) != 0
        } else {
            self.connections
                .iter()
                .any(|&(s, d, g)| s == source_channel && d < route_index && g != 0.)
        }
    }

    pub fn render(
        &self,
        frames: usize,
        input: &[f64],
        output: &mut [f64],
    ) -> Result<(), &'static str> {
        self.render_inner(frames, input, output, None)
    }

    /// Mix a second bank into already rendered destinations without clearing holes.
    pub fn accumulate(
        &self,
        frames: usize,
        input: &[f64],
        output: &mut [f64],
    ) -> Result<(), &'static str> {
        if frames == 0
            || !input.len().is_multiple_of(frames)
            || !output.len().is_multiple_of(frames)
        {
            return Err("Partial channel");
        }
        for &(src, dst, gain) in &self.connections {
            if dst >= output.len() / frames {
                break;
            }
            if src < input.len() / frames && gain != 0. {
                transfer(
                    &input[src * frames..(src + 1) * frames],
                    &mut output[dst * frames..(dst + 1) * frames],
                    gain,
                    true,
                    None,
                )?;
            }
        }
        Ok(())
    }

    /// Meters are retained until reset by the caller. Destination order
    /// determines which outgoing connection updates the source meter.
    pub fn render_metered(
        &self,
        frames: usize,
        input: &[f64],
        output: &mut [f64],
        meters: &mut [i64],
    ) -> Result<(), &'static str> {
        self.render_inner(frames, input, output, Some(meters))
    }

    fn render_inner(
        &self,
        frames: usize,
        input: &[f64],
        output: &mut [f64],
        mut meters: Option<&mut [i64]>,
    ) -> Result<(), &'static str> {
        if frames == 0
            || !input.len().is_multiple_of(frames)
            || !output.len().is_multiple_of(frames)
        {
            return Err("Partial channel");
        }
        let inputs = input.len() / frames;
        let outputs = output.len() / frames;
        if meters.as_ref().is_some_and(|m| m.len() != inputs) {
            return Err("Meter count mismatch");
        }
        // On Windows a single large copy can cost more than the channel
        // loop. Keep it for small blocks (up to 32 channels x 256 frames).
        const DIRECT_COPY_SAMPLES: usize = 32 * 256;
        if self.identity
            && meters.is_none()
            && output.len() <= DIRECT_COPY_SAMPLES
            && outputs <= self.connections.len()
            && outputs <= inputs
        {
            // A complete set of planar unity routes is one contiguous copy.
            output.copy_from_slice(&input[..output.len()]);
            return Ok(());
        }
        // An empty bank still needs to clear stale output. Metered banks
        // must continue below to account for the idle gain of every input.
        if self.connections.is_empty() && meters.is_none() {
            output.fill(0.);
            return Ok(());
        }
        let mut routes = self.connections.iter().peekable();
        let mut seen = 0u64;
        for (dst, target) in output.chunks_exact_mut(frames).enumerate() {
            let mut written = false;
            let mut here = 0u64;
            while let Some(&(src, _, gain)) = routes.next_if(|&&(_, d, _)| d == dst) {
                if src >= inputs || gain == 0. {
                    continue;
                }
                let meter = meters.as_deref_mut().and_then(|m| {
                    if self.already_metered(seen, src, dst) {
                        return None;
                    }
                    if src < 64 {
                        here |= 1u64 << src;
                    }
                    Some(&mut m[src])
                });
                transfer(
                    &input[src * frames..(src + 1) * frames],
                    target,
                    gain,
                    written,
                    meter,
                )?;
                written = true;
            }
            // All duplicate routes to the first destination contribute to its meter.
            seen |= here;
            if !written {
                target.fill(0.)
            }
        }
        if let Some(m) = meters {
            for (src, channel) in input.chunks_exact(frames).enumerate() {
                if !self.already_metered(seen, src, outputs) {
                    let mut peak = crate::pcm::Peak::new(Some(&mut m[src]));
                    for &value in channel {
                        peak.include(value * self.idle_gain);
                    }
                }
            }
        }
        Ok(())
    }
}
