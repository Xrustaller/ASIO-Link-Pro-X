//! The DAW owns the modal picker. The mixer owns the selected device.
use super::*;

use asio_link_host::invite::SetupState;
use profile::Restoration;

pub unsafe fn needs_setup(win: HWND) {
    // Non-interactive failure: return to the DAW without waiting on a notice.
    let _ = set_request(win, SetupState::Failed);
}

fn picker_state() -> SetupState {
    SetupState::Choose {
        wdm: app(|a| a.prefs.wdm),
    }
}

unsafe fn set_request(win: HWND, state: SetupState) -> windows::core::Result<()> {
    SetPropW(win, invite::SETUP_PROPERTY, Some(HANDLE(state.code() as _)))
}

pub(super) unsafe fn clear_request(win: HWND) {
    let _ = RemovePropW(win, invite::SETUP_PROPERTY);
}
pub(super) unsafe fn request_driver(win: HWND) -> windows::core::Result<()> {
    set_request(win, picker_state())
}
pub unsafe fn begin_setup(win: HWND, pid: usize, requested: usize) -> LRESULT {
    if !matches!(SetupState::read(win), SetupState::Choose { .. })
        || !IsWindowEnabled(win).as_bool()
        || !app(|a| {
            a.daw.as_ref().is_some_and(|d| d.pid as usize == pid)
                && a.live.is_none()
                && !a.switching
        })
    {
        return LRESULT(0);
    }
    let menu = tool::window();
    if !menu.0.is_null() && !IsWindowEnabled(menu).as_bool() {
        return LRESULT(0);
    }
    if requested == invite::PICKING_ASIO && set_request(win, SetupState::Picking).is_err() {
        return LRESULT(0);
    }
    if !menu.0.is_null() {
        let _ = EnableWindow(menu, false);
    }
    let _ = EnableWindow(win, false);
    LRESULT(picker_state().code() as isize)
}

pub fn driver_half(high: bool) -> LRESULT {
    let guid = app(|a| a.driver.map_or(0, |id| id.to_u128()));
    LRESULT(if high { guid >> 64 } else { guid } as isize)
}

pub(super) unsafe fn launch_primary(win: HWND) {
    live::launch(win, app(|a| a.prefs.wdm), true, true);
    rearm_picker(win);
}
pub(super) unsafe fn rearm_picker(win: HWND) {
    // launch signals failure before showing the error. Rearm only after dismissal.
    if app(|a| a.daw.is_some() && a.live.is_none()) {
        let _ = request_driver(win);
    }
}
pub unsafe fn first_choice(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
    if !matches!(
        SetupState::read(win),
        SetupState::Choose { .. } | SetupState::Picking
    ) || IsWindowEnabled(win).as_bool()
        || !app(|a| a.daw.is_some() && a.live.is_none() && !a.switching)
    {
        return;
    }
    // Consume this choice before enabling windows that can pump messages.
    // A new BEGIN must not see the picker rearmed until its menu is ready.
    clear_request(win);
    let _ = EnableWindow(win, true);
    let menu = tool::window();
    if !menu.0.is_null() {
        let _ = EnableWindow(menu, true);
    }
    let _ = ShowWindow(win, SW_SHOWNOACTIVATE);
    if msg == invite::CANCEL_DAW_SETUP {
        tool::show(win);
        let _ = request_driver(win);
        return;
    }
    let id = GUID::from_u128((wp.0 as u128) << 64 | lp.0 as u64 as u128);
    let wdm = msg == invite::START_DAW_WDM;
    // Both the mixer and the modal picker can hold stale device lists.
    if !refresh_catalog(id) {
        tool::driver_finished();
        tool::show(win);
        let _ = request_driver(win);
        return;
    }
    if app(|a| apply_choice(a, id, wdm)) {
        launch_primary(win);
    } else {
        needs_setup(win);
    }
    tool::setup_finished();
}

// Choosing the interface authorizes a first start, but does not confirm
// replacing a missing or externally modified profile with the loaded mix.
pub(super) fn apply_choice(a: &mut App, id: GUID, wdm: bool) -> bool {
    let launch = a.dirty() || restore(a, id) != Restoration::Review;
    a.driver = Some(id);
    a.prefs.wdm = wdm;
    launch
}
pub(super) fn refresh_catalog(id: GUID) -> bool {
    #[cfg(not(test))]
    let drivers = asio_link_host::catalog::drivers().unwrap_or_default();
    #[cfg(test)]
    let drivers = crate::tests::SETUP_DRIVERS.take();
    let found = drivers.iter().any(|d| d.id == id);
    app(|a| a.drivers = drivers);
    found
}
