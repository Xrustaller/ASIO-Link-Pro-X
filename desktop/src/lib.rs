mod commands;
mod surface;
use commands::{action, close_window, discard, file};
use surface::{paint, Surface};
mod daw;
mod first_driver;
pub use first_driver::choose_driver;
mod devices;
mod dialog_template;
mod endpoint_names;
mod live;
mod model;
mod parameter;
mod profiles;
mod reset;
mod theme;
mod tool;
mod tray;
mod updates;
mod vad_version;
mod view;
mod windows_store;
use model::*;
use std::{cell::RefCell, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use view::*;
use windows::{
    core::{w, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::*,
        UI::{Controls::Dialogs::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};
// Space for an extended Windows path and its terminating UTF-16 NUL.
const PATH_BUFFER_UNITS: usize = 32_768;

// Only messages registered via RegisterWindowMessageW occupy this range.
const FIRST_REGISTERED_MESSAGE: u32 = 0xc000;

// WM_COMMAND packs a control ID in the low word and a notification in the high word.
fn command_id(parameter: WPARAM) -> i32 {
    i32::from(parameter.0 as u16)
}

fn notification_code(parameter: WPARAM) -> u32 {
    (parameter.0 >> u16::BITS) as u32
}

// Each mixer thread owns one App. Drop the borrow before dispatching more window messages.
thread_local! {
    static STATE: RefCell<Option<App>> = const { RefCell::new(None) };
}
fn app<R>(operation: impl FnOnce(&mut App) -> R) -> R {
    STATE.with(|slot| operation(slot.borrow_mut().as_mut().unwrap()))
}

unsafe fn layout(win: HWND) -> (Layout, i32, i32) {
    let mut client = RECT::default();
    let _ = GetClientRect(win, &mut client);
    (
        Layout::for_client(client.right, client.bottom, GetDpiForWindow(win) as i32),
        client.right.max(1),
        client.bottom.max(1),
    )
}

unsafe fn alert(win: HWND, msg: &str) {
    parameter::notice(win, "ASIO Link Pro X", msg, false);
}

unsafe fn confirm(win: HWND, msg: &str) -> bool {
    parameter::notice(win, "ASIO Link Pro X", msg, true)
}

#[cfg(test)]
thread_local! { static REDRAW_REQUESTED: std::cell::Cell<bool> = const {std::cell::Cell::new(false)}; }
unsafe extern "system" fn proc(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(
        msg,
        asio_link_host::Standalone::RESET_MESSAGE | asio_link_host::Standalone::LATENCY_MESSAGE
    ) {
        live::driver_notification(win, msg, wp.0);
        return LRESULT(0);
    }
    if msg == WM_TIMER && wp.0 == devices::FINISH_TIMER {
        devices::poll_finalizers(win);
        return LRESULT(0);
    }
    if msg == WM_TIMER && wp.0 == daw::TIMER && daw::poll_startup(win) {
        return LRESULT(0);
    }
    if tool::sync(win, msg, wp) || tray::handle(win, msg, wp, lp) {
        return LRESULT(0);
    }
    if matches!(msg, WM_DRAWITEM | WM_MEASUREITEM) {
        if let Some(result) = theme::handle(win, msg, wp, lp) {
            return LRESULT(result);
        }
    }
    let redraw = || {
        #[cfg(test)]
        REDRAW_REQUESTED.set(true);
        let _ = InvalidateRect(Some(win), None, false);
    };
    let mouse = || {
        let (grid, width, height) = layout(win);
        // Captured drags can leave the window, so both packed coordinates are signed.
        let client = (lp.0 as i16 as i32, (lp.0 >> u16::BITS) as i16 as i32);
        (grid, grid.logical_point(client, width, height))
    };
    if matches!(
        msg,
        WM_CLOSE | WM_KEYDOWN | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_TIMER
    ) && app(|model| model.switching)
    {
        return LRESULT(0);
    }
    if (matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN)
        || (msg == WM_KEYDOWN && wp.0 != VK_ESCAPE.0 as usize))
        && app(|model| model.knob.is_some() || model.pressed_reset.is_some())
    {
        return LRESULT(0);
    }
    match msg {
        WM_TIMER if wp.0 == endpoint_names::WINDOWS_TIMER => {
            if endpoint_names::refresh_windows(win) {
                redraw()
            }
        }
        WM_TIMER if wp.0 == endpoint_names::TIMER => {
            if app(|model| {
                // A profile or rack change can clear the hover without WM_MOUSELEAVE.
                if model.endpoints.pin != model.hover_pin {
                    model.endpoints.select(win, None);
                    return false;
                }
                model.endpoints.tick(win, model.wdm_width())
            }) {
                redraw()
            }
        }
        WM_TIMER if wp.0 == updates::TIMER => updates::poll(win),
        WM_TIMER if wp.0 == daw::TIMER => daw::tick(win),
        WM_TIMER => live::tick(win, wp.0),
        WM_GETMINMAXINFO => {
            let limits = &mut *(lp.0 as *mut MINMAXINFO);
            // Minimum outer window size. Layout::for_client applies its own logical minimum after DPI conversion.
            limits.ptMinTrackSize = POINT { x: 940, y: 570 };
        }
        WM_NCLBUTTONDBLCLK if wp.0 == HTCAPTION as usize => {
            let _ = ShowWindow(
                win,
                if IsZoomed(win).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                },
            );
        }
        WM_PAINT => {
            endpoint_names::sync_windows_timer(win);
            paint(win)
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            live::sync_timer(win);
            redraw()
        }
        WM_DISPLAYCHANGE => {
            surface::invalidate();
            redraw();
        }
        WM_DPICHANGED => {
            surface::invalidate();
            redraw();
            let suggested_bounds = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(
                win,
                None,
                suggested_bounds.left,
                suggested_bounds.top,
                suggested_bounds.right - suggested_bounds.left,
                suggested_bounds.bottom - suggested_bounds.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => {
            let (grid, pointer) = mouse();
            app(|model| {
                model.hover_pin = None;
                model.endpoints.select(win, None);
            });
            redraw();
            let button = app(|model| {
                grid.controls(model)
                    .into_iter()
                    .find(|(area, act, _, enabled)| {
                        (*enabled || act.is_reset()) && inside(pointer, *area)
                    })
            });
            if let Some((area, act, _, enabled)) = button {
                if act.is_reset() {
                    if enabled && msg == WM_LBUTTONDOWN {
                        app(|model| {
                            model.pressed_reset = Some(act);
                            model.hover = Some(act);
                        });
                        if IsWindowVisible(win).as_bool() {
                            let _ = SetCapture(win);
                        }
                    }
                    return LRESULT(0);
                }
                if let Action::Delay(group, _) | Action::Master(group) = act {
                    if let Action::Delay(_, index) = act {
                        if msg == WM_RBUTTONDOWN {
                            app(|model| model.reset_delay(group, index));
                            redraw();
                            return LRESULT(0);
                        }
                        // Drag the knob itself. Double-clicking a WDM value opens numeric entry.
                        if pointer.0 > area.0 + 17 || pointer.1 > area.1 + 15 {
                            if msg == WM_LBUTTONDBLCLK && group != AUX_IN {
                                action(win, act);
                            }
                            return LRESULT(0);
                        }
                    }
                    if msg != WM_RBUTTONDOWN {
                        app(|model| {
                            let (pair, initial) = match act {
                                Action::Delay(_, index) => (Some(index), model.delay(group, index)),
                                _ => (None, model.profile.group_level(group).unwrap() as f64),
                            };
                            model.knob = Some(model::Knob {
                                group,
                                pair,
                                y: pointer.1,
                                initial,
                            });
                        });
                        if IsWindowVisible(win).as_bool() {
                            let _ = SetCapture(win);
                        }
                        redraw();
                        return LRESULT(0);
                    }
                }
                if msg != WM_LBUTTONDBLCLK {
                    action(win, act);
                }
                return LRESULT(0);
            }
            if msg == WM_RBUTTONDOWN && app(|model| grid.route_menu(pointer, model)) {
                action(win, Action::List);
                redraw();
                return LRESULT(0);
            }
            let dragging = app(|model| {
                let pin = grid.pin(pointer, model);
                let wire = if pin.is_none() || msg == WM_LBUTTONDBLCLK {
                    grid.wire(pointer, model)
                } else {
                    None
                };
                if let Some(pin) = pin {
                    model.begin(pin, None, pointer)
                } else if let Some((route, pin)) = wire {
                    model.begin(pin, Some(route), pointer)
                } else {
                    model.drag = None;
                    model.selected = None;
                    model.note.clear()
                }
                if msg == WM_LBUTTONDBLCLK {
                    if let (Some(drag), Some((route, _))) = (&mut model.drag, wire) {
                        // A line crossing a tile is still clickable. At a shared
                        // dot require a selected cable instead of guessing one.
                        if !ends(route).contains(&drag.origin) || drag.cable == Some(route) {
                            drag.delete_at = Some((pointer, route));
                        }
                    }
                }
                if msg == WM_RBUTTONDOWN {
                    model.drag = None
                }
                model.drag.is_some()
            });
            if dragging && IsWindowVisible(win).as_bool() {
                let _ = SetCapture(win);
            }
            if msg == WM_RBUTTONDOWN && app(|model| model.selected.is_some()) {
                action(win, Action::Gain)
            }
            redraw()
        }
        windows::Win32::UI::Controls::WM_MOUSELEAVE => {
            if app(|model| {
                let shown = model.endpoints.pin.is_some();
                model.endpoints.select(win, None);
                shown | model.hover.take().is_some() | model.hover_pin.take().is_some()
            }) {
                redraw()
            }
        }
        WM_MOUSEMOVE => {
            let (grid, pointer) = mouse();
            if app(|model| {
                if model.knob.is_some() {
                    model.turn(pointer.1)
                } else if let Some(drag) = &mut model.drag {
                    drag.move_to(pointer)
                } else {
                    let (hit, hand) = grid.hover(model, pointer);
                    if (hand || model.pressed_reset.is_some()) && IsWindowVisible(win).as_bool() {
                        if let Ok(cursor) =
                            LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW })
                        {
                            let _ = SetCursor(Some(cursor));
                        }
                    }
                    let pin = if hit.is_none() {
                        grid.hovered_pin(pointer, model)
                    } else {
                        None
                    };
                    let wdm = pin.filter(|pin| matches!(pin.0, SPEAKERS_IN | MIX_OUT));
                    if hit != model.hover || pin != model.hover_pin || wdm != model.endpoints.pin {
                        model.hover_pin = pin;
                        model.endpoints.select(win, wdm);
                        if hit.is_some() || pin.is_some() {
                            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: win,
                                ..Default::default()
                            });
                        }
                        model.hover = hit;
                        true
                    } else {
                        false
                    }
                }
            }) {
                redraw()
            }
        }
        WM_LBUTTONUP => {
            let (grid, pointer) = mouse();
            let clicked = app(|model| {
                if let Some(pressed) = model.pressed_reset.take() {
                    let hit = grid
                        .controls(model)
                        .into_iter()
                        .any(|(area, act, _, enabled)| {
                            act == pressed && enabled && inside(pointer, area)
                        });
                    model.hover = hit.then_some(pressed);
                    return model.hover;
                }
                if model.knob.is_some() {
                    model.turn(pointer.1);
                    model.finish_turn(false);
                } else if let Some(drag) = &mut model.drag {
                    drag.move_to(pointer);
                    model.drop_at(grid.pin(pointer, model))
                }
                None
            });
            if IsWindowVisible(win).as_bool() {
                let _ = ReleaseCapture();
            }
            if let Some(act) = clicked {
                action(win, act);
            }
            redraw()
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            app(|model| {
                model.pressed_reset = None;
                model.drag = None;
                model.finish_turn(true);
            });
            redraw()
        }
        WM_KEYDOWN => {
            const KEY_F4: usize = VK_F4.0 as usize;
            const KEY_O: usize = VK_O.0 as usize;
            const KEY_N: usize = VK_N.0 as usize;
            const KEY_S: usize = VK_S.0 as usize;
            const KEY_Z: usize = VK_Z.0 as usize;
            const KEY_DELETE: usize = VK_DELETE.0 as usize;
            const KEY_ESCAPE: usize = VK_ESCAPE.0 as usize;
            let ctrl = GetKeyState(i32::from(VK_CONTROL.0)) < 0;
            match (ctrl, wp.0) {
                (_, KEY_F4) => action(win, Action::Tool),
                _ if wp.0 != KEY_ESCAPE && app(|model| model.drag.is_some()) => (),
                (true, KEY_O) => action(win, Action::Open),
                (true, KEY_N) => action(win, Action::Create),
                (true, KEY_S) if GetKeyState(i32::from(VK_SHIFT.0)) < 0 => {
                    action(win, Action::SaveAs)
                }
                (true, KEY_S) => action(win, Action::Save),
                (true, KEY_Z) => action(win, Action::Undo),
                (_, KEY_DELETE) => action(win, Action::Delete),
                (_, KEY_ESCAPE) => {
                    app(|model| {
                        model.pressed_reset = None;
                        model.drag = None;
                        model.finish_turn(true);
                        model.selected = None;
                        model.note.clear()
                    });
                    if IsWindowVisible(win).as_bool() {
                        let _ = ReleaseCapture();
                    }
                    redraw()
                }
                _ => (),
            }
        }
        WM_CLOSE
            if app(|model| {
                model.daw.is_some()
                    && model
                        .live
                        .as_ref()
                        .is_some_and(|grid| grid.primary.is_some())
            }) =>
        {
            let _ = ShowWindow(win, SW_HIDE);
        }
        WM_CLOSE => {
            close_window(win);
        }
        asio_link_host::invite::BEGIN_DAW_SETUP => {
            return daw::begin_setup(win, wp.0, lp.0 as usize)
        }
        asio_link_host::invite::DAW_DRIVER_HALF => return daw::driver_half(lp.0 != 0),
        asio_link_host::invite::RESUME_DAW => daw::resume(win, wp.0),
        asio_link_host::invite::START_DAW
        | asio_link_host::invite::START_DAW_WDM
        | asio_link_host::invite::CANCEL_DAW_SETUP => daw::first_choice(win, msg, wp, lp),
        WM_DESTROY => {
            asio_link_host::Standalone::unwatch_resets(win);
            surface::invalidate();
            tray::remove(win);
            PostQuitMessage(0)
        }
        _ => return DefWindowProcW(win, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe fn run(embedded: bool) -> windows::core::Result<()> {
    let since = std::time::Instant::now();
    // A DLL may only adjust its own UI thread. The DAW owns the process-wide DPI policy.
    if embedded {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    } else {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    tool::load_language();
    let mut model = App::new();
    let auto = if embedded {
        daw::load(&mut model, std::process::id())?
    } else {
        let mut args = std::env::args_os().skip(1);
        // The standalone EXE accepts an optional profile, --startup or --daw PID.
        let file = args.next().filter(|value| value != "--startup");
        let from_daw = file.as_deref() == Some(std::ffi::OsStr::new("--daw"));
        if from_daw {
            let Some(pid) = args
                .next()
                .and_then(|value| value.to_str()?.parse::<u32>().ok())
            else {
                return Ok(());
            };
            daw::load(&mut model, pid)?
        } else {
            let auto = tool::load(&mut model, file.is_none());
            profiles::startup(&mut model, file, auto)
        }
    };
    let from_daw = model.daw.is_some();
    STATE.with(|value| *value.borrow_mut() = Some(model));
    let win = create_window()?;
    tray::install(win);
    if from_daw {
        daw::startup(win, auto, since)?
    } else {
        tool::startup(win, auto);
    }
    if tool::check_at_start() {
        updates::start(win);
    }
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        let tool = tool::window();
        if !tool.0.is_null() && IsDialogMessageW(tool, &msg).as_bool() {
            continue;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    Ok(())
}

pub fn standalone() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--reset-settings")) {
        if let Err(e) = reset::run() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    session(false);
}

pub use tool::embedded_enabled;

/// Run on a dedicated, freshly created thread in the primary DAW.
pub fn embedded_session() {
    session(true);
}

fn session(embedded: bool) {
    unsafe {
        use windows::Win32::System::Com::*;
        if let Err(e) = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() {
            alert(HWND::default(), &e.to_string());
            return;
        }
        if let Err(e) = run(embedded) {
            alert(HWND::default(), &e.to_string())
        }
        drop(STATE.with(|slot| slot.borrow_mut().take()));
        CoUninitialize();
    }
}

unsafe fn own_module() -> windows::core::Result<HMODULE> {
    let mut module = HMODULE::default();
    GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        PCWSTR(own_module as *const () as *const u16),
        &mut module,
    )?;
    Ok(module)
}

unsafe fn create_window() -> windows::core::Result<HWND> {
    let instance = HINSTANCE(own_module()?.0);
    let class_name = HSTRING::from(app(|model| {
        model
            .daw
            .as_ref()
            .map(|session| format!("AsioLinkProX-{}", session.pid))
            .unwrap_or_else(|| "AsioRustDesktopX64".into())
    }));
    let class = PCWSTR(class_name.as_ptr());
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance,
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hIcon: theme::icon(32),
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        ..Default::default()
    };
    // A pinned DLL can reopen its window after the DAW releases ASIO.
    if RegisterClassW(&window_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(windows::core::Error::from_thread());
    }
    let win = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        &daw::title(),
        // Windows draws the minimize/maximize buttons as a pair.
        // Keep resizing and caption double-click with only Close visible.
        WS_CAPTION | WS_SYSMENU | WS_THICKFRAME,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        // Leave space for the desktop margins and taskbar on small screens.
        1240.min(GetSystemMetrics(SM_CXSCREEN) - 40),
        770.min(GetSystemMetrics(SM_CYSCREEN) - 85),
        None,
        None,
        Some(instance),
        None,
    )?;
    theme::caption(win);
    Ok(win)
}

#[cfg(test)]
mod tests;

#[used]
#[no_mangle]
pub static R8BRAIN_LICENSE: [u8; include_bytes!("../../host/vendor/r8brain/License.txt").len()] =
    *include_bytes!("../../host/vendor/r8brain/License.txt");
