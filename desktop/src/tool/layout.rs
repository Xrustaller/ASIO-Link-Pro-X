use super::*;
pub(super) fn layout(update: Option<HWND>) -> Vec<u32> {
    let mut b = crate::dialog_template::DialogTemplate::new(
        "ASIO Link Pro X",
        [354, 438],
        9,
        WS_MINIMIZEBOX.0,
        WS_EX_COMPOSITED.0,
    );
    let mut item = |cls: u16, id: u16, x: u16, y: u16, w: u16, h: u16, style: u32, s: &str| {
        if let Some(win) = update {
            if !s.is_empty() && id != 92 {
                unsafe {
                    let _ = SetDlgItemTextW(win, id as i32, &HSTRING::from(s));
                }
            }
            return;
        }
        let (cls, h, style) = if (90..=92).contains(&id) {
            (0x82, 12, 0)
        } else {
            (cls, h, style)
        };
        let style = if cls == 0x80 && matches!(id, 1 | 2 | 50..=57) {
            WS_TABSTOP.0 | BS_OWNERDRAW as u32
        } else {
            style
        };
        b.control(cls, id, [x, y, w, h], style, s)
    };
    let tab = WS_TABSTOP.0;
    let cb = tab | BS_AUTOCHECKBOX as u32;
    item(0x80, 90, 8, 6, 338, 129, BS_GROUPBOX as u32, " ASIO ");
    for (i, x, y, label) in [
        (0, 16, 21, asio_link_host::tr!("Драйвер", "Driver")),
        (1, 16, 43, asio_link_host::tr!("Частота, Гц", "Rate, Hz")),
        (2, 181, 43, asio_link_host::tr!("Буфер", "Buffer")),
        (3, 16, 65, asio_link_host::tr!("Входы", "Inputs")),
        (4, 181, 65, asio_link_host::tr!("Выходы", "Outputs")),
    ] {
        item(0x82, 80 + i, x, y + 2, 57, 12, 0, label);
        item(
            0x85,
            10 + i,
            x + 58,
            y,
            if i == 0 { 262 } else { 97 },
            128,
            tab | WS_VSCROLL.0
                | CBS_DROPDOWNLIST as u32
                | CBS_HASSTRINGS as u32
                | CBS_OWNERDRAWFIXED as u32,
            "",
        )
    }
    item(0x80, 20, 16, 86, 121, 13, cb, "ASIO + ASIOVADPRO");
    item(
        0x80,
        40,
        143,
        86,
        84,
        13,
        cb,
        asio_link_host::tr!("Тест 440 Гц", "440 Hz tone"),
    );
    item(
        0x80,
        41,
        233,
        86,
        104,
        13,
        cb,
        asio_link_host::tr!("Вход → выход", "Input → output"),
    );
    for (id, x, label) in [
        (50, 16, "Init ASIO"),
        (53, 179, asio_link_host::tr!("Панель ASIO", "ASIO panel")),
    ] {
        item(0x80, id, x, 105, 157, 20, tab, label)
    }
    item(
        0x80,
        91,
        8,
        141,
        338,
        76,
        BS_GROUPBOX as u32,
        asio_link_host::tr!(" Запуск и интерфейс ", " Startup and interface "),
    );
    item(
        0x80,
        92,
        8,
        222,
        338,
        71,
        BS_GROUPBOX as u32,
        " ASIOVADPRO   /   WDM ",
    );
    for (id, x, y, s) in [
        (
            21,
            16,
            154,
            asio_link_host::tr!("Запускать ASIO автоматически", "Start ASIO automatically"),
        ),
        (
            22,
            183,
            154,
            asio_link_host::tr!("Запускать при входе в Windows", "Start with Windows"),
        ),
        (
            23,
            16,
            173,
            asio_link_host::tr!("Запускать свёрнутым", "Start minimized"),
        ),
        (
            24,
            183,
            173,
            asio_link_host::tr!(
                "Выводить на передний план при запуске",
                "Bring to front on startup"
            ),
        ),
    ] {
        item(0x80, id, x, y, 161, 13, cb, s)
    }
    for (id, x, label) in [
        (
            32,
            16,
            asio_link_host::tr!("Включить NETWORK", "Enable NETWORK"),
        ),
        (
            25,
            126,
            asio_link_host::tr!("Включить LOOPER", "Enable LOOPER"),
        ),
        (
            26,
            232,
            asio_link_host::tr!("Включить NETWORK 2", "Enable NETWORK 2"),
        ),
    ] {
        item(0x80, id, x, 192, 104, 13, cb, label);
    }
    for (id, x, y, s) in [
        (
            27,
            16,
            236,
            asio_link_host::tr!("Синхронизация по таймеру ASIO", "Use ASIO clock for WDM"),
        ),
        (
            28,
            183,
            236,
            asio_link_host::tr!("Согласовать формат WDM с ASIO", "Match WDM format to ASIO"),
        ),
        (
            29,
            16,
            255,
            asio_link_host::tr!("ASIOVADPRO 01 по умолчанию", "Use ASIOVADPRO 01 by default"),
        ),
        (
            30,
            183,
            255,
            asio_link_host::tr!("Разрешить 32-битный PCM", "Allow 32-bit PCM"),
        ),
        (
            42,
            16,
            274,
            asio_link_host::tr!("Тестовый сигнал WDM (880 Гц)", "WDM test tone (880 Hz)"),
        ),
    ] {
        item(0x80, id, x, y, 161, 13, cb, s)
    }
    item(
        0x80,
        54,
        183,
        271,
        153,
        17,
        tab,
        asio_link_host::tr!("Звук Windows…", "Windows Sound…"),
    );
    item(0x82, 70, 12, 292, 332, 12, 0, "");
    item(
        0x82,
        93,
        12,
        305,
        77,
        12,
        0,
        asio_link_host::tr!("Мониторинг", "Monitoring"),
    );
    item(0x82, 71, 96, 305, 248, 12, 0, "");
    item(0x82, 74, 12, 318, 332, 12, 0, "");
    item(0x82, 73, 12, 331, 332, 12, 0, "");
    item(
        0x82,
        85,
        16,
        347,
        76,
        13,
        0,
        asio_link_host::tr!("Язык", "Language"),
    );
    item(
        0x85,
        15,
        96,
        344,
        97,
        72,
        tab | CBS_DROPDOWNLIST as u32 | CBS_HASSTRINGS as u32 | CBS_OWNERDRAWFIXED as u32,
        "",
    );
    item(0x82, 72, 202, 347, 142, 13, 0, "");
    item(
        0x80,
        31,
        16,
        369,
        190,
        13,
        cb,
        asio_link_host::tr!(
            "Проверять обновления при запуске",
            "Check for updates at startup"
        ),
    );
    item(0x80, 57, 211, 365, 134, 19, tab, "");
    item(
        0x80,
        33,
        16,
        390,
        302,
        13,
        cb,
        asio_link_host::tr!(
            "Запускать движок внутри DAW (после перезапуска DAW)",
            "Run engine inside DAW (restart DAW to apply)"
        ),
    );
    item(
        0x80,
        theme::INFO_BUTTON,
        323,
        387,
        22,
        19,
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        asio_link_host::tr!("Режимы движка", "Engine modes"),
    );
    for (id, x, w, label) in [
        (55, 10, 89, asio_link_host::tr!("Сбросить", "Reset")),
        (56, 104, 68, asio_link_host::tr!("О программе", "About")),
        (1, 178, 82, asio_link_host::tr!("Применить", "Apply")),
        (2, 265, 80, asio_link_host::tr!("Закрыть", "Close")),
    ] {
        item(0x80, id, x, 411, w, 19, tab | u32::from(id == 1), label)
    }
    b.finish()
}
