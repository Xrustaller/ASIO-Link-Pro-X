//! The DAW owns the modal picker. The mixer owns the selected device.
use super::*;

use asio_link_host::invite::SetupState;
use profile::Restoration;

pub unsafe fn needs_setup(window: HWND) {
    // Non-interactive failure: return to the DAW without waiting on a notice.
    let _ = set_request(window, SetupState::Failed);
}

fn picker_state() -> SetupState {
    SetupState::Choose {
        wdm: app(|mixer| mixer.prefs.wdm),
    }
}

unsafe fn set_request(window: HWND, state: SetupState) -> windows::core::Result<()> {
    SetPropW(
        window,
        invite::SETUP_PROPERTY,
        Some(HANDLE(state.code() as _)),
    )
}

pub(super) unsafe fn clear_request(window: HWND) {
    let _ = RemovePropW(window, invite::SETUP_PROPERTY);
}

pub(super) unsafe fn request_driver(window: HWND) -> windows::core::Result<()> {
    set_request(window, picker_state())
}

pub unsafe fn begin_setup(window: HWND, pid: usize, requested: usize) -> LRESULT {
    if !matches!(SetupState::read(window), SetupState::Choose { .. })
        || !IsWindowEnabled(window).as_bool()
        || !app(|mixer| {
            mixer
                .daw
                .as_ref()
                .is_some_and(|session| session.pid as usize == pid)
                && mixer.live.is_none()
                && !mixer.switching
        })
    {
        return LRESULT(0);
    }
    let menu = tool::window();
    if !menu.0.is_null() && !IsWindowEnabled(menu).as_bool() {
        return LRESULT(0);
    }
    if requested == invite::PICKING_ASIO && set_request(window, SetupState::Picking).is_err() {
        return LRESULT(0);
    }
    if !menu.0.is_null() {
        let _ = EnableWindow(menu, false);
    }
    let _ = EnableWindow(window, false);
    LRESULT(picker_state().code() as isize)
}

// The x64 picker exchanges a GUID as two 64-bit window-message values.
pub fn driver_half(high: bool) -> LRESULT {
    let guid = app(|mixer| mixer.driver.map_or(0, |id| id.to_u128()));
    LRESULT(if high { guid >> u64::BITS } else { guid } as isize)
}

pub(super) unsafe fn launch_primary(window: HWND) {
    live::launch(window, app(|mixer| mixer.prefs.wdm), true, true);
    rearm_picker(window);
}

pub(super) unsafe fn rearm_picker(window: HWND) {
    // launch signals failure before showing the error. Rearm only after dismissal.
    if app(|mixer| mixer.daw.is_some() && mixer.live.is_none()) {
        let _ = request_driver(window);
    }
}

pub unsafe fn first_choice(window: HWND, message: u32, guid_high: WPARAM, guid_low: LPARAM) {
    if !matches!(
        SetupState::read(window),
        SetupState::Choose { .. } | SetupState::Picking
    ) || IsWindowEnabled(window).as_bool()
        || !app(|mixer| mixer.daw.is_some() && mixer.live.is_none() && !mixer.switching)
    {
        return;
    }
    // Consume this choice before enabling windows that can pump messages.
    // A new BEGIN must not see the picker rearmed until its menu is ready.
    clear_request(window);
    let _ = EnableWindow(window, true);
    let menu = tool::window();
    if !menu.0.is_null() {
        let _ = EnableWindow(menu, true);
    }
    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
    if message == invite::CANCEL_DAW_SETUP {
        tool::show(window);
        let _ = request_driver(window);
        return;
    }
    // LPARAM is signed. Convert to u64 first to avoid extending its sign bit.
    let id = GUID::from_u128((guid_high.0 as u128) << u64::BITS | u128::from(guid_low.0 as u64));
    let wdm = message == invite::START_DAW_WDM;
    // Both the mixer and the modal picker can hold stale device lists.
    if !refresh_catalog(id) {
        tool::driver_finished();
        tool::show(window);
        let _ = request_driver(window);
        return;
    }
    if app(|mixer| apply_choice(mixer, id, wdm)) {
        launch_primary(window);
    } else {
        needs_setup(window);
    }
    tool::setup_finished();
}

// Choosing the interface authorizes a first start, but does not confirm
// replacing a missing or externally modified profile with the loaded mix.
pub(super) fn apply_choice(mixer: &mut App, id: GUID, wdm: bool) -> bool {
    let launch = mixer.dirty() || restore(mixer, id) != Restoration::Review;
    mixer.driver = Some(id);
    mixer.prefs.wdm = wdm;
    launch
}

pub(super) fn refresh_catalog(id: GUID) -> bool {
    #[cfg(not(test))]
    let drivers = asio_link_host::catalog::drivers().unwrap_or_default();
    #[cfg(test)]
    let drivers = crate::tests::SETUP_DRIVERS.take();
    let found = drivers.iter().any(|driver| driver.id == id);
    app(|mixer| mixer.drivers = drivers);
    found
}
