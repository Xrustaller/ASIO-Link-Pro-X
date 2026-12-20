#![windows_subsystem = "windows"]
mod daw;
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
use model::*;
use std::{cell::RefCell, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use view::*;
use windows::{
    core::{w, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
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
    let dpi = GetDpiForWindow(win).max(96) as i32;
    (
        Layout {
            w: (r.right * 96 / dpi).max(1000),
            h: (r.bottom * 96 / dpi).max(628),
        },
        r.right.max(1),
        r.bottom.max(1),
    )
}
// The main window is owned by the UI thread. Cache only the drawing surface,
// never the frame contents: meters and routes are rendered on every WM_PAINT.
thread_local! {
    static SURFACE: RefCell<Option<Surface>> = const { RefCell::new(None) };
}
struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    size: (i32, i32),
}
impl Surface {
    unsafe fn new(screen: HDC, w: i32, h: i32) -> Option<Self> {
        let dc = CreateCompatibleDC(Some(screen));
        if dc.0.is_null() {
            return None;
        }
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        if bitmap.0.is_null() {
            let _ = DeleteDC(dc);
            return None;
        }
        let original = SelectObject(dc, bitmap.into());
        if original.0.is_null() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            return None;
        }
        Some(Self {
            dc,
            bitmap,
            original,
            size: (w, h),
        })
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.dc, self.original);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

unsafe fn draw_scaled(dc: HDC, l: Layout, w: i32, h: i32) {
    let _ = SetMapMode(dc, MM_ANISOTROPIC);
    let _ = SetWindowExtEx(dc, l.w, l.h, None);
    let _ = SetViewportExtEx(dc, w, h, None);
    app(|a| draw(dc, l, a));
    let _ = SetMapMode(dc, MM_TEXT);
}
unsafe fn paint(win: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let screen = BeginPaint(win, &mut ps);
    let (l, w, h) = layout(win);
    SURFACE.with_borrow_mut(|slot| {
        if slot.as_ref().is_none_or(|s| s.size != (w, h)) {
            *slot = Surface::new(screen, w, h);
        }
        if let Some(surface) = slot {
            draw_scaled(surface.dc, l, w, h);
            if BitBlt(screen, 0, 0, w, h, Some(surface.dc), 0, 0, SRCCOPY).is_ok() {
                return;
            }
            *slot = None;
        }
        // Allocation or copy failed. Paint directly and retry buffering next frame.
        draw_scaled(screen, l, w, h);
    });
    let _ = EndPaint(win, &ps);
}
unsafe fn alert(win: HWND, msg: &str) {
    parameter::notice(win, "ASIO Link Pro X", msg, false);
}
unsafe fn confirm(win: HWND, msg: &str) -> bool {
    parameter::notice(win, "ASIO Link Pro X", msg, true)
}
unsafe fn discard(win: HWND) -> bool {
    !app(|a| a.dirty())
        || confirm(
            win,
            asio_link_host::tr!(
                "Продолжить без сохранения изменений?",
                "Continue without saving changes?"
            ),
        )
}
unsafe fn file(win: HWND, mode: Action) {
    let save = mode != Action::Open;
    if mode != Action::SaveAs && !discard(win) {
        return;
    }
    let mut buf = vec![0u16; 32768];
    let filter: Vec<_> = if mode == Action::Create {
        asio_link_host::tr!("Профиль OAS\0*.oas\0\0", "OAS profile\0*.oas\0\0")
    } else if save {
        asio_link_host::tr!(
            "Профиль OAS\0*.oas\0Сессия ALP\0*.alp\0\0",
            "OAS profile\0*.oas\0ALP session\0*.alp\0\0"
        )
    } else {
        asio_link_host::tr!(
            "Профиль или сессия\0*.oas;*.alp\0\0",
            "Profile or session\0*.oas;*.alp\0\0"
        )
    }
    .encode_utf16()
    .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: win,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | if save {
                OFN_NOTESTFILECREATE
            } else {
                OFN_FILEMUSTEXIST
            },
        lpstrTitle: if mode == Action::Create {
            if asio_link_host::english() {
                w!("Create profile")
            } else {
                w!("Создать профиль")
            }
        } else if save {
            if asio_link_host::english() {
                w!("Save a new copy")
            } else {
                w!("Сохранить новую копию")
            }
        } else {
            if asio_link_host::english() {
                w!("Open profile or session")
            } else {
                w!("Открыть профиль или сессию")
            }
        },
        ..Default::default()
    };
    let ok = if save {
        GetSaveFileNameW(&mut dialog)
    } else {
        GetOpenFileNameW(&mut dialog)
    };
    if !ok.as_bool() {
        return;
    }
    let n = buf.iter().position(|&x| x == 0).unwrap_or(buf.len());
    let mut path = PathBuf::from(OsString::from_wide(&buf[..n]));
    if save && path.extension().is_none() {
        path.set_extension(if dialog.nFilterIndex == 2 {
            "ALP"
        } else {
            "OAS"
        });
    }
    if let Err(e) = app(|a| {
        match mode {
            Action::Create => a.create_profile(&path),
            Action::SaveAs => a.save_copy(&path),
            _ => a.load(&path),
        }
        .map(|_| {
            profiles::remember(a);
            daw::saved(a);
        })
    }) {
        alert(win, &e)
    }
}
use theme::popup as menu;
unsafe fn action(win: HWND, act: Action) {
    use Action::*;
    if app(|a| a.switching || (a.live.is_some() && matches!(act, Create | Source))) {
        return;
    }
    match act {
        ResetNetwork | ResetAsio | Devices | Record | Net(_) => devices::handle(win, act),
        Flow => app(|a| {
            a.flow = !a.flow;
            a.hover_bus = None;
        }),
        Audio => live::toggle(win),
        Tool => tool::show(win),
        Update => updates::open(win),
        Rack(id) => {
            if let Err(e) = app(|a| a.show_pair(id)) {
                alert(win, &e)
            }
        }
        Profiles => profiles::choose(win),
        Open | Create | SaveAs => file(win, act),
        Save => {
            if app(|a| a.path.is_none()) {
                file(win, SaveAs)
            } else if app(|a| a.dirty())
                && confirm(
                    win,
                    &app(|a| {
                        asio_link_host::local_format!(
                            "Сохранить изменения в «{}»?",
                            "Save changes to “{}”?",
                            a.label()
                        )
                    }),
                )
            {
                if let Err(e) = app(|a| a.save_current().map(|_| daw::saved(a))) {
                    alert(win, &e)
                }
            }
        }
        Undo => app(|a| a.undo()),
        Delete => app(|a| a.edit(-1)),
        List => {
            let names = app(|a| {
                a.routes
                    .iter()
                    .copied()
                    .map(|r| route_text(r, a.rack))
                    .collect::<Vec<_>>()
            });
            if let Some(i) = menu(win, names) {
                app(|a| {
                    let r = a.routes[i];
                    a.selected = Some(r);
                })
            }
        }
        Source => {
            if let Some(i) = menu(
                win,
                [
                    "ASIO IN",
                    "WDM IN",
                    "DAW OUT",
                    asio_link_host::tr!("Выключить тест", "Disable test"),
                ]
                .map(String::from)
                .to_vec(),
            ) {
                let n = if i == 3 {
                    None
                } else if let Some(j) =
                    menu(win, (0..32).map(|n| src_label(Some(i * 32 + n))).collect())
                {
                    Some(i * 32 + j)
                } else {
                    return;
                };
                app(|a| {
                    a.note.clear();
                    a.source = n;
                    a.measure()
                })
            }
        }
        Delay(4, _) => (),
        Master(_) | Gain | Delay(..) => parameter::ask(win, act),
        Map(g, k) => {
            if let Some(i) = menu(
                win,
                vec![
                    asio_link_host::tr!("Добавить связи 1–1", "Add 1–1 connections").into(),
                    asio_link_host::tr!("Очистить банк…", "Clear bank…").into(),
                ],
            ) {
                if i == 0
                    || confirm(
                        win,
                        asio_link_host::tr!(
                            "Очистить все связи этого банка?",
                            "Clear all routes in this bank?"
                        ),
                    )
                {
                    app(|a| a.map(g, k, i == 1))
                }
            }
        }
    }
    let _ = InvalidateRect(Some(win), None, false);
}
unsafe fn close_window(win: HWND) -> bool {
    if app(|a| a.dirty())
        && !confirm(
            win,
            asio_link_host::tr!("Выйти без сохранения?", "Exit without saving?"),
        )
    {
        return false;
    }
    if app(|a| a.live.is_some()) {
        live::stop(win)
    }
    tool::close();
    if app(|a| {
        if let Some(pending) = &mut a.finalizing {
            pending.closing = true;
            a.switching = true;
            true
        } else {
            false
        }
    }) {
        let _ = InvalidateRect(Some(win), None, false);
        return true;
    }
    let _ = DestroyWindow(win);
    true
}
#[cfg(test)]
thread_local! { static REDRAW_REQUESTED: std::cell::Cell<bool> = const {std::cell::Cell::new(false)}; }
unsafe extern "system" fn proc(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == devices::FLAC_TIMER {
        devices::poll_record(win);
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
        (
            l,
            (
                (lp.0 as i16 as i32) * l.w / w,
                ((lp.0 >> 16) as i16 as i32) * l.h / h,
            ),
        )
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
        WM_TIMER if wp.0 == endpoint_names::TIMER => {
            if app(|a| a.endpoints.tick(win)) {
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
        WM_PAINT => paint(win),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => redraw(),
        WM_DISPLAYCHANGE => {
            SURFACE.take();
            redraw();
        }
        WM_DPICHANGED => {
            SURFACE.take();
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
            app(|a| a.endpoints.select(win, None));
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
            if msg == WM_LBUTTONDBLCLK {
                app(|a| {
                    if let Some((r, _)) = l.wire(xy, a) {
                        a.selected = Some(r);
                        a.edit(-1);
                    }
                });
                redraw();
                return LRESULT(0);
            }
            if msg == WM_RBUTTONDOWN && app(|a| l.route_menu(xy, a)) {
                action(win, Action::List);
                redraw();
                return LRESULT(0);
            }
            let dragging = app(|a| {
                if let Some(p) = l.pin(xy, a) {
                    a.begin(p, None, xy)
                } else if let Some((r, p)) = l.wire(xy, a) {
                    a.begin(p, Some(r), xy)
                } else {
                    a.selected = None;
                    a.note.clear()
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
                shown | a.hover.take().is_some() | a.hover_bus.take().is_some()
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
                    std::mem::replace(&mut d.xy, xy) != xy
                } else {
                    let control = l.controls(a).into_iter().find(|c| inside(xy, c.0));
                    let hand = control.as_ref().is_some_and(|c| c.1.is_reset() && c.3);
                    if (hand || a.pressed_reset.is_some()) && IsWindowVisible(win).as_bool() {
                        if let Ok(cursor) =
                            LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW })
                        {
                            let _ = SetCursor(Some(cursor));
                        }
                    }
                    let hit = control.map(|c| c.1);
                    let pin = if hit.is_none() { l.pin(xy, a) } else { None };
                    let bus = pin.filter(|p| a.flow && p.bus());
                    let wdm = pin.filter(|p| matches!(p.0, 2 | 3));
                    if hit != a.hover || bus != a.hover_bus || wdm != a.endpoints.pin {
                        a.hover_bus = bus;
                        a.endpoints.select(win, wdm);
                        if hit.is_some() || bus.is_some() || wdm.is_some() {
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
                } else if a.drag.is_some() {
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
        asio_link_host::invite::RESUME_DAW => daw::resume(win, wp.0),
        WM_DESTROY => {
            SURFACE.take();
            tray::remove(win);
            PostQuitMessage(0)
        }
        _ => return DefWindowProcW(win, msg, wp, lp),
    }
    LRESULT(0)
}
unsafe fn run() -> windows::core::Result<()> {
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    tool::load_language();
    let mut a = App::new();
    let mut args = std::env::args_os().skip(1);
    let file = args.next().filter(|s| s != "--startup");
    let from_daw = file.as_deref() == Some(std::ffi::OsStr::new("--daw"));
    let auto = if from_daw {
        let Some(pid) = args.next().and_then(|s| s.to_str()?.parse::<u32>().ok()) else {
            return Ok(());
        };
        daw::load(&mut a, pid)?
    } else {
        let auto = tool::load(&mut a, file.is_none());
        profiles::startup(&mut a, file, auto)
    };
    STATE.with(|s| *s.borrow_mut() = Some(a));
    let win = create_window()?;
    tray::install(win);
    if from_daw {
        daw::startup(win, auto)?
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
fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--reset-settings")) {
        if let Err(e) = reset::run() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    unsafe {
        use windows::Win32::System::Com::*;
        if let Err(e) = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() {
            alert(HWND::default(), &e.to_string());
            return;
        }
        if let Err(e) = run() {
            alert(HWND::default(), &e.to_string())
        }
        drop(STATE.with(|s| s.borrow_mut().take()));
        CoUninitialize();
    }
}

unsafe fn create_window() -> windows::core::Result<HWND> {
    let inst = HINSTANCE(GetModuleHandleW(None)?.0);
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
    if RegisterClassW(&wc) == 0 {
        return Err(windows::core::Error::from_thread());
    }
    let win = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        &daw::title(),
        WS_OVERLAPPEDWINDOW,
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
