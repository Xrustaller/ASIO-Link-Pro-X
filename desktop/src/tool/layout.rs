use super::*;
use crate::dialog_template::DialogTemplate;
use asio_link_host::tr;

const TAB: u32 = WS_TABSTOP.0;
const CHECK: u32 = TAB | BS_AUTOCHECKBOX as u32;
const COMBO: u32 =
    TAB | CBS_DROPDOWNLIST as u32 | CBS_HASSTRINGS as u32 | CBS_OWNERDRAWFIXED as u32;
pub(super) const VAD_HEADER: u16 = 92;

pub(super) fn template() -> Vec<u32> {
    let mut template = DialogTemplate::new("ASIO Link Pro X", [544, 374], 9, 0, WS_EX_COMPOSITED.0);
    Menu::Build(&mut template).populate();
    template.finish()
}

pub(super) unsafe fn translate(win: HWND) {
    Menu::Translate(win).populate();
}

// Walk the same controls for both languages without rebuilding an open dialog.
enum Menu<'a> {
    Build(&'a mut DialogTemplate),
    Translate(HWND),
}

impl Menu<'_> {
    fn item(&mut self, class: u16, id: u16, rect: [u16; 4], style: u32, text: &str) {
        match self {
            Self::Build(template) => template.control(class, id, rect, style, text),
            Self::Translate(win) if !text.is_empty() && id != VAD_HEADER => unsafe {
                let _ = SetDlgItemTextW(*win, id.into(), &HSTRING::from(text));
            },
            Self::Translate(_) => {}
        }
    }
    fn label(&mut self, id: u16, rect: [u16; 4], text: &str) {
        self.item(0x82, id, rect, 0, text)
    }
    fn button(&mut self, id: u16, rect: [u16; 4], text: &str) {
        self.item(0x80, id, rect, TAB | BS_OWNERDRAW as u32, text)
    }
    fn checkbox(&mut self, id: u16, rect: [u16; 4], text: &str) {
        self.item(0x80, id, rect, CHECK, text)
    }
    fn populate(&mut self) {
        self.rules();
        self.asio();
        self.wdm();
        self.tabs();
        self.startup();
        self.audio_test();
        self.updates();
        self.monitor();
        self.actions();
    }
    fn rules(&mut self) {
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
            self.label(id, [x, y, w, h], "");
        }
    }
    fn asio(&mut self) {
        self.label(
            90,
            [12, 8, 320, 12],
            tr!("Драйвер и движок ASIO", "ASIO driver and engine"),
        );
        for (i, x, y, label) in [
            (0, 12, 24, tr!("Драйвер", "Driver")),
            (1, 12, 46, tr!("Частота, Гц", "Rate, Hz")),
            (2, 177, 46, tr!("Буфер", "Buffer")),
            (3, 12, 68, tr!("Входы", "Inputs")),
            (4, 177, 68, tr!("Выходы", "Outputs")),
        ] {
            self.label(80 + i, [x, y + 2, 57, 12], label);
            self.item(
                0x85,
                10 + i,
                [x + 58, y, if i == 0 { 262 } else { 97 }, 128],
                COMBO | WS_VSCROLL.0,
                "",
            )
        }
        self.checkbox(
            33,
            [12, 90, 290, 13],
            tr!(
                "Запускать движок внутри DAW (после перезапуска DAW)",
                "Run engine inside DAW (restart DAW to apply)"
            ),
        );
        self.button(
            theme::INFO_BUTTON,
            [310, 87, 22, 19],
            tr!("Режимы движка", "Engine modes"),
        );
        self.button(50, [12, 114, 157, 20], "");
        self.button(
            53,
            [175, 114, 157, 20],
            tr!("Панель драйвера ASIO…", "ASIO control panel…"),
        );
    }
    fn wdm(&mut self) {
        self.label(VAD_HEADER, [12, 151, 320, 12], "ASIOVADPRO / WDM");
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
            self.checkbox(id, [x, y, 155, 13], label)
        }
        self.button(
            54,
            [177, 199, 155, 18],
            tr!("Звук Windows…", "Windows Sound…"),
        );
    }
    fn tabs(&mut self) {
        self.label(
            94,
            [12, 231, 320, 12],
            tr!("Вкладки маршрутизации", "Routing tabs"),
        );
        for (id, x, label) in [
            (32, 12, tr!("Включить NETWORK", "Enable NETWORK")),
            (25, 122, tr!("Включить LOOPER", "Enable LOOPER")),
            (26, 228, tr!("Включить NETWORK 2", "Enable NETWORK 2")),
        ] {
            self.checkbox(id, [x, 247, 104, 13], label);
        }
    }
    fn startup(&mut self) {
        self.label(
            91,
            [360, 8, 172, 12],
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
            self.checkbox(id, [360, y, 172, 13], label)
        }
        self.label(85, [360, 103, 54, 13], tr!("Язык", "Language"));
        self.item(0x85, 15, [416, 100, 116, 72], COMBO, "");
    }
    fn audio_test(&mut self) {
        self.label(95, [360, 133, 172, 12], tr!("Проверка звука", "Audio test"));
        for (id, y, label) in [
            (40, 148, tr!("Сигнал ASIO (440 Гц)", "ASIO tone (440 Hz)")),
            (42, 166, tr!("Сигнал WDM (880 Гц)", "WDM tone (880 Hz)")),
            (
                41,
                184,
                tr!("Направить вход на выход", "Route input to output"),
            ),
        ] {
            self.checkbox(id, [360, y, 172, 13], label)
        }
    }
    fn updates(&mut self) {
        self.label(96, [360, 209, 68, 12], tr!("Обновления", "Updates"));
        self.label(72, [430, 209, 102, 12], "");
        self.checkbox(
            31,
            [360, 226, 172, 13],
            tr!(
                "Проверять обновления при запуске",
                "Check for updates at startup"
            ),
        );
        self.button(57, [360, 244, 172, 19], "");
    }
    fn monitor(&mut self) {
        self.label(93, [12, 278, 78, 12], tr!("Мониторинг", "Monitoring"));
        self.label(70, [94, 278, 438, 12], "");
        for (id, y) in [(71, 293), (74, 307), (73, 321)] {
            self.label(id, [12, y, 520, 12], "");
        }
    }
    fn actions(&mut self) {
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
            self.button(id, [x, 345, w, 20], label)
        }
    }
}
