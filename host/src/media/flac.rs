//! FLAC STREAMINFO + fixed-size frames, independent 24-bit subframes.
use std::{
    fs::OpenOptions,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::Path,
};
// Marker (4), metadata header (4), block sizes (4) and frame sizes (6)
// precede the packed rate, channel count, bit depth and sample count.
const STREAMINFO_FORMAT_OFFSET: u64 = 18;
const SAMPLE_COUNT_BITS: u32 = 36;
const SAMPLE_BYTES: usize = 3;
const FRAME_OVERHEAD: usize = 32; // Header, subframe prefixes and trailing CRC.
const MAX_FRAME_NUMBER: u32 = 0x7fff_ffff; // Fixed-size blocks use 31-bit frame numbers.

pub(super) struct File {
    out: BufWriter<std::fs::File>,
    block_frames: usize,
    number: u32,
    format: u64,
    buf: Vec<u8>,
}

// FLAC uses MSB-first CRCs with a zero initial value. The header's CRC8
// occupies the high byte so both checksums share one update operation.
const HEADER_CRC: [u16; 256] = table(0x0700);
const FRAME_CRC: [u16; 256] = table(0x8005);

const fn table(polynomial: u16) -> [u16; 256] {
    let mut result = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut remainder = (index as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            remainder = if remainder & 0x8000 != 0 {
                (remainder << 1) ^ polynomial
            } else {
                remainder << 1
            };
            bit += 1;
        }
        result[index] = remainder;
        index += 1;
    }
    result
}

fn crc(data: &[u8], table: &[u16; 256]) -> u16 {
    data.iter().fold(0, |remainder, &byte| {
        (remainder << 8) ^ table[((remainder >> 8) as u8 ^ byte) as usize]
    })
}

// FLAC encodes fixed-block frame numbers like UTF-8. Leading ones give
// the byte count, then each continuation byte carries six bits.
fn write_frame_number(frame: &mut Vec<u8>, frame_number: u32) {
    let count = match frame_number {
        0..=127 => {
            frame.push(frame_number as u8);
            return;
        }
        128..=2047 => 2,
        2048..=65535 => 3,
        65536..=2097151 => 4,
        2097152..=67108863 => 5,
        _ => 6,
    };
    frame.push((0xffu8 << (8 - count)) | ((frame_number >> (6 * (count - 1))) as u8));
    for group in (0..count - 1).rev() {
        frame.push(128 | ((frame_number >> (6 * group)) as u8 & 63))
    }
}

impl File {
    pub fn create(
        path: &Path,
        channels: usize,
        rate: u32,
        block_frames: usize,
    ) -> io::Result<Self> {
        let mut out = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
        // Last metadata block (0x80), 34 bytes of STREAMINFO, equal min/max block sizes.
        out.write_all(b"fLaC\x80\0\0\x22")?;
        for _ in 0..2 {
            out.write_all(&(block_frames as u16).to_be_bytes())?
        }
        out.write_all(&[0; 6])?; // Unknown min/max encoded frame sizes.
                                 // 20 bits Hz, 3 bits channels−1, 5 bits depth−1 (24-bit), then 36 bits
                                 // of sample count. Leave it zero until the final frame has been written.
        let format =
            (rate as u64) << 44 | ((channels - 1) as u64) << 41 | 23u64 << SAMPLE_COUNT_BITS;
        out.write_all(&format.to_be_bytes())?;
        out.write_all(&[0; 16])?; // Zero digest indicates no MD5 was calculated.
        out.flush()?;
        Ok(Self {
            out,
            block_frames,
            number: 0,
            format,
            buf: Vec::with_capacity(channels * block_frames * SAMPLE_BYTES + FRAME_OVERHEAD),
        })
    }

    pub fn write(&mut self, block: &[f64]) -> io::Result<()> {
        if (self.number as u64 + 1) * self.block_frames as u64 >= 1u64 << SAMPLE_COUNT_BITS
            || self.number > MAX_FRAME_NUMBER
        {
            return Err(io::Error::other("FLAC length"));
        }
        let frame = &mut self.buf;
        frame.clear();
        // Sync, fixed blocking, explicit 16-bit block size minus one.
        // The channel count minus one occupies the high nibble.
        frame.extend([
            0xff,
            0xf8,
            0x70,
            ((block.len() / self.block_frames - 1) as u8) << 4,
        ]);
        write_frame_number(frame, self.number);
        frame.extend(((self.block_frames - 1) as u16).to_be_bytes());
        frame.push((crc(frame, &HEADER_CRC) >> 8) as u8);
        for lane in block.chunks_exact(self.block_frames) {
            let constant = lane.iter().all(|&sample| sample == lane[0]);
            // Subframe type occupies bits 1..6 (0 = constant, 1 = verbatim).
            frame.push(if constant { 0 } else { 2 });
            for &sample in &lane[..if constant { 1 } else { self.block_frames }] {
                // Retain the top 24 bits of the original signed 32-bit conversion.
                let pcm32 = (sample.clamp(-1., 1.) * i32::MAX as f64) as i32;
                frame.extend_from_slice(&pcm32.to_be_bytes()[..SAMPLE_BYTES]);
            }
        }
        frame.extend(crc(frame, &FRAME_CRC).to_be_bytes());
        self.out.write_all(frame)?;
        self.number += 1;
        Ok(())
    }

    pub fn finish(mut self, before_sync: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.out.seek(SeekFrom::Start(STREAMINFO_FORMAT_OFFSET))?;
        self.out.write_all(
            &(self.format | (self.number as u64 * self.block_frames as u64)).to_be_bytes(),
        )?;
        self.out.flush()?;
        before_sync()?;
        self.out.get_ref().sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::{crc, FRAME_CRC, HEADER_CRC};

    fn bitwise(data: &[u8], polynomial: u16) -> u16 {
        let mut remainder = 0u16;
        for &byte in data {
            remainder ^= (byte as u16) << 8;
            for _ in 0..8 {
                remainder = if remainder & 0x8000 != 0 {
                    (remainder << 1) ^ polynomial
                } else {
                    remainder << 1
                }
            }
        }
        remainder
    }

    #[test]
    fn checksums_match_bitwise_encoder() {
        let input: Vec<_> = (0..=255).cycle().take(6160).collect();
        for (polynomial, table) in [(0x0700, &HEADER_CRC), (0x8005, &FRAME_CRC)] {
            for length in (0..=256).chain([1552, 6160]) {
                assert_eq!(
                    crc(&input[..length], table),
                    bitwise(&input[..length], polynomial)
                );
            }
        }
    }

    #[test]
    #[ignore = "offline CRC timing only"]
    fn measure_crc() {
        for channels in [2, 8] {
            let input: Vec<_> = (0..=255).cycle().take(16 + 256 * 3 * channels).collect();
            for table in [false, true] {
                let mut times = [0; 9];
                for elapsed in &mut times {
                    let start = std::time::Instant::now();
                    for _ in 0..256 {
                        let data = std::hint::black_box(&input);
                        std::hint::black_box(if table {
                            crc(data, &FRAME_CRC)
                        } else {
                            bitwise(data, 0x8005)
                        });
                    }
                    *elapsed = start.elapsed().as_nanos() / 256;
                }
                times.sort_unstable();
                println!("FLAC CRC {channels}ch table={table} {} ns", times[4]);
            }
        }
    }

    #[test]
    fn frames() {
        let path = std::env::var_os("ASIO_FLAC_TEST").map(std::path::PathBuf::from);
        let tmp = path.clone().unwrap_or_else(|| {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        });
        let mut file = super::File::create(&tmp, 8, 48000, 256).unwrap();
        assert!(super::File::create(&tmp, 8, 48000, 256).is_err());
        let mut samples = [0.; 2048];
        samples[0] = 1.;
        samples[2047] = -1.;
        for _ in 0..131 {
            file.write(&samples).unwrap()
        }
        file.finish(|| Ok(())).unwrap();
        let data = std::fs::read(&tmp).unwrap();
        assert_eq!(&data[..4], b"fLaC");
        assert_eq!(
            u64::from_be_bytes(data[18..26].try_into().unwrap()) & 0xfffffffff,
            131 * 256
        );
        if path.is_none() {
            std::fs::remove_file(tmp).unwrap()
        }
    }
}
