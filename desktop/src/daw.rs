//! Primary ASIO session in either engine mode. All device/UI work stays off the DAW's callbacks.
use super::*;
use asio_link_core::oas::{Document, Route};
use asio_link_host::invite::{self, profile_key, Invite};
use std::{
    fs,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use windows::{core::GUID, Win32::System::Threading::*};
pub const TIMER: usize = 74;
const DAW_POLL_MS: u32 = 250;
// A DAW may release and reopen ASIO while its process remains alive.
const RELEASE_GRACE: Duration = Duration::from_secs(2);
mod profile;
mod setup;
mod startup;
#[cfg(test)]
mod tests;

pub(super) use profile::{restore, saved, saved_driver, Restoration};
use profile::{restore_selected, save, saved_snapshot};
use setup::launch_primary;
pub(super) use setup::{begin_setup, driver_half, first_choice, needs_setup};
pub(super) use startup::{poll_startup, waiting};
pub struct Session {
    pub pid: u32,
    owner: OwnedHandle,
    exe: PathBuf,
    dir: PathBuf,
    released: Option<Instant>,
    resume: bool,
    pending: Option<startup::PendingStartup>,
}

pub unsafe fn load(mixer: &mut App, pid: u32) -> windows::core::Result<bool> {
    let handle = OpenProcess(
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        false,
        pid,
    )?;
    let owner = OwnedHandle::from_raw_handle(handle.0);
    // Reserve the Win32 extended path limit, including the terminating NUL.
    let mut image_path = vec![0u16; 32_768];
    let mut path_len = image_path.len() as u32;
    QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        PWSTR(image_path.as_mut_ptr()),
        &mut path_len,
    )?;
    let exe = PathBuf::from(OsString::from_wide(&image_path[..path_len as usize]));
    let host_key = profile_key(&exe).map_err(|_| windows::core::Error::from(E_FAIL))?;
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(E_FAIL)?)
        .join("AsioLinkRust")
        .join("Hosts")
        .join(host_key);
    mixer.daw = Some(Session {
        pid,
        owner,
        exe,
        dir,
        released: None,
        resume: false,
        pending: None,
    });
    let auto_start = tool::load(mixer, false);
    profiles::startup(mixer, None, auto_start);
    Ok(restore_selected(mixer, saved_driver(mixer)))
}

// The primary mixer has already routed the input. Its invitation needs a
// unity diagonal so the client sees each host channel exactly once.
pub fn direct(width: usize) -> Document {
    let mut main = asio_link_core::oas::Profile::empty();
    for channel in 0..width as u8 {
        main.set(Route {
            group: DRIVER_IN,
            bank: 0,
            row: channel,
            column: channel,
            level: asio_link_core::oas::UNITY,
        })
        .unwrap();
    }
    Document {
        main,
        extra: Vec::new(),
    }
}

pub fn publish(mixer: &App, live: &mut live::Live, persist: bool) -> Result<(), String> {
    let Some(session) = &mixer.daw else {
        return Ok(());
    };
    let stream = live.stream();
    let key = stream
        .add_realtime_daw_with_retries(
            mixer.prefs.hz == 0,
            mixer.prefs.frames == 0,
            live::GRAPH_RETRIES,
            live::GRAPH_RETRY_INTERVAL,
        )
        .map_err(|error| asio_link_host::local_format!(FMT_ASIO_ERROR, e = error))?;
    let invite = Invite {
        key,
        rate: stream.rate(),
        frames: stream.frames() as u32,
        channels: stream.width() as u32,
        profile: direct(stream.width()),
    };
    let ticket = invite
        .publish_daw_with(&session.exe, session.pid, || {
            if persist && !live.awaiting_return {
                save(mixer, live.wdm)?;
            }
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    live.primary = Some(ticket);
    Ok(())
}

pub fn title() -> HSTRING {
    let mut caption = String::from(concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION")));
    app(|mixer| {
        if let Some(name) = mixer
            .daw
            .as_ref()
            .and_then(|session| session.exe.file_name())
        {
            caption.push_str(" - ");
            caption.push_str(&name.to_string_lossy());
        }
    });
    HSTRING::from(caption)
}

pub unsafe fn startup(
    window: HWND,
    auto_start: bool,
    started_at: Instant,
) -> windows::core::Result<()> {
    if SetTimer(Some(window), TIMER, DAW_POLL_MS, None) == 0 {
        return Err(windows::core::Error::from_thread());
    }
    startup::start(window, auto_start, started_at)
}

unsafe fn show_mixer(window: HWND, auto_start: bool) {
    // A DAW may release its ASIO device whenever another window takes focus.
    let mode = app(|mixer| {
        if auto_start && mixer.prefs.minimized {
            if tray::available(window) {
                SW_HIDE
            } else {
                SW_SHOWMINNOACTIVE
            }
        } else if !auto_start || mixer.prefs.focus {
            SW_SHOWNORMAL
        } else {
            SW_SHOWNOACTIVATE
        }
    });
    let _ = ShowWindow(window, mode);
    if !auto_start {
        needs_setup(window);
    }
}

pub unsafe fn resume(window: HWND, pid: usize) {
    let restart = app(|mixer| {
        let Some(session) = mixer.daw.as_mut() else {
            return false;
        };
        if !session.resume
            || session.pid as usize != pid
            || mixer.switching
            || mixer.live.is_some()
            || WaitForSingleObject(HANDLE(session.owner.as_raw_handle()), 0) != WAIT_TIMEOUT
        {
            return false;
        }
        session.resume = false;
        true
    });
    if restart {
        launch_primary(window);
    }
}

pub unsafe fn tick(window: HWND) {
    enum CloseReason {
        ProcessExited,
        DeviceReleased,
    }
    let close_reason = app(|mixer| {
        let session = mixer.daw.as_mut()?;
        if WaitForSingleObject(HANDLE(session.owner.as_raw_handle()), 0) == WAIT_OBJECT_0 {
            return Some(CloseReason::ProcessExited);
        }
        let state = mixer.live.as_ref().and_then(|live| {
            live.primary
                .as_ref()
                .and_then(|ticket| live.stream().peer_status(ticket.key))
        });
        if state == Some(live::DAW_RELEASED) {
            return (session.released.get_or_insert_with(Instant::now).elapsed() >= RELEASE_GRACE)
                .then_some(CloseReason::DeviceReleased);
        }
        session.released = None;
        None
    });
    let Some(reason) = close_reason else { return };
    let exited = matches!(reason, CloseReason::ProcessExited);
    let _ = KillTimer(Some(window), TIMER);
    // Let init return promptly even while a modal confirmation is open.
    needs_setup(window);
    if app(|mixer| mixer.live.is_some()) {
        live::stop(window)
    }
    if exited {
        app(|mixer| mixer.daw = None);
    }
    if app(|mixer| mixer.dirty()) {
        let _ = ShowWindow(window, SW_RESTORE);
    }
    if !close_window(window) && !exited {
        // Keep the unsaved document and process handle, not the hardware.
        app(|mixer| {
            if let Some(session) = mixer.daw.as_mut() {
                session.released = None;
                session.resume = true;
            }
        });
        setup::clear_request(window);
        let _ = SetTimer(Some(window), TIMER, DAW_POLL_MS, None);
    }
}
