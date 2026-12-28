use super::*;
use crate::dialog_template::DialogTemplate;
const VALUE_CONTROL: i32 = 101;
const ALL_PAIRS_CONTROL: i32 = 102;
// Indices 0..15 address one stereo pair. The model accepts 16 as "apply to all".
const ALL_PAIRS: usize = 16;
const MAX_GROUP_LEVEL: f64 = asio_link_core::oas::UNITY as f64;

struct ParameterInput {
    value: f64,
    timing: bool,
    master: bool,
    all: bool,
}

fn parse_parameter(text: &str, timing: bool) -> Option<f64> {
    let value = text.trim().replace(',', ".").parse::<f64>().ok()?;
    (value.is_finite()
        && if timing {
            (-MAX_WDM_DELAY_MS..=MAX_WDM_DELAY_MS).contains(&value)
        } else {
            value >= 0. && value.fract() == 0. && value <= i32::MAX as f64
        })
    .then_some(value)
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
    match command_id(wp) {
        1 => {
            let input = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ParameterInput;
            if input.is_null() {
                return 0;
            }
            let mut buffer = [0u16; 128];
            let length = GetDlgItemTextW(hwnd, VALUE_CONTROL, &mut buffer) as usize;
            let timing = (*input).timing;
            let Some(value) = parse_parameter(&String::from_utf16_lossy(&buffer[..length]), timing)
                .filter(|value| !(*input).master || *value <= MAX_GROUP_LEVEL)
            else {
                alert(
                    hwnd,
                    if timing {
                        asio_link_host::tr!(ENTER_A_LATENCY_FROM_50_TO_50)
                    } else if (*input).master {
                        asio_link_host::tr!(ENTER_A_LEVEL_FROM_0_TO_256)
                    } else {
                        asio_link_host::tr!(ENTER_AN_INTEGER_FROM_0_TO_2147483647)
                    },
                );
                return 1;
            };
            (*input).value = value;
            (*input).all = timing
                && SendDlgItemMessageW(hwnd, ALL_PAIRS_CONTROL, BM_GETCHECK, WPARAM(0), LPARAM(0))
                    .0
                    == 1;
            let _ = EndDialog(hwnd, 1);
        }
        2 => {
            let _ = EndDialog(hwnd, 0);
        }
        _ => return 0,
    }
    1
}

fn template(timing: bool, initial: f64) -> Vec<u32> {
    layout_template(timing, &initial.to_string(), None)
}

fn layout_template(timing: bool, initial: &str, custom: Option<(&str, &str)>) -> Vec<u32> {
    let title = if let Some((title, _)) = custom {
        title
    } else if timing {
        asio_link_host::tr!(WDM_LATENCY)
    } else {
        asio_link_host::tr!(SIGNAL_LEVEL)
    };
    let mut template = DialogTemplate::modal(title, 215, if timing { 100 } else { 81 }, 10);
    let mut item = |kind, id, x, y, width, height, flags, label: &str| {
        template.control(kind, id, [x, y, width, height], flags, label)
    };
    item(
        DialogTemplate::STATIC,
        100,
        10,
        9,
        196,
        13,
        0,
        if let Some((_, label)) = custom {
            label
        } else if timing {
            asio_link_host::tr!(LATENCY_MS)
        } else {
            asio_link_host::tr!(OAS_LEVEL_256_0_DB)
        },
    );
    item(
        DialogTemplate::EDIT,
        VALUE_CONTROL as u16,
        10,
        25,
        194,
        16,
        (WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32,
        initial,
    );
    if timing {
        item(
            DialogTemplate::BUTTON,
            ALL_PAIRS_CONTROL as u16,
            10,
            48,
            195,
            14,
            WS_TABSTOP.0 | BS_AUTOCHECKBOX as u32,
            asio_link_host::tr!(ALL_GROUPS),
        )
    }
    let y = if timing { 72 } else { 53 };
    item(
        DialogTemplate::BUTTON,
        1,
        65,
        y,
        68,
        17,
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        asio_link_host::tr!(APPLY),
    );
    item(
        DialogTemplate::BUTTON,
        2,
        138,
        y,
        66,
        17,
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        asio_link_host::tr!(CANCEL),
    );
    template.finish()
}

pub unsafe fn ask(win: HWND, act: Action) {
    let initial = app(|model| match act {
        Action::Gain => model.selected.map(|route| route.level as f64),
        Action::Master(group) => model.profile.group_level(group).map(f64::from),
        Action::Delay(group, i) => Some(model.delay(group, i)),
        _ => None,
    });
    let Some(value) = initial else { return };
    let mut input = ParameterInput {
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
        app(|model| match act {
            Action::Gain => model.edit(input.value as i32),
            Action::Master(group) => model.parameter(group, None, input.value),
            Action::Delay(group, i) => model.parameter(
                group,
                Some(if input.all { ALL_PAIRS } else { i }),
                input.value,
            ),
            _ => (),
        })
    } else if result < 0 {
        alert(win, asio_link_host::tr!(COULD_NOT_OPEN_THE_SETTINGS_DIALOG))
    }
}

#[test]
fn values() {
    assert_eq!(parse_parameter("-50", true), Some(-50.));
    assert_eq!(parse_parameter("50.1", true), None);
    assert_eq!(parse_parameter("12,5", true), Some(12.5));
    assert_eq!(parse_parameter("12.5", false), None);
    assert_eq!(parse_parameter("NaN", true), None);
    assert_eq!(parse_parameter("-1", false), None);
    assert_eq!(parse_parameter("117", false), Some(117.));
}

#[test]
fn native_controls() {
    for timing in [false, true] {
        let data = template(timing, 12.5);
        let mut input = ParameterInput {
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
            let mut buffer = [0u16; 20];
            let length = GetDlgItemTextW(win, VALUE_CONTROL, &mut buffer);
            assert_eq!(String::from_utf16_lossy(&buffer[..length as usize]), "12.5");
            assert_eq!(GetDlgItem(Some(win), ALL_PAIRS_CONTROL).is_ok(), timing);
            theme::assert_static_colors(win, 100, theme::PANEL, TEXT);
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
    if msg == WM_COMMAND && matches!(command_id(wp), 1 | 2) {
        if command_id(wp) == 1 {
            let mut buffer = [0u16; 129];
            let length = GetDlgItemTextW(win, VALUE_CONTROL, &mut buffer) as usize;
            let ptr = GetWindowLongPtrW(win, GWLP_USERDATA) as *mut String;
            if let Some(out) = ptr.as_mut() {
                *out = String::from_utf16_lossy(&buffer[..length])
                    .trim()
                    .to_owned()
            }
        }
        let _ = EndDialog(win, if command_id(wp) == 1 { 1 } else { 0 });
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

unsafe extern "system" fn notice_proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(window, msg, wp, lp) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            let default = if lp.0 != 0 { 2 } else { 1 };
            SendMessageW(window, DM_SETDEFID, Some(WPARAM(default)), None);
            if let Ok(button) = GetDlgItem(Some(window), default as i32) {
                let _ = SetFocus(Some(button));
            }
            0
        }
        WM_COMMAND if matches!(command_id(wp), 1 | 2) => {
            let _ = EndDialog(window, (command_id(wp)) as isize);
            1
        }
        WM_CLOSE => {
            let _ = EndDialog(window, 2);
            1
        }
        _ => 0,
    }
}

fn notice_template(title: &str, msg: &str, question: bool) -> Vec<u32> {
    // Estimate wrapping at the fixed 252-unit width. Longer notices scroll after 15 lines.
    let lines = msg
        .lines()
        .map(|line| line.chars().count() / 39 + 1)
        .sum::<usize>();
    let height = lines.clamp(2, 15) as u16 * 13 + 8;
    let mut template = DialogTemplate::modal(title, 276, height + 50, 10);
    let mut add = |kind, id, x, y, window, h, flags, label: &str| {
        template.control(kind, id, [x, y, window, h], flags, label)
    };
    add(
        DialogTemplate::EDIT,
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
            DialogTemplate::BUTTON,
            2,
            198,
            height + 19,
            66,
            19,
            button,
            asio_link_host::tr!(NO),
        );
    }
    add(
        DialogTemplate::BUTTON,
        1,
        if question { 126 } else { 198 },
        height + 19,
        66,
        19,
        button,
        if question {
            asio_link_host::tr!(YES)
        } else {
            asio_link_host::tr!(OK)
        },
    );
    template.finish()
}

pub unsafe fn notice(window: HWND, title: &str, msg: &str, question: bool) -> bool {
    let template = notice_template(title, msg, question);
    let result = DialogBoxIndirectParamW(
        None,
        template.as_ptr().cast(),
        Some(window),
        Some(notice_proc),
        LPARAM(question as isize),
    );
    if result < 0 {
        return MessageBoxW(
            Some(window),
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
            let template = notice_template("ASIO Link Pro X", "ASIO\nWDM", question);
            let window = CreateDialogIndirectParamW(
                None,
                template.as_ptr().cast(),
                None,
                Some(notice_proc),
                LPARAM(question as isize),
            )
            .unwrap();
            assert!(GetDlgItem(Some(window), 1).is_ok());
            assert_eq!(GetDlgItem(Some(window), 2).is_ok(), question);
            theme::assert_static_colors(window, 100, theme::PANEL, TEXT);
            assert_eq!(
                SendMessageW(window, DM_GETDEFID, None, None).0 & 65535,
                if question { 2 } else { 1 }
            );
            assert!(!IsWindowVisible(window).as_bool());
            DestroyWindow(window).unwrap();
        }
    }
}
