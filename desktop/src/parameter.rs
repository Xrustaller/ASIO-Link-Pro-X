use super::*;
struct Input {
    value: f64,
    timing: bool,
    master: bool,
    all: bool,
}
fn number(s: &str, timing: bool) -> Option<f64> {
    let x = s.trim().replace(',', ".").parse::<f64>().ok()?;
    (x.is_finite()
        && if timing {
            (-50. ..=50.).contains(&x)
        } else {
            x >= 0. && x.fract() == 0. && x <= i32::MAX as f64
        })
    .then_some(x)
}
unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(hwnd, msg, wp, lp) {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
        return 1;
    }
    if msg != WM_COMMAND {
        return 0;
    }
    match wp.0 & 65535 {
        1 => {
            let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Input;
            if p.is_null() {
                return 0;
            }
            let mut s = [0u16; 128];
            let n = GetDlgItemTextW(hwnd, 101, &mut s) as usize;
            let timing = (*p).timing;
            let Some(v) = number(&String::from_utf16_lossy(&s[..n]), timing)
                .filter(|v| !(*p).master || *v <= 256.)
            else {
                alert(
                    hwnd,
                    if timing {
                        asio_link_host::tr!(
                            "Задержка от −50 до 50 мс.",
                            "Enter a latency from −50 to 50 ms."
                        )
                    } else if (*p).master {
                        asio_link_host::tr!("Уровень от 0 до 256.", "Enter a level from 0 to 256.")
                    } else {
                        asio_link_host::tr!(
                            "Введите целое число от 0 до 2147483647.",
                            "Enter an integer from 0 to 2147483647."
                        )
                    },
                );
                return 1;
            };
            (*p).value = v;
            (*p).all =
                timing && SendDlgItemMessageW(hwnd, 102, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1;
            let _ = EndDialog(hwnd, 1);
        }
        2 => {
            let _ = EndDialog(hwnd, 0);
        }
        _ => return 0,
    }
    1
}
fn string(b: &mut Vec<u16>, s: &str) {
    b.extend(s.encode_utf16());
    b.push(0)
}
// Standard DLGTEMPLATE, followed by DWORD-aligned DLGITEMTEMPLATE controls.
fn template(timing: bool, initial: f64) -> Vec<u32> {
    layout_template(timing, &initial.to_string(), None)
}
fn layout_template(timing: bool, initial: &str, custom: Option<(&str, &str)>) -> Vec<u32> {
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32;
    let mut b = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        if timing { 5 } else { 4 },
        0,
        0,
        215,
        if timing { 100 } else { 81 },
        0,
        0,
    ];
    string(
        &mut b,
        if let Some((title, _)) = custom {
            title
        } else if timing {
            asio_link_host::tr!("Задержка WDM", "WDM latency")
        } else {
            asio_link_host::tr!("Уровень сигнала", "Signal level")
        },
    );
    b.push(10);
    string(&mut b, "Segoe UI");
    let mut item = |kind: u16, id: u16, x: u16, y: u16, w: u16, h: u16, flags: u32, label: &str| {
        if b.len() % 2 == 1 {
            b.push(0)
        }
        let s = flags | (WS_CHILD | WS_VISIBLE).0;
        b.extend([
            s as u16,
            (s >> 16) as u16,
            0,
            0,
            x,
            y,
            w,
            h,
            id,
            65535,
            kind,
        ]);
        string(&mut b, label);
        b.push(0);
    };
    item(
        0x82,
        100,
        10,
        9,
        196,
        13,
        0,
        if let Some((_, label)) = custom {
            label
        } else if timing {
            asio_link_host::tr!("Задержка, мс", "Latency, ms")
        } else {
            asio_link_host::tr!("Уровень OAS   ·   256 = 0 dB", "OAS level   ·   256 = 0 dB")
        },
    );
    item(
        0x81,
        101,
        10,
        25,
        194,
        16,
        (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32,
        initial,
    );
    if timing {
        item(
            0x80,
            102,
            10,
            48,
            195,
            14,
            WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
            asio_link_host::tr!("Все группы", "All groups"),
        )
    }
    let y = if timing { 72 } else { 53 };
    item(
        0x80,
        1,
        65,
        y,
        68,
        17,
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        asio_link_host::tr!("Применить", "Apply"),
    );
    item(
        0x80,
        2,
        138,
        y,
        66,
        17,
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        asio_link_host::tr!("Отмена", "Cancel"),
    );
    b.push(0);
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}
pub unsafe fn ask(win: HWND, act: Action) {
    let initial = app(|a| match act {
        Action::Gain => a.selected.map(|r| r.level as f64),
        Action::Master(g) => a.profile.group_level(g).map(f64::from),
        Action::Delay(g, i) => Some(a.delay(g, i)),
        _ => None,
    });
    let Some(value) = initial else { return };
    let mut input = Input {
        timing: matches!(act, Action::Delay(..)),
        master: matches!(act, Action::Master(_)),
        all: false,
        value,
    };
    let data = template(input.timing, if value.is_finite() { value } else { 0. });
    let result = DialogBoxIndirectParamW(
        None,
        data.as_ptr().cast(),
        Some(win),
        Some(dialog),
        LPARAM((&raw mut input) as isize),
    );
    if result == 1 {
        app(|a| match act {
            Action::Gain => a.edit(input.value as i32),
            Action::Master(g) => a.parameter(g, None, input.value),
            Action::Delay(g, i) => {
                a.parameter(g, Some(if input.all { 16 } else { i }), input.value)
            }
            _ => (),
        })
    } else if result < 0 {
        alert(
            win,
            asio_link_host::tr!(
                "Ошибка открытия окна параметров.",
                "Could not open the settings dialog."
            ),
        )
    }
}
#[test]
fn values() {
    assert_eq!(number("-50", true), Some(-50.));
    assert_eq!(number("50.1", true), None);
    assert_eq!(number("12,5", true), Some(12.5));
    assert_eq!(number("12.5", false), None);
    assert_eq!(number("NaN", true), None);
    assert_eq!(number("-1", false), None);
    assert_eq!(number("117", false), Some(117.));
}

#[test]
fn native_controls() {
    for timing in [false, true] {
        let data = template(timing, 12.5);
        let mut input = Input {
            timing,
            master: false,
            value: 12.5,
            all: false,
        };
        unsafe {
            let win = CreateDialogIndirectParamW(
                None,
                data.as_ptr().cast(),
                None,
                Some(dialog),
                LPARAM((&raw mut input) as isize),
            )
            .unwrap();
            assert!(!IsWindowVisible(win).as_bool());
            let mut s = [0u16; 20];
            let n = GetDlgItemTextW(win, 101, &mut s);
            assert_eq!(String::from_utf16_lossy(&s[..n as usize]), "12.5");
            assert_eq!(GetDlgItem(Some(win), 102).is_ok(), timing);
            DestroyWindow(win).unwrap();
        }
    }
}

unsafe extern "system" fn prompt_proc(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(win, msg, wp, lp) {
        return result;
    }
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(win, GWLP_USERDATA, lp.0);
        return 1;
    }
    if msg == WM_COMMAND && matches!(wp.0 & 65535, 1 | 2) {
        if wp.0 & 65535 == 1 {
            let mut s = [0u16; 129];
            let n = GetDlgItemTextW(win, 101, &mut s) as usize;
            let ptr = GetWindowLongPtrW(win, GWLP_USERDATA) as *mut String;
            if let Some(out) = ptr.as_mut() {
                *out = String::from_utf16_lossy(&s[..n]).trim().to_owned()
            }
        }
        let _ = EndDialog(win, if wp.0 & 65535 == 1 { 1 } else { 0 });
        return 1;
    }
    0
}
pub unsafe fn prompt(win: HWND, title: &str, label: &str, default: &str) -> Option<String> {
    let data = layout_template(false, default, Some((title, label)));
    let mut value = String::new();
    let rc = DialogBoxIndirectParamW(
        None,
        data.as_ptr().cast(),
        Some(win),
        Some(prompt_proc),
        LPARAM((&raw mut value) as isize),
    );
    (rc == 1).then_some(value)
}

unsafe extern "system" fn notice_proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(w, msg, wp, lp) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            let default = if lp.0 != 0 { 2 } else { 1 };
            SendMessageW(w, DM_SETDEFID, Some(WPARAM(default)), None);
            if let Ok(button) = GetDlgItem(Some(w), default as i32) {
                let _ = SetFocus(Some(button));
            }
            0
        }
        WM_COMMAND if matches!(wp.0 & 65535, 1 | 2) => {
            let _ = EndDialog(w, (wp.0 & 65535) as isize);
            1
        }
        WM_CLOSE => {
            let _ = EndDialog(w, 2);
            1
        }
        _ => 0,
    }
}
fn notice_template(title: &str, msg: &str, question: bool) -> Vec<u32> {
    let lines = msg
        .lines()
        .map(|s| s.chars().count() / 39 + 1)
        .sum::<usize>();
    let height = lines.clamp(2, 15) as u16 * 13 + 8;
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU).0 | (DS_MODALFRAME | DS_CENTER | DS_SETFONT) as u32;
    let mut b = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        if question { 3 } else { 2 },
        0,
        0,
        276,
        height + 50,
        0,
        0,
    ];
    string(&mut b, title);
    b.push(10);
    string(&mut b, "Segoe UI");
    let mut add =
        |kind: u16, id: u16, x: u16, y: u16, width: u16, h: u16, flags: u32, text: &str| {
            if b.len() % 2 == 1 {
                b.push(0)
            }
            let style = (WS_CHILD | WS_VISIBLE).0 | flags;
            b.extend([
                style as u16,
                (style >> 16) as u16,
                0,
                0,
                x,
                y,
                width,
                h,
                id,
                65535,
                kind,
            ]);
            string(&mut b, text);
            b.push(0);
        };
    add(
        0x81,
        100,
        12,
        11,
        252,
        height,
        ES_MULTILINE as u32 | ES_READONLY as u32 | WS_VSCROLL.0 | ES_AUTOVSCROLL as u32,
        &msg.replace("\r\n", "\n").replace('\n', "\r\n"),
    );
    let button = WS_TABSTOP.0 | BS_OWNERDRAW as u32;
    if question {
        add(
            0x80,
            2,
            198,
            height + 19,
            66,
            19,
            button,
            asio_link_host::tr!("Нет", "No"),
        );
    }
    add(
        0x80,
        1,
        if question { 126 } else { 198 },
        height + 19,
        66,
        19,
        button,
        if question {
            asio_link_host::tr!("Да", "Yes")
        } else {
            asio_link_host::tr!("ОК", "OK")
        },
    );
    b.push(0);
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}
pub unsafe fn notice(w: HWND, title: &str, msg: &str, question: bool) -> bool {
    let b = notice_template(title, msg, question);
    let result = DialogBoxIndirectParamW(
        None,
        b.as_ptr().cast(),
        Some(w),
        Some(notice_proc),
        LPARAM(question as isize),
    );
    if result < 0 {
        return MessageBoxW(
            Some(w),
            &HSTRING::from(msg),
            &HSTRING::from(title),
            if question {
                MB_YESNO | MB_DEFBUTTON2
            } else {
                MB_OK
            },
        ) == IDYES;
    }
    result == 1
}

#[test]
fn notice_controls() {
    unsafe {
        for question in [false, true] {
            let b = notice_template("ASIO Link Pro X", "ASIO\nWDM", question);
            let w = CreateDialogIndirectParamW(
                None,
                b.as_ptr().cast(),
                None,
                Some(notice_proc),
                LPARAM(question as isize),
            )
            .unwrap();
            assert!(GetDlgItem(Some(w), 1).is_ok());
            assert_eq!(GetDlgItem(Some(w), 2).is_ok(), question);
            assert_eq!(
                SendMessageW(w, DM_GETDEFID, None, None).0 & 65535,
                if question { 2 } else { 1 }
            );
            assert!(!IsWindowVisible(w).as_bool());
            DestroyWindow(w).unwrap();
        }
    }
}
