//! Read-only x64 ASIO discovery. Enumeration never instantiates a driver.
use super::{asio_slot, Bridge, Ptr};
use asio_link_core::oas::Profile;
use std::ptr::null_mut;
use windows::{
    core::{w, GUID, PCWSTR, PWSTR},
    Win32::{Foundation::ERROR_NO_MORE_ITEMS, System::Registry::*},
};

pub struct Entry {
    pub name: String,
    pub id: GUID,
}

struct RegistryKey(HKEY);
impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

// Do not load a Link client as its own hardware driver.
const DESKTOP_CLIENT: GUID = GUID::from_u128(0x7a8e54f6_fd54_4464_91e0_e84b6b5fb0ac);
const ORIGINAL_ASIO_LINK: GUID = GUID::from_u128(0xf1442b0b_6489_449b_9f32_d26c52f0c491);
const DEVELOPMENT_DRIVER: GUID = GUID::from_u128(0x67472d87_a356_4a76_9f4f_2397b0659d52);

fn is_hardware_candidate(id: GUID) -> bool {
    id != GUID::zeroed()
        && id != DESKTOP_CLIENT
        && id != ORIGINAL_ASIO_LINK
        && id != DEVELOPMENT_DRIVER
}

pub fn drivers() -> windows::core::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\ASIO"),
            None,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
        .ok()?;
        let key = RegistryKey(key);
        for index in 0.. {
            // RegEnumKeyExW counts UTF-16 units. Keep a trailing zero for
            // RegGetValueW, which reads a null-terminated key name.
            const NAME_CAPACITY: u32 = 256;
            let mut name = [0u16; NAME_CAPACITY as usize + 1];
            let mut name_len = NAME_CAPACITY;
            let status = RegEnumKeyExW(
                key.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            );
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            status.ok()?;
            let mut clsid_buffer = [0u16; 64];
            let mut value_bytes = size_of_val(&clsid_buffer) as u32;
            if RegGetValueW(
                key.0,
                PCWSTR(name.as_ptr()),
                w!("CLSID"),
                RRF_RT_REG_SZ,
                None,
                Some(clsid_buffer.as_mut_ptr().cast()),
                Some(&mut value_bytes),
            )
            .is_err()
            {
                continue;
            }
            let clsid_text = String::from_utf16_lossy(
                &clsid_buffer[..clsid_buffer
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(clsid_buffer.len())],
            );
            let clsid_text = clsid_text
                .strip_prefix('{')
                .and_then(|v| v.strip_suffix('}'))
                .unwrap_or(&clsid_text);
            if let Ok(id) = GUID::try_from(clsid_text) {
                if is_hardware_candidate(id) {
                    entries.push(Entry {
                        name: String::from_utf16_lossy(&name[..name_len as usize]),
                        id,
                    });
                }
            }
        }
    }
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    Ok(entries)
}

const INVALID_PRESET: i32 = windows::Win32::Foundation::E_INVALIDARG.0;
const DRIVER_NOT_REGISTERED: i32 = windows::Win32::Foundation::REGDB_E_CLASSNOTREG.0;

// ALP x64 v1: signature, 36-byte text CLSID, little-endian channel count,
// then the complete OAS profile (including optional routing records).
const SIGNATURE: &[u8; 8] = b"ALPX64\x01\0";
const CHANNELS_OFFSET: usize = SIGNATURE.len() + 36;
const PROFILE_OFFSET: usize = CHANNELS_OFFSET + size_of::<u32>();
pub struct Preset {
    pub id: GUID,
    pub channels: usize,
    pub profile: Profile,
}

impl Preset {
    pub const SIZE: usize = PROFILE_OFFSET + asio_link_core::oas::PROFILE_SIZE;

    pub fn supports_length(len: usize) -> bool {
        Profile::supports_length(len.saturating_sub(PROFILE_OFFSET))
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, i32> {
        if !Self::supports_length(bytes.len()) || &bytes[..SIGNATURE.len()] != SIGNATURE {
            return Err(INVALID_PRESET);
        }
        let id = GUID::try_from(
            std::str::from_utf8(&bytes[SIGNATURE.len()..CHANNELS_OFFSET])
                .map_err(|_| INVALID_PRESET)?,
        )
        .map_err(|_| INVALID_PRESET)?;
        let channels =
            u32::from_le_bytes(bytes[CHANNELS_OFFSET..PROFILE_OFFSET].try_into().unwrap()) as usize;
        if !is_hardware_candidate(id) || !(1..=64).contains(&channels) {
            return Err(INVALID_PRESET);
        }
        let profile =
            Profile::parse(bytes[PROFILE_OFFSET..].to_vec()).map_err(|_| INVALID_PRESET)?;
        Ok(Self {
            id,
            channels,
            profile,
        })
    }

    fn resolve<T>(
        self,
        entries: &[Entry],
        open: impl FnOnce(GUID, Profile, usize) -> Result<T, i32>,
    ) -> Result<T, i32> {
        if !is_hardware_candidate(self.id) || !entries.iter().any(|entry| entry.id == self.id) {
            return Err(DRIVER_NOT_REGISTERED);
        }
        open(self.id, self.profile, self.channels)
    }

    /// # Safety
    /// Caller must initialize COM, trust the selected installed driver and
    /// keep the apartment alive until the resulting bridge is released.
    pub unsafe fn activate(self) -> Result<Bridge, i32> {
        let entries = drivers().map_err(|e| e.code().0)?;
        self.resolve(&entries, |id, profile, channels| {
            let mut device: Ptr = null_mut();
            // The original requests IASIO with the class ID as the interface ID.
            let status = CoCreateInstance(
                &id,
                null_mut(),
                windows::Win32::System::Com::CLSCTX_INPROC_SERVER.0,
                &id,
                &mut device,
            );
            if status < 0 {
                return Err(status);
            }
            if device.is_null() {
                return Err(DRIVER_NOT_REGISTERED);
            }
            let bridge = Bridge::new(device, profile, channels).map_err(|_| INVALID_PRESET);
            // Bridge::new retains its own reference. Release the activation
            // reference even when bridge construction failed.
            call!(device, asio_slot::RELEASE, u32);
            bridge
        })
    }
}

#[link(name = "ole32")]
extern "system" {
    fn CoCreateInstance(
        class: *const GUID,
        outer: Ptr,
        context: u32,
        iid: *const GUID,
        out: *mut Ptr,
    ) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Vec<u8> {
        let mut bytes = b"ALPX64\x01\0aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_vec();
        bytes.extend(32u32.to_le_bytes());
        bytes.extend(crate::tests::profile_fixture(0xff));
        bytes
    }

    #[test]
    fn exact_selection_only() {
        let bytes = fixture();
        let preset = Preset::parse(&bytes).unwrap();
        let id = preset.id;
        let list = [
            Entry {
                name: "Other".into(),
                id: GUID::from_u128(2),
            },
            Entry {
                name: "Mock".into(),
                id,
            },
        ];
        assert_eq!(
            preset.resolve(&list[..1], |_, _, _| panic!()),
            Err::<(), _>(DRIVER_NOT_REGISTERED)
        );
        Preset::parse(&bytes)
            .unwrap()
            .resolve(&list, |selected, profile, count| {
                assert_eq!(selected, id);
                assert_eq!(profile.bytes(), &bytes[PROFILE_OFFSET..]);
                assert_eq!(count, 32);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn reject_invalid_or_recursive() {
        for offset in [0, 6, 8, 44, 48] {
            let mut bytes = fixture();
            bytes[offset] = 255;
            assert!(Preset::parse(&bytes).is_err())
        }
        for id in [
            "67472D87-A356-4A76-9F4F-2397B0659D52",
            "f1442b0b-6489-449b-9f32-d26c52f0c491",
        ] {
            let mut bytes = fixture();
            bytes[SIGNATURE.len()..CHANNELS_OFFSET].copy_from_slice(id.as_bytes());
            assert!(Preset::parse(&bytes).is_err())
        }
    }
}
