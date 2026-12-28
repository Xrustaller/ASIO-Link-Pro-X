//! Explicit Rust multiclient API. The client's audio worker calls Process once
//! per switch. A timeout is not a switch and must not advance the ASIO half.
use super::*;
use asio_link_host::multi::{Key, Remote};

/// # Safety
/// device is a live hosted IASIO from this DLL, key is writable for 16 bytes.
/// Serialize with other control operations, after createBuffers.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkAddPeer(device: Ptr, timeout_ms: u32, key: *mut Key) -> i32 {
    if device.is_null() || key.is_null() {
        return E_POINTER.0;
    }
    let Some(bridge) = (*device.cast::<ComObject>()).hosted.as_ref() else {
        return INVALID;
    };
    mapped(bridge.add_peer(timeout_ms).map(|k| *key = k))
}

/// # Safety
/// Same device lifetime as AddPeer, with the original 16-byte key.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkRemovePeer(device: Ptr, key: *const Key) -> i32 {
    if device.is_null() || key.is_null() {
        return E_POINTER.0;
    }
    let Some(bridge) = (*device.cast::<ComObject>()).hosted.as_ref() else {
        return INVALID;
    };
    mapped(bridge.remove_peer(*key))
}

/// # Safety
/// key and OAS must be readable, out writable. On success the client owns
/// the returned opaque context until AsioLinkClosePeer.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkOpenPeer(
    key: *const Key,
    channels: u32,
    frames: u32,
    rate: f64,
    data: *const u8,
    len: usize,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if key.is_null() {
        return INVALID;
    }
    let Some(profile) = session::read_profile(data, len) else {
        return INVALID;
    };
    mapped(
        Remote::open(*key, channels as usize, frames as usize, rate, &profile).map(|r| {
            *out = Box::into_raw(Box::new(r)).cast();
            LIVE_OBJECTS.fetch_add(1, SeqCst);
        }),
    )
}

type Render = unsafe extern "system" fn(Ptr, u64, i32, i32, u64, *const f64, *mut f64, usize);
/// # Safety
/// One caller per context. The callback must not reenter, close the peer,
/// retain pointers, or write beyond the planar sample count.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkProcessPeer(
    context: Ptr,
    render: Option<Render>,
    user: Ptr,
) -> i32 {
    let Some(peer) = context.cast::<Remote>().as_mut() else {
        return E_POINTER.0;
    };
    let Some(render) = render else { return INVALID };
    // The raw render API has no asioMessage callback. Consume pending
    // notifications so they cannot keep the next block from being delivered.
    let _ = peer.take_notices();
    match peer.process(|block, input, output| {
        render(
            user,
            block.sequence,
            block.half,
            block.direct,
            block.timestamp,
            input.as_ptr(),
            output.as_mut_ptr(),
            input.len(),
        )
    }) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => mapped(Err(e)),
    }
}

/// # Safety
/// Pass an owned peer exactly once, after ProcessPeer returns.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkClosePeer(context: Ptr) -> i32 {
    if context.is_null() {
        return E_POINTER.0;
    }
    drop(Box::from_raw(context.cast::<Remote>()));
    LIVE_OBJECTS.fetch_sub(1, SeqCst);
    0
}
