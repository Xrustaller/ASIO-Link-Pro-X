//! Installer only. Windows can reuse the previous Speakers format after PnP
//! reports success. Check both sets of endpoints and repair only stale formats.
use super::*;
use asio_link_core::LegacyDeviceLayout;
use windows::Win32::{System::Variant::VT_BLOB, UI::Shell::PropertiesSystem::IPropertyStore};

fn slot(path: &str, instance: &str) -> Option<usize> {
    let path = path.to_ascii_lowercase();
    path.contains(instance).then(|| wave_index(&path)).flatten()
}

// MIX can advertise stereo even with eight-channel Speakers. Preserve an
// already matching eight-channel recording format in that case.
fn needs_repair(flow: EDataFlow, channels: u32, current: u32, oem: u32) -> Option<bool> {
    if oem != channels && !(flow == eCapture && oem == 2) {
        return None;
    }
    Some(current != oem && current != channels)
}

unsafe fn format(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<[u8; 40]> {
    let mut value = store.GetValue(key).ok()?;
    // Audio format properties are VT_BLOB, not VT_VECTOR | VT_UI1.
    // Copy the bounded payload before releasing the owning PROPVARIANT.
    let data = &value.Anonymous.Anonymous;
    let bytes = (data.vt == VT_BLOB)
        .then(|| data.Anonymous.blob)
        .and_then(|blob| {
            if blob.pBlobData.is_null() || !matches!(blob.cbSize, 18 | 40) {
                return None;
            }
            let mut bytes = [0u8; 40];
            std::ptr::copy_nonoverlapping(blob.pBlobData, bytes.as_mut_ptr(), blob.cbSize as usize);
            match (
                blob.cbSize,
                u16::from_le_bytes([bytes[0], bytes[1]]),
                bytes[16],
                bytes[17],
            ) {
                (18, 1 | 3, 0, 0) | (40, 0xfffe, 22, 0) => Some(bytes),
                _ => None,
            }
        });
    let _ = PropVariantClear(&mut value);
    bytes
}

unsafe fn ready(
    enumerator: &IMMDeviceEnumerator,
    instance: &str,
    layout: LegacyDeviceLayout,
) -> Option<bool> {
    let (count, channels) = layout.settings();
    let mut policy = None;
    let mut changed = false;
    for flow in [eRender, eCapture] {
        let devices = enumerator
            .EnumAudioEndpoints(
                flow,
                DEVICE_STATE(DEVICE_STATE_ACTIVE.0 | DEVICE_STATE_DISABLED.0),
            )
            .ok()?;
        let mut seen = 0u32;
        for i in 0..devices.GetCount().ok()? {
            let Ok(device) = devices.Item(i) else {
                continue;
            };
            let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
                continue;
            };
            let Some(index) = property(&store, &KS_PATH)
                .ok()
                .and_then(|path| slot(&path, instance))
            else {
                continue;
            };
            if seen & (1 << index) != 0 {
                return None;
            }
            seen |= 1 << index;
            if device.GetState().ok()? == DEVICE_STATE_DISABLED {
                continue;
            }
            let current = format(&store, &PKEY_AudioEngine_DeviceFormat)?;
            let oem = format(&store, &PKEY_AudioEngine_OEMFormat)?;
            let width = |b: &[u8; 40]| u16::from_le_bytes([b[2], b[3]]) as u32;
            if needs_repair(flow, channels, width(&current), width(&oem))? {
                let id = device.GetId().ok()?;
                let name = id.to_string();
                CoTaskMemFree(Some(id.0.cast()));
                if policy.is_none() {
                    policy = Some(PolicySession::open().ok()?);
                }
                policy
                    .as_ref()?
                    .format(&HSTRING::from(name.ok()?), &oem)
                    .ok()?;
                changed = true;
            }
        }
        if seen != (1 << count) - 1 {
            return None;
        }
    }
    Some(!changed)
}

/// Only call after explicit ASIOVADPRO installation or rollback in the setup helper.
pub fn verify_installed_layout(id: &str, layout: LegacyDeviceLayout) -> bool {
    let instance = format!(r"\{}#", id.to_ascii_lowercase().replace('\\', "#"));
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return false;
        }
        // Endpoint properties can lag behind a reinstall. Give Windows
        // 200 ms before each of the 40 checks, including the first.
        let verified = (0..40).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return false;
            };
            ready(&enumerator, &instance, layout) == Some(true)
        });
        CoUninitialize();
        verified
    }
}

#[test]
fn repair_only_stale_widths_after_layout_changes() {
    assert_eq!(needs_repair(eRender, 2, 8, 2), Some(true));
    assert_eq!(needs_repair(eRender, 8, 2, 8), Some(true));
    assert_eq!(needs_repair(eRender, 2, 2, 2), Some(false));
    assert_eq!(needs_repair(eRender, 2, 8, 8), None);
    assert_eq!(needs_repair(eCapture, 8, 2, 2), Some(false));
    assert_eq!(needs_repair(eCapture, 8, 8, 2), Some(false));
    assert_eq!(needs_repair(eCapture, 2, 8, 2), Some(true));
}

#[test]
fn match_only_the_installed_adapter() {
    let id = r"\root#media#0000#";
    assert_eq!(slot(r"{2}.\\?\ROOT#MEDIA#0000#{guid}\Wave16", id), Some(15));
    assert_eq!(slot(r"{2}.\\?\root#media#0001#{guid}\wave1", id), None);
    assert_eq!(slot(r"{2}.\\?\root#media#0000#{guid}\wave17", id), None);
}
