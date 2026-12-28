//! ASIOVADPRO 2.4.4.2 packet layout. No device handle is opened here.
//! 0x180028410, 0x1800285a0 and 0x1800286f0.
use crate::{
    pcm::{Channel, Format},
    LegacyDeviceLayout,
};

// Byte offsets in the x64 ASIOVADPRO transfer buffer. All tables reserve
// sixteen entries even with the 4 × 8 layout. Each format is WAVEFORMATEX.
pub(super) const FORMAT_BYTES: usize = 18;
const WORD_BYTES: usize = size_of::<u32>();
const MAX_DEVICES: usize = 16;
const OFFSET_TABLE: usize = 0x20;
const STRICT_CLOCK: usize = 0x60;
const REQUEST_FORMATS: usize = 0x64;
const RESERVED_BEFORE_STATUS: usize = 0x184;
const STATUS: usize = 0x188;
const PACKET_ERROR: usize = STATUS + MAX_DEVICES * WORD_BYTES;
const CORRECTIONS: usize = 0x1cc;
const RESERVED_TABLE: usize = 0x20c;
const SPEAKER_FORMATS: usize = 0x24c;
const MIX_FORMATS: usize = 0x36c;
const SPEAKER_ACTIVE: usize = 0x48c;
const MIX_ACTIVE: usize = 0x4cc;
const FORMAT_CHANGED: usize = 0x50c;
pub const HEADER: usize = 0x54c;
// The completion count covers only the response region, starting at STATUS.
pub const RESPONSE: usize = HEADER - STATUS;

const NO_DEVICE: u32 = 0x8000_0069;
const TRANSFER_FAILED: u32 = 0x8000_0064;
const DRIVER_REPORTED_ERROR: u32 = 0x8000_0066;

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

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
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

    pub(super) fn clear(&mut self) {
        self.bytes.fill(0);
    }

    pub fn audio(&mut self) -> &mut [u8] {
        &mut self.bytes[HEADER..]
    }

    fn write_u32(&mut self, offset: usize, value: u32) {
        self.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub fn status(&self, device: usize) -> Option<u32> {
        (device < self.devices).then(|| read_u32(&self.bytes, STATUS + 4 * device))
    }

    pub fn changed(&self) -> bool {
        (0..self.devices).any(|i| read_u32(&self.bytes, FORMAT_CHANGED + WORD_BYTES * i) == 1)
    }

    fn fill_statuses(&mut self, value: u32) {
        for i in 0..self.devices {
            self.write_u32(STATUS + i * 4, value)
        }
    }

    pub fn exchange(
        &mut self,
        request: Request<'_>,
        connected: bool,
        send: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> Result<Outcome, &'static str> {
        if request.offsets.len() != self.devices {
            return Err("Offset count mismatch");
        }
        // A short reply can leave previous flags in the shared request buffer.
        for table in [
            CORRECTIONS,
            RESERVED_TABLE,
            SPEAKER_ACTIVE,
            MIX_ACTIVE,
            FORMAT_CHANGED,
        ] {
            self.bytes[table..table + self.devices * WORD_BYTES].fill(0);
        }
        if !connected {
            self.bytes[STATUS..HEADER].fill(0);
            self.fill_statuses(NO_DEVICE);
            return Ok(Outcome::Missing);
        }
        let write = request.direction == Direction::Write;
        // Seed the status array with the driver’s per-direction request codes.
        self.fill_statuses(if write { 2 } else { 3 });
        self.write_u32(0, request.frames);
        self.write_u32(4, (self.bytes.len() - HEADER) as u32);
        self.write_u32(8, if write { 1 } else { request.flag });
        self.write_u32(12, request.mode);
        // Offset 16 selects the operation: MIX write (1), streaming read (0)
        // or a read with mode zero (2). The timestamp follows at byte 20.
        self.write_u32(
            16,
            if write {
                1
            } else if request.mode != 0 {
                0
            } else {
                2
            },
        );
        self.bytes[20..28].copy_from_slice(&request.timestamp.to_le_bytes());
        self.write_u32(28, request.rate);
        for (i, &frame_offset) in request.offsets.iter().enumerate() {
            self.write_u32(OFFSET_TABLE + i * WORD_BYTES, frame_offset as u32)
        }
        self.write_u32(STRICT_CLOCK, request.strict as u32);
        self.write_u32(RESERVED_BEFORE_STATUS, 0);
        if !write && request.mode == 0 && request.flag != 0 {
            return Ok(Outcome::Deferred);
        }
        // The same buffer serves both directions. Never inherit a previous error.
        self.write_u32(PACKET_ERROR, 0);
        let Some(returned_bytes) = send(&mut self.bytes) else {
            self.fill_statuses(TRANSFER_FAILED);
            return Ok(Outcome::Failed);
        };
        let error_code = read_u32(&self.bytes, PACKET_ERROR);
        if error_code != 0 {
            self.fill_statuses(DRIVER_REPORTED_ERROR);
            return Ok(Outcome::Reported(error_code));
        }
        Ok(if returned_bytes == RESPONSE {
            Outcome::Complete
        } else {
            Outcome::Short
        })
    }
}

// Device-specific audio areas follow the header in equal-sized slots.
// Each slot has room for 32-bit samples, even if Windows reports 16/24-bit PCM.
fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

pub(super) struct DeviceFormat {
    pub(super) codec: Channel,
    pub(super) channels: usize,
}

impl Packet {
    pub(super) fn correction(&self, device: usize) -> i32 {
        read_u32(&self.bytes, CORRECTIONS + WORD_BYTES * device) as i32
    }

    fn mix_slot(device: usize) -> std::ops::Range<usize> {
        let start = REQUEST_FORMATS + device * FORMAT_BYTES;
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

    pub(super) fn speaker_mismatch(&self, device: usize, rate: u32) -> Option<u32> {
        match self.status(device)? {
            1 | 0x80000000 => mismatch(self.format_bytes(device, false)?, rate),
            _ => None,
        }
    }

    pub(super) fn format_bytes(&self, device: usize, write: bool) -> Option<&[u8]> {
        let (active, base) = if write {
            (MIX_ACTIVE, MIX_FORMATS)
        } else {
            (SPEAKER_ACTIVE, SPEAKER_FORMATS)
        };
        if device >= self.devices || read_u32(&self.bytes, active + 4 * device) == 0 {
            return None;
        }
        Some(&self.bytes[base + FORMAT_BYTES * device..base + FORMAT_BYTES * (device + 1)])
    }
}

pub(super) fn mismatch(bytes: &[u8], rate: u32) -> Option<u32> {
    let reported_rate = DeviceFormat::rate(bytes);
    (reported_rate != 0 && reported_rate != rate).then_some(reported_rate)
}

impl DeviceFormat {
    pub(super) fn rate(bytes: &[u8]) -> u32 {
        read_u32(bytes, 4)
    }

    pub(super) fn parse(bytes: &[u8], rate: u32, devices: usize) -> Option<Self> {
        // WAVEFORMATEX: channel count, bytes per frame and bits per sample.
        let channels = read_u16(bytes, 2) as usize;
        let stride = read_u16(bytes, 12) as usize;
        let format = match read_u16(bytes, 14) {
            16 => Format::I16,
            24 => Format::I24,
            32 => Format::I32,
            _ => return None,
        };
        if channels == 0
            || channels > 32 / devices
            || Self::rate(bytes) != rate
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
        let mut packet = Packet::new(LegacyDeviceLayout::SixteenStereo, 0).unwrap();
        let device = 15;
        packet.write_u32(0x24c + 18 * device + 4, 44100);
        packet.write_u32(STATUS + device * 4, 1);
        assert_eq!(packet.speaker_mismatch(device, 48000), None);
        packet.write_u32(0x48c + device * 4, 1);
        assert_eq!(packet.speaker_mismatch(device, 48000), Some(44100));
        assert_eq!(packet.speaker_mismatch(device, 44100), None);
        packet.write_u32(STATUS + device * 4, 0x80000000);
        assert_eq!(packet.speaker_mismatch(device, 48000), Some(44100));
        packet.write_u32(STATUS + device * 4, 5);
        assert_eq!(packet.speaker_mismatch(device, 48000), None);
    }

    #[test]
    fn mix_delivery_requires_matching_format_and_active_status() {
        for layout in [
            LegacyDeviceLayout::SixteenStereo,
            LegacyDeviceLayout::FourEightChannel,
        ] {
            let mut packet = Packet::new(layout, 0).unwrap();
            let device = packet.devices - 1;
            let mut format_bytes = [0; FORMAT_BYTES];
            format_bytes[2] = 2;
            format_bytes[4..8].copy_from_slice(&48000u32.to_le_bytes());
            format_bytes[12] = 4;
            format_bytes[14] = 16;
            packet.set_mix_format(device, &format_bytes);
            assert_eq!(packet.delivered_channels(device, &format_bytes, 48000), 0);
            packet.write_u32(STATUS + device * 4, 1);
            assert_eq!(packet.delivered_channels(device, &format_bytes, 48000), 2);
            assert_eq!(packet.delivered_channels(device, &format_bytes, 44100), 0);
            format_bytes[17] = 1;
            assert_eq!(packet.delivered_channels(device, &format_bytes, 48000), 0);
        }
    }
}
