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
thread_local! {static STATE:RefCell<Option<App>>=const{RefCell::new(None)};}
fn app<R>(f: impl FnOnce(&mut App) -> R) -> R {
    STATE.with(|s| f(s.borrow_mut().as_mut().unwrap()))
}
unsafe fn layout(win: HWND) -> (Layout, i32, i32) {
    let mut r = RECT::default();
    let _ = GetClientRect(win, &mut r);
    (
        Layout::for_client(r.right, r.bottom, GetDpiForWindow(win) as i32),
        r.right.max(1),
        r.bottom.max(1),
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
    if msg == asio_link_host::Standalone::RESET_MESSAGE {
        live::driver_reset(win, wp.0);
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
        let (l, w, h) = layout(win);
        let client = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
        (l, l.logical_point(client, w, h))
    };
    if matches!(
        msg,
        WM_CLOSE | WM_KEYDOWN | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_TIMER
    ) && app(|a| a.switching)
    {
        return LRESULT(0);
    }
    if (matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN)
        || (msg == WM_KEYDOWN && wp.0 != 27))
        && app(|a| a.knob.is_some() || a.pressed_reset.is_some())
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
            if app(|a| {
                // A profile or rack change can clear the hover without WM_MOUSELEAVE.
                if a.endpoints.pin != a.hover_pin {
                    a.endpoints.select(win, None);
                    return false;
                }
                a.endpoints.tick(win, a.wdm_width())
            }) {
                redraw()
            }
        }
        WM_TIMER if wp.0 == updates::TIMER => updates::poll(win),
        WM_TIMER if wp.0 == daw::TIMER => daw::tick(win),
        WM_TIMER => live::tick(win, wp.0),
        WM_GETMINMAXINFO => {
            let i = &mut *(lp.0 as *mut MINMAXINFO);
            i.ptMinTrackSize = POINT { x: 940, y: 570 };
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
            let r = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(
                win,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => {
            let (l, xy) = mouse();
            app(|a| {
                a.hover_pin = None;
                a.endpoints.select(win, None);
            });
            redraw();
            let button = app(|a| {
                l.controls(a).into_iter().find(|(area, act, _, enabled)| {
                    (*enabled || act.is_reset()) && inside(xy, *area)
                })
            });
            if let Some((area, act, _, enabled)) = button {
                if act.is_reset() {
                    if enabled && msg == WM_LBUTTONDOWN {
                        app(|a| {
                            a.pressed_reset = Some(act);
                            a.hover = Some(act);
                        });
                        if IsWindowVisible(win).as_bool() {
                            let _ = SetCapture(win);
                        }
                    }
                    return LRESULT(0);
                }
                if let Action::Delay(group, _) | Action::Master(group) = act {
                    if let Action::Delay(_, i) = act {
                        if msg == WM_RBUTTONDOWN {
                            app(|a| a.reset_delay(group, i));
                            redraw();
                            return LRESULT(0);
                        }
                        if xy.0 > area.0 + 17 || xy.1 > area.1 + 15 {
                            if msg == WM_LBUTTONDBLCLK && group != 4 {
                                action(win, act);
                            }
                            return LRESULT(0);
                        }
                    }
                    if msg != WM_RBUTTONDOWN {
                        app(|a| {
                            let (pair, initial) = match act {
                                Action::Delay(_, i) => (Some(i), a.delay(group, i)),
                                _ => (None, a.profile.group_level(group).unwrap() as f64),
                            };
                            a.knob = Some(model::Knob {
                                group,
                                pair,
                                y: xy.1,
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
            if msg == WM_RBUTTONDOWN && app(|a| l.route_menu(xy, a)) {
                action(win, Action::List);
                redraw();
                return LRESULT(0);
            }
            let dragging = app(|a| {
                let pin = l.pin(xy, a);
                let wire = if pin.is_none() || msg == WM_LBUTTONDBLCLK {
                    l.wire(xy, a)
                } else {
                    None
                };
                if let Some(p) = pin {
                    a.begin(p, None, xy)
                } else if let Some((r, p)) = wire {
                    a.begin(p, Some(r), xy)
                } else {
                    a.drag = None;
                    a.selected = None;
                    a.note.clear()
                }
                if msg == WM_LBUTTONDBLCLK {
                    if let (Some(d), Some((r, _))) = (&mut a.drag, wire) {
                        // A line crossing a tile is still clickable. At a shared
                        // dot require a selected cable instead of guessing one.
                        if !ends(r).contains(&d.origin) || d.cable == Some(r) {
                            d.delete_at = Some((xy, r));
                        }
                    }
                }
                if msg == WM_RBUTTONDOWN {
                    a.drag = None
                }
                a.drag.is_some()
            });
            if dragging && IsWindowVisible(win).as_bool() {
                let _ = SetCapture(win);
            }
            if msg == WM_RBUTTONDOWN && app(|a| a.selected.is_some()) {
                action(win, Action::Gain)
            }
            redraw()
        }
        windows::Win32::UI::Controls::WM_MOUSELEAVE => {
            if app(|a| {
                let shown = a.endpoints.pin.is_some();
                a.endpoints.select(win, None);
                shown | a.hover.take().is_some() | a.hover_pin.take().is_some()
            }) {
                redraw()
            }
        }
        WM_MOUSEMOVE => {
            let (l, xy) = mouse();
            if app(|a| {
                if a.knob.is_some() {
                    a.turn(xy.1)
                } else if let Some(d) = &mut a.drag {
                    d.move_to(xy)
                } else {
                    let (hit, hand) = l.hover(a, xy);
                    if (hand || a.pressed_reset.is_some()) && IsWindowVisible(win).as_bool() {
                        if let Ok(cursor) =
                            LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW })
                        {
                            let _ = SetCursor(Some(cursor));
                        }
                    }
                    let pin = if hit.is_none() {
                        l.hovered_pin(xy, a)
                    } else {
                        None
                    };
                    let wdm = pin.filter(|p| matches!(p.0, 2 | 3));
                    if hit != a.hover || pin != a.hover_pin || wdm != a.endpoints.pin {
                        a.hover_pin = pin;
                        a.endpoints.select(win, wdm);
                        if hit.is_some() || pin.is_some() {
                            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: win,
                                ..Default::default()
                            });
                        }
                        a.hover = hit;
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
            let (l, xy) = mouse();
            let clicked = app(|a| {
                if let Some(pressed) = a.pressed_reset.take() {
                    let hit = l.controls(a).into_iter().any(|(area, act, _, enabled)| {
                        act == pressed && enabled && inside(xy, area)
                    });
                    a.hover = hit.then_some(pressed);
                    return a.hover;
                }
                if a.knob.is_some() {
                    a.turn(xy.1);
                    a.finish_turn(false);
                } else if let Some(d) = &mut a.drag {
                    d.move_to(xy);
                    a.drop_at(l.pin(xy, a))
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
            app(|a| {
                a.pressed_reset = None;
                a.drag = None;
                a.finish_turn(true);
            });
            redraw()
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(17) < 0;
            match (ctrl, wp.0) {
                (_, 115) => action(win, Action::Tool),
                _ if wp.0 != 27 && app(|a| a.drag.is_some()) => (),
                (true, 79) => action(win, Action::Open),
                (true, 78) => action(win, Action::Create),
                (true, 83) if GetKeyState(16) < 0 => action(win, Action::SaveAs),
                (true, 83) => action(win, Action::Save),
                (true, 90) => action(win, Action::Undo),
                (_, 46) => action(win, Action::Delete),
                (_, 27) => {
                    app(|a| {
                        a.pressed_reset = None;
                        a.drag = None;
                        a.finish_turn(true);
                        a.selected = None;
                        a.note.clear()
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
            if app(|a| a.daw.is_some() && a.live.as_ref().is_some_and(|l| l.primary.is_some())) =>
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
    if embedded {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    } else {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    tool::load_language();
    let mut a = App::new();
    let auto = if embedded {
        daw::load(&mut a, std::process::id())?
    } else {
        let mut args = std::env::args_os().skip(1);
        let file = args.next().filter(|s| s != "--startup");
        let from_daw = file.as_deref() == Some(std::ffi::OsStr::new("--daw"));
        if from_daw {
            let Some(pid) = args.next().and_then(|s| s.to_str()?.parse::<u32>().ok()) else {
                return Ok(());
            };
            daw::load(&mut a, pid)?
        } else {
            let auto = tool::load(&mut a, file.is_none());
            profiles::startup(&mut a, file, auto)
        }
    };
    let from_daw = a.daw.is_some();
    STATE.with(|s| *s.borrow_mut() = Some(a));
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
        drop(STATE.with(|s| s.borrow_mut().take()));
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
    let inst = HINSTANCE(own_module()?.0);
    let class_name = HSTRING::from(app(|a| {
        a.daw
            .as_ref()
            .map(|d| format!("AsioLinkProX-{}", d.pid))
            .unwrap_or_else(|| "AsioRustDesktopX64".into())
    }));
    let class = PCWSTR(class_name.as_ptr());
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: inst,
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hIcon: theme::icon(32),
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        ..Default::default()
    };
    // A pinned DLL can reopen its window after the DAW releases ASIO.
    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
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
        1240.min(GetSystemMetrics(SM_CXSCREEN) - 40),
        770.min(GetSystemMetrics(SM_CYSCREEN) - 85),
        None,
        None,
        Some(inst),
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
