//! Planar audio engine and legacy ASIO Link adapters.
#![forbid(unsafe_code)]

/// Only for the original ASIOVADPRO device (x64 VA 0x140008008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyDeviceLayout {
    FourEightChannel,
    SixteenStereo,
}

impl LegacyDeviceLayout {
    pub const fn from_settings(devices: u32, channels_per_device: u32) -> Option<Self> {
        match (devices, channels_per_device) {
            (4, 8) => Some(Self::FourEightChannel),
            (16, 2) => Some(Self::SixteenStereo),
            _ => None,
        }
    }

    pub const fn settings(self) -> (u32, u32) {
        match self {
            Self::FourEightChannel => (4, 8),
            Self::SixteenStereo => (16, 2),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LegacyDeviceLayout;

    #[test]
    fn supported_configurations_round_trip() {
        for pair in [(4, 8), (16, 2)] {
            let layout = LegacyDeviceLayout::from_settings(pair.0, pair.1).unwrap();
            assert_eq!(layout.settings(), pair);
        }
    }

    #[test]
    fn rejects_other_layouts_even_with_32_channels() {
        for (devices, channels_per_device) in [
            (0, 0),
            (1, 32),
            (8, 4),
            (32, 1),
            (16, 8),
            (4, 2),
            (u32::MAX, 2),
        ] {
            assert_eq!(
                LegacyDeviceLayout::from_settings(devices, channels_per_device),
                None
            );
        }
    }
}

/// One block of planar audio. A channel's first writer replaces stale samples.
/// Later writers accumulate without clipping (x64 DLL, VA 0x180011ca0).
pub struct MixBlock<'a> {
    samples: &'a mut [f64],
    written: &'a mut [bool],
    frames: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MixError {
    InvalidShape,
    InvalidChannel,
}

impl<'a> MixBlock<'a> {
    pub fn new(
        samples: &'a mut [f64],
        written: &'a mut [bool],
        frames: usize,
    ) -> Result<Self, MixError> {
        if frames == 0
            || written.is_empty()
            || written.len().checked_mul(frames) != Some(samples.len())
        {
            return Err(MixError::InvalidShape);
        }
        written.fill(false);
        Ok(Self {
            samples,
            written,
            frames,
        })
    }

    /// The source has the same planar layout as the destination.
    pub fn mix(&mut self, source: &[f64], channels: &[usize]) -> Result<(), MixError> {
        if source.len() != self.samples.len() {
            return Err(MixError::InvalidShape);
        }
        if channels
            .iter()
            .any(|&channel| channel >= self.written.len())
        {
            return Err(MixError::InvalidChannel);
        }
        for &channel in channels {
            let start = channel * self.frames;
            let input_samples = &source[start..start + self.frames];
            let output_samples = &mut self.samples[start..start + self.frames];
            if self.written[channel] {
                for (out, input) in output_samples.iter_mut().zip(input_samples) {
                    *out += input;
                }
            } else {
                output_samples.copy_from_slice(input_samples);
                self.written[channel] = true;
            }
        }
        Ok(())
    }

    /// Unwritten channels have no valid samples in this block.
    pub fn channel(&self, index: usize) -> Option<&[f64]> {
        if !*self.written.get(index)? {
            return None;
        }
        let start = index * self.frames;
        Some(&self.samples[start..start + self.frames])
    }
}

#[cfg(test)]
mod mix_tests {
    use super::*;

    #[test]
    fn first_writer_copies_then_adds_without_clipping() {
        let mut output = [99.0; 6];
        let mut flags = [true; 2];
        let mut block = MixBlock::new(&mut output, &mut flags, 3).unwrap();
        block.mix(&[9., 9., 9., 0.5, 1., -1.], &[1]).unwrap();
        assert_eq!(block.channel(0), None);
        assert_eq!(block.channel(1).unwrap(), &[0.5, 1., -1.]);
        block.mix(&[1., 2., 3., 1., -1., -1.], &[0, 1]).unwrap();
        assert_eq!(block.channel(0).unwrap(), &[1., 2., 3.]);
        assert_eq!(block.channel(1).unwrap(), &[1.5, 0., -2.]);
    }

    #[test]
    fn bad_inputs_do_not_partially_mix() {
        let mut output = [0.; 2];
        let mut flags = [false];
        assert!(MixBlock::new(&mut output, &mut flags, 1).is_err());
        let mut block = MixBlock::new(&mut output, &mut flags, 2).unwrap();
        assert_eq!(block.mix(&[1., 2.], &[0, 1]), Err(MixError::InvalidChannel));
        assert_eq!(block.mix(&[], &[0]), Err(MixError::InvalidShape));
        assert_eq!(block.channel(0), None);
    }
}

pub mod oas;

pub mod matrix;

#[test]
fn native_routes_are_independent_of_legacy_limits() {
    let mut samples = vec![0.; 513];
    let mut flags = vec![false; 513];
    let mut input = vec![0.; 513];
    input[512] = 0.5;
    let mut block = MixBlock::new(&mut samples, &mut flags, 1).unwrap();
    block.mix(&input, &[512]).unwrap();
    assert_eq!(block.channel(512).unwrap(), &[0.5]);
    let plan = matrix::Matrix::new(vec![(512, 301, 2.)]).unwrap();
    plan.render(1, &input, &mut samples).unwrap();
    assert_eq!(samples[301], 1.);
}

pub mod null_asio;
pub mod pcm;
pub mod stream;
pub mod wdm;
