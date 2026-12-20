//! Start the primary engine outside DllMain and audio callbacks.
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
unsafe fn restore(win: windows::Win32::Foundation::HWND) {
    let _ = ShowWindowAsync(win, SW_RESTORE);
    let _ = SetForegroundWindow(win);
}
pub(super) unsafe fn show() -> bool {
    let class = HSTRING::from(format!("AsioLinkProX-{}", std::process::id()));
    let Ok(w) = FindWindowW(&class, PCWSTR::null()) else {
        return false;
    };
    restore(w);
    true
}
static EMBEDDED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(super) fn running() -> bool {
    RUNNING.load(SeqCst)
}

unsafe fn start_embedded() -> Option<()> {
    if RUNNING.swap(true, SeqCst) {
        return Some(());
    }
    // The UI can outlive the last COM reference. Its window procedures and
    // detached workers must remain executable until the DAW exits.
    let mut module = HMODULE::default();
    if GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
        PCWSTR(start_embedded as *const () as *const u16),
        &mut module,
    )
    .is_err()
        || std::thread::Builder::new()
            .name("ASIO Link Pro X".into())
            .spawn(|| {
                struct Reset;
                impl Drop for Reset {
                    fn drop(&mut self) {
                        RUNNING.store(false, SeqCst);
                    }
                }
                let _guard = Reset;
                asio_desktop::embedded_session();
            })
            .is_err()
    {
        RUNNING.store(false, SeqCst);
        return None;
    }
    Some(())
}

unsafe fn wait_for_host() -> Option<Invite> {
    if let Ok(inv) = Invite::daw() {
        return Some(inv);
    }
    let class = HSTRING::from(format!("AsioLinkProX-{}", std::process::id()));
    let mut child = if let Ok(win) = FindWindowW(&class, PCWSTR::null()) {
        restore(win);
        if !GetPropW(win, windows::core::w!("AsioLinkProX.NeedsSetup"))
            .0
            .is_null()
        {
            return Invite::daw().ok();
        }
        // Keep the control panel side-effect free. Only IASIO::init asks
        // a retained window to publish another primary invitation.
        let _ = PostMessageW(
            Some(win),
            asio_link_host::invite::RESUME_DAW,
            windows::Win32::Foundation::WPARAM(std::process::id() as usize),
            windows::Win32::Foundation::LPARAM(0),
        );
        None
    } else if *EMBEDDED.get_or_init(asio_desktop::embedded_enabled) {
        start_embedded()?;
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
        } else if window.is_none() && !running() {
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
