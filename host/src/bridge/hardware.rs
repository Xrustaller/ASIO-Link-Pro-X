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
            return Ok(Self::Direct(64));
        }
        let bank = |k| {
            Matrix::from_profile(profile, DRIVER_OUT, k, true).map_err(|_| Error::InvalidConfig)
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
        let f = self.frames;
        let (input, output) = match &self.tool {
            Some(t) => (
                &self.mix[..t.config.inputs * f],
                &host[..t.config.outputs * f],
            ),
            None => (&self.mix[..], host),
        };
        match &self.hardware_routes {
            HardwareRoutes::Direct(width) => {
                let len = (width * f).min(output.len()).min(self.hardware.len());
                if let Some(rows) = &mut self.activity {
                    // send_outputs measured this block; publish_meters clears
                    // both rows after encoding. Never include a muted tail.
                    let [driver, .., virtual_out] = rows.as_mut();
                    let n = len / f;
                    driver.0[..n].copy_from_slice(&virtual_out.0[..n]);
                }
                Ok(&output[..len])
            }
            HardwareRoutes::Mix { host_in, host_out } => {
                let width = host_in
                    .destination_count()
                    .max(host_out.destination_count());
                let len = (width * f).min(self.hardware.len());
                let samples = &mut self.hardware[..len];
                host_out
                    .render(f, output, samples)
                    .map_err(|_| Error::BadBuffers)?;
                if !host_in.is_empty() {
                    host_in
                        .accumulate(f, input, samples)
                        .map_err(|_| Error::BadBuffers)?;
                }
                if let Some(rows) = &mut self.activity {
                    rows[0].record(samples, f);
                }
                Ok(samples)
            }
        }
    }
}
