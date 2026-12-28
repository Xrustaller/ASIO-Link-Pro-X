//! One notification icon per routing window, including independent DAW instances.
use super::*;
use std::cell::Cell;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
const TRAY_CALLBACK: u32 = WM_USER + 1;
// Retry while Explorer is starting or rebuilding its notification area.
const RETRY_TIMER: usize = 75;
const RETRY_DELAY_MS: u32 = 2_000;
const TRAY_ICON_ID: usize = 1;

thread_local! {
    static CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    static RUNNING: Cell<bool> = const { Cell::new(false) };
    static OWNER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}
pub fn available(win: HWND) -> bool {
    OWNER.get() == win && !win.0.is_null()
}

#[cfg(test)]
pub(super) fn running() -> bool {
    RUNNING.get()
}

fn data(win: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: win,
        uID: TRAY_ICON_ID as u32,
        ..Default::default()
    }
}

pub unsafe fn set_running(win: HWND, running: bool) {
    if RUNNING.replace(running) == running || !available(win) {
        return;
    }
    let mut info = data(win);
    info.uFlags = NIF_ICON;
    info.hIcon = theme::tray_icon(GetSystemMetrics(SM_CXSMICON).max(16), running);
    if !Shell_NotifyIconW(NIM_MODIFY, &info).as_bool() {
        install(win);
    }
}

pub unsafe fn install(win: HWND) {
    let mut info = data(win);
    info.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    info.uCallbackMessage = TRAY_CALLBACK;
    info.hIcon = theme::tray_icon(GetSystemMetrics(SM_CXSMICON).max(16), RUNNING.get());
    GetWindowTextW(win, &mut info.szTip);
    if Shell_NotifyIconW(NIM_ADD, &info).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &info).as_bool()
    {
        OWNER.set(win);
        let _ = KillTimer(Some(win), RETRY_TIMER);
    } else {
        OWNER.set(HWND::default());
        let _ = SetTimer(Some(win), RETRY_TIMER, RETRY_DELAY_MS, None);
    }
}

pub unsafe fn remove(win: HWND) {
    RUNNING.set(false);
    let _ = KillTimer(Some(win), RETRY_TIMER);
    if available(win) {
        OWNER.set(HWND::default());
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(win));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Command {
    Open,
    Exit,
}

fn menu_header() -> Vec<String> {
    vec![
        daw::title().to_string_lossy(),
        app(|model| asio_status(model).0.into()),
    ]
}

fn commands() -> Vec<(Command, &'static str)> {
    let mut commands = vec![(Command::Open, asio_link_host::tr!(OPEN_ACTION))];
    if app(|model| model.daw.is_none()) {
        commands.push((Command::Exit, asio_link_host::tr!(EXIT)));
    }
    commands
}

unsafe fn open(win: HWND) {
    let _ = ShowWindow(win, SW_RESTORE);
    let _ = SetForegroundWindow(win);
}

pub unsafe fn handle(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    if (msg >= FIRST_REGISTERED_MESSAGE && msg == CREATED.with(|message| *message))
        || (msg == WM_TIMER && wp.0 == RETRY_TIMER)
    {
        install(win);
        return true;
    }
    if !available(win) {
        return false;
    }
    // The shell reserves the low four bits of WM_SYSCOMMAND for internal flags.
    if msg == WM_SYSCOMMAND && (wp.0 & 0xfff0) as u32 == SC_CLOSE {
        let _ = ShowWindow(win, SW_HIDE);
        return true;
    }
    if msg != TRAY_CALLBACK || wp.0 != TRAY_ICON_ID {
        return false;
    }
    if !IsWindowEnabled(win).as_bool() || app(|model| model.switching) {
        return true;
    }
    match lp.0 as u32 {
        WM_LBUTTONUP => {
            if IsWindowVisible(win).as_bool() && !IsIconic(win).as_bool() {
                let _ = ShowWindow(win, SW_HIDE);
            } else {
                open(win);
            }
        }
        WM_RBUTTONUP => {
            let _ = SetForegroundWindow(win);
            let action = theme::popup_with_header(win, menu_header(), &commands());
            // Give the foreground window a message after dismissing the tray menu.
            let _ = PostMessageW(Some(win), WM_NULL, WPARAM(0), LPARAM(0));
            match action {
                Some(Command::Open) => open(win),
                Some(Command::Exit) if app(|model| model.daw.is_none()) => {
                    if app(|model| model.dirty()) {
                        open(win);
                    }
                    let _ = PostMessageW(Some(win), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                _ => {}
            }
        }
        _ => {}
    }
    true
}

#[cfg(test)]
pub(super) unsafe fn check_caption_close(win: HWND) {
    let items = menu_header();
    assert_eq!(
        items[0],
        concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(items[1], asio_link_host::tr!(ASIO_STOPPED));
    assert_eq!(
        commands(),
        [
            (Command::Open, asio_link_host::tr!(OPEN_ACTION)),
            (Command::Exit, asio_link_host::tr!(EXIT)),
        ]
    );
    // The test desktop has no Explorer. Simulate an installed icon for this window.
    let close = WPARAM(SC_CLOSE as usize);
    assert!(!handle(win, WM_SYSCOMMAND, close, LPARAM(0)));
    OWNER.set(win);
    assert!(handle(win, WM_SYSCOMMAND, close, LPARAM(0)));
    assert!(IsWindow(Some(win)).as_bool());
    assert!(!IsWindowVisible(win).as_bool());
    OWNER.set(HWND::default());
}

#[cfg(test)]
pub(super) fn check_hosted_menu() {
    let items = menu_header();
    let exe = std::env::current_exe().unwrap();
    assert!(items[0].ends_with(exe.file_name().unwrap().to_str().unwrap()));
    assert_eq!(items[1], app(|model| asio_status(model).0));
    assert_eq!(
        commands(),
        [(Command::Open, asio_link_host::tr!(OPEN_ACTION))]
    );
}

#[cfg(test)]
#[test]
fn start_and_stop_update_tray_state_without_explorer() {
    unsafe {
        let window = HWND::default();
        assert!(!available(window));
        set_running(window, true);
        assert!(RUNNING.get());
        set_running(window, false);
        assert!(!RUNNING.get());
    }
}
