//! Machine-local WASAPI bindings. Opening a downloaded OAS/ALP cannot
//! nominate a microphone or speaker. Only this user's own saved selection at
//! the same path and revision can be reactivated.
use crate::{
    model::{WINDOWS_IN, WINDOWS_OUT},
    profiles, tool,
};
use asio_link_core::oas::{Route, UNITY};
use asio_link_host::{
    invite::profile_key,
    wasapi::{Config, Endpoint, SLOTS},
};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"ALPXWAS\x01";
// Older versions must reject exclusive bindings instead of opening them shared.
const MAGIC_EXCLUSIVE: &[u8; 8] = b"ALPXWAS\x02";
const MAX_TEXT: usize = 4096;
const MAX_SIZE: u64 = 128 * 1024;
// Capture and playback each have stereo slots routed to two 64-channel banks.
const HOST_CHANNELS: u8 = 64;
const MAX_ROUTES: usize = 2 * SLOTS * 2 * 2 * HOST_CHANNELS as usize;
// Four one-byte coordinates followed by a little-endian 16-bit gain.
const ROUTE_BYTES: usize = 4 + size_of::<u16>();

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        asio_link_host::tr!(WINDOWS_BAD_SETTINGS),
    )
}

fn location(path: &Path) -> io::Result<PathBuf> {
    Ok(tool::file()?.with_file_name(format!("WindowsAudio-{}.bin", profile_key(path)?)))
}

// Detect edits by other profile tools without extending either file format.
fn revision(data: &[u8]) -> [u8; 8] {
    // FNV-1a is part of the persisted revision format.
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    data.iter()
        .fold(OFFSET_BASIS, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
        })
        .to_le_bytes()
}

fn exclusive_mask(config: &Config) -> io::Result<u8> {
    let mut mask = 0;
    for (slot, &enabled) in config.exclusive_outputs.iter().enumerate() {
        if enabled {
            if config.outputs[slot].is_none() {
                return Err(invalid());
            }
            mask |= 1 << slot;
        }
    }
    Ok(mask)
}

/// Pin automatic startup to the selected IDs, directions, output modes and
/// routes. Keep existing shared-mode stamps valid across upgrades.
pub fn stamp(config: &Config) -> io::Result<Option<[u8; 8]>> {
    if config == &Config::default() {
        return Ok(None);
    }
    let mut identities = Vec::new();
    for port in config.inputs.iter().chain(&config.outputs) {
        match port {
            Some(endpoint) => text(&mut identities, &endpoint.id)?,
            None => identities.extend(0u16.to_le_bytes()),
        }
    }
    write_routes(&mut identities, config);
    let mask = exclusive_mask(config)?;
    if mask != 0 {
        identities.push(mask);
    }
    Ok(Some(revision(&identities)))
}

fn write_routes(encoded: &mut Vec<u8>, config: &Config) {
    for route in &config.routes {
        encoded.extend([route.group as u8, route.bank, route.row, route.column]);
        encoded.extend((route.level as u16).to_le_bytes());
    }
}

fn text(encoded: &mut Vec<u8>, value: &str) -> io::Result<()> {
    if value.is_empty() || value.len() > MAX_TEXT || value.contains('\0') {
        return Err(invalid());
    }
    encoded.extend((value.len() as u16).to_le_bytes());
    encoded.extend(value.as_bytes());
    Ok(())
}

fn read_text(remaining: &mut &[u8]) -> io::Result<String> {
    let byte_len = u16::from_le_bytes(
        remaining
            .split_off(..size_of::<u16>())
            .ok_or_else(invalid)?
            .try_into()
            .unwrap(),
    ) as usize;
    if !(1..=MAX_TEXT).contains(&byte_len) {
        return Err(invalid());
    }
    let bytes = remaining.split_off(..byte_len).ok_or_else(invalid)?;
    if bytes.contains(&0) {
        return Err(invalid());
    }
    Ok(std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .to_owned())
}

fn encode(profile: &[u8], config: &Config) -> io::Result<Vec<u8>> {
    let mask = exclusive_mask(config)?;
    let mut encoded = if mask == 0 { MAGIC } else { MAGIC_EXCLUSIVE }.to_vec();
    encoded.extend(revision(profile));
    if mask != 0 {
        encoded.push(mask);
    }
    for port in config.inputs.iter().chain(&config.outputs) {
        let Some(endpoint) = port else {
            encoded.push(0);
            continue;
        };
        encoded.push(endpoint.channels as u8);
        encoded.extend(endpoint.rate.to_le_bytes());
        text(&mut encoded, &endpoint.id)?;
        text(&mut encoded, &endpoint.name)?;
    }
    write_routes(&mut encoded, config);
    if decode(profile, &encoded)? != *config {
        return Err(invalid());
    }
    Ok(encoded)
}

fn decode(profile: &[u8], bytes: &[u8]) -> io::Result<Config> {
    let (version, mut remaining) = bytes.split_at_checked(MAGIC.len()).ok_or_else(invalid)?;
    if version != MAGIC && version != MAGIC_EXCLUSIVE {
        return Err(invalid());
    }
    if remaining
        .split_off(..size_of::<u64>())
        .ok_or_else(invalid)?
        != revision(profile)
    {
        return Ok(Config::default());
    }
    let mask = if version == MAGIC_EXCLUSIVE {
        let value = *remaining.split_off_first().ok_or_else(invalid)?;
        if value == 0 {
            return Err(invalid());
        }
        value
    } else {
        0
    };
    let mut config = Config::default();
    for ports in [&mut config.inputs, &mut config.outputs] {
        for slot in 0..SLOTS {
            let channels = usize::from(*remaining.split_off_first().ok_or_else(invalid)?);
            if channels == 0 {
                continue;
            }
            let rate = u32::from_le_bytes(
                remaining
                    .split_off(..size_of::<u32>())
                    .ok_or_else(invalid)?
                    .try_into()
                    .unwrap(),
            );
            let id = read_text(&mut remaining)?;
            if channels > 2
                || ports[..slot]
                    .iter()
                    .flatten()
                    .any(|endpoint| endpoint.id == id)
            {
                return Err(invalid());
            }
            ports[slot] = Some(Endpoint {
                id,
                name: read_text(&mut remaining)?,
                channels,
                rate,
            });
        }
    }
    config.exclusive_outputs = std::array::from_fn(|slot| mask & (1 << slot) != 0);
    if exclusive_mask(&config)? != mask {
        return Err(invalid());
    }
    let (routes, tail) = remaining.as_chunks::<ROUTE_BYTES>();
    if !tail.is_empty() || routes.len() > MAX_ROUTES {
        return Err(invalid());
    }
    // Strict coordinate order rejects duplicate routes regardless of gain.
    let mut previous = None;
    for &[group_id, bank, row, column, low, high] in routes {
        let group = u32::from(group_id);
        let ports = match group {
            WINDOWS_IN => &config.inputs,
            WINDOWS_OUT => &config.outputs,
            _ => return Err(invalid()),
        };
        let Some(Some(port)) = ports.get(usize::from(row / 2)) else {
            return Err(invalid());
        };
        let level = i32::from(u16::from_le_bytes([low, high]));
        let key = (group, bank, row, column);
        if previous.is_some_and(|previous_key| previous_key >= key)
            || usize::from(row % 2) >= port.channels
            || bank > 1
            || column >= HOST_CHANNELS
            || level > UNITY
        {
            return Err(invalid());
        }
        config.routes.push(Route {
            group,
            bank,
            row,
            column,
            level,
        });
        previous = Some(key);
    }
    Ok(config)
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = vec![];
    // One extra byte distinguishes an oversized file from an exact fit.
    file.take(MAX_SIZE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SIZE {
        return Err(invalid());
    }
    Ok(Some(bytes))
}

pub fn load(path: &Path, profile: &[u8]) -> io::Result<Config> {
    match read(&location(path)?)? {
        Some(bytes) => decode(profile, &bytes),
        None => Ok(Config::default()),
    }
}

fn publish(path: &Path, bytes: Option<&[u8]>) -> io::Result<()> {
    match bytes {
        Some(contents) => {
            fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
            profiles::replace(path, contents)
        }
        None => match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    }
}

pub fn save(path: &Path, profile: &[u8], config: &Config) -> io::Result<()> {
    let data = (config != &Config::default())
        .then(|| encode(profile, config))
        .transpose()?;
    publish(&location(path)?, data.as_deref())
}

// The caller holds the profile's writer lock. Stage the local selection
// first. A mismatched revision stays silent even after an interrupted save.
pub fn replace(path: &Path, old: &[u8], new: &[u8], config: &Config) -> io::Result<()> {
    let local = location(path)?;
    let previous = read(&local)?;
    save(path, new, config)?;
    if new != old {
        if let Err(error) = profiles::replace(path, new) {
            publish(&local, previous.as_deref())?;
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // v1, empty profile, one 48 kHz stereo output (ID "x", name "y").
    const LEGACY: &[u8] = b"ALPXWAS\x01\x25\x23\x22\x84\xe4\x9c\xf2\xcb\
                            \0\0\0\0\x02\x80\xbb\0\0\x01\0x\x01\0y\0\0\0";

    #[test]
    fn windows_shared_output_preserves_v1_bytes_and_startup_stamp() {
        let mut config = decode(b"", LEGACY).unwrap();
        assert_eq!(config.exclusive_outputs, [false; SLOTS]);
        assert_eq!(encode(b"", &config).unwrap(), LEGACY);
        assert_eq!(
            stamp(&config).unwrap(),
            Some(0x3b5d38bb39c953f4u64.to_le_bytes())
        );
        config.exclusive_outputs[0] = true;
        let data = encode(b"", &config).unwrap();
        assert!(data.starts_with(MAGIC_EXCLUSIVE));
        assert_eq!(decode(b"", &data).unwrap(), config);
        assert_eq!(decode(b"changed", &data).unwrap(), Config::default());
        config.exclusive_outputs[0] = false;
        assert_eq!(encode(b"", &config).unwrap(), LEGACY);
    }

    #[test]
    fn windows_output_modes_round_trip_independently_for_every_slot() {
        let mut config = decode(b"", LEGACY).unwrap();
        let output = config.outputs[0].clone().unwrap();
        config.outputs = std::array::from_fn(|slot| {
            Some(Endpoint {
                id: format!("out-{slot}"),
                ..output.clone()
            })
        });
        let mut stamps = std::collections::BTreeSet::new();
        for mask in 0..(1 << SLOTS) {
            config.exclusive_outputs = std::array::from_fn(|slot| mask & (1 << slot) != 0);
            assert!(stamps.insert(stamp(&config).unwrap()));
            let data = encode(b"profile", &config).unwrap();
            assert_eq!(decode(b"profile", &data).unwrap(), config);
        }
    }

    #[test]
    fn windows_exclusive_mask_rejects_empty_unknown_and_unassigned_slots() {
        let mut config = decode(b"", LEGACY).unwrap();
        config.exclusive_outputs[0] = true;
        let mut data = encode(b"", &config).unwrap();
        let offset = MAGIC_EXCLUSIVE.len() + 8;
        assert!(decode(b"", &data[..offset]).is_err());
        for invalid in [0, 0x81, 3] {
            data[offset] = invalid;
            assert!(decode(b"", &data).is_err());
        }
        config.exclusive_outputs[1] = true;
        assert!(stamp(&config).is_err());
        assert!(encode(b"", &config).is_err());
    }
}
