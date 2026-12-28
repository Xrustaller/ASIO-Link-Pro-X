use super::*;
use crate::dialog_template::DialogTemplate;
use asio_link_host::tr;

const TAB: u32 = WS_TABSTOP.0;
const CHECK: u32 = TAB | BS_AUTOCHECKBOX as u32;
const COMBO: u32 =
    TAB | CBS_DROPDOWNLIST as u32 | CBS_HASSTRINGS as u32 | CBS_OWNERDRAWFIXED as u32;
pub(super) const VAD_HEADER: i32 = 92;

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
    fn item(&mut self, class: u16, id: i32, rect: [u16; 4], style: u32, text: &str) {
        match self {
            Self::Build(template) => template.control(class, id as u16, rect, style, text),
            Self::Translate(win) if !text.is_empty() && id != VAD_HEADER => unsafe {
                let _ = SetDlgItemTextW(*win, id, &HSTRING::from(text));
            },
            Self::Translate(_) => {}
        }
    }

    fn label(&mut self, id: i32, rect: [u16; 4], text: &str) {
        self.item(DialogTemplate::STATIC, id, rect, 0, text)
    }

    fn button(&mut self, id: i32, rect: [u16; 4], text: &str) {
        self.item(
            DialogTemplate::BUTTON,
            id,
            rect,
            TAB | BS_OWNERDRAW as u32,
            text,
        )
    }

    fn checkbox(&mut self, id: i32, rect: [u16; 4], text: &str) {
        self.item(DialogTemplate::BUTTON, id, rect, CHECK, text)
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
        for (id, x, y, width, height) in [
            (100, 346, 10, 1, 254),
            (101, 12, 145, 320, 1),
            (102, 12, 224, 320, 1),
            (103, 360, 127, 172, 1),
            (104, 360, 202, 172, 1),
            (105, 12, 271, 520, 1),
            (106, 12, 337, 520, 1),
        ] {
            self.label(id, [x, y, width, height], "");
        }
    }

    fn asio(&mut self) {
        self.label(90, [12, 8, 320, 12], tr!(ASIO_DRIVER_AND_ENGINE));
        // Labels 80..84 align with selectors DRIVER..OUTPUTS. The first selector spans both columns.
        for (i, x, y, label) in [
            (0, 12, 24, tr!(DRIVER)),
            (1, 12, 46, tr!(RATE_HZ)),
            (2, 177, 46, tr!(BUFFER)),
            (3, 12, 68, tr!(INPUTS)),
            (4, 177, 68, tr!(OUTPUTS)),
        ] {
            self.label(80 + i, [x, y + 2, 57, 12], label);
            self.item(
                DialogTemplate::COMBO_BOX,
                control::DRIVER + i,
                [x + 58, y, if i == 0 { 262 } else { 97 }, 128],
                COMBO | WS_VSCROLL.0,
                "",
            )
        }
        self.checkbox(
            control::EMBEDDED,
            [12, 90, 290, 13],
            tr!(RUN_ENGINE_INSIDE_DAW_RESTART_DAW_TO),
        );
        self.button(
            i32::from(theme::INFO_BUTTON),
            [310, 87, 22, 19],
            tr!(ENGINE_MODES),
        );
        self.button(control::INITIALIZE, [12, 114, 157, 20], "");
        self.button(
            control::ASIO_PANEL,
            [175, 114, 157, 20],
            tr!(ASIO_CONTROL_PANEL),
        );
    }

    fn wdm(&mut self) {
        self.label(VAD_HEADER, [12, 151, 320, 12], "ASIOVADPRO / WDM");
        for (id, x, y, label) in [
            (control::WDM, 12, 166, tr!(ENABLE_ASIOVADPRO)),
            (
                control::DEFAULT_DEVICE,
                177,
                166,
                tr!(USE_ASIOVADPRO_01_BY_DEFAULT),
            ),
            (control::STRICT_CLOCK, 12, 183, tr!(USE_ASIO_CLOCK_FOR_WDM)),
            (
                control::MATCH_FORMAT,
                177,
                183,
                tr!(MATCH_WDM_FORMAT_TO_ASIO),
            ),
            (control::PCM32, 12, 202, tr!(ALLOW_32_BIT_PCM)),
        ] {
            self.checkbox(id, [x, y, 155, 13], label)
        }
        self.button(
            control::WINDOWS_SOUND,
            [177, 199, 155, 18],
            tr!(WINDOWS_SOUND),
        );
    }

    fn tabs(&mut self) {
        self.label(94, [12, 231, 157, 12], tr!(ROUTING_TABS));
        self.button(
            control::WINDOWS_DEVICES,
            [177, 228, 155, 17],
            tr!(WINDOWS_AUDIO_DEVICES),
        );
        for (id, x, label) in [
            (control::NETWORK, 12, tr!(ENABLE_NETWORK)),
            (control::LOOPER, 122, tr!(ENABLE_LOOPER_TAB)),
            (control::NETWORK2, 228, tr!(ENABLE_NETWORK_2)),
        ] {
            self.checkbox(id, [x, 247, 104, 13], label);
        }
    }

    fn startup(&mut self) {
        self.label(91, [360, 8, 172, 12], tr!(STARTUP_AND_INTERFACE));
        for (id, y, label) in [
            (control::LOGIN, 24, tr!(START_WITH_WINDOWS)),
            (control::AUTO_START, 42, tr!(START_ASIO_AUTOMATICALLY)),
            (control::MINIMIZED, 60, tr!(START_MINIMIZED)),
            (control::FOCUS, 78, tr!(BRING_TO_FRONT_ON_STARTUP)),
        ] {
            self.checkbox(id, [360, y, 172, 13], label)
        }
        self.label(85, [360, 103, 54, 13], tr!(LANGUAGE));
        self.item(
            DialogTemplate::COMBO_BOX,
            control::LANGUAGE,
            [416, 100, 116, 72],
            COMBO,
            "",
        );
    }

    fn audio_test(&mut self) {
        self.label(95, [360, 133, 172, 12], tr!(AUDIO_TEST));
        for (id, y, label) in [
            (control::ASIO_TONE, 148, tr!(ASIO_TONE_440_HZ)),
            (control::WDM_TONE, 166, tr!(WDM_TONE_880_HZ)),
            (control::MONITOR_INPUT, 184, tr!(ROUTE_INPUT_TO_OUTPUT)),
        ] {
            self.checkbox(id, [360, y, 172, 13], label)
        }
    }

    fn updates(&mut self) {
        self.label(96, [360, 209, 68, 12], tr!(UPDATES));
        self.label(control::VERSION, [430, 209, 102, 12], "");
        self.checkbox(
            control::CHECK_UPDATES,
            [360, 226, 172, 13],
            tr!(CHECK_FOR_UPDATES_AT_STARTUP),
        );
        self.button(control::UPDATE, [360, 244, 172, 19], "");
    }

    fn monitor(&mut self) {
        self.label(93, [12, 278, 78, 12], tr!(MONITORING));
        self.label(control::STATUS, [94, 278, 438, 12], "");
        for (id, y) in [
            (control::TIMING, 293),
            (control::STAGES, 307),
            (control::COUNTERS, 321),
        ] {
            self.label(id, [12, y, 520, 12], "");
        }
    }

    fn actions(&mut self) {
        for (id, x, width, label) in [
            (control::RESET, 12, 84, tr!(RESET)),
            (control::ABOUT, 102, 92, tr!(ABOUT)),
            (control::APPLY, 342, 92, tr!(APPLY)),
            (
                control::EXIT,
                440,
                92,
                if app(|model| model.daw.is_some()) {
                    tr!(CLOSE_MENU)
                } else {
                    tr!(EXIT)
                },
            ),
        ] {
            self.button(id, [x, 345, width, 20], label)
        }
    }
}
