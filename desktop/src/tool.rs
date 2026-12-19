//! Native ASIO Link Pro X. Configuration belongs only to the Rust host.
use super::*;
use asio_link_host::ToolConfig;
use std::cell::Cell;
use std::io;
use windows::core::GUID;
use windows::Win32::System::Registry::*;

const RATES: [u32; 13] = [
    0, 11025, 12000, 22050, 24000, 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000,
];
fn sizes() -> Vec<i32> {
    [0, 4, 8, 16]
        .into_iter()
        .chain((32..=2048).step_by(16))
        .collect()
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub hz: u32,
    pub frames: i32,
    pub inputs: usize,
    pub outputs: usize,
    pub wdm: bool,
    pub auto: bool,
    pub login: bool,
    pub minimized: bool,
    pub focus: bool,
    pub looper: bool,
    pub net2: bool,
    pub strict: bool,
    pub format: bool,
    pub default_audio: bool,
    pub allow32: bool,
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            hz: 0,
            frames: 0,
            inputs: 32,
            outputs: 32,
            wdm: true,
            auto: false,
            login: false,
            minimized: false,
            focus: false,
            looper: false,
            net2: false,
            strict: false,
            format: false,
            default_audio: false,
            allow32: false,
        }
    }
}
impl Prefs {
    pub fn config(&self, width: usize) -> ToolConfig {
        let same = self.inputs.max(self.outputs) == width;
        ToolConfig {
            hz: self.hz,
            frames: self.frames,
            inputs: if same { self.inputs } else { width },
            outputs: if same { self.outputs } else { width },
            strict: self.strict,
            allow32: self.allow32,
        }
    }
    fn flags(&self) -> [bool; 11] {
        [
            self.wdm,
            self.auto,
            self.login,
            self.minimized,
            self.focus,
            self.looper,
            self.net2,
            self.strict,
            self.format,
            self.default_audio,
            self.allow32,
        ]
    }
    fn parse(hz: u32, frames: i32, inputs: usize, outputs: usize, b: [bool; 11]) -> Option<Self> {
        if !RATES.contains(&hz)
            || !sizes().contains(&frames)
            || !(1..=64).contains(&inputs.max(outputs))
        {
            return None;
        }
        let [wdm, auto, login, minimized, focus, looper, net2, strict, format, default_audio, allow32] =
            b;
        Some(Self {
            hz,
            frames,
            inputs,
            outputs,
            wdm,
            auto,
            login,
            minimized,
            focus,
            looper,
            net2,
            strict,
            format,
            default_audio,
            allow32,
        })
    }
    pub(crate) fn bytes(&self, id: Option<GUID>, profile: &[u8]) -> Vec<u8> {
        let mut b = b"ALTOOL01".to_vec();
        b.extend(self.hz.to_le_bytes());
        b.extend(self.frames.to_le_bytes());
        b.extend([self.inputs as u8, self.outputs as u8]);
        b.extend(self.flags().map(u8::from));
        b.extend(id.unwrap_or_default().to_u128().to_le_bytes());
        if self.auto {
            b.extend(profile)
        }
        b
    }
    pub(crate) fn decode(b: &[u8]) -> Option<(Self, Option<GUID>)> {
        if b.len() < 45 || &b[..8] != b"ALTOOL01" || b[18..29].iter().any(|&v| v > 1) {
            return None;
        }
        let cfg = Self::parse(
            u32::from_le_bytes(b[8..12].try_into().ok()?),
            i32::from_le_bytes(b[12..16].try_into().ok()?),
            b[16] as usize,
            b[17] as usize,
            std::array::from_fn(|i| b[18 + i] != 0),
        )?;
        let guid = GUID::from_u128(u128::from_le_bytes(b[29..45].try_into().ok()?));
        let id = (guid != GUID::zeroed()).then_some(guid);
        if cfg.auto {
            id?;
            asio_link_core::oas::Document::parse(b[45..].to_vec()).ok()?;
        } else if b.len() != 45 {
            return None;
        }
        Some((cfg, id))
    }
}
fn file() -> io::Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::Error::other("LOCALAPPDATA"))?)
            .join("AsioLinkRust")
            .join("Tool.bin"),
    )
}
pub fn load(a: &mut App, restore: bool) -> bool {
    let Some(b) = file().ok().and_then(|p| std::fs::read(p).ok()) else {
        return false;
    };
    let Some((prefs, id)) = Prefs::decode(&b) else {
        a.note = asio_link_host::tr!(
            "Повреждены настройки Tool. Автозапуск отменён.",
            "Invalid Tool settings. Auto start cancelled."
        )
        .into();
        return false;
    };
    let auto = restore && prefs.auto;
    a.driver = id;
    a.channels = prefs.inputs.max(prefs.outputs);
    a.prefs = prefs;
    if auto {
        a.restore_tool(&b[45..])
    }
    auto
}
unsafe fn login(on: bool) -> Result<(), String> {
    let path = std::env::current_exe().map_err(|e| e.to_string())?;
    let value = format!("\"{}\" --startup", path.display());
    let bytes: Vec<u8> = value
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    if on && bytes.len() > 520 {
        return Err(asio_link_host::tr!(
            "Слишком длинный путь EXE для запуска при входе",
            "EXE path too long for Windows startup"
        )
        .into());
    }
    let mut k = HKEY::default();
    RegCreateKeyExW(
        HKEY_CURRENT_USER,
        w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
        None,
        None,
        REG_OPTION_NON_VOLATILE,
        KEY_SET_VALUE,
        None,
        &mut k,
        None,
    )
    .ok()
    .map_err(|e| e.to_string())?;
    let result = if on {
        RegSetValueExW(k, w!("AsioLinkRust"), None, REG_SZ, Some(&bytes))
    } else {
        RegDeleteValueW(k, w!("AsioLinkRust"))
    };
    let _ = RegCloseKey(k);
    if !on && result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    result.ok().map_err(|e| e.to_string())
}
thread_local! {static WINDOW:Cell<HWND>=Cell::new(HWND::default());}
pub fn window() -> HWND {
    WINDOW.with(Cell::get)
}
pub unsafe fn close() {
    let w = window();
    if !w.0.is_null() {
        let _ = DestroyWindow(w);
    }
}
fn text(v: &mut Vec<u16>, s: &str) {
    v.extend(s.encode_utf16());
    v.push(0)
}
pub unsafe fn load_language() {
    // Per-user override takes precedence over the installer's machine default.
    let saved = file()
        .ok()
        .and_then(|f| std::fs::read_to_string(f.with_file_name("Language.txt")).ok());
    let en = match saved.as_deref() {
        Some("en") => true,
        Some("ru") => false,
        _ => {
            let mut buf = [0u16; 8];
            let mut size = size_of_val(&buf) as u32;
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!(r"Software\ASIO Link Pro X"),
                w!("Language"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .is_ok()
                && buf.starts_with(&[101, 110, 0])
        }
    };
    asio_link_host::set_english(en)
}
unsafe fn change_language(w: HWND, main: HWND, en: bool) -> io::Result<()> {
    let path = file()?.with_file_name("Language.txt");
    std::fs::create_dir_all(path.parent().unwrap())?;
    profiles::replace(&path, if en { b"en" } else { b"ru" })?;
    asio_link_host::set_english(en);
    // Reuse the same label definitions without reloading unsaved controls or the audio engine.
    layout(Some(w));
    let pick = selected(w, 10);
    driver_list(w, Some(pick));
    refresh(w);
    let _ = InvalidateRect(Some(w), None, true);
    let _ = InvalidateRect(Some(main), None, false);
    Ok(())
}
fn layout(update: Option<HWND>) -> Vec<u32> {
    let style =
        (WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX).0 | (DS_CENTER | DS_SETFONT) as u32;
    let mut b = vec![
        style as u16,
        (style >> 16) as u16,
        0,
        0,
        0,
        0,
        0,
        354,
        367,
        0,
        0,
    ];
    text(&mut b, "ASIO Link Pro X");
    b.push(9);
    text(&mut b, "Segoe UI");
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
        b[4] += 1;
        if b.len() % 2 == 1 {
            b.push(0)
        }
        let style = if cls == 0x80 && matches!(id, 1 | 2 | 50..=56) {
            WS_TABSTOP.0 | BS_OWNERDRAW as u32
        } else {
            style
        };
        let f = (WS_CHILD | WS_VISIBLE).0 | style;
        b.extend([f as u16, (f >> 16) as u16, 0, 0, x, y, w, h, id, 65535, cls]);
        text(&mut b, s);
        b.push(0)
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
        asio_link_host::tr!("Тон 440 Гц", "440 Hz tone"),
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
            asio_link_host::tr!(
                "Свернуть и запустить ASIO",
                "Start minimized and start ASIO"
            ),
        ),
        (
            22,
            183,
            154,
            asio_link_host::tr!("Запускать вместе с Windows", "Start with Windows"),
        ),
        (
            23,
            16,
            173,
            asio_link_host::tr!("Свернуть основное окно", "Minimize main window"),
        ),
        (
            24,
            183,
            173,
            asio_link_host::tr!("Разрешить фокус окна", "Allow window focus"),
        ),
        (
            25,
            16,
            192,
            asio_link_host::tr!("Показать LOOPER", "Show LOOPER"),
        ),
        (
            26,
            183,
            192,
            asio_link_host::tr!("Показать NETWORK 2", "Show NETWORK 2"),
        ),
        (
            27,
            16,
            236,
            asio_link_host::tr!("Строгий такт ASIO", "Strict ASIO clock"),
        ),
        (
            28,
            183,
            236,
            asio_link_host::tr!("Автонастройка формата", "Auto-set audio format"),
        ),
        (
            29,
            16,
            255,
            asio_link_host::tr!("Устройства по умолчанию", "Set default audio devices"),
        ),
        (
            30,
            183,
            255,
            asio_link_host::tr!("Разрешить PCM 32 бит", "Allow 32-bit PCM"),
        ),
        (
            42,
            16,
            274,
            asio_link_host::tr!("Тон WDM 880 Гц", "880 Hz WDM tone"),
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
        asio_link_host::tr!("Панель звука Windows…", "Windows Sound…"),
    );
    item(0x82, 70, 12, 298, 332, 13, 0, "");
    item(
        0x82,
        85,
        16,
        317,
        76,
        13,
        0,
        asio_link_host::tr!("Язык", "Language"),
    );
    item(
        0x85,
        15,
        96,
        314,
        162,
        72,
        tab | CBS_DROPDOWNLIST as u32 | CBS_HASSTRINGS as u32 | CBS_OWNERDRAWFIXED as u32,
        "",
    );
    for (id, x, w, label) in [
        (55, 10, 89, asio_link_host::tr!("Сбросить", "Reset")),
        (56, 104, 68, asio_link_host::tr!("О программе", "About")),
        (1, 178, 82, asio_link_host::tr!("Применить", "Apply")),
        (2, 265, 80, asio_link_host::tr!("Закрыть", "Close")),
    ] {
        item(0x80, id, x, 340, w, 19, tab | u32::from(id == 1), label)
    }
    b.push(0);
    b.chunks_exact(2)
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}
unsafe fn send(w: HWND, id: i32, msg: u32, x: usize, y: isize) -> isize {
    SendDlgItemMessageW(w, id, msg, WPARAM(x), LPARAM(y)).0
}
unsafe fn check(w: HWND, id: i32, on: bool) {
    send(w, id, BM_SETCHECK, on as usize, 0);
}
unsafe fn selected(w: HWND, id: i32) -> usize {
    send(w, id, CB_GETCURSEL, 0, 0) as usize
}
unsafe fn checked(w: HWND, id: i32) -> bool {
    send(w, id, BM_GETCHECK, 0, 0) == 1
}
unsafe fn combo(w: HWND, id: i32, list: Vec<String>, pick: usize) {
    send(w, id, CB_RESETCONTENT, 0, 0);
    for s in list {
        let value = HSTRING::from(s);
        send(w, id, CB_ADDSTRING, 0, value.as_ptr() as isize);
    }
    send(w, id, CB_SETCURSEL, pick, 0);
}
unsafe fn driver_list(w: HWND, preserve: Option<usize>) {
    let (mut names, pick) = app(|a| {
        (
            a.drivers.iter().map(|d| d.name.clone()).collect::<Vec<_>>(),
            a.drivers
                .iter()
                .position(|d| Some(d.id) == a.driver)
                .map_or(0, |i| i + 1),
        )
    });
    names.insert(
        0,
        asio_link_host::tr!("Выберите ASIO x64", "Select ASIO x64").into(),
    );
    combo(w, 10, names, preserve.unwrap_or(pick));
}
unsafe fn fill(w: HWND, p: Prefs) {
    driver_list(w, None);
    let label = |n: i32| {
        if n == 0 {
            "ASIO preferred".into()
        } else {
            n.to_string()
        }
    };
    combo(
        w,
        11,
        RATES.iter().map(|&x| label(x as i32)).collect(),
        RATES.iter().position(|&x| x == p.hz).unwrap_or(0),
    );
    combo(
        w,
        12,
        sizes().into_iter().map(label).collect(),
        sizes().iter().position(|&x| x == p.frames).unwrap_or(0),
    );
    for (id, n) in [(13, p.inputs), (14, p.outputs)] {
        combo(w, id, (0..=64).map(|x| x.to_string()).collect(), n)
    }
    for (i, on) in p.flags().into_iter().enumerate() {
        check(w, 20 + i as i32, on)
    }
    refresh(w)
}
unsafe fn read(w: HWND) -> Result<Prefs, String> {
    let hz = *RATES
        .get(selected(w, 11))
        .ok_or(asio_link_host::tr!("Частота", "Sample rate"))?;
    let f = *sizes()
        .get(selected(w, 12))
        .ok_or(asio_link_host::tr!("Буфер", "Buffer"))?;
    Prefs::parse(
        hz,
        f,
        selected(w, 13),
        selected(w, 14),
        std::array::from_fn(|i| checked(w, 20 + i as i32)),
    )
    .ok_or(
        asio_link_host::tr!(
            "Выберите хотя бы один вход или выход.",
            "Select at least one input or output."
        )
        .into(),
    )
}
unsafe fn refresh(w: HWND) {
    let (active, running, tone, through, wave, label) = app(|a| match &a.live {
        Some(l) => (
            true,
            l.started,
            l.tone,
            l.through,
            l.wave.is_some(),
            l.status(),
        ),
        None => (
            false,
            false,
            false,
            false,
            false,
            asio_link_host::tr!("ASIO остановлен", "ASIO stopped").into(),
        ),
    });
    let managed = app(|a| live::daw_running(a));
    let init = if managed {
        asio_link_host::tr!("Управляется DAW", "Controlled by DAW")
    } else if active && !running {
        asio_link_host::tr!("Освободить ASIO", "Release ASIO")
    } else {
        "Init ASIO"
    };
    let _ = SetDlgItemTextW(w, 50, &HSTRING::from(init));
    for (id, value) in [(40, tone), (41, through), (42, wave)] {
        check(w, id, value)
    }
    for id in (10..=14)
        .chain(20..=30)
        .chain(40..=42)
        .chain(50..=55)
        .chain([1])
    {
        let enable = match id {
            21 | 22 if app(|a| a.daw.is_some()) => false,
            40..=42 => running && !managed,
            50 => !running,
            53 => active,
            54 => true,
            _ => !active,
        };
        if let Ok(c) = GetDlgItem(Some(w), id) {
            let _ = EnableWindow(c, enable);
        }
    }
    let _ = SetDlgItemTextW(w, 70, &HSTRING::from(label));
}

unsafe fn apply(w: HWND) -> Result<(), String> {
    let p = read(w)?;
    let choice = selected(w, 10);
    let (id, old, data) = app(|a| {
        let id = choice
            .checked_sub(1)
            .and_then(|i| a.drivers.get(i))
            .map(|d| d.id);
        (id, a.prefs.clone(), a.encode(false))
    });
    if !app(|a| a.daw.is_some()) {
        if id.is_none() && p.auto {
            return Err(
                asio_link_host::tr!("Выберите драйвер ASIO.", "Select an ASIO driver.").into(),
            );
        }
        let bytes = p.bytes(id, &data?);
        let path = file().map_err(|e| e.to_string())?;
        if p.auto
            && std::fs::read(&path).ok().as_deref() != Some(&bytes)
            && !confirm(
                w,
                &asio_link_host::local_format!(
                    "Запускать ASIO с текущими маршрутами?{}{}",
                    "Start ASIO with the current routes?{}{}",
                    if p.wdm && p.format {
                        asio_link_host::tr!(
                            "\nИзменится формат ASIOVADPRO.",
                            "\nThe ASIOVADPRO format will change."
                        )
                    } else {
                        ""
                    },
                    if p.wdm && p.default_audio {
                        asio_link_host::tr!(
                            "\nASIOVADPRO станет устройством по умолчанию.",
                            "\nASIOVADPRO will be the default device."
                        )
                    } else {
                        ""
                    }
                ),
            )
        {
            return Err(asio_link_host::tr!("Автозапуск отменён", "Auto start cancelled").into());
        }
        if old.login != p.login
            && !confirm(
                w,
                if p.login {
                    asio_link_host::tr!(
                        "Добавить ASIO Link Pro X в автозагрузку?",
                        "Start ASIO Link Pro X with Windows?"
                    )
                } else {
                    asio_link_host::tr!(
                        "Убрать ASIO Link Pro X из автозагрузки?",
                        "Remove ASIO Link Pro X from Windows startup?"
                    )
                },
            )
        {
            return Err(asio_link_host::tr!("Изменения отменены", "Changes cancelled").into());
        }
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        if old.login != p.login {
            login(p.login)?
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            if p.login != old.login {
                let _ = login(old.login);
            }
            return Err(e.to_string());
        }
    }
    app(|a| {
        if let Some(selected) = id.filter(|_| a.daw.is_some() && a.driver != id && !a.dirty()) {
            daw::restore(a, selected);
        }
        a.driver = id;
        a.channels = p.inputs.max(p.outputs);
        if (a.rack == 6 && !p.looper) || (a.rack == 8 && !p.net2) {
            let _ = a.show_pair(4);
        }
        a.prefs = p;
    });
    Ok(())
}
unsafe fn command(w: HWND, main: HWND, id: i32) -> Result<(), String> {
    if app(|a| a.switching) {
        return Ok(());
    }
    if matches!(id, 1 | 40..=42 | 50 | 55) && app(|a| live::daw_running(a)) {
        return Ok(());
    }
    let active = app(|a| a.live.is_some());
    match id {
        1 if !active => {
            apply(w)?;
            let _ = DestroyWindow(w);
            let _ = ShowWindow(main, SW_RESTORE);
            let _ = SetForegroundWindow(main);
            let _ = InvalidateRect(Some(main), None, false);
            return Ok(());
        }
        2 => {
            let _ = DestroyWindow(w);
            return Ok(());
        }
        50 if !active => {
            apply(w)?;
            let wdm = app(|a| a.prefs.wdm);
            live::launch(main, wdm, false, false);
        }
        50 if app(|a| a.live.as_ref().is_some_and(|l| !l.started)) => live::stop(main),
        53 if active => devices::control(|l| l.stream().panel().map_err(|e| format!("{e:?}")))?,
        54 => devices::sound_panel()?,
        55 if !active => {
            fill(w, Prefs::default());
            send(w, 10, CB_SETCURSEL, 0, 0);
        }
        56 => {
            parameter::notice(
                w,
                asio_link_host::tr!("О программе", "About"),
                asio_link_host::tr!(
                    "ASIO Link Pro X\nАвтор порта на Rust — Xrustaller\n\nr8brain-free-src · MIT",
                    "ASIO Link Pro X\nRust port by Xrustaller\n\nr8brain-free-src · MIT"
                ),
                false,
            );
        }
        40..=42 if active => {
            let on = checked(w, id);
            if on
                && !confirm(
                    w,
                    match id {
                        40 => asio_link_host::tr!(
                            "Включить тон ASIO 440 Гц?",
                            "Enable 440 Hz ASIO test tone?"
                        ),
                        41 => asio_link_host::tr!(
                            "Направить входы на выходы? Возможна обратная связь.",
                            "Route inputs to outputs? Feedback is possible."
                        ),
                        _ => asio_link_host::tr!(
                            "Включить тон WDM 880 Гц?",
                            "Enable 880 Hz WDM test tone?"
                        ),
                    },
                )
            {
                return Ok(());
            }
            devices::control(|l| {
                if !l.started {
                    return Err(
                        asio_link_host::tr!("Сначала запустите ASIO", "Start ASIO first").into(),
                    );
                }
                if id == 42 {
                    l.wave = if on {
                        Some(asio_link_host::warm::WaveTone::play(
                            l.stream().rate() as u32
                        )?)
                    } else {
                        None
                    };
                } else {
                    let tone = if id == 40 { on } else { l.tone };
                    let through = if id == 41 { on } else { l.through };
                    l.stream()
                        .test_signal(tone, through)
                        .map_err(|e| format!("{e:?}"))?;
                    l.tone = tone;
                    l.through = through;
                }
                Ok(())
            })?;
        }
        _ => (),
    }
    Ok(())
}
unsafe extern "system" fn dialog(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = theme::handle(w, msg, wp, lp) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(w, GWLP_USERDATA, lp.0);
            combo(
                w,
                15,
                vec!["Русский".into(), "English".into()],
                asio_link_host::english() as usize,
            );
            let version = vad_version::installed();
            let _ = SetDlgItemTextW(
                w,
                92,
                &HSTRING::from(format!(" ASIOVADPRO {}   /   WDM", version.label())),
            );
            let mut p = app(|a| a.prefs.clone());
            let c = app(|a| p.config(a.channels));
            p.inputs = c.inputs;
            p.outputs = c.outputs;
            fill(w, p);
            let _ = SetTimer(Some(w), 72, 500, None);
            1
        }
        WM_COMMAND => {
            let main = HWND(GetWindowLongPtrW(w, GWLP_USERDATA) as _);
            let id = (wp.0 & 65535) as i32;
            if id == 15 && (wp.0 >> 16) as u32 == CBN_SELCHANGE {
                if let Err(e) = change_language(w, main, selected(w, 15) == 1) {
                    send(w, 15, CB_SETCURSEL, asio_link_host::english() as usize, 0);
                    alert(w, &e.to_string());
                }
                return 1;
            }
            if !matches!(id,1|2|40..=42|50..=56) {
                return 0;
            }
            if let Err(e) = command(w, main, id) {
                alert(w, &e)
            }
            if IsWindow(Some(w)).as_bool() {
                refresh(w);
                let _ = InvalidateRect(Some(main), None, false);
            }
            1
        }
        WM_TIMER => {
            if !app(|a| a.switching) {
                refresh(w)
            }
            1
        }
        WM_CLOSE => {
            let _ = DestroyWindow(w);
            1
        }
        WM_DESTROY => {
            WINDOW.with(|h| h.set(HWND::default()));
            0
        }
        _ => 0,
    }
}
unsafe fn create(main: HWND) -> windows::core::Result<HWND> {
    let data = layout(None);
    let w = CreateDialogIndirectParamW(
        None,
        data.as_ptr().cast(),
        None,
        Some(dialog),
        LPARAM(main.0 as isize),
    )?;
    WINDOW.with(|v| v.set(w));
    Ok(w)
}
pub unsafe fn show(main: HWND) {
    let mut w = window();
    if w.0.is_null() {
        match create(main) {
            Ok(h) => w = h,
            Err(e) => return alert(main, &e.to_string()),
        }
    }
    let _ = ShowWindow(w, SW_RESTORE);
    let _ = SetForegroundWindow(w);
}
pub unsafe fn prepare_start(main: HWND) -> bool {
    let w = window();
    if !w.0.is_null() {
        if let Err(e) = apply(w) {
            alert(w, &e);
            return false;
        }
    }
    if !app(|a| a.drivers.iter().any(|d| Some(d.id) == a.driver)) {
        show(main);
        return false;
    }
    close();
    true
}
pub unsafe fn startup(main: HWND, auto: bool) {
    let prefs = app(|a| a.prefs.clone());
    let _ = ShowWindow(
        main,
        if prefs.minimized {
            if tray::available(main) {
                SW_HIDE
            } else {
                SW_SHOWMINNOACTIVE
            }
        } else if prefs.focus {
            SW_SHOW
        } else {
            SW_SHOWNOACTIVATE
        },
    );
    if auto {
        if !tray::available(main) {
            if let Ok(w) = create(main) {
                let _ = ShowWindow(w, SW_SHOWMINNOACTIVE);
            }
        }
        live::launch(main, prefs.wdm, true, true);
        if app(|a| a.live.is_none()) {
            let _ = ShowWindow(main, SW_RESTORE);
        }
    } else if prefs.minimized
        || !file().is_ok_and(|p| p.is_file())
        || app(|a| !a.drivers.iter().any(|d| Some(d.id) == a.driver))
    {
        show(main)
    }
}
#[cfg(test)]
pub unsafe fn managed_dialog_test(main: HWND) {
    let w = create(main).unwrap();
    let enabled = |id| IsWindowEnabled(GetDlgItem(Some(w), id).unwrap()).as_bool();
    for id in [1, 10, 11, 12, 13, 14, 20, 21, 22, 40, 41, 42, 50, 55] {
        assert!(!enabled(id), "control {id}");
    }
    for id in [2, 15, 53, 54, 56] {
        assert!(enabled(id), "control {id}");
    }
    for id in [1, 40, 41, 42, 50, 55] {
        command(w, main, id).unwrap();
    }
    assert!(app(|a| live::daw_running(a)));
    close();
}
#[cfg(test)]
pub fn dialog_roundtrip() {
    unsafe {
        let w = create(HWND::default()).unwrap();
        assert!(!IsWindowVisible(w).as_bool());
        for id in [51, 52] {
            assert!(GetDlgItem(Some(w), id).is_err());
        }
        assert_eq!(read(w).unwrap(), Prefs::default());
        let shown = |id| {
            let mut s = [0u16; 128];
            let n = GetDlgItemTextW(w, id, &mut s) as usize;
            String::from_utf16_lossy(&s[..n])
        };
        assert_eq!(shown(10), "Выберите ASIO x64");
        assert_eq!(shown(11), "ASIO preferred");
        assert_eq!(shown(12), "ASIO preferred");
        assert_eq!((shown(13), shown(14)), ("32".into(), "32".into()));
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            crate::tests::preview(w, PathBuf::from(path).with_file_name("tool.bmp"));
        }
        let p = Prefs {
            inputs: 0,
            outputs: 64,
            frames: 2032,
            hz: 384000,
            strict: true,
            allow32: true,
            net2: true,
            looper: true,
            auto: true,
            ..Default::default()
        };
        fill(w, p.clone());
        assert_eq!(read(w).unwrap(), p);
        assert_eq!(shown(11), "384000");
        assert_eq!(shown(12), "2032");
        assert_eq!(shown(13), "0");
        assert_eq!(shown(14), "64");
        let id = GUID::new().unwrap();
        let b = p.bytes(Some(id), &app(|a| a.encode(false).unwrap()));
        assert_eq!(Prefs::decode(&b), Some((p, Some(id))));
        assert!(Prefs::decode(&b[..b.len() - 1]).is_none());
        send(w, 14, CB_SETCURSEL, 0, 0);
        assert!(read(w).is_err());
        close();
    }
}
