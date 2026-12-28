//! OAS records from ASIO Link Pro 2.4.4.2. Edit the backing bytes in place
//! so unknown fields and inactive cells survive a round trip.
use crate::matrix::Matrix;

const MAIN_GROUPS: usize = 5;
const MAGIC: u32 = 0x404a7f;
// Four little-endian words precede the HOST IN and HOST OUT matrices.
const HEADER_BYTES: usize = 4 * size_of::<u32>();
/// Byte offset of the rack identifier in an OAS record.
pub const GROUP_ID: usize = 8;
/// Byte offset of the rack gain, in the same units as a route.
pub const GROUP_GAIN: usize = 12;
const SIDE: usize = 64;
const CELL_BYTES: usize = size_of::<i32>();
const BANK_BYTES: usize = SIDE * SIDE * CELL_BYTES;
/// First byte after the two routing matrices.
pub const METADATA: usize = HEADER_BYTES + 2 * BANK_BYTES;
/// Byte offset of the 16 stereo-pair delays in milliseconds.
pub const WDM_DELAYS: usize = 0x80a8;
/// Storage width of one little-endian delay value.
pub const DELAY_BYTES: usize = size_of::<f64>();

// Offsets within one OAS network record. The address is zero-padded and
// followed by two padding bytes before the aligned 32-bit format fields.
pub const NETWORK_SYNC: usize = METADATA + 1;
pub const NETWORK_ADDRESS: usize = METADATA + 2;
pub const NETWORK_ADDRESS_BYTES: usize = 128;
pub const NETWORK_BITS: usize = NETWORK_ADDRESS + NETWORK_ADDRESS_BYTES + 2;
pub const NETWORK_RATE: usize = NETWORK_BITS + size_of::<u32>();

// OAS stores a single network delay immediately before the WDM delay table.
pub const NETWORK_DELAY: usize = WDM_DELAYS - DELAY_BYTES;

/// An unused cell. Zero instead keeps a connected, muted route.
pub const DISCONNECTED: i32 = -1;
/// Gain code for 0 dB.
pub const UNITY: i32 = 256;

pub const RECORD_SIZE: usize = 0x8128;
pub const PROFILE_SIZE: usize = MAIN_GROUPS * RECORD_SIZE;
pub const MAX_DOCUMENT_SIZE: usize = 10 * RECORD_SIZE;
/// ASIO Link Pro X physical destinations. Banks 0 and 1 receive HOST IN and HOST OUT.
pub const DRIVER_OUT: u32 = 10;
const OUTPUT_VERSION: &[u8; 8] = b"ALPXOUT1";
// Both matrices use row-major order. The optional hardware record uses
// the same cell layout as the original five groups.
fn cell_offset(bank: u8, row: usize, column: usize) -> usize {
    HEADER_BYTES + usize::from(bank) * BANK_BYTES + (row * SIDE + column) * CELL_BYTES
}

fn initialize_record(record: &mut [u8], group: u32) {
    let header = [MAGIC, RECORD_SIZE as u32, group, UNITY as u32];
    for (field, value) in record[..HEADER_BYTES]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(header)
    {
        field.copy_from_slice(&value.to_le_bytes());
    }
    // Every byte of a signed -1 is 0xff.
    record[HEADER_BYTES..METADATA].fill(0xff);
}

fn bank_cells(block: &[u8], bank: u8) -> impl Iterator<Item = (u8, u8, i32)> + '_ {
    let start = cell_offset(bank, 0, 0);
    block[start..start + BANK_BYTES]
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            (
                (index / SIDE) as u8,
                (index % SIDE) as u8,
                word(cell) as i32,
            )
        })
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub group: u32,
    pub bank: u8,
    pub row: u8,
    pub column: u8,
    pub level: i32,
}

/// The original save loop (18003c599..18003c7bf) appends optional pairs.
/// With the looper flag, both extra slots can point to the last output
/// record. Never invent looper routes for these repeated group 5 blocks.
pub struct Document {
    pub main: Profile,
    pub extra: Vec<u8>,
}

impl Document {
    /// Check the exact file length before reading any untrusted OAS bytes.
    pub fn supports_length(len: usize) -> bool {
        len.is_multiple_of(RECORD_SIZE) && (PROFILE_SIZE..=MAX_DOCUMENT_SIZE).contains(&len)
    }

    pub fn parse(mut bytes: Vec<u8>) -> Result<Self, &'static str> {
        if !Self::supports_length(bytes.len()) {
            return Err("Invalid OAS length");
        }
        // The optional hardware record is always last on disk, after all
        // original racks. In memory it follows the five main records.
        let mut extra = bytes.split_off(PROFILE_SIZE);
        if !extra.len().is_multiple_of(2 * RECORD_SIZE) {
            bytes.extend(extra.drain(extra.len() - RECORD_SIZE..));
        }
        let main = Profile::parse(bytes)?;
        let mut ids = Vec::new();
        for record in extra.as_chunks::<RECORD_SIZE>().0 {
            if word(record) != MAGIC || word(&record[4..]) != RECORD_SIZE as u32 {
                return Err("Invalid OAS extension");
            }
            ids.push(word(&record[GROUP_ID..]));
        }
        if !matches!(
            ids.as_slice(),
            [] | [5, 5] | [6, 7] | [8, 9] | [6, 7, 8, 9] | [5, 5, 8, 9]
        ) {
            return Err("Unexpected OAS extension groups");
        }
        Ok(Self { main, extra })
    }

    pub fn has_looper(&self) -> bool {
        self.extra
            .as_chunks::<{ 2 * RECORD_SIZE }>()
            .0
            .iter()
            .any(|record| word(&record[GROUP_ID..]) == 6)
    }

    pub fn compose(main: &[u8], extra: &[u8]) -> Vec<u8> {
        let (original, outputs) = main.split_at(PROFILE_SIZE);
        [original, extra, outputs].concat()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        Self::compose(self.main.bytes(), &self.extra)
    }

    pub fn auxiliary(self, network: bool) -> Result<Profile, &'static str> {
        if self.extra.is_empty() {
            return Ok(self.main);
        }
        let id = if network { 8 } else { 6 };
        let pair = self
            .extra
            .as_chunks::<{ 2 * RECORD_SIZE }>()
            .0
            .iter()
            .find(|b| word(&b[GROUP_ID..]) == id)
            .ok_or("Missing auxiliary group pair")?;
        let mut profile_bytes = self.main.0;
        for block in profile_bytes.as_chunks_mut::<RECORD_SIZE>().0 {
            let group = word(&block[GROUP_ID..]);
            if matches!(group, 4 | 5) {
                // Reuse the main NETWORK pair (IDs 4/5) for either auxiliary rack.
                let start = (group - 4) as usize * RECORD_SIZE;
                block.copy_from_slice(&pair[start..start + RECORD_SIZE]);
                block[GROUP_ID..GROUP_GAIN].copy_from_slice(&group.to_le_bytes());
            }
        }
        Profile::parse(profile_bytes)
    }
}

#[derive(Clone)]
pub struct Profile(Vec<u8>);
impl Profile {
    pub fn supports_length(len: usize) -> bool {
        len == PROFILE_SIZE || len == PROFILE_SIZE + RECORD_SIZE
    }

    /// A new desktop patch has no connections. A missing output record,
    /// in contrast, means the original fixed 1:1 hardware connection.
    pub fn disconnected() -> Self {
        let mut profile = Self::empty();
        profile.append_outputs(false);
        profile
    }

    pub fn legacy_outputs(&self) -> bool {
        self.0.len() == PROFILE_SIZE
    }

    fn append_outputs(&mut self, identity: bool) {
        self.0.resize(PROFILE_SIZE + RECORD_SIZE, 0);
        let record = &mut self.0[PROFILE_SIZE..];
        initialize_record(record, DRIVER_OUT);
        record[METADATA..METADATA + OUTPUT_VERSION.len()].copy_from_slice(OUTPUT_VERSION);
        if identity {
            // Older profiles sent each HOST OUT straight to its matching hardware output.
            for channel in 0..SIDE {
                let start = cell_offset(1, channel, channel);
                record[start..start + CELL_BYTES].copy_from_slice(&UNITY.to_le_bytes());
            }
        }
    }

    fn ensure_outputs(&mut self) {
        if self.legacy_outputs() {
            self.append_outputs(true);
        }
    }

    /// New five-rack profile without routes. Preserve the desktop MIX and network defaults.
    pub fn empty() -> Self {
        let mut bytes = vec![0; PROFILE_SIZE];
        for (index, record) in bytes
            .as_chunks_mut::<RECORD_SIZE>()
            .0
            .iter_mut()
            .enumerate()
        {
            let group = index as u32 + 1; // OAS group IDs start at one.
            initialize_record(record, group);
            match group {
                3 => {
                    // The original MIX bank starts with 25 ms on every stereo pair.
                    for delay in record[WDM_DELAYS..].as_chunks_mut::<DELAY_BYTES>().0 {
                        delay.copy_from_slice(&25f64.to_le_bytes());
                    }
                }
                4 | 5 => {
                    const LOOPBACK: &[u8] = b"127.0.0.1";
                    record[NETWORK_ADDRESS..NETWORK_ADDRESS + LOOPBACK.len()]
                        .copy_from_slice(LOOPBACK);
                    record[NETWORK_BITS..NETWORK_RATE].copy_from_slice(&16u32.to_le_bytes());
                    record[NETWORK_RATE..NETWORK_RATE + size_of::<u32>()]
                        .copy_from_slice(&44_100u32.to_le_bytes());
                }
                _ => {}
            }
        }
        Self(bytes)
    }

    pub fn parse(bytes: Vec<u8>) -> Result<Self, &'static str> {
        if !Self::supports_length(bytes.len()) {
            return Err("Invalid main OAS length");
        }
        if let Some(record) = bytes
            .get(PROFILE_SIZE..)
            .filter(|record| !record.is_empty())
        {
            if word(record) != MAGIC
                || word(&record[4..]) != RECORD_SIZE as u32
                || word(&record[GROUP_ID..]) != DRIVER_OUT
                || &record[METADATA..METADATA + OUTPUT_VERSION.len()] != OUTPUT_VERSION
            {
                return Err("Invalid ASIO Link Pro X output record");
            }
        }
        let mut seen = [false; MAIN_GROUPS + 1];
        for block in bytes[..PROFILE_SIZE].as_chunks::<RECORD_SIZE>().0 {
            if word(block) != MAGIC || word(&block[4..]) != RECORD_SIZE as u32 {
                return Err("Unsupported OAS header");
            }
            let group = word(&block[GROUP_ID..]) as usize;
            if !(1..=MAIN_GROUPS).contains(&group) || seen[group] {
                return Err("Invalid or repeated OAS group");
            }
            seen[group] = true;
        }
        Ok(Self(bytes))
    }

    pub fn group(&self, id: u32) -> Option<&[u8; RECORD_SIZE]> {
        self.0
            .as_chunks::<RECORD_SIZE>()
            .0
            .iter()
            .find(|record| word(&record[GROUP_ID..]) == id)
    }

    pub fn group_level(&self, group: u32) -> Option<i32> {
        self.group(group)
            .map(|record| word(&record[GROUP_GAIN..]) as i32)
    }

    /// Only the final 16 f64 values of SPEAKERS and MIX may differ.
    /// A record reordering or a change to any unknown field falls back to a full update.
    pub fn matches_except_wdm_delays(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self
                .0
                .as_chunks::<RECORD_SIZE>()
                .0
                .iter()
                .zip(other.0.as_chunks::<RECORD_SIZE>().0)
                .all(|(current, candidate)| {
                    let end = match word(&current[GROUP_ID..]) {
                        2 | 3 => WDM_DELAYS,
                        _ => RECORD_SIZE,
                    };
                    current[..end] == candidate[..end]
                })
    }

    /// Copy the two delay tables by group ID. Both profiles have been validated
    /// but their records may be in different orders.
    pub fn copy_wdm_delays_from(&mut self, source: &Self) {
        for dst in self.0.as_chunks_mut::<RECORD_SIZE>().0 {
            let group = word(&dst[GROUP_ID..]);
            if matches!(group, 2 | 3) {
                let src = source.group(group).expect("validated WDM group");
                dst[WDM_DELAYS..].copy_from_slice(&src[WDM_DELAYS..]);
            }
        }
    }

    /// Edit one SPEAKERS or MIX delay without replacing the underlying document.
    /// Preserve the exact float representation, including values restored by Undo.
    pub fn set_wdm_delay(
        &mut self,
        group: u32,
        pair: usize,
        delay_ms: f64,
    ) -> Result<(), &'static str> {
        if !matches!(group, 2 | 3) || pair >= 16 {
            return Err("Invalid WDM delay slot");
        }
        let block = self
            .0
            .as_chunks_mut::<RECORD_SIZE>()
            .0
            .iter_mut()
            .find(|record| word(&record[GROUP_ID..]) == group)
            .ok_or("Unknown group")?;
        let start = WDM_DELAYS + pair * DELAY_BYTES;
        block[start..start + DELAY_BYTES].copy_from_slice(&delay_ms.to_le_bytes());
        Ok(())
    }

    /// WDM timing arrays start at offset 0x80a8 in each OAS group.
    pub fn wdm_offsets(&self, group: u32, sample_rate: u32) -> Option<[i32; 16]> {
        // SPEAKERS reads earlier frames, MIX schedules later frames. Convert
        // milliseconds to signed frame offsets by truncating toward zero.
        let divisor = match group {
            2 => -1000.,
            3 => 1000.,
            _ => return None,
        };
        let block = self.group(group)?;
        let mut offsets = [0; 16];
        for (i, offset) in offsets.iter_mut().enumerate() {
            let start = WDM_DELAYS + i * DELAY_BYTES;
            let delay_ms = f64::from_le_bytes(block[start..start + DELAY_BYTES].try_into().ok()?);
            let frames = (sample_rate as f64 * delay_ms / divisor).trunc();
            if !(i32::MIN as f64..=i32::MAX as f64).contains(&frames) {
                return None;
            }
            *offset = frames as i32;
        }
        Some(offsets)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn routes(&self) -> impl Iterator<Item = Route> + '_ {
        Self::block_routes(&self.0)
    }

    /// Iterate matrices in a sequence of OAS group records, including auxiliary racks.
    pub fn block_routes(bytes: &[u8]) -> impl Iterator<Item = Route> + '_ {
        bytes
            .as_chunks::<RECORD_SIZE>()
            .0
            .iter()
            .flat_map(|record| {
                let group = word(&record[GROUP_ID..]);
                (0..=1).flat_map(move |bank| {
                    bank_cells(record, bank).filter_map(move |(row, column, level)| {
                        (level >= 0).then_some(Route {
                            group,
                            bank,
                            row,
                            column,
                            level,
                        })
                    })
                })
            })
    }

    pub fn set(&mut self, route: Route) -> Result<(), &'static str> {
        if route.bank > 1
            || usize::from(route.row) >= SIDE
            || usize::from(route.column) >= SIDE
            || route.level < DISCONNECTED
        {
            return Err("Invalid route");
        }
        if route.group == DRIVER_OUT {
            self.ensure_outputs();
        }
        let record = self
            .0
            .as_chunks_mut::<RECORD_SIZE>()
            .0
            .iter_mut()
            .find(|record| word(&record[GROUP_ID..]) == route.group)
            .ok_or("Unknown group")?;
        let offset = cell_offset(
            route.bank,
            usize::from(route.row),
            usize::from(route.column),
        );
        record[offset..offset + CELL_BYTES].copy_from_slice(&route.level.to_le_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Vec<u8> {
        let mut data = vec![255; PROFILE_SIZE];
        for (i, record) in data.as_chunks_mut::<RECORD_SIZE>().0.iter_mut().enumerate() {
            record[..4].copy_from_slice(&MAGIC.to_le_bytes());
            record[4..8].copy_from_slice(&(RECORD_SIZE as u32).to_le_bytes());
            record[12..16].copy_from_slice(&256i32.to_le_bytes());
            record[8..12].copy_from_slice(&(i as u32 + 1).to_le_bytes());
        }
        data
    }

    #[test]
    fn wdm_delay_edit_is_local_and_respects_record_order() {
        let mut bytes = fixture();
        bytes.rotate_left(2 * RECORD_SIZE);
        let mut profile = Profile::parse(bytes.clone()).unwrap();
        let address = profile.bytes().as_ptr();
        for (group, index) in [(2, 4), (3, 0)] {
            for pair in 0..16 {
                let value = pair as f64 - 7.5;
                let begin = index * RECORD_SIZE + WDM_DELAYS + 8 * pair;
                bytes[begin..begin + 8].copy_from_slice(&value.to_le_bytes());
                profile.set_wdm_delay(group, pair, value).unwrap();
                assert_eq!(profile.bytes(), bytes);
                assert_eq!(profile.bytes().as_ptr(), address);
            }
        }
        assert!(profile.set_wdm_delay(2, 16, 0.).is_err());
        assert!(profile.set_wdm_delay(4, 0, 0.).is_err());
        assert_eq!(profile.bytes(), bytes);
        let mut other = Profile::parse(fixture()).unwrap();
        let address = other.bytes().as_ptr();
        other.copy_wdm_delays_from(&profile);
        assert_eq!(other.bytes().as_ptr(), address);
        bytes.rotate_right(2 * RECORD_SIZE);
        assert_eq!(other.bytes(), bytes);
    }

    #[test]
    fn integer_group_volume_and_shared_input() {
        let mut bytes = fixture();
        bytes[12..16].copy_from_slice(&129i32.to_le_bytes());
        let mut profile = Profile::parse(bytes).unwrap();
        profile
            .set(Route {
                group: 1,
                bank: 0,
                row: 0,
                column: 0,
                level: 129,
            })
            .unwrap();
        let mut out = [0.];
        Matrix::from_profile(&profile, 1, 0, false)
            .unwrap()
            .render(1, &[1.], &mut out)
            .unwrap();
        assert_eq!(out, [65. / 256.]);
        Matrix::shared_input(&profile, 1, 0)
            .unwrap()
            .render(1, &[1.], &mut out)
            .unwrap();
        assert_eq!(out, [129. / 256.]);
    }

    #[test]
    fn edits_last_cell_without_touching_metadata() {
        let bytes = fixture();
        let mut profile = Profile::parse(bytes.clone()).unwrap();
        let route = Route {
            group: 5,
            bank: 1,
            row: 63,
            column: 63,
            level: 256,
        };
        profile.set(route).unwrap();
        assert_eq!(profile.routes().collect::<Vec<_>>(), [route]);
        assert!(profile.set(Route { row: 64, ..route }).is_err());
        profile.set(Route { level: -1, ..route }).unwrap();
        assert_eq!(profile.bytes(), bytes);
    }

    #[test]
    fn new_profile_is_empty_and_independent_after_cloning() {
        let profile = Profile::empty();
        assert_eq!(profile.routes().count(), 0);
        assert_eq!(profile.wdm_offsets(2, 48000), Some([0; 16]));
        assert_eq!(profile.wdm_offsets(3, 48000), Some([1200; 16]));
        let mut copy = profile.clone();
        copy.set(Route {
            group: 1,
            bank: 0,
            row: 0,
            column: 0,
            level: 256,
        })
        .unwrap();
        assert_eq!(copy.routes().count(), 1);
        assert_eq!(profile.routes().count(), 0);
        assert_eq!(
            Document::parse(profile.bytes().to_vec())
                .unwrap()
                .into_bytes(),
            profile.bytes()
        );
    }

    #[test]
    fn malformed_files_rejected() {
        let mut data = fixture();
        data[RECORD_SIZE + 8] = 1;
        assert!(Profile::parse(data).is_err());
        assert!(Profile::parse(vec![0; RECORD_SIZE * 5]).is_err());
        assert!(Profile::parse(vec![0; RECORD_SIZE * 5 - 1]).is_err());
    }

    #[test]
    fn short_notification_after_idle() {
        let mut profile = Profile::parse(fixture()).unwrap();
        let route = Route {
            group: 2,
            bank: 0,
            row: 0,
            column: 1,
            level: 256,
        };
        profile.set(route).unwrap();
        profile
            .set(Route {
                row: 1,
                level: 128,
                ..route
            })
            .unwrap();
        let matrix = Matrix::from_profile(&profile, 2, 0, false).unwrap();
        let mut out = [0.; 960];
        let mut input = [0.; 960];
        for _ in 0..200 {
            matrix.render(480, &input, &mut out).unwrap();
        }
        input[0] = 0.5;
        input[480] = 0.25;
        matrix.render(480, &input, &mut out).unwrap();
        assert_eq!(out[480], 0.625);
        assert!(out[..480].iter().all(|v| *v == 0.));
        matrix.render(480, &[0.; 960], &mut out).unwrap();
        assert_eq!(out, [0.; 960]);
    }
}

impl Matrix {
    pub fn from_profile(
        profile: &Profile,
        group: u32,
        bank: u8,
        transpose: bool,
    ) -> Result<Self, &'static str> {
        Self::compile(profile, group, bank, transpose, true)
    }

    /// Multi shared input (0x180012100) uses the per-cell value directly.
    pub fn shared_input(profile: &Profile, group: u32, bank: u8) -> Result<Self, &'static str> {
        Self::compile(profile, group, bank, false, false)
    }

    fn compile(
        profile: &Profile,
        group: u32,
        bank: u8,
        transpose: bool,
        apply_master: bool,
    ) -> Result<Self, &'static str> {
        if (!(1..=MAIN_GROUPS as u32).contains(&group) && group != DRIVER_OUT) || bank > 1 {
            return Err("Invalid bank or group");
        }
        let block = profile.group(group).ok_or("Unknown group")?;
        let master = word(&block[GROUP_GAIN..]) as i32;
        // Only this bank is used by this matrix. Leave the other nine untouched.
        let connections = bank_cells(block, bank)
            .filter_map(|(row, column, level)| {
                if level <= 0 {
                    return None;
                }
                let (src, dst) = if transpose {
                    (column, row)
                } else {
                    (row, column)
                };
                // x64 imul and signed division toward zero before gain conversion.
                let level = if apply_master {
                    master.wrapping_mul(level) / UNITY
                } else {
                    level
                };
                Some((src as usize, dst as usize, level as f64 / f64::from(UNITY)))
            })
            .collect();
        Self::with_idle_gain(
            connections,
            if apply_master {
                master as f64 / f64::from(UNITY)
            } else {
                1.
            },
        )
    }
}

#[cfg(test)]
mod extended {
    use super::*;
    #[test]
    fn hardware_extension_is_optional_and_follows_original_records() {
        let legacy = Profile::empty();
        let mut mapped = legacy.clone();
        mapped
            .set(Route {
                group: DRIVER_OUT,
                bank: 1,
                row: 0,
                column: 0,
                level: -1,
            })
            .unwrap();
        assert!(!legacy.matches_except_wdm_delays(&mapped));
        assert!(!mapped.matches_except_wdm_delays(&legacy));
        assert_eq!(mapped.routes().count(), 63);
        assert!(mapped.routes().all(|r| r.group == DRIVER_OUT
            && r.bank == 1
            && r.row == r.column
            && r.row > 0
            && r.level == 256));
        let blank = Profile::disconnected();
        assert!(!blank.legacy_outputs());
        assert_eq!(blank.routes().count(), 0);
        for groups in [
            &[][..],
            &[5, 5],
            &[6, 7],
            &[8, 9],
            &[5, 5, 8, 9],
            &[6, 7, 8, 9],
        ] {
            let mut original = legacy.bytes().to_vec();
            for &id in groups {
                let mut record = legacy.group(5).unwrap().to_vec();
                record[8] = id;
                original.extend(record);
            }
            let doc = Document::parse(original.clone()).unwrap();
            assert!(doc.main.legacy_outputs());
            assert_eq!(doc.into_bytes(), original);
            for patch in [&blank, &mapped] {
                let mut bytes = Document::compose(patch.bytes(), &original[PROFILE_SIZE..]);
                assert!(bytes.starts_with(&original));
                let doc = Document::parse(bytes.clone()).unwrap();
                assert_eq!(doc.main.bytes(), patch.bytes());
                assert_eq!(doc.into_bytes(), bytes);
                bytes[original.len() + 0x8017] ^= 1;
                assert!(Document::parse(bytes).is_err());
            }
        }
    }

    #[test]
    fn optional_pairs() {
        let mut bytes = Vec::new();
        for g in [2u32, 3, 1, 4, 5, 6, 7, 8, 9] {
            let mut record = vec![255; RECORD_SIZE];
            for (dst, n) in record.as_chunks_mut::<4>().0.iter_mut().zip([
                MAGIC,
                RECORD_SIZE as u32,
                g,
                256 + g,
            ]) {
                dst.copy_from_slice(&n.to_le_bytes())
            }
            bytes.extend(record);
        }
        for (net, id) in [(true, 8), (false, 6)] {
            let file = Document::parse(bytes.clone()).unwrap();
            assert_eq!(file.extra, &bytes[PROFILE_SIZE..]);
            let profile = file.auxiliary(net).unwrap();
            assert_eq!(profile.group_level(4), Some(256 + id));
            assert_eq!(profile.group_level(5), Some(257 + id));
        }
        for i in [5, 6] {
            bytes.copy_within(4 * RECORD_SIZE..PROFILE_SIZE, i * RECORD_SIZE);
        }
        assert!(Document::parse(bytes.clone())
            .unwrap()
            .auxiliary(false)
            .is_err());
        assert!(Document::parse(bytes.clone())
            .unwrap()
            .auxiliary(true)
            .is_ok());
        bytes.pop();
        assert!(Document::parse(bytes).is_err());
    }
}
