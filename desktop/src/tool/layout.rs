use super::*;
use asio_link_host::tr;
pub(super) fn layout(update: Option<HWND>) -> Vec<u32> {
    let mut b = crate::dialog_template::DialogTemplate::new(
        "ASIO Link Pro X",
        [544, 374],
        9,
        0,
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
        let style = if cls == 0x80 && matches!(id, 1 | 50..=57 | 59) {
            WS_TABSTOP.0 | BS_OWNERDRAW as u32
        } else {
            style
        };
        b.control(cls, id, [x, y, w, h], style, s)
    };
    let tab = WS_TABSTOP.0;
    let cb = tab | BS_AUTOCHECKBOX as u32;
    // Keep the rules separate from the controls so they never paint over a checkbox.
    for (id, x, y, w, h) in [
        (100, 346, 10, 1, 254),
        (101, 12, 145, 320, 1),
        (102, 12, 224, 320, 1),
        (103, 360, 127, 172, 1),
        (104, 360, 202, 172, 1),
        (105, 12, 271, 520, 1),
        (106, 12, 337, 520, 1),
    ] {
        item(0x82, id, x, y, w, h, 0, "");
    }
    item(
        0x82,
        90,
        12,
        8,
        320,
        12,
        0,
        tr!("Драйвер и движок ASIO", "ASIO driver and engine"),
    );
    for (i, x, y, label) in [
        (0, 12, 24, tr!("Драйвер", "Driver")),
        (1, 12, 46, tr!("Частота, Гц", "Rate, Hz")),
        (2, 177, 46, tr!("Буфер", "Buffer")),
        (3, 12, 68, tr!("Входы", "Inputs")),
        (4, 177, 68, tr!("Выходы", "Outputs")),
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
    item(
        0x80,
        33,
        12,
        90,
        290,
        13,
        cb,
        tr!(
            "Запускать движок внутри DAW (после перезапуска DAW)",
            "Run engine inside DAW (restart DAW to apply)"
        ),
    );
    item(
        0x80,
        theme::INFO_BUTTON,
        310,
        87,
        22,
        19,
        tab | BS_OWNERDRAW as u32,
        tr!("Режимы движка", "Engine modes"),
    );
    item(0x80, 50, 12, 114, 157, 20, tab, "");
    item(
        0x80,
        53,
        175,
        114,
        157,
        20,
        tab,
        tr!("Панель драйвера ASIO…", "ASIO control panel…"),
    );

    item(0x82, 92, 12, 151, 320, 12, 0, "ASIOVADPRO / WDM");
    for (id, x, y, label) in [
        (20, 12, 166, tr!("Включить ASIOVADPRO", "Enable ASIOVADPRO")),
        (
            29,
            177,
            166,
            tr!("ASIOVADPRO 01 по умолчанию", "Use ASIOVADPRO 01 by default"),
        ),
        (
            27,
            12,
            183,
            tr!("Синхронизация по таймеру ASIO", "Use ASIO clock for WDM"),
        ),
        (
            28,
            177,
            183,
            tr!("Согласовать формат WDM с ASIO", "Match WDM format to ASIO"),
        ),
        (
            30,
            12,
            202,
            tr!("Разрешить 32-битный PCM", "Allow 32-bit PCM"),
        ),
    ] {
        item(0x80, id, x, y, 155, 13, cb, label)
    }
    item(
        0x80,
        54,
        177,
        199,
        155,
        18,
        tab,
        tr!("Звук Windows…", "Windows Sound…"),
    );

    item(
        0x82,
        94,
        12,
        231,
        320,
        12,
        0,
        tr!("Вкладки маршрутизации", "Routing tabs"),
    );
    for (id, x, label) in [
        (32, 12, tr!("Включить NETWORK", "Enable NETWORK")),
        (25, 122, tr!("Включить LOOPER", "Enable LOOPER")),
        (26, 228, tr!("Включить NETWORK 2", "Enable NETWORK 2")),
    ] {
        item(0x80, id, x, 247, 104, 13, cb, label);
    }

    item(
        0x82,
        91,
        360,
        8,
        172,
        12,
        0,
        tr!("Запуск и интерфейс", "Startup and interface"),
    );
    for (id, y, label) in [
        (
            22,
            24,
            tr!("Запускать при входе в Windows", "Start with Windows"),
        ),
        (
            21,
            42,
            tr!("Запускать ASIO автоматически", "Start ASIO automatically"),
        ),
        (23, 60, tr!("Запускать свёрнутым", "Start minimized")),
        (
            24,
            78,
            tr!(
                "Выводить на передний план при запуске",
                "Bring to front on startup"
            ),
        ),
    ] {
        item(0x80, id, 360, y, 172, 13, cb, label)
    }
    item(0x82, 85, 360, 103, 54, 13, 0, tr!("Язык", "Language"));
    item(
        0x85,
        15,
        416,
        100,
        116,
        72,
        tab | CBS_DROPDOWNLIST as u32 | CBS_HASSTRINGS as u32 | CBS_OWNERDRAWFIXED as u32,
        "",
    );

    item(
        0x82,
        95,
        360,
        133,
        172,
        12,
        0,
        tr!("Проверка звука", "Audio test"),
    );
    for (id, y, label) in [
        (40, 148, tr!("Сигнал ASIO (440 Гц)", "ASIO tone (440 Hz)")),
        (42, 166, tr!("Сигнал WDM (880 Гц)", "WDM tone (880 Hz)")),
        (
            41,
            184,
            tr!("Направить вход на выход", "Route input to output"),
        ),
    ] {
        item(0x80, id, 360, y, 172, 13, cb, label)
    }
    item(0x82, 96, 360, 209, 68, 12, 0, tr!("Обновления", "Updates"));
    item(0x82, 72, 430, 209, 102, 12, 0, "");
    item(
        0x80,
        31,
        360,
        226,
        172,
        13,
        cb,
        tr!(
            "Проверять обновления при запуске",
            "Check for updates at startup"
        ),
    );
    item(0x80, 57, 360, 244, 172, 19, tab, "");

    item(
        0x82,
        93,
        12,
        278,
        78,
        12,
        0,
        tr!("Мониторинг", "Monitoring"),
    );
    item(0x82, 70, 94, 278, 438, 12, 0, "");
    for (id, y) in [(71, 293), (74, 307), (73, 321)] {
        item(0x82, id, 12, y, 520, 12, 0, "");
    }
    for (id, x, w, label) in [
        (55, 12, 84, tr!("Сбросить", "Reset")),
        (56, 102, 92, tr!("О программе", "About")),
        (1, 342, 92, tr!("Применить", "Apply")),
        (
            59,
            440,
            92,
            if app(|a| a.daw.is_some()) {
                tr!("Закрыть меню", "Close menu")
            } else {
                tr!("Выход", "Exit")
            },
        ),
    ] {
        item(0x80, id, x, 345, w, 20, tab, label)
    }
    b.finish()
}
