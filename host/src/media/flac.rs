//! FLAC STREAMINFO + fixed-size frames, independent 24-bit subframes.
use std::{
    fs::OpenOptions,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::Path,
};
pub(super) struct File {
    out: BufWriter<std::fs::File>,
    f: usize,
    number: u32,
    format: u64,
    buf: Vec<u8>,
}
// FLAC uses MSB-first CRCs with a zero initial value. The header's CRC8
// occupies the high byte so both checksums share one update operation.
const HEADER_CRC: [u16; 256] = table(0x0700);
const FRAME_CRC: [u16; 256] = table(0x8005);

const fn table(poly: u16) -> [u16; 256] {
    let mut result = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut r = (index as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 0x8000 != 0 {
                (r << 1) ^ poly
            } else {
                r << 1
            };
            bit += 1;
        }
        result[index] = r;
        index += 1;
    }
    result
}
fn crc(data: &[u8], table: &[u16; 256]) -> u16 {
    data.iter().fold(0, |r, &byte| {
        (r << 8) ^ table[((r >> 8) as u8 ^ byte) as usize]
    })
}
fn number(b: &mut Vec<u8>, n: u32) {
    let count = match n {
        0..=127 => {
            b.push(n as u8);
            return;
        }
        128..=2047 => 2,
        2048..=65535 => 3,
        65536..=2097151 => 4,
        2097152..=67108863 => 5,
        _ => 6,
    };
    b.push((0xffu8 << (8 - count)) | ((n >> (6 * (count - 1))) as u8));
    for i in (0..count - 1).rev() {
        b.push(128 | ((n >> (6 * i)) as u8 & 63))
    }
}
impl File {
    pub fn create(path: &Path, n: usize, rate: u32, f: usize) -> io::Result<Self> {
        let mut out = BufWriter::new(OpenOptions::new().write(true).create_new(true).open(path)?);
        out.write_all(b"fLaC\x80\0\0\x22")?;
        for _ in 0..2 {
            out.write_all(&(f as u16).to_be_bytes())?
        }
        out.write_all(&[0; 6])?;
        let format = (rate as u64) << 44 | ((n - 1) as u64) << 41 | 23u64 << 36;
        out.write_all(&format.to_be_bytes())?;
        out.write_all(&[0; 16])?;
        out.flush()?;
        Ok(Self {
            out,
            f,
            number: 0,
            format,
            buf: Vec::with_capacity(n * f * 3 + 32),
        })
    }
    pub fn write(&mut self, block: &[f64]) -> io::Result<()> {
        if (self.number as u64 + 1) * self.f as u64 >= 1u64 << 36 || self.number > 0x7fffffff {
            return Err(io::Error::other("FLAC length"));
        }
        let b = &mut self.buf;
        b.clear();
        b.extend([0xff, 0xf8, 0x70, ((block.len() / self.f - 1) as u8) << 4]);
        number(b, self.number);
        b.extend(((self.f - 1) as u16).to_be_bytes());
        b.push((crc(b, &HEADER_CRC) >> 8) as u8);
        for lane in block.chunks_exact(self.f) {
            let constant = lane.iter().all(|&x| x == lane[0]);
            b.push(if constant { 0 } else { 2 });
            for &x in &lane[..if constant { 1 } else { self.f }] {
                let v = (x.clamp(-1., 1.) * 2147483647.) as i32;
                b.extend_from_slice(&v.to_be_bytes()[..3]);
            }
        }
        b.extend(crc(b, &FRAME_CRC).to_be_bytes());
        self.out.write_all(b)?;
        self.number += 1;
        Ok(())
    }
    pub fn finish(mut self, before_sync: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        self.out.seek(SeekFrom::Start(18))?;
        self.out
            .write_all(&(self.format | (self.number as u64 * self.f as u64)).to_be_bytes())?;
        self.out.flush()?;
        before_sync()?;
        self.out.get_ref().sync_all()
    }
}
#[cfg(test)]
mod tests {
    use super::{crc, FRAME_CRC, HEADER_CRC};

    fn bitwise(data: &[u8], poly: u16) -> u16 {
        let mut r = 0u16;
        for &byte in data {
            r ^= (byte as u16) << 8;
            for _ in 0..8 {
                r = if r & 0x8000 != 0 {
                    (r << 1) ^ poly
                } else {
                    r << 1
                }
            }
        }
        r
    }

    #[test]
    fn checksums_match_bitwise_encoder() {
        let input: Vec<_> = (0..=255).cycle().take(6160).collect();
        for (poly, table) in [(0x0700, &HEADER_CRC), (0x8005, &FRAME_CRC)] {
            for n in (0..=256).chain([1552, 6160]) {
                assert_eq!(crc(&input[..n], table), bitwise(&input[..n], poly));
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
                for t in &mut times {
                    let start = std::time::Instant::now();
                    for _ in 0..256 {
                        let data = std::hint::black_box(&input);
                        std::hint::black_box(if table {
                            crc(data, &FRAME_CRC)
                        } else {
                            bitwise(data, 0x8005)
                        });
                    }
                    *t = start.elapsed().as_nanos() / 256;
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
