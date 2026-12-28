//! Start the primary engine outside DllMain and audio callbacks.
use super::*;
use asio_link_host::invite::{self, Invite, SetupState};
use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{Foundation::HMODULE, System::LibraryLoader::*, UI::WindowsAndMessaging::*},
};

unsafe fn companion() -> Option<PathBuf> {
    let mut module = HMODULE::default();
    GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        PCWSTR(companion as *const () as *const u16),
        &mut module,
    )
    .ok()?;
    let mut path_buffer = vec![0u16; 32768];
    let len = GetModuleFileNameW(Some(module), &mut path_buffer) as usize;
    if len == 0 || len >= path_buffer.len() {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&path_buffer[..len]))
        .with_file_name("ASIO Link Pro X.exe");
    path.is_file().then_some(path)
}

unsafe fn restore(win: windows::Win32::Foundation::HWND) {
    let _ = ShowWindowAsync(win, SW_RESTORE);
    let _ = SetForegroundWindow(win);
}

pub(super) unsafe fn show() -> bool {
    let class = HSTRING::from(format!("AsioLinkProX-{}", std::process::id()));
    let Ok(window) = FindWindowW(&class, PCWSTR::null()) else {
        return false;
    };
    restore(window);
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

// All messages use integer values only, including across process boundaries.
unsafe fn setup_query(win: HWND, msg: u32, arg: isize) -> Option<usize> {
    let mut value = 0;
    let sent = SendMessageTimeoutW(
        win,
        msg,
        WPARAM(std::process::id() as usize),
        LPARAM(arg),
        SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
        1000, // Bound one synchronous UI request to one second.
        Some(&mut value),
    );
    (sent.0 != 0).then_some(value)
}

unsafe fn dialog_owner(owner: Ptr) -> Option<HWND> {
    let mut pid = 0;
    let parent = HWND(owner);
    (!owner.is_null()
        && GetWindowThreadProcessId(parent, Some(&mut pid)) != 0
        && pid == std::process::id())
    .then_some(parent)
}

enum Submission {
    Initial,
    Submitted,
    Legacy,
}

// Once BEGIN succeeds, the mixer and its settings are disabled until START or CANCEL.
unsafe fn submit_driver(win: HWND, owner: Ptr) -> Option<Submission> {
    let response = setup_query(win, invite::BEGIN_DAW_SETUP, invite::PICKING_ASIO as _);
    let wdm = match response.map(SetupState::from) {
        Some(SetupState::Choose { wdm }) => wdm,
        Some(_) => return None,
        None => {
            // A timed-out BEGIN may still reach the UI thread.
            let _ = PostMessageW(Some(win), invite::CANCEL_DAW_SETUP, WPARAM(0), LPARAM(0));
            return None;
        }
    };
    // Sample the acknowledgement before posting START. A legacy mixer leaves
    // the picker request set even while START is still waiting in its queue.
    let setup = if SetupState::read(win) == SetupState::Picking {
        Submission::Submitted
    } else {
        Submission::Legacy
    };
    let selected = setup_query(win, invite::DAW_DRIVER_HALF, 1)
        .zip(setup_query(win, invite::DAW_DRIVER_HALF, 0))
        .map(|(hi, lo)| windows::core::GUID::from_u128((hi as u128) << 64 | lo as u128));
    if let Some((id, wdm)) = asio_desktop::choose_driver(dialog_owner(owner), wdm, selected) {
        let guid = id.to_u128();
        let message = if wdm {
            invite::START_DAW_WDM
        } else {
            invite::START_DAW
        };
        if PostMessageW(
            Some(win),
            message,
            // Two pointer-sized message arguments carry the 128-bit driver ID on x64.
            WPARAM((guid >> 64) as usize),
            LPARAM(guid as isize),
        )
        .is_ok()
        {
            return Some(setup);
        }
    }
    if setup_query(win, invite::CANCEL_DAW_SETUP, 0).is_none() {
        let _ = PostMessageW(Some(win), invite::CANCEL_DAW_SETUP, WPARAM(0), LPARAM(0));
    }
    None
}

unsafe fn wait_for_host(owner: Ptr) -> Option<Invite> {
    if let Ok(inv) = Invite::daw() {
        return Some(inv);
    }
    let class = HSTRING::from(format!("AsioLinkProX-{}", std::process::id()));
    let mut child = if let Ok(win) = FindWindowW(&class, PCWSTR::null()) {
        // A saved session may still be opening hardware. Activating its window
        // during init can block the owner thread and steal focus from the DAW.
        if SetupState::read(win) != SetupState::Opening {
            restore(win);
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
        let companion_path = companion()?;
        Some(
            Command::new(&companion_path)
                .current_dir(companion_path.parent()?)
                .arg("--daw")
                .arg(std::process::id().to_string())
                .spawn()
                .ok()?,
        )
    };
    const HARDWARE_TIMEOUT: Duration = Duration::from_secs(3);
    // Bound the hardware wait separately from the interactive first-run dialog.
    let mut until = Instant::now() + HARDWARE_TIMEOUT;
    let mut setup = Submission::Initial;
    while Instant::now() < until {
        if let Ok(inv) = Invite::daw() {
            return Some(inv);
        }
        let window = FindWindowW(&class, PCWSTR::null()).ok();
        if let Some(win) = window {
            match (SetupState::read(win), &setup) {
                (SetupState::Choose { .. }, Submission::Initial) => {
                    setup = submit_driver(win, owner)?;
                    until = Instant::now() + HARDWARE_TIMEOUT;
                }
                (SetupState::Opening, _)
                | (SetupState::Picking, Submission::Submitted)
                | (SetupState::Choose { .. }, Submission::Legacy) => (),
                // A fresh picker request after acknowledgement means the
                // selection was rejected. Do not reopen it in the same init.
                _ => return Invite::daw().ok(),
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
    Invite::daw().ok()
}

pub(super) unsafe fn init(this: This, owner: Ptr) -> i32 {
    if (*this).peer.is_some() {
        return peer_asio::init(this, null_mut());
    }
    // The modal picker can dispatch another init on the same DAW thread.
    static INITIALIZING: Mutex<()> = Mutex::new(());
    let Ok(_guard) = INITIALIZING.try_lock() else {
        return 0;
    };
    let Some(inv) = wait_for_host(owner) else {
        (*this).setup_needed = true;
        return 0;
    };
    (*this).setup_needed = false;
    let bytes = inv.profile.into_bytes();
    let mut peer = null_mut();
    let result_code = peer_asio::AsioLinkCreateMultiClient(
        &inv.key,
        inv.channels,
        inv.frames,
        inv.rate,
        bytes.as_ptr(),
        bytes.len(),
        &mut peer,
    );
    if result_code != 0 {
        return 0;
    }
    // Keep the original COM identity and all references acquired before init.
    let peer = peer as This;
    (*this).peer = (*peer).peer.take();
    (*this).table = (*peer).table;
    release(peer);
    peer_asio::init(this, null_mut())
}
