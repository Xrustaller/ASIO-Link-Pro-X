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
mod profile;
mod setup;
mod startup;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) use profile::Restoration;
pub(super) use profile::{restore, saved, saved_driver};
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
    pending: Option<startup::Pending>,
}
pub unsafe fn load(a: &mut App, pid: u32) -> windows::core::Result<bool> {
    let handle = OpenProcess(
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        false,
        pid,
    )?;
    let owner = OwnedHandle::from_raw_handle(handle.0);
    let mut name = vec![0u16; 32768];
    let mut len = name.len() as u32;
    QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        PWSTR(name.as_mut_ptr()),
        &mut len,
    )?;
    let exe = PathBuf::from(OsString::from_wide(&name[..len as usize]));
    let key = profile_key(&exe).map_err(|_| windows::core::Error::from(E_FAIL))?;
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(E_FAIL)?)
        .join("AsioLinkRust")
        .join("Hosts")
        .join(key);
    a.daw = Some(Session {
        pid,
        owner,
        exe,
        dir,
        released: None,
        resume: false,
        pending: None,
    });
    tool::load(a, false);
    profiles::startup(a, None, false);
    Ok(restore_selected(a, saved_driver(a)))
}
pub fn direct(width: usize) -> Document {
    let mut main = asio_link_core::oas::Profile::empty();
    for i in 0..width as u8 {
        main.set(Route {
            group: 1,
            bank: 0,
            row: i,
            column: i,
            level: 256,
        })
        .unwrap();
    }
    Document {
        main,
        extra: Vec::new(),
    }
}
pub fn attach(a: &App, l: &mut live::Live) -> Result<(), String> {
    publish(a, l, true)
}
pub fn publish(a: &App, l: &mut live::Live, persist: bool) -> Result<(), String> {
    let Some(d) = &a.daw else { return Ok(()) };
    let s = l.stream();
    let key = s
        .add_realtime_daw_with_retries(
            a.prefs.hz == 0,
            a.prefs.frames == 0,
            20,
            Duration::from_millis(2),
        )
        .map_err(|e| asio_link_host::local_format!(FMT_ASIO_ERROR, e = e))?;
    let invite = Invite {
        key,
        rate: s.rate(),
        frames: s.frames() as u32,
        channels: s.width() as u32,
        profile: direct(s.width()),
    };
    if persist && !l.awaiting_return {
        save(a, l.wdm).map_err(|e| e.to_string())?;
    }
    let ticket = invite
        .publish_daw(&d.exe, d.pid)
        .map_err(|e| e.to_string())?;
    l.primary = Some(ticket);
    Ok(())
}
pub fn title() -> HSTRING {
    let mut caption = String::from(concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION")));
    app(|a| {
        if let Some(name) = a.daw.as_ref().and_then(|d| d.exe.file_name()) {
            caption.push_str(" - ");
            caption.push_str(&name.to_string_lossy());
        }
    });
    HSTRING::from(caption)
}
pub unsafe fn startup(win: HWND, auto: bool, since: Instant) -> windows::core::Result<()> {
    if SetTimer(Some(win), TIMER, 250, None) == 0 {
        return Err(windows::core::Error::from_thread());
    }
    startup::start(win, auto, since)
}
unsafe fn show_mixer(win: HWND, auto: bool) {
    // A DAW may release its ASIO device whenever another window takes focus.
    let mode = app(|a| {
        if auto && a.prefs.minimized {
            if tray::available(win) {
                SW_HIDE
            } else {
                SW_SHOWMINNOACTIVE
            }
        } else if !auto || a.prefs.focus {
            SW_SHOWNORMAL
        } else {
            SW_SHOWNOACTIVATE
        }
    });
    let _ = ShowWindow(win, mode);
    if !auto {
        needs_setup(win);
    }
}
pub unsafe fn resume(win: HWND, pid: usize) {
    let restart = app(|a| {
        let Some(d) = a.daw.as_mut() else {
            return false;
        };
        if !d.resume
            || d.pid as usize != pid
            || a.switching
            || a.live.is_some()
            || WaitForSingleObject(HANDLE(d.owner.as_raw_handle()), 0) != WAIT_TIMEOUT
        {
            return false;
        }
        d.resume = false;
        true
    });
    if restart {
        launch_primary(win);
    }
}

pub unsafe fn tick(win: HWND) {
    let end = app(|a| {
        let d = a.daw.as_mut()?;
        if WaitForSingleObject(HANDLE(d.owner.as_raw_handle()), 0) == WAIT_OBJECT_0 {
            return Some(true);
        }
        let state = a.live.as_ref().and_then(|l| {
            l.primary
                .as_ref()
                .and_then(|t| l.stream().peer_status(t.key))
        });
        if state == Some(2) {
            return (d.released.get_or_insert_with(Instant::now).elapsed()
                >= Duration::from_secs(2))
            .then_some(false);
        }
        d.released = None;
        None
    });
    let Some(exited) = end else { return };
    let _ = KillTimer(Some(win), TIMER);
    // Let init return promptly even while a modal confirmation is open.
    needs_setup(win);
    if app(|a| a.live.is_some()) {
        live::stop(win)
    }
    if exited {
        app(|a| a.daw = None);
    }
    if app(|a| a.dirty()) {
        let _ = ShowWindow(win, SW_RESTORE);
    }
    if !close_window(win) && !exited {
        // Keep the unsaved document and process handle, not the hardware.
        app(|a| {
            if let Some(d) = a.daw.as_mut() {
                d.released = None;
                d.resume = true;
            }
        });
        setup::clear_request(win);
        let _ = SetTimer(Some(win), TIMER, 250, None);
    }
}
