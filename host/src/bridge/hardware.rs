use super::activity::row;
use super::{Client, Error, Matrix, Profile, Result};
use asio_link_core::oas::DRIVER_OUT;

/// Compiled on the control thread, including when a profile is replaced live.
/// A zero-length direct prefix means explicitly disconnected outputs.
pub(super) enum HardwareRoutes {
    Direct(usize),
    Mix { host_in: Matrix, host_out: Matrix },
}

impl HardwareRoutes {
    pub(super) fn prepare(profile: &Profile) -> Result<Self> {
        if profile.legacy_outputs() {
            // Legacy profiles predate explicit hardware routing. All 64
            // virtual channels are eligible for a 1:1 hardware return.
            return Ok(Self::Direct(crate::MAX_ROUTED_CHANNELS));
        }
        let bank = |bank_index| {
            Matrix::from_profile(profile, DRIVER_OUT, bank_index, true)
                .map_err(|_| Error::InvalidConfig)
        };
        let host_in = bank(0)?;
        let host_out = bank(1)?;
        let width = host_out.destination_count();
        if host_in.is_empty() && host_out.is_identity(width) {
            Ok(Self::Direct(width))
        } else {
            Ok(Self::Mix { host_in, host_out })
        }
    }
}

impl Client {
    /// The encoder silences lanes beyond this slice. All other consumers
    /// (WDM, network, loopback and recording) tap the original virtual buses.
    pub(crate) fn device_output<'a>(&'a mut self, host: &'a [f64]) -> Result<&'a [f64]> {
        let frames = self.frames;
        let (input, output) = match &self.tool {
            Some(tool) => (
                &self.host_input[..tool.config.inputs * frames],
                &host[..tool.config.outputs * frames],
            ),
            None => (&self.host_input[..], host),
        };
        match &self.hardware_routes {
            HardwareRoutes::Direct(width) => {
                let sample_count = (width * frames).min(output.len()).min(self.hardware.len());
                if let Some(rows) = &mut self.activity {
                    // send_outputs measured this block. publish_meters clears
                    // both rows after encoding. Never include a muted tail.
                    let [driver, .., virtual_out] = rows.as_mut();
                    let channels = sample_count / frames;
                    driver.0[..channels].copy_from_slice(&virtual_out.0[..channels]);
                }
                Ok(&output[..sample_count])
            }
            HardwareRoutes::Mix { host_in, host_out } => {
                let width = host_in
                    .destination_count()
                    .max(host_out.destination_count());
                let sample_count = (width * frames).min(self.hardware.len());
                let samples = &mut self.hardware[..sample_count];
                host_out
                    .render(frames, output, samples)
                    .map_err(|_| Error::BadBuffers)?;
                if !host_in.is_empty() {
                    host_in
                        .accumulate(frames, input, samples)
                        .map_err(|_| Error::BadBuffers)?;
                }
                if let Some(rows) = &mut self.activity {
                    rows[row::DRIVER_OUT].record(samples, frames);
                }
                Ok(samples)
            }
        }
    }
}
