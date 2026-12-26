use super::*;
use crate::dialog_template::DialogTemplate;
use std::cell::Cell;

const REFRESH: u16 = 3;
const FIRST: u16 = 10;
const EXCLUSIVE: u16 = 20;

fn field(direction: usize, slot: usize) -> u16 {
    FIRST + (direction * SLOTS + slot) as u16
}

pub(super) fn template() -> Vec<u32> {
    let mut b = DialogTemplate::new(
        tr!(WINDOWS_AUDIO_DEVICES).trim_end_matches('…'),
        [584, 194],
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
        b.control(0x82, 90 + direction as u16, [x, 10, 229, 13], 0, "");
        for slot in 0..SLOTS {
            let id = field(direction, slot);
            let y = 28 + slot as u16 * 24;
            b.control(
                0x82,
                50 + id,
                [x, y + 3, 17, 12],
                0,
                &format!("{:02}", slot + 1),
            );
            b.control(0x85, id, [x + 19, y, 210, 138], combo, "");
            if direction == 1 {
                b.control(
                    0x80,
                    EXCLUSIVE + slot as u16,
                    [494, y + 1, 78, 14],
                    WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
                    tr!(WINDOWS_EXCLUSIVE),
                );
            }
        }
    }
    b.control(0x82, 97, [12, 120, 560, 13], 0, tr!(WINDOWS_EXCLUSIVE_HELP));
    b.control(
        0x82,
        98,
        [12, 133, 560, 13],
        0,
        tr!(WINDOWS_EXCLUSIVE_LIMITS),
    );
    b.control(0x82, 100, [12, 152, 560, 1], 0, "");
    for (id, x, width, text) in [
        (REFRESH, 12, 112, tr!(WINDOWS_REFRESH)),
        (1, 382, 92, tr!(OK)),
        (2, 480, 92, tr!(CANCEL)),
    ] {
        b.control(
            0x80,
            id,
            [x, 163, width, 20],
            WS_TABSTOP.0 | BS_OWNERDRAW as u32,
            text,
        );
    }
    b.finish()
}

unsafe fn display_exclusive(w: HWND, draft: &Draft, slot: usize) {
    let id = i32::from(EXCLUSIVE) + slot as i32;
    let checked = WPARAM(usize::from(draft.exclusive_outputs[slot]));
    SendDlgItemMessageW(w, id, BM_SETCHECK, checked, LPARAM(0));
    if let Ok(button) = GetDlgItem(Some(w), id) {
        let _ = EnableWindow(button, draft.lists[1].slots[slot].is_some());
    }
}

unsafe fn display(
    w: HWND,
    direction: usize,
    list: &List,
    except: Option<usize>,
) -> Result<(), String> {
    let title = [tr!(WINDOWS_MICROPHONES), tr!(WINDOWS_SPEAKER)][direction];
    let heading = match list.notice {
        Some(notice) => format!("{title}  ·  {notice}"),
        None => title.to_owned(),
    };
    let _ = SetDlgItemTextW(w, 90 + direction as i32, &HSTRING::from(heading));
    for (slot, current) in list.slots.iter().enumerate() {
        if Some(slot) == except {
            continue;
        }
        let id = i32::from(field(direction, slot));
        let send = |msg, arg, value| SendDlgItemMessageW(w, id, msg, WPARAM(arg), LPARAM(value)).0;
        let add = |s: &str| {
            let text = HSTRING::from(s);
            usize::try_from(send(CB_ADDSTRING, 0, text.as_ptr() as isize))
                .map_err(|_| tr!(WINDOWS_BAD_SETTINGS))
        };
        send(CB_RESETCONTENT, 0, 0);
        send(CB_SETDROPPEDWIDTH, GetDpiForWindow(w) as usize * 5, 0);
        let mut pick = add(tr!(WINDOWS_FREE_SLOT))?;
        for choice in list.options(slot) {
            let index = add(&choice.label)?;
            if current.as_ref().is_some_and(|p| p.id == choice.port.id) {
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
    pub(super) draft: RefCell<Draft>,
    scan: fn(bool) -> Result<Vec<Endpoint>, String>,
    busy: Cell<bool>,
}

impl Picker {
    pub(super) fn new(scan: fn(bool) -> Result<Vec<Endpoint>, String>) -> Self {
        Self {
            draft: RefCell::new(app(|a| Draft::new(a))),
            scan,
            busy: Cell::new(false),
        }
    }

    unsafe fn refresh(&self, w: HWND) -> Result<(), String> {
        // MMDevice can pump messages. Never hold the app or the dialog's
        // draft across enumeration or a confirmation prompt.
        let devices = [true, false].map(self.scan);
        let mut draft = self.draft.borrow_mut();
        for (i, result) in devices.into_iter().enumerate() {
            draft.lists[i].refresh(result);
            display(w, i, &draft.lists[i], None)?;
        }
        for slot in 0..SLOTS {
            display_exclusive(w, &draft, slot);
        }
        Ok(())
    }

    unsafe fn change(&self, w: HWND, id: u16, code: u32) -> Result<(), String> {
        let send = |msg| SendDlgItemMessageW(w, id.into(), msg, WPARAM(0), LPARAM(0)).0;
        // A highlighted item can still be cancelled with Escape. Wait for
        // closeup before clearing the current device's exclusive setting.
        if code == CBN_SELCHANGE && send(CB_GETDROPPEDSTATE) != 0 {
            return Ok(());
        }
        let i = usize::from(id - FIRST);
        let (direction, slot) = (i / SLOTS, i % SLOTS);
        let mut draft = self.draft.borrow_mut();
        let index = usize::try_from(send(CB_GETCURSEL)).map_err(|_| tr!(WINDOWS_UNAVAILABLE))?;
        draft.select(direction, slot, index)?;
        if direction == 1 {
            display_exclusive(w, &draft, slot);
        }
        // Keep focus while updating the other three fields.
        display(w, direction, &draft.lists[direction], Some(slot))
    }

    pub(super) fn apply(&self, confirm_change: impl FnOnce(&str) -> bool) -> Result<bool, String> {
        let next = app(|a| self.draft.borrow().plan(a))?;
        let prompt = self.draft.borrow().warning(&next);
        if prompt.is_some_and(|message| !confirm_change(&message)) {
            return Ok(false);
        }
        app(|a| {
            self.draft.borrow().check(a)?;
            a.accept_windows(next)
        })?;
        Ok(true)
    }
}

pub(super) unsafe extern "system" fn dialog(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_CTLCOLORSTATIC && GetDlgCtrlID(HWND(lp.0 as _)) == 100 {
        return theme::control_brush(wp, 0x35485d, TEXT);
    }
    if let Some(result) = theme::handle(w, msg, wp, lp) {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(w, GWLP_USERDATA, lp.0);
    } else if !matches!(msg, WM_CLOSE | WM_COMMAND) {
        return 0;
    }
    let Some(picker) = (GetWindowLongPtrW(w, GWLP_USERDATA) as *const Picker).as_ref() else {
        return 0;
    };
    if picker.busy.replace(true) {
        return 1;
    }
    let id = wp.0 as u16;
    let code = (wp.0 >> 16) as u32;
    let result = if msg == WM_CLOSE || (msg == WM_COMMAND && id == 2) {
        let _ = EndDialog(w, 0);
        Ok(())
    } else if msg == WM_INITDIALOG || (id == REFRESH && code == BN_CLICKED) {
        picker.refresh(w)
    } else if (FIRST..FIRST + 2 * SLOTS as u16).contains(&id)
        && matches!(code, CBN_SELCHANGE | CBN_CLOSEUP)
    {
        picker.change(w, id, code)
    } else if (EXCLUSIVE..EXCLUSIVE + SLOTS as u16).contains(&id) && code == BN_CLICKED {
        let slot = usize::from(id - EXCLUSIVE);
        let mut draft = picker.draft.borrow_mut();
        draft.exclusive_outputs[slot] = draft.lists[1].slots[slot].is_some()
            && SendDlgItemMessageW(w, id.into(), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1;
        Ok(())
    } else if id == 1 && code == BN_CLICKED {
        picker.apply(|message| confirm(w, message)).map(|accepted| {
            if accepted {
                let _ = EndDialog(w, 1);
            }
        })
    } else {
        picker.busy.set(false);
        return 0;
    };
    if let Err(e) = result {
        alert(w, &e);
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
