use super::*;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::{
    Graphics::Dwm::*,
    UI::Controls::{
        SetWindowTheme, BST_CHECKED, BST_HOT, DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED,
        ODS_FOCUS, ODS_SELECTED, ODT_BUTTON, ODT_COMBOBOX, ODT_MENU,
    },
};
pub(super) const PANEL: u32 = 0x151d29;
const FIELD: u32 = 0x1d2a39;
const ACTIVE: u32 = 0x21483f;
pub const INFO_BUTTON: u16 = 58;
// Resource IDs in product.rc. LoadImageW expects MAKEINTRESOURCE-style pointers.
const IDLE_ICON: usize = 101;
const RUNNING_ICON: usize = 102;

pub unsafe fn icon(px: i32) -> HICON {
    tray_icon(px, false)
}

pub unsafe fn tray_icon(px: i32, running: bool) -> HICON {
    let Ok(module) = own_module() else {
        return HICON::default();
    };
    let resource_id = if running { RUNNING_ICON } else { IDLE_ICON };
    LoadImageW(
        Some(HINSTANCE(module.0)),
        PCWSTR(resource_id as *const u16),
        IMAGE_ICON,
        px,
        px,
        LR_SHARED,
    )
    .map(|icon_handle| HICON(icon_handle.0))
    .unwrap_or_default()
}

pub unsafe fn caption(window: HWND) {
    for (kind, px) in [(ICON_SMALL, 16), (ICON_BIG, 32)] {
        let image = icon(px);
        SendMessageW(
            window,
            WM_SETICON,
            Some(WPARAM(kind as usize)),
            Some(LPARAM(image.0 as isize)),
        );
    }
    let dark = 1i32;
    let _ = DwmSetWindowAttribute(
        window,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark as *const i32).cast(),
        size_of_val(&dark) as u32,
    );
    let background = color(PANEL);
    let _ = DwmSetWindowAttribute(
        window,
        DWMWA_CAPTION_COLOR,
        (&background as *const COLORREF).cast(),
        size_of_val(&background) as u32,
    );
}

thread_local! { static ITEMS: RefCell<Vec<String>> = const {RefCell::new(Vec::new())}; }
pub unsafe fn popup(window: HWND, items: Vec<String>) -> Option<usize> {
    let mut cursor = POINT::default();
    let _ = GetCursorPos(&mut cursor);
    popup_at(window, items, cursor)
}

// Return the command itself so that adding a status line cannot shift the actions.
pub unsafe fn popup_with_header<T: Copy>(
    window: HWND,
    mut header: Vec<String>,
    commands: &[(T, &str)],
) -> Option<T> {
    let mut cursor = POINT::default();
    let _ = GetCursorPos(&mut cursor);
    let header_len = header.len();
    header.push(String::new());
    let first_command = header.len();
    header.extend(commands.iter().map(|(_, label)| String::from(*label)));
    let row = popup_impl(window, header, cursor, header_len)?;
    commands
        .get(row.checked_sub(first_command)?)
        .map(|&(cmd, _)| cmd)
}

pub unsafe fn popup_at(window: HWND, items: Vec<String>, cursor: POINT) -> Option<usize> {
    popup_impl(window, items, cursor, 0)
}

unsafe fn append_items(menu: HMENU, items: &[String], header_len: usize) {
    for (i, label) in items.iter().enumerate() {
        if label.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            continue;
        }
        let flags = if i < header_len {
            MF_STRING | MF_GRAYED
        } else {
            MF_STRING
        };
        // TrackPopupMenu reserves zero for cancellation. Keep row indices even for separators.
        let _ = AppendMenuW(menu, flags, i + 1, &HSTRING::from(label.replace('&', "&&")));
        let _ = SetMenuItemInfoW(
            menu,
            i as u32,
            true,
            &MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE,
                fType: MFT_OWNERDRAW,
                ..Default::default()
            },
        );
    }
}

unsafe fn popup_impl(
    window: HWND,
    items: Vec<String>,
    cursor: POINT,
    header_len: usize,
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let menu = CreatePopupMenu().ok()?;
    let brush = CreateSolidBrush(color(PANEL));
    let _ = SetMenuInfo(
        menu,
        &MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: brush,
            ..Default::default()
        },
    );
    append_items(menu, &items, header_len);
    // The modal menu can re-enter another popup. Restore the outer labels afterwards.
    let old = ITEMS.replace(items);
    let command_id = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY,
        cursor.x,
        cursor.y,
        None,
        window,
        None,
    )
    .0;
    ITEMS.replace(old);
    let _ = DestroyMenu(menu);
    let _ = DeleteObject(brush.into());
    (command_id > 0).then(|| command_id as usize - 1)
}

fn menu_text(id: u32) -> Vec<u16> {
    ITEMS.with(|items| {
        items
            .borrow()
            .get(id.wrapping_sub(1) as usize)
            .map(|label| label.encode_utf16().collect())
            .unwrap_or_default()
    })
}

unsafe fn menu_font(window: HWND) -> HFONT {
    CreateFontW(
        -scale(window, 13),
        0,
        0,
        0,
        500,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        w!("Segoe UI"),
    )
}

unsafe fn scale(window: HWND, logical_pixels: i32) -> i32 {
    const BASE_DPI: u32 = 96;
    logical_pixels * GetDpiForWindow(window).max(BASE_DPI) as i32 / BASE_DPI as i32
}

unsafe fn draw(window: HWND, item: &DRAWITEMSTRUCT) {
    let dc = item.hDC;
    let saved = SaveDC(dc);
    let button = item.CtlType == ODT_BUTTON;
    let info = button && item.CtlID == u32::from(INFO_BUTTON);
    let menu = item.CtlType == ODT_MENU;
    let font = if menu {
        menu_font(window)
    } else {
        HFONT(SendMessageW(item.hwndItem, WM_GETFONT, None, None).0 as _)
    };
    let _ = SelectObject(dc, font.into());
    let mut text = if menu {
        menu_text(item.itemID)
    } else if info {
        vec![b'i' as u16]
    } else if button {
        let mut buffer = [0u16; 256];
        let length = GetWindowTextW(item.hwndItem, &mut buffer);
        buffer[..length as usize].to_vec()
    } else {
        let id = WPARAM(item.itemID as usize);
        let len = SendMessageW(item.hwndItem, CB_GETLBTEXTLEN, Some(id), None).0;
        if len < 0 {
            Vec::new()
        } else {
            let mut buffer = vec![0u16; len as usize + 1];
            SendMessageW(
                item.hwndItem,
                CB_GETLBTEXT,
                Some(id),
                Some(LPARAM(buffer.as_mut_ptr() as isize)),
            );
            buffer.truncate(len as usize);
            buffer
        }
    };
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let active = !disabled && (item.itemState.0 & ODS_SELECTED.0 != 0);
    let focus = item.itemState.0 & ODS_FOCUS.0 != 0;
    let primary = button && item.CtlID == 1 && !disabled && !active;
    let background = if primary {
        MINT
    } else if active {
        ACTIVE
    } else if menu {
        PANEL
    } else {
        FIELD
    };
    let foreground = if disabled {
        0x8190a4
    } else if primary {
        BG
    } else if active || info {
        MINT
    } else {
        TEXT
    };
    let mut bounds = item.rcItem;
    let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
    let _ = SelectObject(dc, GetStockObject(DC_PEN));
    let _ = SetDCBrushColor(dc, color(if button { PANEL } else { background }));
    FillRect(dc, &bounds, HBRUSH(GetStockObject(DC_BRUSH).0));
    if button {
        let _ = SetDCBrushColor(dc, color(background));
        let _ = SetDCPenColor(
            dc,
            color(if focus {
                TEXT
            } else if primary || info {
                MINT
            } else {
                0x35485c
            }),
        );
        if info {
            let size =
                (bounds.right - bounds.left).min(bounds.bottom - bounds.top) - scale(window, 4);
            bounds.left += (bounds.right - bounds.left - size) / 2;
            bounds.top += (bounds.bottom - bounds.top - size) / 2;
            bounds.right = bounds.left + size;
            bounds.bottom = bounds.top + size;
            let _ = Ellipse(dc, bounds.left, bounds.top, bounds.right, bounds.bottom);
        } else {
            let _ = RoundRect(
                dc,
                bounds.left,
                bounds.top,
                bounds.right,
                bounds.bottom,
                7,
                7,
            );
        }
    } else {
        bounds.left += scale(window, if menu { 12 } else { 5 });
        bounds.right -= scale(window, 4);
    }
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SetTextColor(dc, color(foreground));
    if !text.is_empty() {
        DrawTextW(
            dc,
            &mut text,
            &mut bounds,
            DT_NOPREFIX
                | DT_SINGLELINE
                | DT_VCENTER
                | DT_END_ELLIPSIS
                | if button { DT_CENTER } else { DT_LEFT },
        );
    }
    let _ = RestoreDC(dc, saved);
    if menu {
        let _ = DeleteObject(font.into());
    }
}

// Popup windows are outside the dialog's composited area.
unsafe fn draw_buffered_row(window: HWND, item: &DRAWITEMSTRUCT) -> bool {
    let bounds = item.rcItem;
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    if width <= 0 || height <= 0 {
        return false;
    }
    let Some(row) = Surface::new(item.hDC, width, height) else {
        return false;
    };
    // Render in row-local coordinates, then copy to the original owner-draw DC.
    let mut buffered_item = *item;
    buffered_item.hDC = row.dc;
    buffered_item.rcItem = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    draw(window, &buffered_item);
    BitBlt(
        item.hDC,
        bounds.left,
        bounds.top,
        width,
        height,
        Some(row.dc),
        0,
        0,
        SRCCOPY,
    )
    .is_ok()
}

pub(super) unsafe fn control_brush(wp: WPARAM, background: u32, text: u32) -> isize {
    let dc = HDC(wp.0 as _);
    let _ = SetBkColor(dc, color(background));
    let _ = SetTextColor(dc, color(text));
    let _ = SetDCBrushColor(dc, color(background));
    GetStockObject(DC_BRUSH).0 as isize
}

pub unsafe fn handle(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    match msg {
        WM_INITDIALOG => {
            caption(window);
            // Standard dialogs use IDs up to 102 (the apply-to-all checkbox).
            for id in 1..=102 {
                if let Ok(child) = GetDlgItem(Some(window), id) {
                    let checkbox = GetWindowLongW(child, GWL_STYLE) & BS_TYPEMASK
                        == BS_AUTOCHECKBOX
                        && SendMessageW(child, WM_GETDLGCODE, None, None).0 as u32 & DLGC_BUTTON
                            != 0;
                    // Numeric IDs are local to each dialog. Only subclass an
                    // actual combo box in the settings and device pickers.
                    let combo = (10..=17).contains(&id) && {
                        let mut class = [0u16; 16];
                        let class_length = GetClassNameW(child, &mut class) as usize;
                        &class[..class_length] == w!("ComboBox").as_wide()
                    };
                    if checkbox || combo {
                        let _ = SetWindowSubclass(child, Some(field), 1, usize::from(checkbox));
                    }
                    let _ = SetWindowTheme(child, w!("DarkMode_Explorer"), PCWSTR::null());
                }
            }
            None
        }
        WM_CTLCOLORDLG | WM_CTLCOLORBTN | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT
        | WM_CTLCOLORLISTBOX => {
            let heading =
                msg == WM_CTLCOLORSTATIC && (90..=96).contains(&GetDlgCtrlID(HWND(lp.0 as _)));
            let background = if matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX) {
                FIELD
            } else {
                PANEL
            };
            Some(control_brush(
                wp,
                background,
                if heading { MINT } else { TEXT },
            ))
        }
        WM_MEASUREITEM if lp.0 != 0 => {
            let measurement = &mut *(lp.0 as *mut MEASUREITEMSTRUCT);
            if measurement.CtlType == ODT_MENU {
                let dc = GetDC(Some(window));
                let font = menu_font(window);
                let old = SelectObject(dc, font.into());
                let mut size = windows::Win32::Foundation::SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &menu_text(measurement.itemID), &mut size);
                let _ = SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                ReleaseDC(Some(window), dc);
                measurement.itemWidth =
                    (size.cx + scale(window, 24)).max(scale(window, 100)) as u32;
                measurement.itemHeight = scale(window, 26) as u32;
            } else if measurement.CtlType == ODT_COMBOBOX {
                measurement.itemHeight = scale(window, 20) as u32;
            } else {
                return None;
            }
            Some(1)
        }
        WM_DRAWITEM if lp.0 != 0 => {
            let item = &*(lp.0 as *const DRAWITEMSTRUCT);
            if !matches!(item.CtlType, ODT_MENU | ODT_BUTTON | ODT_COMBOBOX) {
                return None;
            }
            if item.CtlType == ODT_BUTTON || !draw_buffered_row(window, item) {
                draw(window, item);
            }
            Some(1)
        }
        _ => None,
    }
}

// Keep the native auto-checkbox for input, accessibility and BM_* state.
// Themed buttons can ignore WM_CTLCOLORSTATIC and draw black text on PANEL.
unsafe fn draw_check(window: HWND, dc: HDC, bounds: &mut RECT, enabled: bool) {
    let state = SendMessageW(window, BM_GETSTATE, None, None).0 as u32;
    let checked = state & BST_CHECKED.0 != 0;
    let pressed = state & BST_PUSHED != 0;
    let accent = if !enabled {
        DIM
    } else if pressed {
        TEXT
    } else {
        MINT
    };
    let border = if enabled && state & BST_FOCUS != 0 {
        TEXT
    } else if checked || state & (BST_PUSHED | BST_HOT) != 0 {
        accent
    } else if enabled {
        DIM
    } else {
        0x536377
    };
    // Tick vertices below use a 13 × 13 design grid, scaled to the actual checkbox.
    const CHECKBOX_GRID: i32 = 13;
    let size = scale(window, CHECKBOX_GRID)
        .min(bounds.bottom)
        .min(bounds.right);
    let top = (bounds.bottom - size) / 2;
    let radius = scale(window, 5);
    let fill = if checked {
        accent
    } else if pressed {
        ACTIVE
    } else {
        FIELD
    };
    let _ = SetDCPenColor(dc, color(border));
    let _ = SetDCBrushColor(dc, color(fill));
    let _ = RoundRect(dc, 0, top, size, top + size, radius, radius);
    if checked {
        let point = |x, y| POINT {
            x: x * size / CHECKBOX_GRID,
            y: top + y * size / CHECKBOX_GRID,
        };
        let _ = SetDCPenColor(dc, color(BG));
        let _ = SetDCBrushColor(dc, color(BG));
        let _ = Polygon(
            dc,
            &[
                point(2, 6),
                point(3, 5),
                point(5, 7),
                point(10, 2),
                point(11, 3),
                point(5, 9),
            ],
        );
    }
    bounds.left += size + scale(window, 4);
}

unsafe extern "system" fn field(
    window: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    is_checkbox: usize,
) -> LRESULT {
    let checkbox = is_checkbox != 0;
    match msg {
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(window, Some(field), id);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PRINT | WM_PRINTCLIENT | WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = if msg == WM_PAINT {
                BeginPaint(window, &mut paint)
            } else {
                HDC(wp.0 as _)
            };
            let saved = SaveDC(dc);
            let mut bounds = RECT::default();
            let _ = GetClientRect(window, &mut bounds);
            let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
            let _ = SelectObject(dc, GetStockObject(DC_PEN));
            let _ = SetDCBrushColor(dc, color(PANEL));
            FillRect(dc, &bounds, HBRUSH(GetStockObject(DC_BRUSH).0));
            let enabled = IsWindowEnabled(window).as_bool();
            if checkbox {
                draw_check(window, dc, &mut bounds, enabled);
            } else {
                let _ = SetDCBrushColor(dc, color(FIELD));
                let _ = SetDCPenColor(
                    dc,
                    color(if GetFocus() == window { MINT } else { 0x35485c }),
                );
                let _ = RoundRect(dc, 0, 0, bounds.right, bounds.bottom, 6, 6);
                bounds.left = scale(window, 7);
                // Reserve the right-hand strip for the combo arrow before drawing text.
                bounds.right -= scale(window, 21);
                let x = bounds.right + scale(window, 10);
                let y = bounds.bottom / 2;
                let _ = SetDCPenColor(dc, color(DIM));
                let _ = MoveToEx(dc, x - 4, y - 2, None);
                let _ = LineTo(dc, x, y + 2);
                let _ = LineTo(dc, x + 5, y - 3);
            }
            let font = SendMessageW(window, WM_GETFONT, None, None);
            let _ = SelectObject(dc, HFONT(font.0 as _).into());
            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, color(if enabled { TEXT } else { DIM }));
            let mut label = [0u16; 512];
            let length = GetWindowTextW(window, &mut label) as usize;
            if length > 0 {
                DrawTextW(
                    dc,
                    &mut label[..length],
                    &mut bounds,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            let _ = RestoreDC(dc, saved);
            if msg == WM_PAINT {
                let _ = EndPaint(window, &paint);
            }
            return LRESULT(0);
        }
        _ => (),
    }
    let result = DefSubclassProc(window, msg, wp, lp);
    if matches!(
        msg,
        WM_SETFOCUS
            | WM_KILLFOCUS
            | CB_SETCURSEL
            | BM_SETCHECK
            | BM_SETSTATE
            | WM_SETTEXT
            | WM_THEMECHANGED
            | WM_ENABLE
            | WM_KEYDOWN
            | WM_LBUTTONUP
            | WM_MOUSEWHEEL
            | WM_COMMAND
    ) {
        let _ = InvalidateRect(Some(window), None, false);
    }
    result
}

#[cfg(test)]
pub(super) unsafe fn assert_static_colors(window: HWND, id: i32, background: u32, text: u32) {
    let child = GetDlgItem(Some(window), id).unwrap();
    let dc = CreateCompatibleDC(None);
    SendMessageW(
        window,
        WM_CTLCOLORSTATIC,
        Some(WPARAM(dc.0 as usize)),
        Some(LPARAM(child.0 as isize)),
    );
    let actual = (GetBkColor(dc), GetDCBrushColor(dc), GetTextColor(dc));
    let _ = DeleteDC(dc);
    assert_eq!(
        actual,
        (color(background), color(background), color(text)),
        "control {id}"
    );
}

#[cfg(test)]
pub unsafe fn test_menu(window: HWND) {
    let menu = CreatePopupMenu().unwrap();
    append_items(
        menu,
        &[
            "Title".into(),
            "Status".into(),
            String::new(),
            "Open".into(),
        ],
        2,
    );
    assert_eq!(GetMenuItemCount(Some(menu)), 4);
    for i in [0, 1, 3] {
        let flags = GetMenuState(menu, i, MF_BYPOSITION);
        assert_ne!(flags, u32::MAX);
        assert_eq!(flags & (MF_GRAYED | MF_DISABLED).0 != 0, i < 2);
    }
    DestroyMenu(menu).unwrap();
    let old = ITEMS.replace(vec!["ASIO DRIVER IN".into()]);
    let mut measurement = MEASUREITEMSTRUCT {
        CtlType: ODT_MENU,
        itemID: 1,
        ..Default::default()
    };
    assert_eq!(
        SendMessageW(
            window,
            WM_MEASUREITEM,
            None,
            Some(LPARAM((&raw mut measurement) as isize))
        )
        .0,
        1
    );
    assert!(measurement.itemHeight >= 26 && measurement.itemWidth >= 100);
    let screen = GetDC(Some(window));
    let dc = CreateCompatibleDC(Some(screen));
    let bmp = CreateCompatibleBitmap(
        screen,
        measurement.itemWidth as i32,
        measurement.itemHeight as i32,
    );
    let prev = SelectObject(dc, bmp.into());
    let mut item = DRAWITEMSTRUCT {
        CtlType: ODT_MENU,
        itemID: 1,
        hDC: dc,
        rcItem: RECT {
            left: 0,
            top: 0,
            right: measurement.itemWidth as i32,
            bottom: measurement.itemHeight as i32,
        },
        ..Default::default()
    };
    for background in [PANEL, ACTIVE] {
        assert_eq!(
            SendMessageW(
                window,
                WM_DRAWITEM,
                None,
                Some(LPARAM((&raw mut item) as isize))
            )
            .0,
            1
        );
        assert_eq!(GetPixel(dc, 1, 1), color(background));
        item.itemState = ODS_SELECTED;
    }
    let _ = SelectObject(dc, prev);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(dc);
    ReleaseDC(Some(window), screen);
    ITEMS.replace(old);
}
