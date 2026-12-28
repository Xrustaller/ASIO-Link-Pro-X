//! One direction of the audio graph. All audio storage is supplied before
//! the first callback. Backends own their actual ASIO and WDM buffers.
use crate::{
    matrix::Matrix,
    oas::UNITY,
    pcm::{Channel, Format},
};

#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub format: Format,
    pub channels: usize,
    pub interleaved: bool,
}

impl Layout {
    fn length(self, frames: usize) -> Result<usize, &'static str> {
        if frames == 0 || self.channels == 0 {
            return Err("Empty layout");
        }
        self.channels
            .checked_mul(frames)
            .and_then(|n| n.checked_mul(self.format.width()))
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or("Layout overflow")
    }

    fn channel(self, channel_index: usize, frames: usize) -> (usize, Channel) {
        let width = self.format.width();
        // Interleaved channels start one sample apart. Planar channels start one block apart.
        let (offset, stride) = if self.interleaved {
            (channel_index * width, self.channels * width)
        } else {
            (channel_index * frames * width, width)
        };
        (
            offset,
            Channel {
                format: self.format,
                stride,
            },
        )
    }
}

pub struct Stream {
    frames: usize,
    source: Layout,
    target: Layout,
    plan: Matrix,
    input: Vec<f64>,
    output: Vec<f64>,
    meters: Vec<i64>,
}

fn zeros<T: Default + Clone>(len: usize) -> Result<Vec<T>, &'static str> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| "Cannot allocate stream")?;
    buffer.resize(len, T::default());
    Ok(buffer)
}

impl Stream {
    pub fn new(
        frames: usize,
        source: Layout,
        target: Layout,
        plan: Matrix,
    ) -> Result<Self, &'static str> {
        source.length(frames)?;
        target.length(frames)?;
        Ok(Self {
            frames,
            source,
            target,
            plan,
            input: zeros(frames * source.channels)?,
            output: zeros(frames * target.channels)?,
            meters: zeros(source.channels)?,
        })
    }

    pub fn meters(&self) -> &[i64] {
        &self.meters
    }

    pub fn reset_meters(&mut self) {
        self.meters.fill(0)
    }

    pub fn process(
        &mut self,
        source_bytes: &[u8],
        target_bytes: &mut [u8],
    ) -> Result<(), &'static str> {
        if source_bytes.len() != self.source.length(self.frames)?
            || target_bytes.len() != self.target.length(self.frames)?
        {
            return Err("Audio block length mismatch");
        }
        for (channel_index, channel) in self.input.chunks_exact_mut(self.frames).enumerate() {
            let (offset, codec) = self.source.channel(channel_index, self.frames);
            codec.decode(&source_bytes[offset..], channel, UNITY, false, None)?;
        }
        self.plan
            .render_metered(self.frames, &self.input, &mut self.output, &mut self.meters)?;
        for (channel_index, channel) in self.output.chunks_exact(self.frames).enumerate() {
            let (offset, codec) = self.target.channel(channel_index, self.frames);
            codec.encode(channel, &mut target_bytes[offset..], UNITY, None)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interleaved_notification_after_idle() {
        let source = Layout {
            format: Format::I16,
            channels: 2,
            interleaved: true,
        };
        let target = Layout {
            format: Format::F64,
            channels: 2,
            interleaved: false,
        };
        let mut stream = Stream::new(
            480,
            source,
            target,
            Matrix::new(vec![(0, 1, 1.), (1, 0, 1.)]).unwrap(),
        )
        .unwrap();
        let mut input = [0u8; 1920];
        let mut out = [0u8; 7680];
        for _ in 0..200 {
            stream.process(&input, &mut out).unwrap()
        }
        input[..2].copy_from_slice(&32767i16.to_le_bytes());
        input[2..4].copy_from_slice(&(-32767i16).to_le_bytes());
        stream.process(&input, &mut out).unwrap();
        assert_eq!(out[..8], (-1f64).to_le_bytes());
        assert_eq!(out[3840..3848], 1f64.to_le_bytes());
        assert_eq!(stream.meters(), &[2147483647, 0]);
        stream.reset_meters();
        assert_eq!(stream.meters(), &[0, 0]);
        let previous = out;
        assert!(stream.process(&input[..1919], &mut out).is_err());
        assert_eq!(previous, out);
    }

    #[test]
    fn planar_to_packed_24() {
        let planar = Layout {
            format: Format::F32,
            channels: 2,
            interleaved: false,
        };
        let packed = Layout {
            format: Format::I24,
            channels: 2,
            interleaved: true,
        };
        let mut stream = Stream::new(
            2,
            planar,
            packed,
            Matrix::new(vec![(0, 0, 1.), (1, 1, 1.)]).unwrap(),
        )
        .unwrap();
        let input: Vec<_> = [1f32, 0., 0., -1.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let mut out = [0u8; 12];
        stream.process(&input, &mut out).unwrap();
        assert_eq!(out, [255, 255, 127, 0, 0, 0, 0, 0, 0, 0, 0, 128]);
    }
}
