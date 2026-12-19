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
pub unsafe fn install(win: HWND) {
    let mut info = data(win);
    info.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    info.uCallbackMessage = CALLBACK;
    info.hIcon = theme::icon(GetSystemMetrics(SM_CXSMICON).max(16));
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
    let _ = KillTimer(Some(win), RETRY);
    if available(win) {
        OWNER.set(HWND::default());
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(win));
    }
}
pub unsafe fn handle(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    if (msg >= 0xc000 && msg == CREATED.with(|m| *m)) || (msg == WM_TIMER && wp.0 == RETRY) {
        install(win);
        return true;
    }
    if !available(win) {
        return false;
    }
    if msg == WM_SYSCOMMAND {
        match (wp.0 & 0xfff0) as u32 {
            SC_MINIMIZE | SC_CLOSE => {
                // Allow cancellation while a DAW is waiting for its first driver.
                if (wp.0 & 0xfff0) as u32 == SC_CLOSE
                    && app(|a| a.daw.is_some() && a.live.is_none())
                {
                    return false;
                }
                let _ = ShowWindow(win, SW_HIDE);
                return true;
            }
            _ => return false,
        }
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
                let _ = ShowWindow(win, SW_RESTORE);
                let _ = SetForegroundWindow(win);
            }
        }
        WM_RBUTTONDOWN if app(|a| a.daw.is_none()) => {
            let _ = SetForegroundWindow(win);
            let exit =
                theme::popup(win, vec![asio_link_host::tr!("Выход", "Exit").into()]).is_some();
            let _ = PostMessageW(Some(win), WM_NULL, WPARAM(0), LPARAM(0));
            if exit {
                if app(|a| a.dirty()) {
                    let _ = ShowWindow(win, SW_RESTORE);
                }
                let _ = PostMessageW(Some(win), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        _ => {}
    }
    true
}
