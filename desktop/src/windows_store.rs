//! Machine-local WASAPI bindings. Opening a downloaded OAS/ALP cannot
//! nominate a microphone or speaker. Only this user's own saved selection at
//! the same path and revision can be reactivated.
use crate::{
    model::{WINDOWS_IN, WINDOWS_OUT},
    profiles, tool,
};
use asio_link_core::oas::Route;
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
const MAX_ROUTES: usize = 2 * SLOTS * 2 * 2 * 64;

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
    data.iter()
        .fold(0xcbf29ce484222325u64, |v, b| {
            (v ^ u64::from(*b)).wrapping_mul(0x100000001b3)
        })
        .to_le_bytes()
}

fn exclusive_mask(cfg: &Config) -> io::Result<u8> {
    let mut mask = 0;
    for (slot, &enabled) in cfg.exclusive_outputs.iter().enumerate() {
        if enabled {
            if cfg.outputs[slot].is_none() {
                return Err(invalid());
            }
            mask |= 1 << slot;
        }
    }
    Ok(mask)
}

/// Pin automatic startup to the selected IDs, directions, output modes and
/// routes. Keep existing shared-mode stamps valid across upgrades.
pub fn stamp(cfg: &Config) -> io::Result<Option<[u8; 8]>> {
    if cfg == &Config::default() {
        return Ok(None);
    }
    let mut identities = Vec::new();
    for port in cfg.inputs.iter().chain(&cfg.outputs) {
        match port {
            Some(p) => text(&mut identities, &p.id)?,
            None => identities.extend(0u16.to_le_bytes()),
        }
    }
    write_routes(&mut identities, cfg);
    let mask = exclusive_mask(cfg)?;
    if mask != 0 {
        identities.push(mask);
    }
    Ok(Some(revision(&identities)))
}

fn write_routes(dst: &mut Vec<u8>, cfg: &Config) {
    for r in &cfg.routes {
        dst.extend([r.group as u8, r.bank, r.row, r.column]);
        dst.extend((r.level as u16).to_le_bytes());
    }
}

fn text(dst: &mut Vec<u8>, value: &str) -> io::Result<()> {
    if value.is_empty() || value.len() > MAX_TEXT || value.contains('\0') {
        return Err(invalid());
    }
    dst.extend((value.len() as u16).to_le_bytes());
    dst.extend(value.as_bytes());
    Ok(())
}

fn read_text(src: &mut &[u8]) -> io::Result<String> {
    let len =
        u16::from_le_bytes(src.split_off(..2).ok_or_else(invalid)?.try_into().unwrap()) as usize;
    if !(1..=MAX_TEXT).contains(&len) {
        return Err(invalid());
    }
    let bytes = src.split_off(..len).ok_or_else(invalid)?;
    if bytes.contains(&0) {
        return Err(invalid());
    }
    Ok(std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .to_owned())
}

fn encode(profile: &[u8], cfg: &Config) -> io::Result<Vec<u8>> {
    let mask = exclusive_mask(cfg)?;
    let mut dst = if mask == 0 { MAGIC } else { MAGIC_EXCLUSIVE }.to_vec();
    dst.extend(revision(profile));
    if mask != 0 {
        dst.push(mask);
    }
    for port in cfg.inputs.iter().chain(&cfg.outputs) {
        let Some(p) = port else {
            dst.push(0);
            continue;
        };
        dst.push(p.channels as u8);
        dst.extend(p.rate.to_le_bytes());
        text(&mut dst, &p.id)?;
        text(&mut dst, &p.name)?;
    }
    write_routes(&mut dst, cfg);
    if decode(profile, &dst)? != *cfg {
        return Err(invalid());
    }
    Ok(dst)
}

fn decode(profile: &[u8], bytes: &[u8]) -> io::Result<Config> {
    let (version, mut src) = bytes.split_at_checked(MAGIC.len()).ok_or_else(invalid)?;
    if version != MAGIC && version != MAGIC_EXCLUSIVE {
        return Err(invalid());
    }
    if src.split_off(..8).ok_or_else(invalid)? != revision(profile) {
        return Ok(Config::default());
    }
    let mask = if version == MAGIC_EXCLUSIVE {
        let value = *src.split_off_first().ok_or_else(invalid)?;
        if value == 0 {
            return Err(invalid());
        }
        value
    } else {
        0
    };
    let mut cfg = Config::default();
    for ports in [&mut cfg.inputs, &mut cfg.outputs] {
        for slot in 0..SLOTS {
            let channels = usize::from(*src.split_off_first().ok_or_else(invalid)?);
            if channels == 0 {
                continue;
            }
            let rate =
                u32::from_le_bytes(src.split_off(..4).ok_or_else(invalid)?.try_into().unwrap());
            let id = read_text(&mut src)?;
            if channels > 2 || ports[..slot].iter().flatten().any(|e| e.id == id) {
                return Err(invalid());
            }
            ports[slot] = Some(Endpoint {
                id,
                name: read_text(&mut src)?,
                channels,
                rate,
            });
        }
    }
    cfg.exclusive_outputs = std::array::from_fn(|slot| mask & (1 << slot) != 0);
    if exclusive_mask(&cfg)? != mask {
        return Err(invalid());
    }
    let (routes, tail) = src.as_chunks::<6>();
    if !tail.is_empty() || routes.len() > MAX_ROUTES {
        return Err(invalid());
    }
    let mut previous = None;
    for &[g, bank, row, column, lo, hi] in routes {
        let group = u32::from(g);
        let ports = match group {
            WINDOWS_IN => &cfg.inputs,
            WINDOWS_OUT => &cfg.outputs,
            _ => return Err(invalid()),
        };
        let Some(Some(port)) = ports.get(usize::from(row / 2)) else {
            return Err(invalid());
        };
        let level = i32::from(u16::from_le_bytes([lo, hi]));
        let key = (group, bank, row, column);
        if previous.is_some_and(|p| p >= key)
            || usize::from(row % 2) >= port.channels
            || bank > 1
            || column >= 64
            || level > 256
        {
            return Err(invalid());
        }
        cfg.routes.push(Route {
            group,
            bank,
            row,
            column,
            level,
        });
        previous = Some(key);
    }
    Ok(cfg)
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = vec![];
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
        Some(b) => {
            fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
            profiles::replace(path, b)
        }
        None => match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
    }
}

pub fn save(path: &Path, profile: &[u8], cfg: &Config) -> io::Result<()> {
    let data = (cfg != &Config::default())
        .then(|| encode(profile, cfg))
        .transpose()?;
    publish(&location(path)?, data.as_deref())
}

// The caller holds the profile's writer lock. Stage the local selection
// first. A mismatched revision stays silent even after an interrupted save.
pub fn replace(path: &Path, old: &[u8], new: &[u8], cfg: &Config) -> io::Result<()> {
    let local = location(path)?;
    let previous = read(&local)?;
    save(path, new, cfg)?;
    if new != old {
        if let Err(e) = profiles::replace(path, new) {
            publish(&local, previous.as_deref())?;
            return Err(e);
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
        let mut cfg = decode(b"", LEGACY).unwrap();
        assert_eq!(cfg.exclusive_outputs, [false; SLOTS]);
        assert_eq!(encode(b"", &cfg).unwrap(), LEGACY);
        assert_eq!(
            stamp(&cfg).unwrap(),
            Some(0x3b5d38bb39c953f4u64.to_le_bytes())
        );
        cfg.exclusive_outputs[0] = true;
        let data = encode(b"", &cfg).unwrap();
        assert!(data.starts_with(MAGIC_EXCLUSIVE));
        assert_eq!(decode(b"", &data).unwrap(), cfg);
        assert_eq!(decode(b"changed", &data).unwrap(), Config::default());
        cfg.exclusive_outputs[0] = false;
        assert_eq!(encode(b"", &cfg).unwrap(), LEGACY);
    }

    #[test]
    fn windows_output_modes_round_trip_independently_for_every_slot() {
        let mut cfg = decode(b"", LEGACY).unwrap();
        let output = cfg.outputs[0].clone().unwrap();
        cfg.outputs = std::array::from_fn(|slot| {
            Some(Endpoint {
                id: format!("out-{slot}"),
                ..output.clone()
            })
        });
        let mut stamps = std::collections::BTreeSet::new();
        for mask in 0..(1 << SLOTS) {
            cfg.exclusive_outputs = std::array::from_fn(|slot| mask & (1 << slot) != 0);
            assert!(stamps.insert(stamp(&cfg).unwrap()));
            let data = encode(b"profile", &cfg).unwrap();
            assert_eq!(decode(b"profile", &data).unwrap(), cfg);
        }
    }

    #[test]
    fn windows_exclusive_mask_rejects_empty_unknown_and_unassigned_slots() {
        let mut cfg = decode(b"", LEGACY).unwrap();
        cfg.exclusive_outputs[0] = true;
        let mut data = encode(b"", &cfg).unwrap();
        let offset = MAGIC_EXCLUSIVE.len() + 8;
        assert!(decode(b"", &data[..offset]).is_err());
        for invalid in [0, 0x81, 3] {
            data[offset] = invalid;
            assert!(decode(b"", &data).is_err());
        }
        cfg.exclusive_outputs[1] = true;
        assert!(stamp(&cfg).is_err());
        assert!(encode(b"", &cfg).is_err());
    }
}
