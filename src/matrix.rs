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
    let mut peak = crate::pcm::Peak::new(meter);
    for (&sample, to) in src.iter().zip(dst) {
        let value = if gain == 1.0 { sample } else { gain * sample };
        peak.include(value);
        *to = if add { value + *to } else { value };
    }
    Ok(())
}

pub struct Matrix {
    pub(crate) idle_gain: f64,
    pub(crate) connections: Vec<(usize, usize, f64)>,
}
impl Matrix {
    pub fn new(connections: Vec<(usize, usize, f64)>) -> Result<Self, &'static str> {
        if connections.iter().any(|r| !r.2.is_finite()) {
            return Err("Non-finite gain");
        }
        Ok(Self {
            connections,
            idle_gain: 1.,
        })
    }
    pub fn render(
        &self,
        frames: usize,
        input: &[f64],
        output: &mut [f64],
    ) -> Result<(), &'static str> {
        self.render_inner(frames, input, output, None)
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
        if frames == 0 || input.len() % frames != 0 || output.len() % frames != 0 {
            return Err("Partial channel");
        }
        let inputs = input.len() / frames;
        let outputs = output.len() / frames;
        if meters.as_ref().is_some_and(|m| m.len() != inputs) {
            return Err("Meter count mismatch");
        }
        for (dst, target) in output.chunks_exact_mut(frames).enumerate() {
            let mut written = false;
            for &(src, channel, gain) in &self.connections {
                if channel != dst || src >= inputs || gain == 0.0 {
                    continue;
                }
                let meter = meters.as_deref_mut().and_then(|m| {
                    if self
                        .connections
                        .iter()
                        .any(|&(s, d, g)| s == src && d < dst && g != 0.)
                    {
                        None
                    } else {
                        Some(&mut m[src])
                    }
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
            if !written {
                target.fill(0.)
            }
        }
        if let Some(m) = meters {
            for (src, channel) in input.chunks_exact(frames).enumerate() {
                if !self
                    .connections
                    .iter()
                    .any(|&(s, d, g)| s == src && d < outputs && g != 0.)
                {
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
