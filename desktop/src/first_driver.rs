//! First IASIO::init only. Use a native modal loop on the calling thread so
//! user selection is separate from the bounded wait for hardware startup.
use super::*;
use crate::dialog_template::DialogTemplate;
use asio_link_host::{
    catalog,
    i18n::{messages, Language},
};
use std::cell::Cell;
use windows::core::GUID;

const DRIVER_SELECTOR: i32 = 10;
const WDM_SWITCH: i32 = 20;

struct DriverChoice {
    drivers: Vec<catalog::Entry>,
    wdm: bool,
    selected: Option<GUID>,
    language: Cell<Option<Language>>,
}

impl DriverChoice {
    // The picker runs on the DAW thread. Keep its captions independent of the
    // mixer thread, which receives the same settings broadcast in either order.
    unsafe fn translate(&self, window: HWND) -> bool {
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
        let combo = |msg, index, param| {
            SendDlgItemMessageW(window, DRIVER_SELECTOR, msg, WPARAM(index), LPARAM(param)).0
        };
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
            (WDM_SWITCH, messages::ENABLE_ASIOVADPRO[lang]),
            (1, messages::OK[lang]),
            (2, messages::CANCEL[lang]),
        ] {
            let _ = SetDlgItemTextW(window, id, &HSTRING::from(label));
        }
        true
    }
}

unsafe extern "system" fn dialog(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(window, msg, wp, lp) {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, lp.0);
        let data = &*(lp.0 as *const DriverChoice);
        if !data.translate(window) {
            let _ = EndDialog(window, 0);
            return 1;
        }
        for driver in &data.drivers {
            let text = HSTRING::from(driver.name.as_str());
            let inserted = SendDlgItemMessageW(
                window,
                DRIVER_SELECTOR,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(text.as_ptr() as isize),
            );
            if inserted.0 < 0 {
                let _ = EndDialog(window, 0);
                return 1;
            }
        }
        // Item zero is the prompt. Only positive indices identify a driver.
        let index = data
            .drivers
            .iter()
            .position(|driver| Some(driver.id) == data.selected)
            .map_or(0, |i| i + 1);
        SendDlgItemMessageW(
            window,
            DRIVER_SELECTOR,
            CB_SETCURSEL,
            WPARAM(index),
            LPARAM(0),
        );
        if let Ok(button) = GetDlgItem(Some(window), 1) {
            let _ = EnableWindow(button, index > 0);
        }
        SendDlgItemMessageW(
            window,
            WDM_SWITCH,
            BM_SETCHECK,
            WPARAM(data.wdm as usize),
            LPARAM(0),
        );
        return 1;
    }
    if tool::settings_changed(msg) {
        let data = GetWindowLongPtrW(window, GWLP_USERDATA) as *const DriverChoice;
        if let Some(data) = data.as_ref() {
            data.translate(window);
        }
        return 1;
    }
    if msg == WM_CLOSE || (msg == WM_COMMAND && command_id(wp) == 2) {
        let _ = EndDialog(window, 0);
        return 1;
    }
    if msg != WM_COMMAND {
        return 0;
    }
    let index = SendDlgItemMessageW(window, DRIVER_SELECTOR, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
    match command_id(wp) {
        DRIVER_SELECTOR if notification_code(wp) == CBN_SELCHANGE => {
            if let Ok(button) = GetDlgItem(Some(window), 1) {
                let _ = EnableWindow(button, index > 0);
            }
        }
        1 if index > 0 => {
            let data = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut DriverChoice;
            (*data).wdm =
                SendDlgItemMessageW(window, WDM_SWITCH, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1;
            let _ = EndDialog(window, index);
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
    let mut choice = DriverChoice {
        drivers: catalog::drivers().unwrap_or_default(),
        wdm,
        selected,
        language: Cell::new(None),
    };
    let mut template = DialogTemplate::modal("ASIO Link Pro X", 260, 106, 9);
    template.control(DialogTemplate::STATIC, 90, [10, 8, 240, 13], 0, "");
    template.control(
        DialogTemplate::COMBO_BOX,
        DRIVER_SELECTOR as u16,
        [10, 25, 240, 130],
        WS_TABSTOP.0
            | WS_VSCROLL.0
            | CBS_DROPDOWNLIST as u32
            | CBS_HASSTRINGS as u32
            | CBS_OWNERDRAWFIXED as u32,
        "",
    );
    template.control(
        DialogTemplate::BUTTON,
        WDM_SWITCH as u16,
        [10, 51, 240, 13],
        WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
        "",
    );
    template.control(
        DialogTemplate::BUTTON,
        1,
        [76, 76, 84, 20],
        WS_TABSTOP.0 | WS_DISABLED.0 | BS_OWNERDRAW as u32,
        "",
    );
    template.control(
        DialogTemplate::BUTTON,
        2,
        [166, 76, 84, 20],
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        "",
    );
    let template = template.finish();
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
