//! ASIO little-endian input and interleaved WDM channels, x64 2.4.4.2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    I16,
    I24,
    I32,
    F32,
    F64,
}
impl Format {
    pub fn from_asio(id: i32) -> Option<Self> {
        Some(match id {
            16 => Self::I16,
            17 => Self::I24,
            18 | 24..=27 => Self::I32,
            19 => Self::F32,
            20 => Self::F64,
            _ => return None,
        })
    }
    pub fn width(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
    fn sample(self, b: &[u8]) -> f64 {
        match self {
            Self::I16 => i16::from_le_bytes([b[0], b[1]]) as f64 / 32767.,
            Self::I24 => i32::from_le_bytes([0, b[0], b[1], b[2]]) as f64 / 2147483647.,
            Self::I32 => i32::from_le_bytes(b[..4].try_into().unwrap()) as f64 / 2147483647.,
            Self::F32 => f32::from_le_bytes(b[..4].try_into().unwrap()) as f64,
            Self::F64 => f64::from_le_bytes(b[..8].try_into().unwrap()),
        }
    }
    fn put(self, b: &mut [u8], x: f64) {
        // CVTTSD2SI yields INT_MIN for an unrepresentable result.
        fn int(x: f64) -> i32 {
            if x >= 2147483648. || x.is_nan() {
                i32::MIN
            } else {
                x as i32
            }
        }
        match self {
            Self::I16 => b[..2].copy_from_slice(&(int(x * 32767.) as i16).to_le_bytes()),
            Self::I24 => b[..3].copy_from_slice(&int(x * 2147483647.).to_le_bytes()[1..]),
            Self::I32 => b[..4].copy_from_slice(&int(x * 2147483647.).to_le_bytes()),
            Self::F32 => b[..4].copy_from_slice(&(x as f32).to_le_bytes()),
            Self::F64 => b[..8].copy_from_slice(&x.to_le_bytes()),
        }
    }
}
#[derive(Clone, Copy)]
pub struct Channel {
    pub format: Format,
    pub stride: usize,
}
impl Channel {
    fn check(self, len: usize, frames: usize) -> Result<(), &'static str> {
        let w = self.format.width();
        if self.stride < w || (frames > 0 && (len < w || (frames - 1) > (len - w) / self.stride)) {
            return Err("Channel exceeds buffer");
        }
        Ok(())
    }
    pub fn decode(
        self,
        bytes: &[u8],
        dst: &mut [f64],
        level: i32,
        add: bool,
        meter: Option<&mut i64>,
    ) -> Result<(), &'static str> {
        self.check(bytes.len(), dst.len())?;
        let mut peak = Peak::new(meter);
        for (chunk, out) in bytes.chunks(self.stride).zip(dst) {
            let value = self.format.sample(chunk) * (level as f64 / 256.);
            peak.include(value);
            *out = if add { value + *out } else { value };
        }
        Ok(())
    }
    pub fn encode(
        self,
        src: &[f64],
        bytes: &mut [u8],
        level: i32,
        meter: Option<&mut i64>,
    ) -> Result<(), &'static str> {
        self.check(bytes.len(), src.len())?;
        let mut peak = Peak::new(meter);
        for (&input, chunk) in src.iter().zip(bytes.chunks_mut(self.stride)) {
            let value = input * (level as f64 / 256.);
            peak.include(value);
            self.format.put(chunk, value);
        }
        Ok(())
    }
}
pub(crate) struct Peak<'a> {
    out: Option<&'a mut i64>,
    peak: f64,
}
impl<'a> Peak<'a> {
    pub(crate) fn new(out: Option<&'a mut i64>) -> Self {
        let peak = out.as_deref().copied().unwrap_or_default() as f64 / 2147483647.;
        Self { out, peak }
    }
    pub(crate) fn include(&mut self, x: f64) {
        if self.peak < x {
            self.peak = x
        }
    }
}
impl Drop for Peak<'_> {
    fn drop(&mut self) {
        if let Some(out) = self.out.take() {
            let v = self.peak * 2147483647.;
            *out = if v >= 9223372036854775808. || v.is_nan() {
                i64::MIN
            } else {
                v as i64
            };
        }
    }
}
