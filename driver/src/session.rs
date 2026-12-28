//! Hosted ASIO session exports. Validate input sizes before forming FFI slices.
use super::*;
use asio_link_core::oas::Profile;

/// Caller guarantees readable memory for a non-null full-sized profile.
pub(super) unsafe fn read_profile(data: *const u8, len: usize) -> Option<Profile> {
    if data.is_null() || !Profile::supports_length(len) {
        return None;
    }
    Profile::parse(std::slice::from_raw_parts(data, len).to_vec()).ok()
}

unsafe fn publish_bridge(bridge: Bridge, out: *mut Ptr) -> i32 {
    let code = allocate_object(false, &CLSID_DRIVER, out);
    if code == 0 {
        (*(*out as This)).hosted = Some(bridge);
    }
    code
}

/// Developer entry point, no COM activation or registration.
/// # Safety
/// device must be a live x64 IASIO interface on the owner thread. Profile
/// points to a readable OAS block. Caller owns the returned COM reference
/// and must serialize lifecycle operations outside audio callbacks.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateHosted(
    device: Ptr,
    profile: *const u8,
    len: usize,
    channels: i32,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if device.is_null() || channels <= 0 {
        return INVALID;
    }
    let Some(profile) = read_profile(profile, len) else {
        return INVALID;
    };
    let Ok(bridge) = Bridge::new(device, profile, channels as usize) else {
        return INVALID;
    };
    publish_bridge(bridge, out)
}

/// Hosted stream with an injected synchronous packet transport.
/// # Safety
/// Same conditions as AsioLinkCreateHosted. send must remain callable until
/// final Release and must use the packet only for the duration of a call.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateWithTransport(
    device: Ptr,
    profile: *const u8,
    len: usize,
    channels: i32,
    devices: u32,
    send: Option<asio_link_host::Transfer>,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    let Some(send) = send else { return INVALID };
    let Some(layout) = packet_layout(devices) else {
        return INVALID;
    };
    let code = AsioLinkCreateHosted(device, profile, len, channels, out);
    if code == 0 {
        if let Some(bridge) = (*(*out as This)).hosted.as_mut() {
            bridge.transport(layout, send);
        }
    }
    code
}

fn packet_layout(devices: u32) -> Option<asio_link_core::LegacyDeviceLayout> {
    match devices {
        4 => Some(asio_link_core::LegacyDeviceLayout::FourEightChannel),
        16 => Some(asio_link_core::LegacyDeviceLayout::SixteenStereo),
        _ => None,
    }
}

/// Open an ALP session. A non-null device supplies an explicit test backend
/// in place of COM activation. This does not start the stream.
/// # Safety
/// Caller supplies readable session bytes, a writable result pointer and
/// either a valid IASIO device or a trusted session and initialized COM.
/// If supplied, send must follow AsioLinkCreateWithTransport requirements.
/// Serialize lifecycle operations just as for AsioLinkCreateHosted.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateSession(
    data: *const u8,
    len: usize,
    device: Ptr,
    devices: u32,
    send: Option<asio_link_host::Transfer>,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if data.is_null() || !asio_link_host::catalog::Preset::supports_length(len) {
        return INVALID;
    }
    let preset = match asio_link_host::catalog::Preset::parse(std::slice::from_raw_parts(data, len))
    {
        Ok(p) => p,
        Err(e) => return e,
    };
    let transport = match (devices, send) {
        (0, None) => None,
        (n, Some(send)) => match packet_layout(n) {
            Some(layout) => Some((layout, send)),
            None => return INVALID,
        },
        _ => return INVALID,
    };
    let mut bridge = if device.is_null() {
        match preset.activate() {
            Ok(b) => b,
            Err(e) => return e,
        }
    } else {
        match Bridge::new(device, preset.profile, preset.channels) {
            Ok(b) => b,
            Err(_) => return INVALID,
        }
    };
    if let Some((layout, send)) = transport {
        bridge.transport(layout, send)
    }
    publish_bridge(bridge, out)
}

/// Replace routing and group gains, preserving ASIO buffers and WDM transport.
/// # Safety
/// device must be a live IASIO object returned by this DLL. Supply readable
/// OAS bytes. Serialize with lifecycle calls and invoke outside callbacks.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkUpdateProfile(
    device: Ptr,
    data: *const u8,
    len: usize,
) -> i32 {
    if device.is_null() || data.is_null() || !Profile::supports_length(len) {
        return INVALID;
    }
    let Some(bridge) = (*device.cast::<ComObject>()).hosted.as_ref() else {
        return INVALID;
    };
    let Some(profile) = read_profile(data, len) else {
        return INVALID;
    };
    mapped(bridge.update_profile(profile))
}

/// Explicit native activation. This is the only export opening ASIOVADPRO.
/// # Safety
/// Same conditions as AsioLinkCreateSession. devices is writable. If another
/// process owns WDM, return a valid ASIO-only instance and zero devices.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateNativeSession(
    data: *const u8,
    len: usize,
    device: Ptr,
    devices: *mut u32,
    out: *mut Ptr,
) -> i32 {
    use asio_link_host::vad::Fault;
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if devices.is_null() {
        return E_POINTER.0;
    }
    *devices = 0;
    let code = AsioLinkCreateSession(data, len, device, 0, None, out);
    if code != 0 {
        return code;
    }
    let object = (*out).cast::<ComObject>();
    let Some(bridge) = (*object).hosted.as_mut() else {
        *out = null_mut();
        release(object);
        return INVALID;
    };
    let result = bridge.attach_vad();
    match result {
        Ok(layout) => {
            *devices = layout.settings().0;
            0
        }
        Err(Fault::Busy) => 0,
        Err(e) => {
            *out = null_mut();
            release(object);
            match e {
                Fault::System(hr) => hr,
                Fault::Version => {
                    windows::Win32::Foundation::ERROR_REVISION_MISMATCH
                        .to_hresult()
                        .0
                }
                _ => INVALID,
            }
        }
    }
}
