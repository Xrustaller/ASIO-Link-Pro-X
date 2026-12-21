//! One notification icon per routing window, including independent DAW instances.
use super::*;
use std::cell::Cell;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
const CALLBACK: u32 = WM_USER + 1;
const RETRY: usize = 75;
const ID: usize = 1;

thread_local! {
    static CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    static RUNNING: Cell<bool> = const { Cell::new(false) };
    static OWNER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}
pub fn available(win: HWND) -> bool {
    OWNER.get() == win && !win.0.is_null()
}
fn data(win: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: win,
        uID: ID as u32,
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
    info.uCallbackMessage = CALLBACK;
    info.hIcon = theme::tray_icon(GetSystemMetrics(SM_CXSMICON).max(16), RUNNING.get());
    GetWindowTextW(win, &mut info.szTip);
    if Shell_NotifyIconW(NIM_ADD, &info).as_bool() || Shell_NotifyIconW(NIM_MODIFY, &info).as_bool()
    {
        OWNER.set(win);
        let _ = KillTimer(Some(win), RETRY);
    } else {
        OWNER.set(HWND::default());
        let _ = SetTimer(Some(win), RETRY, 2000, None);
    }
}
pub unsafe fn remove(win: HWND) {
    RUNNING.set(false);
    let _ = KillTimer(Some(win), RETRY);
    if available(win) {
        OWNER.set(HWND::default());
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(win));
    }
}
const HEADER_ROWS: usize = 2;
const OPEN: usize = HEADER_ROWS + 1; // separator
const EXIT: usize = OPEN + 1;

fn menu_items() -> Vec<String> {
    let mut items = vec![
        daw::title().to_string_lossy(),
        app(|a| asio_status(a).0.into()),
        String::new(),
        asio_link_host::tr!(OPEN_ACTION).into(),
    ];
    if app(|a| a.daw.is_none()) {
        items.push(asio_link_host::tr!(EXIT).into());
    }
    items
}

unsafe fn open(win: HWND) {
    let _ = ShowWindow(win, SW_RESTORE);
    let _ = SetForegroundWindow(win);
}

pub unsafe fn handle(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    if (msg >= 0xc000 && msg == CREATED.with(|m| *m)) || (msg == WM_TIMER && wp.0 == RETRY) {
        install(win);
        return true;
    }
    if !available(win) {
        return false;
    }
    if msg == WM_SYSCOMMAND && (wp.0 & 0xfff0) as u32 == SC_CLOSE {
        let _ = ShowWindow(win, SW_HIDE);
        return true;
    }
    if msg != CALLBACK || wp.0 != ID {
        return false;
    }
    if !IsWindowEnabled(win).as_bool() || app(|a| a.switching) {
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
            let action = theme::popup_with_header(win, menu_items(), HEADER_ROWS);
            let _ = PostMessageW(Some(win), WM_NULL, WPARAM(0), LPARAM(0));
            match action {
                Some(OPEN) => open(win),
                Some(EXIT) if app(|a| a.daw.is_none()) => {
                    if app(|a| a.dirty()) {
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
    let items = menu_items();
    assert_eq!(
        items[0],
        concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(items[1], asio_link_host::tr!(ASIO_STOPPED));
    assert_eq!(items[OPEN], asio_link_host::tr!(OPEN_ACTION));
    assert_eq!(items[EXIT], asio_link_host::tr!(EXIT));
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
    let items = menu_items();
    let exe = std::env::current_exe().unwrap();
    assert!(items[0].ends_with(exe.file_name().unwrap().to_str().unwrap()));
    assert_eq!(items[1], app(|a| asio_status(a).0));
    assert_eq!(&items[OPEN..], &[asio_link_host::tr!(OPEN_ACTION)]);
}

#[cfg(test)]
#[test]
fn start_and_stop_update_tray_state_without_explorer() {
    unsafe {
        let w = HWND::default();
        assert!(!available(w));
        set_running(w, true);
        assert!(RUNNING.get());
        set_running(w, false);
        assert!(!RUNNING.get());
    }
}
