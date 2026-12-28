use super::*;
use crate::dialog_template::DialogTemplate;
use std::cell::Cell;

const REFRESH: u16 = 3;
// Capture selectors come first, followed by playback selectors.
const FIRST_SELECTOR: u16 = 10;
const FIRST_EXCLUSIVE_SWITCH: u16 = 20;

fn selector_id(direction: usize, slot: usize) -> u16 {
    FIRST_SELECTOR + (direction * SLOTS + slot) as u16
}

pub(super) fn template() -> Vec<u32> {
    let mut template = DialogTemplate::new(
        tr!(WINDOWS_AUDIO_DEVICES).trim_end_matches('…'),
        [584, 166],
        9,
        DS_MODALFRAME as u32,
        WS_EX_COMPOSITED.0,
    );
    let combo = WS_TABSTOP.0
        | WS_VSCROLL.0
        | CBS_DROPDOWNLIST as u32
        | CBS_HASSTRINGS as u32
        | CBS_OWNERDRAWFIXED as u32;
    for (direction, x) in [12, 257].into_iter().enumerate() {
        template.control(
            DialogTemplate::STATIC,
            90 + direction as u16,
            [x, 10, 229, 13],
            0,
            "",
        );
        for slot in 0..SLOTS {
            let id = selector_id(direction, slot);
            let y = 28 + slot as u16 * 24;
            template.control(
                DialogTemplate::STATIC,
                50 + id,
                [x, y + 3, 17, 12],
                0,
                &format!("{:02}", slot + 1),
            );
            template.control(
                DialogTemplate::COMBO_BOX,
                id,
                [x + 19, y, 210, 138],
                combo,
                "",
            );
            if direction == PLAYBACK {
                template.control(
                    DialogTemplate::BUTTON,
                    FIRST_EXCLUSIVE_SWITCH + slot as u16,
                    [494, y + 1, 78, 14],
                    WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
                    tr!(WINDOWS_EXCLUSIVE),
                );
            }
        }
    }
    template.control(DialogTemplate::STATIC, 100, [12, 124, 560, 1], 0, "");
    for (id, x, width, text) in [
        (REFRESH, 12, 112, tr!(WINDOWS_REFRESH)),
        (1, 382, 92, tr!(OK)),
        (2, 480, 92, tr!(CANCEL)),
    ] {
        template.control(
            DialogTemplate::BUTTON,
            id,
            [x, 135, width, 20],
            WS_TABSTOP.0 | BS_OWNERDRAW as u32,
            text,
        );
    }
    template.finish()
}

unsafe fn display_exclusive(window: HWND, draft: &DeviceDraft, slot: usize) {
    let id = i32::from(FIRST_EXCLUSIVE_SWITCH) + slot as i32;
    let checked = WPARAM(usize::from(draft.exclusive_outputs[slot]));
    SendDlgItemMessageW(window, id, BM_SETCHECK, checked, LPARAM(0));
    if let Ok(button) = GetDlgItem(Some(window), id) {
        let _ = EnableWindow(button, draft.lists[PLAYBACK].slots[slot].is_some());
    }
}

unsafe fn display(
    window: HWND,
    direction: usize,
    list: &DeviceList,
    except: Option<usize>,
) -> Result<(), String> {
    let title = [tr!(WINDOWS_MICROPHONES), tr!(WINDOWS_SPEAKER)][direction];
    let heading = match list.notice {
        Some(notice) => format!("{title}  ·  {notice}"),
        None => title.to_owned(),
    };
    let _ = SetDlgItemTextW(window, 90 + direction as i32, &HSTRING::from(heading));
    for (slot, current) in list.slots.iter().enumerate() {
        if Some(slot) == except {
            continue;
        }
        let id = i32::from(selector_id(direction, slot));
        let send =
            |msg, arg, value| SendDlgItemMessageW(window, id, msg, WPARAM(arg), LPARAM(value)).0;
        let add = |text: &str| {
            let text = HSTRING::from(text);
            usize::try_from(send(CB_ADDSTRING, 0, text.as_ptr() as isize))
                .map_err(|_| tr!(WINDOWS_BAD_SETTINGS))
        };
        send(CB_RESETCONTENT, 0, 0);
        // Keep the drop-down wide enough for a device name and format at any DPI.
        const DROP_DOWN_INCHES: usize = 5;
        send(
            CB_SETDROPPEDWIDTH,
            GetDpiForWindow(window) as usize * DROP_DOWN_INCHES,
            0,
        );
        let mut pick = add(tr!(WINDOWS_FREE_SLOT))?;
        for choice in list.options(slot) {
            let index = add(&choice.label)?;
            if current
                .as_ref()
                .is_some_and(|port| port.id == choice.port.id)
            {
                pick = index;
            }
        }
        if send(CB_SETCURSEL, pick, 0) < 0 {
            return Err(tr!(WINDOWS_BAD_SETTINGS).into());
        }
    }
    Ok(())
}

pub(super) struct Picker {
    pub(super) draft: RefCell<DeviceDraft>,
    scan: fn(bool) -> Result<Vec<Endpoint>, String>,
    busy: Cell<bool>,
}

impl Picker {
    pub(super) fn new(scan: fn(bool) -> Result<Vec<Endpoint>, String>) -> Self {
        Self {
            draft: RefCell::new(app(|model| DeviceDraft::new(model))),
            scan,
            busy: Cell::new(false),
        }
    }

    unsafe fn refresh(&self, window: HWND) -> Result<(), String> {
        // MMDevice can pump messages. Never hold the app or the dialog's
        // draft across enumeration or a confirmation prompt.
        let devices = [true, false].map(self.scan);
        let mut draft = self.draft.borrow_mut();
        for (i, result) in devices.into_iter().enumerate() {
            draft.lists[i].refresh(result);
            display(window, i, &draft.lists[i], None)?;
        }
        for slot in 0..SLOTS {
            display_exclusive(window, &draft, slot);
        }
        Ok(())
    }

    unsafe fn change(&self, window: HWND, id: u16, code: u32) -> Result<(), String> {
        let send = |msg| SendDlgItemMessageW(window, id.into(), msg, WPARAM(0), LPARAM(0)).0;
        // A highlighted item can still be cancelled with Escape. Wait for
        // closeup before clearing the current device's exclusive setting.
        if code == CBN_SELCHANGE && send(CB_GETDROPPEDSTATE) != 0 {
            return Ok(());
        }
        let field_index = usize::from(id - FIRST_SELECTOR);
        let (direction, slot) = (field_index / SLOTS, field_index % SLOTS);
        let mut draft = self.draft.borrow_mut();
        let index = usize::try_from(send(CB_GETCURSEL)).map_err(|_| tr!(WINDOWS_UNAVAILABLE))?;
        draft.select(direction, slot, index)?;
        if direction == PLAYBACK {
            display_exclusive(window, &draft, slot);
        }
        // Keep focus while updating the other three fields.
        display(window, direction, &draft.lists[direction], Some(slot))
    }

    pub(super) fn apply(&self, confirm_change: impl FnOnce(&str) -> bool) -> Result<bool, String> {
        let next = app(|model| self.draft.borrow().plan(model))?;
        let prompt = self.draft.borrow().warning(&next);
        if prompt.is_some_and(|message| !confirm_change(&message)) {
            return Ok(false);
        }
        app(|model| {
            self.draft.borrow().check(model)?;
            model.accept_windows(next)
        })?;
        Ok(true)
    }
}

pub(super) unsafe extern "system" fn dialog(
    window: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> isize {
    if msg == WM_CTLCOLORSTATIC && GetDlgCtrlID(HWND(lp.0 as _)) == 100 {
        return theme::control_brush(wp, 0x35485d, TEXT);
    }
    if let Some(result) = theme::handle(window, msg, wp, lp) {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(window, GWLP_USERDATA, lp.0);
    } else if !matches!(msg, WM_CLOSE | WM_COMMAND) {
        return 0;
    }
    let Some(picker) = (GetWindowLongPtrW(window, GWLP_USERDATA) as *const Picker).as_ref() else {
        return 0;
    };
    if picker.busy.replace(true) {
        return 1;
    }
    let id = wp.0 as u16;
    let code = notification_code(wp);
    let result = if msg == WM_CLOSE || (msg == WM_COMMAND && id == 2) {
        let _ = EndDialog(window, 0);
        Ok(())
    } else if msg == WM_INITDIALOG || (id == REFRESH && code == BN_CLICKED) {
        picker.refresh(window)
    } else if (FIRST_SELECTOR..FIRST_SELECTOR + 2 * SLOTS as u16).contains(&id)
        && matches!(code, CBN_SELCHANGE | CBN_CLOSEUP)
    {
        picker.change(window, id, code)
    } else if (FIRST_EXCLUSIVE_SWITCH..FIRST_EXCLUSIVE_SWITCH + SLOTS as u16).contains(&id)
        && code == BN_CLICKED
    {
        let slot = usize::from(id - FIRST_EXCLUSIVE_SWITCH);
        let mut draft = picker.draft.borrow_mut();
        draft.exclusive_outputs[slot] = draft.lists[PLAYBACK].slots[slot].is_some()
            && SendDlgItemMessageW(window, id.into(), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1;
        Ok(())
    } else if id == 1 && code == BN_CLICKED {
        picker
            .apply(|message| confirm(window, message))
            .map(|accepted| {
                if accepted {
                    let _ = EndDialog(window, 1);
                }
            })
    } else {
        picker.busy.set(false);
        return 0;
    };
    if let Err(e) = result {
        alert(window, &e);
    }
    picker.busy.set(false);
    1
}

pub(crate) unsafe fn choose_devices(owner: HWND) -> Result<(), String> {
    let picker = Picker::new(wasapi::list);
    let data = template();
    let result = DialogBoxIndirectParamW(
        None,
        data.as_ptr().cast(),
        Some(owner),
        Some(dialog),
        LPARAM((&raw const picker) as isize),
    );
    if result < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}
