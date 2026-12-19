//! Start only the installed sibling application, outside DllMain and audio callbacks.
use super::*;
use asio_link_host::invite::Invite;
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{Foundation::HMODULE, System::LibraryLoader::*, UI::WindowsAndMessaging::*},
};

unsafe fn companion() -> Option<PathBuf> {
    let mut m = HMODULE::default();
    GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        PCWSTR(companion as *const () as *const u16),
        &mut m,
    )
    .ok()?;
    let mut buf = vec![0u16; 32768];
    let len = GetModuleFileNameW(Some(m), &mut buf) as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let path =
        PathBuf::from(OsString::from_wide(&buf[..len])).with_file_name("ASIO Link Pro X.exe");
    path.is_file().then_some(path)
}
pub(super) unsafe fn show() -> bool {
    let class = HSTRING::from(format!("AsioLinkProX-{}", std::process::id()));
    let Ok(w) = FindWindowW(&class, PCWSTR::null()) else {
        return false;
    };
    let _ = ShowWindowAsync(w, SW_RESTORE);
    let _ = SetForegroundWindow(w);
    true
}
unsafe fn wait_for_host() -> Option<Invite> {
    if let Ok(inv) = Invite::daw() {
        return Some(inv);
    }
    let mut child = if show() {
        None
    } else {
        let exe = companion()?;
        Some(
            Command::new(&exe)
                .current_dir(exe.parent()?)
                .arg("--daw")
                .arg(std::process::id().to_string())
                .spawn()
                .ok()?,
        )
    };
    // init often runs on the DAW's UI thread. Only wait for automatic
    // startup, without pumping the host's messages or re-entering its ASIO calls.
    let class = HSTRING::from(format!("AsioLinkProX-{}", std::process::id()));
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if let Ok(inv) = Invite::daw() {
            return Some(inv);
        }
        let window = FindWindowW(&class, PCWSTR::null()).ok();
        if let Some(win) = window {
            if !GetPropW(win, windows::core::w!("AsioLinkProX.NeedsSetup"))
                .0
                .is_null()
            {
                return Invite::daw().ok();
            }
        }
        if let Some(proc) = &mut child {
            if proc.try_wait().ok()?.is_some() {
                break;
            }
        } else if window.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}
pub(super) unsafe fn init(p: This) -> i32 {
    if (*p).peer.is_some() {
        return peer_asio::init(p, null_mut());
    }
    let Some(inv) = wait_for_host() else {
        (*p).setup_needed = true;
        return 0;
    };
    (*p).setup_needed = false;
    let bytes = inv.profile.into_bytes();
    let mut peer = null_mut();
    let rc = peer_asio::AsioLinkCreateMultiClient(
        &inv.key,
        inv.channels,
        inv.frames,
        inv.rate,
        bytes.as_ptr(),
        bytes.len(),
        &mut peer,
    );
    if rc != 0 {
        return 0;
    }
    // Keep the original COM identity and all references acquired before init.
    let peer = peer as This;
    (*p).peer = (*peer).peer.take();
    (*p).table = (*peer).table;
    release(peer);
    peer_asio::init(p, null_mut())
}
