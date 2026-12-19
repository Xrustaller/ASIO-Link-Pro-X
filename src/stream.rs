//! One direction of the audio graph. All audio storage is supplied before
//! the first callback. Backends own their actual ASIO and WDM buffers.
use crate::{
    matrix::Matrix,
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
    fn channel(self, ch: usize, frames: usize) -> (usize, Channel) {
        let width = self.format.width();
        let (offset, stride) = if self.interleaved {
            (ch * width, self.channels * width)
        } else {
            (ch * frames * width, width)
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
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| "Cannot allocate stream")?;
    v.resize(len, T::default());
    Ok(v)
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
    pub fn process(&mut self, src: &[u8], dst: &mut [u8]) -> Result<(), &'static str> {
        if src.len() != self.source.length(self.frames)?
            || dst.len() != self.target.length(self.frames)?
        {
            return Err("Audio block length mismatch");
        }
        for (ch, channel) in self.input.chunks_exact_mut(self.frames).enumerate() {
            let (offset, codec) = self.source.channel(ch, self.frames);
            codec.decode(&src[offset..], channel, 256, false, None)?;
        }
        self.plan
            .render_metered(self.frames, &self.input, &mut self.output, &mut self.meters)?;
        for (ch, channel) in self.output.chunks_exact(self.frames).enumerate() {
            let (offset, codec) = self.target.channel(ch, self.frames);
            codec.encode(channel, &mut dst[offset..], 256, None)?;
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
        let mut s = Stream::new(
            480,
            source,
            target,
            Matrix::new(vec![(0, 1, 1.), (1, 0, 1.)]).unwrap(),
        )
        .unwrap();
        let mut input = [0u8; 1920];
        let mut out = [0u8; 7680];
        for _ in 0..200 {
            s.process(&input, &mut out).unwrap()
        }
        input[..2].copy_from_slice(&32767i16.to_le_bytes());
        input[2..4].copy_from_slice(&(-32767i16).to_le_bytes());
        s.process(&input, &mut out).unwrap();
        assert_eq!(out[..8], (-1f64).to_le_bytes());
        assert_eq!(out[3840..3848], 1f64.to_le_bytes());
        assert_eq!(s.meters(), &[2147483647, 0]);
        s.reset_meters();
        assert_eq!(s.meters(), &[0, 0]);
        let previous = out;
        assert!(s.process(&input[..1919], &mut out).is_err());
        assert_eq!(previous, out);
    }
    #[test]
    fn planar_to_packed_24() {
        let a = Layout {
            format: Format::F32,
            channels: 2,
            interleaved: false,
        };
        let b = Layout {
            format: Format::I24,
            channels: 2,
            interleaved: true,
        };
        let mut s =
            Stream::new(2, a, b, Matrix::new(vec![(0, 0, 1.), (1, 1, 1.)]).unwrap()).unwrap();
        let input: Vec<_> = [1f32, 0., 0., -1.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let mut out = [0u8; 12];
        s.process(&input, &mut out).unwrap();
        assert_eq!(out, [255, 255, 127, 0, 0, 0, 0, 0, 0, 0, 0, 128]);
    }
}
