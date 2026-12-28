//! ASIO little-endian input and interleaved WDM channels, x64 2.4.4.2.

use crate::oas::UNITY;

// The original mixer normalizes by the largest positive code. Packed 24-bit
// samples occupy the high three bytes of an i32 and use the same scale.
const PCM16_FULL_SCALE: f64 = i16::MAX as f64;
const PCM32_FULL_SCALE: f64 = i32::MAX as f64;
// These exact powers of two are the first positive values outside each signed range.
const I32_UPPER_BOUND: f64 = -(i32::MIN as f64);
const I64_UPPER_BOUND: f64 = -(i64::MIN as f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Format {
    /// ASIO sample type codes 24–27 use a 32-bit container with fewer valid bits.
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

    fn sample(self, bytes: &[u8]) -> f64 {
        match self {
            Self::I16 => i16::from_le_bytes([bytes[0], bytes[1]]) as f64 / PCM16_FULL_SCALE,
            Self::I24 => {
                i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) as f64 / PCM32_FULL_SCALE
            }
            Self::I32 => {
                i32::from_le_bytes(bytes[..4].try_into().unwrap()) as f64 / PCM32_FULL_SCALE
            }
            Self::F32 => f32::from_le_bytes(bytes[..4].try_into().unwrap()) as f64,
            Self::F64 => f64::from_le_bytes(bytes[..8].try_into().unwrap()),
        }
    }

    fn put(self, bytes: &mut [u8], sample: f64) {
        // CVTTSD2SI yields INT_MIN for an unrepresentable result.
        fn legacy_integer(sample: f64) -> i32 {
            if sample >= I32_UPPER_BOUND || sample.is_nan() {
                i32::MIN
            } else {
                sample as i32
            }
        }
        match self {
            Self::I16 => bytes[..2]
                .copy_from_slice(&(legacy_integer(sample * PCM16_FULL_SCALE) as i16).to_le_bytes()),
            Self::I24 => bytes[..3]
                .copy_from_slice(&legacy_integer(sample * PCM32_FULL_SCALE).to_le_bytes()[1..]),
            Self::I32 => {
                bytes[..4].copy_from_slice(&legacy_integer(sample * PCM32_FULL_SCALE).to_le_bytes())
            }
            Self::F32 => bytes[..4].copy_from_slice(&(sample as f32).to_le_bytes()),
            Self::F64 => bytes[..8].copy_from_slice(&sample.to_le_bytes()),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Channel {
    pub format: Format,
    /// Byte distance between consecutive samples of this channel.
    pub stride: usize,
}

impl Channel {
    fn check(self, buffer_bytes: usize, frames: usize) -> Result<(), &'static str> {
        // Only the last sample must fit, not the padding after it. Divide to avoid overflow.
        let sample_bytes = self.format.width();
        if self.stride < sample_bytes
            || (frames > 0
                && (buffer_bytes < sample_bytes
                    || (frames - 1) > (buffer_bytes - sample_bytes) / self.stride))
        {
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
        // Contiguous ASIO lanes, unity gain. Keep the contiguous
        // loop independent of the interleaved WDM path below.
        if self.stride == 4 && level == UNITY && !add && meter.is_none() {
            let (words, _) = bytes.as_chunks::<4>();
            match self.format {
                Format::F32 => {
                    for (x, &word) in dst.iter_mut().zip(words) {
                        *x = f32::from_le_bytes(word) as f64;
                    }
                    return Ok(());
                }
                Format::I32 => {
                    for (x, &word) in dst.iter_mut().zip(words) {
                        *x = i32::from_le_bytes(word) as f64 / PCM32_FULL_SCALE;
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        if level == UNITY
            && !add
            && meter.is_none()
            && self.stride.is_multiple_of(self.format.width())
        {
            match self.format {
                Format::I16 => return self.decode_pcm::<2>(bytes, dst),
                Format::I24 => return self.decode_pcm::<3>(bytes, dst),
                Format::I32 => return self.decode_pcm::<4>(bytes, dst),
                Format::F32 | Format::F64 => {}
            }
        }
        let mut peak = Peak::new(meter);
        for (chunk, out) in bytes.chunks(self.stride).zip(dst) {
            let value = self.format.sample(chunk) * (f64::from(level) / f64::from(UNITY));
            peak.include(value);
            *out = if add { value + *out } else { value };
        }
        Ok(())
    }

    fn check_stereo(self, bytes: usize, left: usize, right: usize) -> Result<(), &'static str> {
        if self.stride != 2 * self.format.width() || left != right || bytes / self.stride < left {
            return Err("Invalid stereo buffer");
        }
        Ok(())
    }

    /// Two packed PCM channels, unity gain. Read each stereo frame once.
    pub(crate) fn decode_stereo(
        self,
        bytes: &[u8],
        left: &mut [f64],
        right: &mut [f64],
    ) -> Result<(), &'static str> {
        self.check_stereo(bytes.len(), left.len(), right.len())?;
        match self.format {
            Format::I16 => self.decode_pairs::<2>(bytes, left, right),
            Format::I24 => self.decode_pairs::<3>(bytes, left, right),
            Format::I32 => self.decode_pairs::<4>(bytes, left, right),
            _ => return Err("Expected integer PCM"),
        }
        Ok(())
    }

    #[inline(always)]
    fn decode_pairs<const W: usize>(self, bytes: &[u8], left: &mut [f64], right: &mut [f64]) {
        let (words, _) = bytes.as_chunks::<W>();
        let (pairs, _) = words.as_chunks::<2>();
        for ([l, r], (a, b)) in pairs.iter().zip(left.iter_mut().zip(right)) {
            *a = self.format.sample(l);
            *b = self.format.sample(r);
        }
    }

    // The WDM stride is a whole number of PCM words. Choose the word width
    // once per channel and step over the other channels without touching them.
    // The last frame may end just after this channel's word.
    #[inline(always)]
    fn decode_pcm<const W: usize>(self, bytes: &[u8], dst: &mut [f64]) -> Result<(), &'static str> {
        debug_assert_eq!(W, self.format.width());
        let (words, _) = bytes.as_chunks::<W>();
        for (word, out) in words.iter().step_by(self.stride / W).zip(dst) {
            *out = self.format.sample(word);
        }
        Ok(())
    }

    #[inline(always)]
    fn encode_pcm<const W: usize>(self, src: &[f64], bytes: &mut [u8]) -> Result<(), &'static str> {
        debug_assert_eq!(W, self.format.width());
        let (words, _) = bytes.as_chunks_mut::<W>();
        for (word, &x) in words.iter_mut().step_by(self.stride / W).zip(src) {
            self.format.put(word, x);
        }
        Ok(())
    }

    /// Encode two packed integer PCM lanes together at unity gain.
    pub(crate) fn encode_stereo(
        self,
        left: &[f64],
        right: &[f64],
        bytes: &mut [u8],
    ) -> Result<(), &'static str> {
        self.check_stereo(bytes.len(), left.len(), right.len())?;
        match self.format {
            Format::I16 => self.encode_pairs::<2>(left, right, bytes),
            Format::I24 => self.encode_pairs::<3>(left, right, bytes),
            Format::I32 => self.encode_pairs::<4>(left, right, bytes),
            _ => return Err("Expected integer PCM"),
        }
        Ok(())
    }

    #[inline(always)]
    fn encode_pairs<const W: usize>(self, left: &[f64], right: &[f64], bytes: &mut [u8]) {
        let (words, _) = bytes.as_chunks_mut::<W>();
        let (pairs, _) = words.as_chunks_mut::<2>();
        for ([l, r], (&a, &b)) in pairs.iter_mut().zip(left.iter().zip(right)) {
            self.format.put(l, a);
            self.format.put(r, b);
        }
    }

    /// Limit the final physical output after all sends have been summed.
    /// Returns true if this lane exceeded full scale.
    pub fn encode_device(self, src: &[f64], bytes: &mut [u8]) -> Result<bool, &'static str> {
        self.check(bytes.len(), src.len())?;
        if self.stride == 4 && self.format == Format::F32 {
            let (words, _) = bytes.as_chunks_mut::<4>();
            return Ok(encode_device_f32(src, &mut words[..src.len()]));
        }
        let mut overload = false;
        for (&x, chunk) in src.iter().zip(bytes.chunks_mut(self.stride)) {
            let limited = limit(x);
            overload |= x != limited;
            self.format.put(chunk, limited);
        }
        Ok(overload)
    }

    pub fn encode(
        self,
        src: &[f64],
        bytes: &mut [u8],
        level: i32,
        meter: Option<&mut i64>,
    ) -> Result<(), &'static str> {
        self.check(bytes.len(), src.len())?;
        if level == UNITY && meter.is_none() && self.stride.is_multiple_of(self.format.width()) {
            match self.format {
                Format::I16 => return self.encode_pcm::<2>(src, bytes),
                Format::I24 => return self.encode_pcm::<3>(src, bytes),
                Format::I32 => return self.encode_pcm::<4>(src, bytes),
                Format::F32 | Format::F64 => {}
            }
        }
        let mut peak = Peak::new(meter);
        for (&input, chunk) in src.iter().zip(bytes.chunks_mut(self.stride)) {
            let value = input * (f64::from(level) / f64::from(UNITY));
            peak.include(value);
            self.format.put(chunk, value);
        }
        Ok(())
    }
}

/// Bound an output sample to full scale and replace NaN with silence.
#[inline]
pub fn limit(x: f64) -> f64 {
    if x.is_nan() {
        0.
    } else {
        x.clamp(-1., 1.)
    }
}

fn encode_device_f32(src: &[f64], words: &mut [[u8; 4]]) -> bool {
    let (blocks, tail) = src.as_chunks::<8>();
    let (output, rest) = words.as_chunks_mut::<8>();
    for (i, (block, out)) in blocks.iter().zip(output).enumerate() {
        // Check all lanes together before rounding to f32. NaN also fails <=.
        let in_range = block.iter().fold(true, |ok, x| ok & (x.abs() <= 1.));
        if !in_range {
            // Once overloaded, the remaining samples only need limiting.
            let start = i * block.len();
            for (&x, word) in src[start..].iter().zip(&mut words[start..]) {
                *word = (limit(x) as f32).to_le_bytes();
            }
            return true;
        }
        *out = block.map(|x| (x as f32).to_le_bytes());
    }
    let mut overload = false;
    for (&x, word) in tail.iter().zip(rest) {
        let limited = limit(x);
        overload |= x != limited;
        *word = (limited as f32).to_le_bytes();
    }
    overload
}

pub(crate) struct Peak<'a> {
    out: Option<&'a mut i64>,
    peak: f64,
}

impl<'a> Peak<'a> {
    pub(crate) fn new(out: Option<&'a mut i64>) -> Self {
        let peak = out.as_deref().copied().unwrap_or_default() as f64 / PCM32_FULL_SCALE;
        Self { out, peak }
    }

    pub(crate) fn include(&mut self, sample: f64) {
        if self.peak < sample {
            self.peak = sample
        }
    }
}

impl Drop for Peak<'_> {
    fn drop(&mut self) {
        if let Some(out) = self.out.take() {
            let scaled_peak = self.peak * PCM32_FULL_SCALE;
            *out = if scaled_peak >= I64_UPPER_BOUND || scaled_peak.is_nan() {
                i64::MIN
            } else {
                scaled_peak as i64
            };
        }
    }
}

#[test]
fn stereo_pcm_matches_both_separate_channels_and_rejects_short_frames() {
    for format in [Format::I16, Format::I24, Format::I32] {
        let sample_bytes = format.width();
        let codec = Channel {
            format,
            stride: 2 * sample_bytes,
        };
        for frames in [1, 7, 32, 63, 64, 255, 512, 2048] {
            let size = frames * codec.stride;
            let mut raw: Vec<u8> = (0..size + 8).map(|i| ((i * 43) ^ (i >> 5)) as u8).collect();
            raw[..sample_bytes].fill(0);
            raw[sample_bytes - 1] = 0x80;
            raw[sample_bytes..2 * sample_bytes].fill(0xff);
            raw[2 * sample_bytes - 1] = 0x7f;
            let mut left = vec![1.; frames];
            let mut right = vec![1.; frames];
            assert!(codec
                .decode_stereo(&raw[..size - 1], &mut left, &mut right)
                .is_err());
            assert!(codec
                .decode_stereo(&raw, &mut left, &mut right[..frames - 1])
                .is_err());
            assert!(left.iter().chain(&right).all(|&x| x == 1.));
            codec.decode_stereo(&raw, &mut left, &mut right).unwrap();
            for (offset, actual) in [(0, &left), (sample_bytes, &right)] {
                let mut expected = vec![0.; frames];
                codec
                    .decode(&raw[offset..size], &mut expected, 256, false, None)
                    .unwrap();
                assert!(expected
                    .iter()
                    .zip(actual)
                    .all(|(a, b)| a.to_bits() == b.to_bits()));
            }
        }
    }
}

#[test]
fn stereo_output_matches_two_channel_writes_and_leaves_padding_untouched() {
    let left = [-1., -0., 0.125, 1., 0.9375, f64::NAN, f64::INFINITY];
    let right = [1., -0.5, 0., -1., 0.002, 0.75, f64::NEG_INFINITY];
    for format in [Format::I16, Format::I24, Format::I32] {
        let sample_bytes = format.width();
        let codec = Channel {
            format,
            stride: 2 * sample_bytes,
        };
        let size = codec.stride * left.len();
        let mut expected = vec![0x5a; size + 11];
        let mut actual = expected.clone();
        assert!(codec
            .encode_stereo(&left, &right, &mut actual[..size - 1])
            .is_err());
        assert!(codec
            .encode_stereo(&left[..6], &right, &mut actual)
            .is_err());
        assert_eq!(actual, expected);
        codec.encode(&left, &mut expected, 256, None).unwrap();
        codec
            .encode(&right, &mut expected[sample_bytes..], 256, None)
            .unwrap();
        codec.encode_stereo(&left, &right, &mut actual).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn interleaved_pcm_matches_metered_conversion_and_preserves_neighbors() {
    let values = [
        -1.,
        -0.,
        0.,
        0.125,
        -0.5,
        1.,
        1.25,
        -2.,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1. / PCM16_FULL_SCALE,
        f64::from_bits(1),
    ];
    for format in [Format::I16, Format::I24, Format::I32] {
        let sample_bytes = format.width();
        for stride in [
            sample_bytes,
            2 * sample_bytes,
            3 * sample_bytes,
            8 * sample_bytes,
            2 * sample_bytes + 1,
        ] {
            let channel = Channel { format, stride };
            for frames in [0, 1, 7, 64, 127, 256, 511] {
                let src: Vec<_> = values.into_iter().cycle().take(frames).collect();
                let size = if frames == 0 {
                    0
                } else {
                    (frames - 1) * stride + sample_bytes
                };
                let mut expected = vec![0x5a; size + stride];
                let mut actual = expected.clone();
                // A meter forces the general conversion, even at unity gain.
                let mut peak = 0;
                channel
                    .encode(&src, &mut expected, 256, Some(&mut peak))
                    .unwrap();
                channel
                    .encode(&src, &mut actual[..size], 256, None)
                    .unwrap();
                assert_eq!(actual, expected);

                for (i, reference) in actual.iter_mut().enumerate() {
                    *reference = (i.wrapping_mul(37) ^ (i >> 3)) as u8;
                }
                let mut decoded = vec![1.; frames];
                let mut reference = decoded.clone();
                channel
                    .decode(&actual[..size], &mut decoded, 256, false, None)
                    .unwrap();
                channel
                    .decode(&actual, &mut reference, 256, false, Some(&mut peak))
                    .unwrap();
                assert!(decoded
                    .iter()
                    .zip(&reference)
                    .all(|(x, y)| x.to_bits() == y.to_bits()));
                if size > 0 {
                    let short = &mut actual[..size - 1];
                    assert!(channel.encode(&src, short, 256, None).is_err());
                    assert!(channel
                        .decode(short, &mut decoded, 256, false, None)
                        .is_err());
                }
            }
        }
    }
}

#[test]
fn contiguous_pcm_matches_strided_reference() {
    for format in [Format::F32, Format::I32] {
        let packed = Channel { format, stride: 4 };
        let spaced = Channel { format, stride: 8 };
        for frames in [0, 1, 7, 64, 255, 256, 511] {
            let values = [
                -0.,
                0.,
                -1.,
                1.,
                1.25,
                -2.,
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                1e-40,
                0.123456789,
            ];
            let src: Vec<_> = values.into_iter().cycle().take(frames).collect();
            let mut contiguous = vec![0x5a; 4 * frames + 3];
            let mut strided = vec![0x5a; 8 * frames + 3];
            assert_eq!(
                packed.encode_device(&src, &mut contiguous),
                spaced.encode_device(&src, &mut strided)
            );
            assert_eq!(&contiguous[4 * frames..], &[0x5a; 3]);
            for i in 0..frames {
                assert_eq!(contiguous[4 * i..4 * i + 4], strided[8 * i..8 * i + 4]);
                let bits = (i as u32).wrapping_mul(2654435761).to_le_bytes();
                contiguous[4 * i..4 * i + 4].copy_from_slice(&bits);
                strided[8 * i..8 * i + 4].copy_from_slice(&bits);
            }
            let mut left = vec![0.; frames];
            let mut right = vec![0.; frames];
            packed
                .decode(&contiguous, &mut left, 256, false, None)
                .unwrap();
            spaced
                .decode(&strided, &mut right, 256, false, None)
                .unwrap();
            assert!(left
                .iter()
                .zip(right)
                .all(|(x, y)| x.to_bits() == y.to_bits()));
        }
    }
}

#[test]
fn device_f32_detects_overload_before_rounding_and_limits_the_remaining_lane() {
    let codec = Channel {
        format: Format::F32,
        stride: 4,
    };
    let mut samples = [0.25; 27];
    let mut out = [0x5a; 4 * 28];
    for pos in 0..samples.len() {
        for (x, expected, overload) in [
            (1., 1_f32, false),
            (-1., -1., false),
            (-0., -0., false),
            (1_f64.next_up(), 1., true),
            (-1_f64.next_up(), -1., true),
            (f64::NAN, 0., true),
            (f64::INFINITY, 1., true),
            (f64::NEG_INFINITY, -1., true),
        ] {
            samples[pos] = x;
            assert_eq!(codec.encode_device(&samples, &mut out), Ok(overload));
            assert_eq!(out[pos * 4..pos * 4 + 4], expected.to_le_bytes());
            assert_eq!(out[4 * samples.len()..], [0x5a; 4]);
        }
        samples[pos] = 0.25;
    }

    samples[8] = 1.5;
    samples[17] = f64::NAN;
    samples[26] = -1.5;
    assert_eq!(codec.encode_device(&samples, &mut out), Ok(true));
    for (i, &x) in samples.iter().enumerate() {
        let expected = if x.is_nan() {
            0.
        } else {
            x.clamp(-1., 1.) as f32
        };
        assert_eq!(out[i * 4..i * 4 + 4], expected.to_le_bytes());
    }
}

#[test]
fn game_music_and_mic_keep_polarity_on_device_overload() {
    let peak = 0.75 + 0.5 + 0.25;
    for format in [
        Format::I16,
        Format::I24,
        Format::I32,
        Format::F32,
        Format::F64,
    ] {
        let codec = Channel {
            format,
            stride: format.width(),
        };
        let mut raw = [0; 48];
        let mut result = [0.; 6];
        assert!(codec
            .encode_device(&[peak, -peak, 0.25, -0.25, 0., f64::NAN], &mut raw)
            .unwrap());
        codec.decode(&raw, &mut result, 256, false, None).unwrap();
        for (x, y) in result.into_iter().zip([1., -1., 0.25, -0.25, 0., 0.]) {
            assert!((x - y).abs() < 0.00004, "{format:?} {x} != {y}");
        }
        assert!(!codec.encode_device(&[-1., 0., 1.], &mut raw).unwrap());
    }
}

#[test]
fn float_headroom_is_preserved_until_physical_output() {
    for format in [Format::F32, Format::F64] {
        for stride in [format.width(), format.width() + 4] {
            let codec = Channel { format, stride };
            let mut raw = [0; 24];
            let mut decoded = [0.; 2];
            let mix = [1.5, -1.5];
            codec.encode(&mix, &mut raw, 256, None).unwrap();
            codec.decode(&raw, &mut decoded, 256, false, None).unwrap();
            assert_eq!(decoded, mix);

            for samples in [mix, [f64::INFINITY, f64::NEG_INFINITY]] {
                assert!(codec.encode_device(&samples, &mut raw).unwrap());
                codec.decode(&raw, &mut decoded, 256, false, None).unwrap();
                assert_eq!(decoded, [1., -1.]);
            }
            assert!(codec.encode_device(&[f64::NAN, 0.5], &mut raw).unwrap());
            codec.decode(&raw, &mut decoded, 256, false, None).unwrap();
            assert_eq!(decoded, [0., 0.5]);
        }
    }
}
