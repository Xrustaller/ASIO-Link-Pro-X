//! First IASIO::init only. Use a native modal loop on the calling thread so
//! user selection is separate from the bounded wait for hardware startup.
use super::*;
use asio_link_host::{
    catalog,
    i18n::{messages, Language},
};
use std::cell::Cell;
use windows::core::GUID;

struct Choice {
    drivers: Vec<catalog::Entry>,
    wdm: bool,
    selected: Option<GUID>,
    language: Cell<Option<Language>>,
}

impl Choice {
    // The picker runs on the DAW thread. Keep its captions independent of the
    // mixer thread, which receives the same settings broadcast in either order.
    unsafe fn translate(&self, w: HWND) -> bool {
        let language = tool::saved_language();
        let previous = self.language.get();
        if previous == Some(language) {
            return true;
        }
        let lang = language.index();
        let prompt = if self.drivers.is_empty() {
            messages::NO_ASIO_DRIVERS[lang]
        } else {
            messages::SELECT_ASIO_X64[lang]
        };
        let combo =
            |msg, index, param| SendDlgItemMessageW(w, 10, msg, WPARAM(index), LPARAM(param)).0;
        let selected = combo(CB_GETCURSEL, 0, 0);
        let text = HSTRING::from(prompt);
        // Insert first so a failed allocation cannot shift the driver indices.
        if combo(CB_INSERTSTRING, 0, text.as_ptr() as isize) < 0 {
            return false;
        }
        if previous.is_some() {
            combo(CB_DELETESTRING, 1, 0);
            combo(CB_SETCURSEL, selected as usize, 0);
        }
        self.language.set(Some(language));
        for (id, label) in [
            (90, messages::SELECT_ASIO_DRIVER_PROMPT[lang]),
            (20, messages::ENABLE_ASIOVADPRO[lang]),
            (1, messages::OK[lang]),
            (2, messages::CANCEL[lang]),
        ] {
            let _ = SetDlgItemTextW(w, id, &HSTRING::from(label));
        }
        true
    }
}

unsafe extern "system" fn dialog(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(w, msg, wp, lp) {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(w, GWLP_USERDATA, lp.0);
        let data = &*(lp.0 as *const Choice);
        if !data.translate(w) {
            let _ = EndDialog(w, 0);
            return 1;
        }
        for driver in &data.drivers {
            let text = HSTRING::from(driver.name.as_str());
            let inserted = SendDlgItemMessageW(
                w,
                10,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(text.as_ptr() as isize),
            );
            if inserted.0 < 0 {
                let _ = EndDialog(w, 0);
                return 1;
            }
        }
        let index = data
            .drivers
            .iter()
            .position(|d| Some(d.id) == data.selected)
            .map_or(0, |i| i + 1);
        SendDlgItemMessageW(w, 10, CB_SETCURSEL, WPARAM(index), LPARAM(0));
        if let Ok(button) = GetDlgItem(Some(w), 1) {
            let _ = EnableWindow(button, index > 0);
        }
        SendDlgItemMessageW(w, 20, BM_SETCHECK, WPARAM(data.wdm as usize), LPARAM(0));
        return 1;
    }
    if tool::settings_changed(msg) {
        let data = GetWindowLongPtrW(w, GWLP_USERDATA) as *const Choice;
        if let Some(data) = data.as_ref() {
            data.translate(w);
        }
        return 1;
    }
    if msg == WM_CLOSE || (msg == WM_COMMAND && wp.0 & 65535 == 2) {
        let _ = EndDialog(w, 0);
        return 1;
    }
    if msg != WM_COMMAND {
        return 0;
    }
    let index = SendDlgItemMessageW(w, 10, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    match wp.0 & 65535 {
        10 if wp.0 >> 16 == CBN_SELCHANGE as usize => {
            if let Ok(button) = GetDlgItem(Some(w), 1) {
                let _ = EnableWindow(button, index > 0);
            }
        }
        1 if index > 0 => {
            let data = GetWindowLongPtrW(w, GWLP_USERDATA) as *mut Choice;
            (*data).wdm = SendDlgItemMessageW(w, 20, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1;
            let _ = EndDialog(w, index);
        }
        _ => return 0,
    }
    1
}

/// # Safety
/// The optional owner must be a live DAW window for the duration of the dialog.
pub unsafe fn choose_driver(
    owner: Option<HWND>,
    wdm: bool,
    selected: Option<GUID>,
) -> Option<(GUID, bool)> {
    let mut choice = Choice {
        drivers: catalog::drivers().unwrap_or_default(),
        wdm,
        selected,
        language: Cell::new(None),
    };
    let mut b = dialog_template::DialogTemplate::modal("ASIO Link Pro X", 260, 106, 9);
    b.control(0x82, 90, [10, 8, 240, 13], 0, "");
    b.control(
        0x85,
        10,
        [10, 25, 240, 130],
        WS_TABSTOP.0
            | WS_VSCROLL.0
            | CBS_DROPDOWNLIST as u32
            | CBS_HASSTRINGS as u32
            | CBS_OWNERDRAWFIXED as u32,
        "",
    );
    b.control(
        0x80,
        20,
        [10, 51, 240, 13],
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        "",
    );
    b.control(
        0x80,
        1,
        [76, 76, 84, 20],
        WS_TABSTOP.0 | WS_DISABLED.0 | BS_OWNERDRAW as u32,
        "",
    );
    b.control(
        0x80,
        2,
        [166, 76, 84, 20],
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        "",
    );
    let template = b.finish();
    let result = DialogBoxIndirectParamW(
        None,
        template.as_ptr().cast(),
        owner,
        Some(dialog),
        LPARAM((&raw mut choice) as isize),
    );
    let index = usize::try_from(result).ok()?.checked_sub(1)?;
    Some((choice.drivers.get(index)?.id, choice.wdm))
}
