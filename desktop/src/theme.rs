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

pub unsafe fn icon(px: i32) -> HICON {
    tray_icon(px, false)
}
pub unsafe fn tray_icon(px: i32, running: bool) -> HICON {
    let Ok(module) = own_module() else {
        return HICON::default();
    };
    LoadImageW(
        Some(HINSTANCE(module.0)),
        PCWSTR((101usize + usize::from(running)) as *const u16),
        IMAGE_ICON,
        px,
        px,
        LR_SHARED,
    )
    .map(|h| HICON(h.0))
    .unwrap_or_default()
}
pub unsafe fn caption(w: HWND) {
    for (kind, px) in [(ICON_SMALL, 16), (ICON_BIG, 32)] {
        let image = icon(px);
        SendMessageW(
            w,
            WM_SETICON,
            Some(WPARAM(kind as usize)),
            Some(LPARAM(image.0 as isize)),
        );
    }
    let dark = 1i32;
    let _ = DwmSetWindowAttribute(
        w,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark as *const i32).cast(),
        4,
    );
    let bg = color(PANEL);
    let _ = DwmSetWindowAttribute(w, DWMWA_CAPTION_COLOR, (&bg as *const COLORREF).cast(), 4);
}
thread_local! { static ITEMS: RefCell<Vec<String>> = const {RefCell::new(Vec::new())}; }
pub unsafe fn popup(w: HWND, items: Vec<String>) -> Option<usize> {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    popup_at(w, items, pt)
}

// Return the command itself so that adding a status line cannot shift the actions.
pub unsafe fn popup_with_header<T: Copy>(
    w: HWND,
    mut header: Vec<String>,
    commands: &[(T, &str)],
) -> Option<T> {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let header_len = header.len();
    header.push(String::new());
    let first_command = header.len();
    header.extend(commands.iter().map(|(_, label)| String::from(*label)));
    let row = popup_impl(w, header, pt, header_len)?;
    commands
        .get(row.checked_sub(first_command)?)
        .map(|&(cmd, _)| cmd)
}
pub unsafe fn popup_at(w: HWND, items: Vec<String>, pt: POINT) -> Option<usize> {
    popup_impl(w, items, pt, 0)
}
unsafe fn append_items(m: HMENU, items: &[String], header_len: usize) {
    for (i, s) in items.iter().enumerate() {
        if s.is_empty() {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            continue;
        }
        let flags = if i < header_len {
            MF_STRING | MF_GRAYED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(m, flags, i + 1, &HSTRING::from(s.replace('&', "&&")));
        let _ = SetMenuItemInfoW(
            m,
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
unsafe fn popup_impl(w: HWND, items: Vec<String>, pt: POINT, header_len: usize) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let m = CreatePopupMenu().ok()?;
    let brush = CreateSolidBrush(color(PANEL));
    let _ = SetMenuInfo(
        m,
        &MENUINFO {
            cbSize: size_of::<MENUINFO>() as u32,
            fMask: MIM_BACKGROUND,
            hbrBack: brush,
            ..Default::default()
        },
    );
    append_items(m, &items, header_len);
    let old = ITEMS.replace(items);
    let n = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, None, w, None).0;
    ITEMS.replace(old);
    let _ = DestroyMenu(m);
    let _ = DeleteObject(brush.into());
    (n > 0).then(|| n as usize - 1)
}
fn menu_text(id: u32) -> Vec<u16> {
    ITEMS.with(|items| {
        items
            .borrow()
            .get(id.wrapping_sub(1) as usize)
            .map(|s| s.encode_utf16().collect())
            .unwrap_or_default()
    })
}
unsafe fn menu_font(w: HWND) -> HFONT {
    CreateFontW(
        -scale(w, 13),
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
unsafe fn scale(w: HWND, x: i32) -> i32 {
    x * GetDpiForWindow(w).max(96) as i32 / 96
}
unsafe fn draw(w: HWND, d: &DRAWITEMSTRUCT) {
    let dc = d.hDC;
    let saved = SaveDC(dc);
    let button = d.CtlType == ODT_BUTTON;
    let info = button && d.CtlID == u32::from(INFO_BUTTON);
    let menu = d.CtlType == ODT_MENU;
    let font = if menu {
        menu_font(w)
    } else {
        HFONT(SendMessageW(d.hwndItem, WM_GETFONT, None, None).0 as _)
    };
    let _ = SelectObject(dc, font.into());
    let mut text = if menu {
        menu_text(d.itemID)
    } else if info {
        vec![b'i' as u16]
    } else if button {
        let mut b = [0u16; 256];
        let n = GetWindowTextW(d.hwndItem, &mut b);
        b[..n as usize].to_vec()
    } else {
        let id = WPARAM(d.itemID as usize);
        let len = SendMessageW(d.hwndItem, CB_GETLBTEXTLEN, Some(id), None).0;
        if len < 0 {
            Vec::new()
        } else {
            let mut b = vec![0u16; len as usize + 1];
            SendMessageW(
                d.hwndItem,
                CB_GETLBTEXT,
                Some(id),
                Some(LPARAM(b.as_mut_ptr() as isize)),
            );
            b.truncate(len as usize);
            b
        }
    };
    let disabled = d.itemState.0 & ODS_DISABLED.0 != 0;
    let active = !disabled && (d.itemState.0 & ODS_SELECTED.0 != 0);
    let focus = d.itemState.0 & ODS_FOCUS.0 != 0;
    let primary = button && d.CtlID == 1 && !disabled && !active;
    let bg = if primary {
        MINT
    } else if active {
        ACTIVE
    } else if menu {
        PANEL
    } else {
        FIELD
    };
    let fg = if disabled {
        0x8190a4
    } else if primary {
        BG
    } else if active || info {
        MINT
    } else {
        TEXT
    };
    let mut r = d.rcItem;
    let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
    let _ = SelectObject(dc, GetStockObject(DC_PEN));
    let _ = SetDCBrushColor(dc, color(if button { PANEL } else { bg }));
    FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
    if button {
        let _ = SetDCBrushColor(dc, color(bg));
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
            let size = (r.right - r.left).min(r.bottom - r.top) - scale(w, 4);
            r.left += (r.right - r.left - size) / 2;
            r.top += (r.bottom - r.top - size) / 2;
            r.right = r.left + size;
            r.bottom = r.top + size;
            let _ = Ellipse(dc, r.left, r.top, r.right, r.bottom);
        } else {
            let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, 7, 7);
        }
    } else {
        r.left += scale(w, if menu { 12 } else { 5 });
        r.right -= scale(w, 4);
    }
    let _ = SetBkMode(dc, TRANSPARENT);
    let _ = SetTextColor(dc, color(fg));
    if !text.is_empty() {
        DrawTextW(
            dc,
            &mut text,
            &mut r,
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
unsafe fn draw_popup_row(w: HWND, d: &DRAWITEMSTRUCT) -> bool {
    let r = d.rcItem;
    let width = r.right - r.left;
    let height = r.bottom - r.top;
    if width <= 0 || height <= 0 {
        return false;
    }
    let Some(row) = Surface::new(d.hDC, width, height) else {
        return false;
    };
    let mut item = *d;
    item.hDC = row.dc;
    item.rcItem = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    draw(w, &item);
    BitBlt(
        d.hDC,
        r.left,
        r.top,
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

pub unsafe fn handle(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    match msg {
        WM_INITDIALOG => {
            caption(w);
            for id in 1..=102 {
                if let Ok(child) = GetDlgItem(Some(w), id) {
                    let checkbox = GetWindowLongW(child, GWL_STYLE) & BS_TYPEMASK
                        == BS_AUTOCHECKBOX
                        && SendMessageW(child, WM_GETDLGCODE, None, None).0 as u32 & DLGC_BUTTON
                            != 0;
                    // Numeric IDs are local to each dialog. Only subclass an
                    // actual combo box in the settings and device pickers.
                    let combo = (10..=17).contains(&id) && {
                        let mut class = [0u16; 16];
                        let n = GetClassNameW(child, &mut class) as usize;
                        &class[..n] == w!("ComboBox").as_wide()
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
            let bg = if matches!(msg, WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX) {
                FIELD
            } else {
                PANEL
            };
            Some(control_brush(wp, bg, if heading { MINT } else { TEXT }))
        }
        WM_MEASUREITEM if lp.0 != 0 => {
            let m = &mut *(lp.0 as *mut MEASUREITEMSTRUCT);
            if m.CtlType == ODT_MENU {
                let dc = GetDC(Some(w));
                let font = menu_font(w);
                let old = SelectObject(dc, font.into());
                let mut size = windows::Win32::Foundation::SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &menu_text(m.itemID), &mut size);
                let _ = SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                ReleaseDC(Some(w), dc);
                m.itemWidth = (size.cx + scale(w, 24)).max(scale(w, 100)) as u32;
                m.itemHeight = scale(w, 26) as u32;
            } else if m.CtlType == ODT_COMBOBOX {
                m.itemHeight = scale(w, 20) as u32;
            } else {
                return None;
            }
            Some(1)
        }
        WM_DRAWITEM if lp.0 != 0 => {
            let d = &*(lp.0 as *const DRAWITEMSTRUCT);
            if !matches!(d.CtlType, ODT_MENU | ODT_BUTTON | ODT_COMBOBOX) {
                return None;
            }
            if d.CtlType == ODT_BUTTON || !draw_popup_row(w, d) {
                draw(w, d);
            }
            Some(1)
        }
        _ => None,
    }
}

// Keep the native auto-checkbox for input, accessibility and BM_* state.
// Themed buttons can ignore WM_CTLCOLORSTATIC and draw black text on PANEL.
unsafe fn draw_check(w: HWND, dc: HDC, r: &mut RECT, enabled: bool) {
    let state = SendMessageW(w, BM_GETSTATE, None, None).0 as u32;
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
    let size = scale(w, 13).min(r.bottom).min(r.right);
    let top = (r.bottom - size) / 2;
    let radius = scale(w, 5);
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
            x: x * size / 13,
            y: top + y * size / 13,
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
    r.left += size + scale(w, 4);
}

unsafe extern "system" fn field(
    w: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    is_checkbox: usize,
) -> LRESULT {
    let checkbox = is_checkbox != 0;
    match msg {
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(w, Some(field), id);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PRINT | WM_PRINTCLIENT | WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = if msg == WM_PAINT {
                BeginPaint(w, &mut ps)
            } else {
                HDC(wp.0 as _)
            };
            let saved = SaveDC(dc);
            let mut r = RECT::default();
            let _ = GetClientRect(w, &mut r);
            let _ = SelectObject(dc, GetStockObject(DC_BRUSH));
            let _ = SelectObject(dc, GetStockObject(DC_PEN));
            let _ = SetDCBrushColor(dc, color(PANEL));
            FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
            let enabled = IsWindowEnabled(w).as_bool();
            if checkbox {
                draw_check(w, dc, &mut r, enabled);
            } else {
                let _ = SetDCBrushColor(dc, color(FIELD));
                let _ = SetDCPenColor(dc, color(if GetFocus() == w { MINT } else { 0x35485c }));
                let _ = RoundRect(dc, 0, 0, r.right, r.bottom, 6, 6);
                r.left = scale(w, 7);
                r.right -= scale(w, 21);
                let x = r.right + scale(w, 10);
                let y = r.bottom / 2;
                let _ = SetDCPenColor(dc, color(DIM));
                let _ = MoveToEx(dc, x - 4, y - 2, None);
                let _ = LineTo(dc, x, y + 2);
                let _ = LineTo(dc, x + 5, y - 3);
            }
            let font = SendMessageW(w, WM_GETFONT, None, None);
            let _ = SelectObject(dc, HFONT(font.0 as _).into());
            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, color(if enabled { TEXT } else { DIM }));
            let mut label = [0u16; 512];
            let n = GetWindowTextW(w, &mut label) as usize;
            if n > 0 {
                DrawTextW(
                    dc,
                    &mut label[..n],
                    &mut r,
                    DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
                );
            }
            let _ = RestoreDC(dc, saved);
            if msg == WM_PAINT {
                let _ = EndPaint(w, &ps);
            }
            return LRESULT(0);
        }
        _ => (),
    }
    let result = DefSubclassProc(w, msg, wp, lp);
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
        let _ = InvalidateRect(Some(w), None, false);
    }
    result
}

#[cfg(test)]
pub(super) unsafe fn assert_static_colors(w: HWND, id: i32, background: u32, text: u32) {
    let child = GetDlgItem(Some(w), id).unwrap();
    let dc = CreateCompatibleDC(None);
    SendMessageW(
        w,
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
pub unsafe fn test_menu(w: HWND) {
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
    let mut m = MEASUREITEMSTRUCT {
        CtlType: ODT_MENU,
        itemID: 1,
        ..Default::default()
    };
    assert_eq!(
        SendMessageW(w, WM_MEASUREITEM, None, Some(LPARAM((&raw mut m) as isize))).0,
        1
    );
    assert!(m.itemHeight >= 26 && m.itemWidth >= 100);
    let screen = GetDC(Some(w));
    let dc = CreateCompatibleDC(Some(screen));
    let bmp = CreateCompatibleBitmap(screen, m.itemWidth as i32, m.itemHeight as i32);
    let prev = SelectObject(dc, bmp.into());
    let mut d = DRAWITEMSTRUCT {
        CtlType: ODT_MENU,
        itemID: 1,
        hDC: dc,
        rcItem: RECT {
            left: 0,
            top: 0,
            right: m.itemWidth as i32,
            bottom: m.itemHeight as i32,
        },
        ..Default::default()
    };
    for bg in [PANEL, ACTIVE] {
        assert_eq!(
            SendMessageW(w, WM_DRAWITEM, None, Some(LPARAM((&raw mut d) as isize))).0,
            1
        );
        assert_eq!(GetPixel(dc, 1, 1), color(bg));
        d.itemState = ODS_SELECTED;
    }
    let _ = SelectObject(dc, prev);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(dc);
    ReleaseDC(Some(w), screen);
    ITEMS.replace(old);
}
