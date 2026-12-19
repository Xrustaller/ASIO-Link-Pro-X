//! Read-only x64 ASIO discovery. Enumeration never instantiates a driver.
use super::{Bridge, Ptr};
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
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}
fn allowed(id: GUID) -> bool {
    id != GUID::zeroed()
        && id != GUID::from_u128(0x7a8e54f6_fd54_4464_91e0_e84b6b5fb0ac)
        && id != GUID::from_u128(0xf1442b0b_6489_449b_9f32_d26c52f0c491)
        && id != GUID::from_u128(0x67472d87_a356_4a76_9f4f_2397b0659d52)
}
pub fn drivers() -> windows::core::Result<Vec<Entry>> {
    let mut list = Vec::new();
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
        let key = Key(key);
        for index in 0.. {
            let mut name = [0u16; 257];
            let mut len = 256;
            let status = RegEnumKeyExW(
                key.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            status.ok()?;
            let mut value = [0u16; 64];
            let mut size = size_of_val(&value) as u32;
            if RegGetValueW(
                key.0,
                PCWSTR(name.as_ptr()),
                w!("CLSID"),
                RRF_RT_REG_SZ,
                None,
                Some(value.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .is_err()
            {
                continue;
            }
            let raw = String::from_utf16_lossy(
                &value[..value.iter().position(|&x| x == 0).unwrap_or(value.len())],
            );
            let raw = raw
                .strip_prefix('{')
                .and_then(|v| v.strip_suffix('}'))
                .unwrap_or(&raw);
            if let Ok(id) = GUID::try_from(raw) {
                if allowed(id) {
                    list.push(Entry {
                        name: String::from_utf16_lossy(&name[..len as usize]),
                        id,
                    });
                }
            }
        }
    }
    list.sort_by_key(|e| e.name.to_lowercase());
    Ok(list)
}

const INVALID: i32 = 0x80070057u32 as i32;
const MISSING: i32 = 0x80040154u32 as i32;
pub struct Preset {
    pub id: GUID,
    pub channels: usize,
    pub profile: Profile,
}
impl Preset {
    pub fn parse(bytes: &[u8]) -> Result<Self, i32> {
        if bytes.len() != 48 + 5 * 0x8128 || &bytes[..8] != b"ALPX64\x01\0" {
            return Err(INVALID);
        }
        let id = GUID::try_from(std::str::from_utf8(&bytes[8..44]).map_err(|_| INVALID)?)
            .map_err(|_| INVALID)?;
        let channels = u32::from_le_bytes(bytes[44..48].try_into().unwrap()) as usize;
        if !allowed(id) || !(1..=64).contains(&channels) {
            return Err(INVALID);
        }
        let profile = Profile::parse(bytes[48..].to_vec()).map_err(|_| INVALID)?;
        Ok(Self {
            id,
            channels,
            profile,
        })
    }
    fn resolve<T>(
        self,
        list: &[Entry],
        open: impl FnOnce(GUID, Profile, usize) -> Result<T, i32>,
    ) -> Result<T, i32> {
        if !allowed(self.id) || !list.iter().any(|e| e.id == self.id) {
            return Err(MISSING);
        }
        open(self.id, self.profile, self.channels)
    }
    /// # Safety
    /// Caller must initialize COM, trust the selected installed driver and
    /// keep the apartment alive until the resulting bridge is released.
    pub unsafe fn activate(self) -> Result<Bridge, i32> {
        let list = drivers().map_err(|e| e.code().0)?;
        self.resolve(&list, |id, profile, channels| {
            let mut device: Ptr = null_mut();
            // The original requests IASIO with the class ID as the interface ID.
            let hr = CoCreateInstance(&id, null_mut(), 1, &id, &mut device);
            if hr < 0 {
                return Err(hr);
            }
            if device.is_null() {
                return Err(MISSING);
            }
            let bridge = Bridge::new(device, profile, channels).map_err(|_| INVALID);
            call!(device, 2, u32);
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
        let mut b = b"ALPX64\x01\0aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_vec();
        b.extend(32u32.to_le_bytes());
        for i in 1..=5u32 {
            let mut block = vec![255; 0x8128];
            for (p, n) in block.chunks_exact_mut(4).zip([0x404a7fu32, 0x8128, i, 256]) {
                p.copy_from_slice(&n.to_le_bytes())
            }
            b.extend(block)
        }
        b
    }
    #[test]
    fn exact_selection_only() {
        let b = fixture();
        let p = Preset::parse(&b).unwrap();
        let id = p.id;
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
            p.resolve(&list[..1], |_, _, _| panic!()),
            Err::<(), _>(MISSING)
        );
        Preset::parse(&b)
            .unwrap()
            .resolve(&list, |selected, profile, count| {
                assert_eq!(selected, id);
                assert_eq!(profile.bytes(), &b[48..]);
                assert_eq!(count, 32);
                Ok(())
            })
            .unwrap();
    }
    #[test]
    fn reject_invalid_or_recursive() {
        for i in [0, 6, 8, 44, 48] {
            let mut b = fixture();
            b[i] = 255;
            assert!(Preset::parse(&b).is_err())
        }
        for id in [
            "67472D87-A356-4A76-9F4F-2397B0659D52",
            "f1442b0b-6489-449b-9f32-d26c52f0c491",
        ] {
            let mut b = fixture();
            b[8..44].copy_from_slice(id.as_bytes());
            assert!(Preset::parse(&b).is_err())
        }
    }
}
