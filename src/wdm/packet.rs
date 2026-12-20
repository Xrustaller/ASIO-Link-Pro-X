//! ASIOVADPRO 2.4.4.2 packet layout. No device handle is opened here.
//! 0x180028410, 0x1800285a0 and 0x1800286f0.
use crate::LegacyDeviceLayout;
pub(super) const FORMAT_BYTES: usize = 18;
pub const HEADER: usize = 0x54c;
pub const RESPONSE: usize = 0x3c4;
const STATUS: usize = 0x188;
// The SYS response reserves 16 status words even with the 4x8 layout.
// The following word belongs to the whole transfer, not to an endpoint.
const PACKET_ERROR: usize = STATUS + 16 * 4;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Read,
    Write,
}
pub struct Request<'a> {
    pub direction: Direction,
    pub frames: u32,
    pub rate: u32,
    pub timestamp: u64,
    pub flag: u32,
    pub mode: u32,
    pub strict: bool,
    pub offsets: &'a [i32],
}
pub struct Packet {
    bytes: Vec<u8>,
    pub(super) devices: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Missing,
    Deferred,
    Failed,
    Short,
    Reported(u32),
    Complete,
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
impl Packet {
    pub fn new(layout: LegacyDeviceLayout, payload: usize) -> Result<Self, &'static str> {
        let len = HEADER
            .checked_add(payload)
            .filter(|n| *n <= u32::MAX as usize)
            .ok_or("Transfer too large")?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| "Allocation failed")?;
        bytes.resize(len, 0);
        Ok(Self {
            bytes,
            devices: layout.settings().0 as usize,
        })
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn audio(&mut self) -> &mut [u8] {
        &mut self.bytes[HEADER..]
    }
    fn put(&mut self, offset: usize, v: u32) {
        self.bytes[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn status(&self, device: usize) -> Option<u32> {
        (device < self.devices).then(|| word(&self.bytes, STATUS + 4 * device))
    }
    pub fn changed(&self) -> bool {
        (0..self.devices).any(|i| word(&self.bytes, STATUS + 4 * (0xe1 + i)) == 1)
    }
    fn statuses(&mut self, value: u32) {
        for i in 0..self.devices {
            self.put(STATUS + i * 4, value)
        }
    }
    pub fn exchange(
        &mut self,
        req: Request<'_>,
        connected: bool,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        if req.offsets.len() != self.devices {
            return Err("Offset count mismatch");
        }
        for index in [0x11, 0x21, 0xc1, 0xd1, 0xe1] {
            self.bytes[STATUS + 4 * index..STATUS + 4 * (index + self.devices)].fill(0);
        }
        if !connected {
            self.bytes[STATUS..HEADER].fill(0);
            self.statuses(0x80000069);
            return Ok(Outcome::Missing);
        }
        let write = req.direction == Direction::Write;
        self.statuses(if write { 2 } else { 3 });
        self.put(0, req.frames);
        self.put(4, (self.bytes.len() - HEADER) as u32);
        self.put(8, if write { 1 } else { req.flag });
        self.put(12, req.mode);
        self.put(
            16,
            if write {
                1
            } else if req.mode != 0 {
                0
            } else {
                2
            },
        );
        self.bytes[20..28].copy_from_slice(&req.timestamp.to_le_bytes());
        self.put(28, req.rate);
        for (i, &off) in req.offsets.iter().enumerate() {
            self.put(32 + i * 4, off as u32)
        }
        self.put(0x60, req.strict as u32);
        self.put(0x184, 0);
        if !write && req.mode == 0 && req.flag != 0 {
            return Ok(Outcome::Deferred);
        }
        // The same buffer serves both directions. Never inherit a previous error.
        self.put(PACKET_ERROR, 0);
        let Some(len) = send(&mut self.bytes) else {
            self.statuses(0x80000064);
            return Ok(Outcome::Failed);
        };
        let err = word(&self.bytes, PACKET_ERROR);
        if err != 0 {
            self.statuses(0x80000066);
            return Ok(Outcome::Reported(err));
        }
        Ok(if len == RESPONSE {
            Outcome::Complete
        } else {
            Outcome::Short
        })
    }
}

// Device-specific audio areas follow the header in equal-sized slots.
// Each slot has room for 32-bit samples, even if Windows reports 16/24-bit PCM.
use crate::pcm::{Channel, Format};
fn short(b: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([b[offset], b[offset + 1]])
}
pub(super) struct DeviceFormat {
    pub(super) codec: Channel,
    pub(super) channels: usize,
}
impl Packet {
    pub(super) fn correction(&self, device: usize) -> i32 {
        word(&self.bytes, 0x1cc + 4 * device) as i32
    }

    fn mix_slot(device: usize) -> std::ops::Range<usize> {
        let start = 0x64 + device * FORMAT_BYTES;
        start..start + FORMAT_BYTES
    }

    pub(super) fn set_mix_format(&mut self, device: usize, format: &[u8; FORMAT_BYTES]) {
        self.bytes[Self::mix_slot(device)].copy_from_slice(format);
    }

    // The driver can substitute silence when a stream changes format during a block.
    pub(super) fn delivered_channels(
        &self,
        device: usize,
        expected: &[u8; FORMAT_BYTES],
        rate: u32,
    ) -> usize {
        if self.status(device) != Some(1) || self.bytes[Self::mix_slot(device)] != expected[..] {
            return 0;
        }
        DeviceFormat::parse(expected, rate, self.devices).map_or(0, |d| d.channels)
    }

    pub(super) fn speaker_mismatch(&self, i: usize, rate: u32) -> Option<u32> {
        match self.status(i)? {
            1 | 0x80000000 => mismatch(self.format_bytes(i, false)?, rate),
            _ => None,
        }
    }
    pub(super) fn format_bytes(&self, i: usize, write: bool) -> Option<&[u8]> {
        let (active, base) = if write {
            (0x4cc, 0x36c)
        } else {
            (0x48c, 0x24c)
        };
        if i >= self.devices || word(&self.bytes, active + 4 * i) == 0 {
            return None;
        }
        Some(&self.bytes[base + FORMAT_BYTES * i..base + FORMAT_BYTES * (i + 1)])
    }
}
pub(super) fn mismatch(b: &[u8], rate: u32) -> Option<u32> {
    let hz = DeviceFormat::rate(b);
    (hz != 0 && hz != rate).then_some(hz)
}
impl DeviceFormat {
    pub(super) fn rate(b: &[u8]) -> u32 {
        word(b, 4)
    }

    pub(super) fn parse(b: &[u8], rate: u32, devices: usize) -> Option<Self> {
        let channels = short(b, 2) as usize;
        let stride = short(b, 12) as usize;
        let format = match short(b, 14) {
            16 => Format::I16,
            24 => Format::I24,
            32 => Format::I32,
            _ => return None,
        };
        if channels == 0
            || channels > 32 / devices
            || Self::rate(b) != rate
            || stride != channels * format.width()
        {
            return None;
        }
        Some(DeviceFormat {
            codec: Channel { format, stride },
            channels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mismatch_only_on_active_speaker() {
        let mut p = Packet::new(LegacyDeviceLayout::SixteenStereo, 0).unwrap();
        let i = 15;
        p.put(0x24c + 18 * i + 4, 44100);
        p.put(STATUS + i * 4, 1);
        assert_eq!(p.speaker_mismatch(i, 48000), None);
        p.put(0x48c + i * 4, 1);
        assert_eq!(p.speaker_mismatch(i, 48000), Some(44100));
        assert_eq!(p.speaker_mismatch(i, 44100), None);
        p.put(STATUS + i * 4, 0x80000000);
        assert_eq!(p.speaker_mismatch(i, 48000), Some(44100));
        p.put(STATUS + i * 4, 5);
        assert_eq!(p.speaker_mismatch(i, 48000), None);
    }
    #[test]
    fn mix_delivery_requires_matching_format_and_active_status() {
        for layout in [
            LegacyDeviceLayout::SixteenStereo,
            LegacyDeviceLayout::FourEightChannel,
        ] {
            let mut p = Packet::new(layout, 0).unwrap();
            let device = p.devices - 1;
            let mut fmt = [0; FORMAT_BYTES];
            fmt[2] = 2;
            fmt[4..8].copy_from_slice(&48000u32.to_le_bytes());
            fmt[12] = 4;
            fmt[14] = 16;
            p.set_mix_format(device, &fmt);
            assert_eq!(p.delivered_channels(device, &fmt, 48000), 0);
            p.put(STATUS + device * 4, 1);
            assert_eq!(p.delivered_channels(device, &fmt, 48000), 2);
            assert_eq!(p.delivered_channels(device, &fmt, 44100), 0);
            fmt[17] = 1;
            assert_eq!(p.delivered_channels(device, &fmt, 48000), 0);
        }
    }
}
