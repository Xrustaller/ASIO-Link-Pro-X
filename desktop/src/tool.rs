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
    pub network: bool,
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
            network: true,
            looper: false,
            net2: false,
            strict: false,
            format: false,
            default_audio: false,
            allow32: false,
        }
    }
}
fn flag_id(index: usize) -> i32 {
    // 31 is the startup update check, stored separately.
    if index == 11 {
        32
    } else {
        20 + index as i32
    }
}
impl Prefs {
    pub fn tabs(&self) -> impl Iterator<Item = (u8, &'static str)> {
        [
            (4, "NETWORK", self.network),
            (6, "LOOPER", self.looper),
            (8, "NETWORK 2", self.net2),
        ]
        .into_iter()
        .filter_map(|(id, label, on)| on.then_some((id, label)))
    }
    // Preserve the 45-byte header and the profile offset. Old files have
    // only bit 0 (NETWORK 2) set here, so NETWORK remains visible.
    fn stored_flags(&self) -> [u8; 11] {
        let flags = self.flags();
        let mut bytes = std::array::from_fn(|i| u8::from(flags[i]));
        bytes[6] |= u8::from(!self.network) << 1;
        bytes
    }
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
    pub(crate) fn flags(&self) -> [bool; 12] {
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
            self.network,
        ]
    }
    // Driver, ASIO channel layout and WDM enablement belong to the session.
    // Flags 21..30 and 32 are per Windows user, even when restored from a DAW.
    pub fn use_shared(&mut self, shared: &Self) {
        let local = (self.hz, self.frames, self.inputs, self.outputs, self.wdm);
        self.clone_from(shared);
        (self.hz, self.frames, self.inputs, self.outputs, self.wdm) = local;
    }
    fn parse(hz: u32, frames: i32, inputs: usize, outputs: usize, b: [bool; 12]) -> Option<Self> {
        if !RATES.contains(&hz)
            || !sizes().contains(&frames)
            || !(1..=64).contains(&inputs.max(outputs))
        {
            return None;
        }
        let [wdm, auto, login, minimized, focus, looper, net2, strict, format, default_audio, allow32, network] =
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
            network,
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
        b.extend(self.stored_flags());
        b.extend(id.unwrap_or_default().to_u128().to_le_bytes());
        if self.auto {
            b.extend(profile)
        }
        b
    }
    pub(crate) fn decode(b: &[u8]) -> Option<(Self, Option<GUID>)> {
        if b.len() < 45
            || &b[..8] != b"ALTOOL01"
            || b[18..29]
                .iter()
                .enumerate()
                .any(|(i, &v)| v > if i == 6 { 3 } else { 1 })
        {
            return None;
        }
        let cfg = Self::parse(
            u32::from_le_bytes(b[8..12].try_into().ok()?),
            i32::from_le_bytes(b[12..16].try_into().ok()?),
            b[16] as usize,
            b[17] as usize,
            std::array::from_fn(|i| {
                if i == 11 {
                    b[24] & 2 == 0
                } else {
                    b[18 + i] & 1 != 0
                }
            }),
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
pub(super) fn file() -> io::Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::Error::other("LOCALAPPDATA"))?)
            .join("AsioLinkRust")
            .join("Tool.bin"),
    )
}
fn stored(path: &std::path::Path) -> io::Result<Option<(Prefs, Vec<u8>)>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let (prefs, _) = Prefs::decode(&bytes)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Tool.bin"))?;
            Ok(Some((prefs, bytes)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
pub fn shared() -> Option<Prefs> {
    Some(stored(&file().ok()?).ok()??.0)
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
pub(super) unsafe fn login(on: bool) -> Result<(), String> {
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
thread_local! {
    static CHANGED: u32 = unsafe { RegisterWindowMessageW(w!("ASIO.Link.Pro.X.SettingsChanged.1")) };
}
unsafe fn notify() {
    let msg = CHANGED.with(|m| *m);
    if msg != 0 {
        let _ = PostMessageW(
            Some(HWND_BROADCAST),
            msg,
            WPARAM(std::process::id() as usize),
            LPARAM(0),
        );
    }
}
pub unsafe fn sync(main: HWND, msg: u32, wp: WPARAM) -> bool {
    if msg < 0xc000 || !CHANGED.with(|m| *m == msg) {
        return false;
    }
    if wp.0 == std::process::id() as usize {
        return true;
    }
    let w = window();
    let lang = asio_link_host::english();
    load_language();
    if let Some(shared) = shared() {
        let old = app(|a| {
            let old = a.prefs.flags();
            a.prefs.use_shared(&shared);
            a.sync_tabs();
            old
        });
        if !w.0.is_null() {
            for (i, on) in shared.flags().into_iter().enumerate().skip(1) {
                let id = flag_id(i);
                // Keep pending edits in other open settings windows.
                if checked(w, id) == old[i] {
                    check(w, id, on);
                }
            }
        }
    }
    if !w.0.is_null() {
        check(w, 31, check_at_start());
        if lang != asio_link_host::english() {
            translate(w);
        }
        refresh(w);
        let _ = InvalidateRect(Some(w), None, true);
    }
    let _ = InvalidateRect(Some(main), None, false);
    true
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
pub fn check_at_start() -> bool {
    file()
        .ok()
        .and_then(|p| std::fs::read(p.with_file_name("Updates.txt")).ok())
        .as_deref()
        != Some(b"0")
}
fn save_update_setting(on: bool) -> io::Result<()> {
    let path = file()?.with_file_name("Updates.txt");
    std::fs::create_dir_all(path.parent().unwrap())?;
    profiles::replace(&path, if on { b"1" } else { b"0" })
}
pub unsafe fn update_controls(w: HWND) {
    let (label, button, busy) = updates::labels();
    let _ = SetDlgItemTextW(w, 72, &HSTRING::from(label));
    let _ = SetDlgItemTextW(w, 57, &HSTRING::from(button));
    if let Ok(b) = GetDlgItem(Some(w), 57) {
        let _ = EnableWindow(b, !busy);
    }
}
unsafe fn translate(w: HWND) {
    update_controls(w);
    layout(Some(w));
    let pick = selected(w, 10);
    driver_list(w, Some(pick));
    send(w, 15, CB_SETCURSEL, asio_link_host::english() as usize, 0);
    for id in [11, 12] {
        let current = selected(w, id);
        send(w, id, CB_DELETESTRING, 0, 0);
        let s = HSTRING::from(asio_link_host::tr!("По выбору драйвера", "Driver default"));
        send(w, id, CB_INSERTSTRING, 0, s.as_ptr() as isize);
        send(w, id, CB_SETCURSEL, current, 0);
    }
}
unsafe fn change_language(w: HWND, main: HWND, en: bool) -> io::Result<()> {
    let path = file()?.with_file_name("Language.txt");
    std::fs::create_dir_all(path.parent().unwrap())?;
    profiles::replace(&path, if en { b"en" } else { b"ru" })?;
    asio_link_host::set_english(en);
    translate(w);
    notify();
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
        // Present the dialog and its children together, including live statistics.
        WS_EX_COMPOSITED.0 as u16,
        (WS_EX_COMPOSITED.0 >> 16) as u16,
        0,
        0,
        0,
        354,
        419,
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
        let style = if cls == 0x80 && matches!(id, 1 | 2 | 50..=57) {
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
    for (id, x, w, label) in [
        (55, 10, 89, asio_link_host::tr!("Сбросить", "Reset")),
        (56, 104, 68, asio_link_host::tr!("О программе", "About")),
        (1, 178, 82, asio_link_host::tr!("Применить", "Apply")),
        (2, 265, 80, asio_link_host::tr!("Закрыть", "Close")),
    ] {
        item(0x80, id, x, 392, w, 19, tab | u32::from(id == 1), label)
    }
    b.push(0);
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}
unsafe fn send(w: HWND, id: i32, msg: u32, x: usize, y: isize) -> isize {
    SendDlgItemMessageW(w, id, msg, WPARAM(x), LPARAM(y)).0
}
unsafe fn check(w: HWND, id: i32, on: bool) {
    if checked(w, id) != on {
        send(w, id, BM_SETCHECK, on as usize, 0);
    }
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
pub unsafe fn driver_finished() {
    let w = window();
    if !w.0.is_null() {
        driver_list(w, None);
        refresh(w);
    }
}
unsafe fn driver_list(w: HWND, preserve: Option<usize>) {
    let (mut names, pick) = app(|a| {
        (
            a.drivers.iter().map(|d| d.name.clone()).collect::<Vec<_>>(),
            a.drivers
                .iter()
                .position(|d| {
                    Some(d.id)
                        == a.live
                            .as_ref()
                            .and_then(|l| l.requested_driver())
                            .or(a.driver)
                })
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
            asio_link_host::tr!("По выбору драйвера", "Driver default").into()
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
        check(w, flag_id(i), on)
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
        std::array::from_fn(|i| checked(w, flag_id(i))),
    )
    .ok_or(
        asio_link_host::tr!(
            "Выберите хотя бы один вход или выход.",
            "Select at least one input or output."
        )
        .into(),
    )
}
thread_local! { static WARNING: Cell<bool> = const {Cell::new(false)}; }
// Even an identical WM_SETTEXT can repaint a native control synchronously.
unsafe fn refresh_text(w: HWND, id: i32, text: &str) {
    let mut current = [0u16; 512];
    let len = GetDlgItemTextW(w, id, &mut current) as usize;
    if len == current.len() - 1 || !current[..len].iter().copied().eq(text.encode_utf16()) {
        let _ = SetDlgItemTextW(w, id, &HSTRING::from(text));
    }
}
unsafe fn status(w: HWND, label: String) {
    let (initial, saved, daw, unavailable) = app(|a| {
        (
            a.live.as_ref().filter(|l| l.wdm).map(|l| l.initial_flags),
            a.prefs.flags(),
            a.daw.is_some(),
            [6, 8].map(|rack| a.live.is_some() && !a.has_pair(rack)),
        )
    });
    let pick = selected(w, 10);
    let (pending, changing, missing) = app(|a| {
        let id = pick
            .checked_sub(1)
            .and_then(|i| a.drivers.get(i))
            .map(|d| d.id);
        (
            a.live
                .as_ref()
                .is_some_and(|l| l.requested_driver().is_some()),
            live::daw_running(a) && id.is_some() && id != a.driver,
            a.live.is_none() && id.is_none(),
        )
    });
    let error = app(|a| a.live.as_ref().and_then(|l| l.driver_error.clone()));
    let text = if pending {
        Some(asio_link_host::tr!(
            "Ожидание перезапуска ASIO в DAW…",
            "Waiting for DAW to restart ASIO…"
        ))
    } else if changing {
        Some(asio_link_host::tr!(
            "Драйвер изменится после перезапуска ASIO в DAW.",
            "The driver will change after the DAW restarts ASIO."
        ))
    } else if error.is_some() {
        error.as_deref()
    } else if missing {
        Some(asio_link_host::tr!(
            "Выберите ASIO-драйвер.",
            "Select an ASIO driver."
        ))
    } else if initial.is_some_and(|flags| (7..=10).any(|i| checked(w, flag_id(i)) != flags[i])) {
        Some(if daw {
            asio_link_host::tr!(
                "Изменения вступят в силу после перезапуска ASIO в DAW.",
                "Restart ASIO in your DAW to apply changes."
            )
        } else {
            asio_link_host::tr!(
                "Изменения вступят в силу после перезапуска ASIO.",
                "Restart ASIO to apply changes."
            )
        })
    } else if unavailable
        .into_iter()
        .enumerate()
        .any(|(i, missing)| missing && !saved[5 + i] && checked(w, 25 + i as i32))
    {
        Some(asio_link_host::tr!(
            "Новую вкладку можно добавить после остановки ASIO.",
            "Stop ASIO before adding a new tab."
        ))
    } else if [1, 3, 4]
        .into_iter()
        .any(|i| checked(w, flag_id(i)) != saved[i])
    {
        Some(asio_link_host::tr!(
            "Изменения вступят в силу при следующем запуске.",
            "Changes take effect on the next launch."
        ))
    } else {
        None
    };
    WARNING.set(text.is_some());
    refresh_text(w, 70, text.unwrap_or(&label));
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
    let pending = app(|a| {
        a.live
            .as_ref()
            .is_some_and(|l| l.requested_driver().is_some())
    });
    let init = if managed {
        asio_link_host::tr!("Управляется DAW", "Controlled by DAW")
    } else if active && !running {
        asio_link_host::tr!("Освободить ASIO", "Release ASIO")
    } else {
        "Init ASIO"
    };
    refresh_text(w, 50, init);
    for (id, value) in [(40, tone), (41, through), (42, wave)] {
        check(w, id, value)
    }
    for id in (10..=14)
        .chain(20..=30)
        .chain([32])
        .chain(40..=42)
        .chain(50..=55)
        .chain([1])
    {
        let enable = match id {
            10 => !active || (managed && !pending),
            1 => !pending,
            22..=30 | 32 => true,
            21 => !active && app(|a| a.daw.is_none()),
            40..=42 => running && !managed,
            50 => !running,
            53 => active,
            54 => true,
            _ => !active,
        };
        if let Ok(c) = GetDlgItem(Some(w), id) {
            if IsWindowEnabled(c).as_bool() != enable {
                let _ = EnableWindow(c, enable);
            }
        }
    }
    status(w, label);
    let (monitor, stages, errors) = app(|a| {
        let Some(l) = a.live.as_ref().filter(|l| l.started) else {
            return ("—".to_string(), String::new(), String::new());
        };
        let t = l.activity.timing;
        let monitor = asio_link_host::local_format!(
            "ASIO {} · макс. {} мкс      Клиенты {} · макс. {} мкс",
            "ASIO {} · peak {} µs      Clients {} · peak {} µs",
            t.processing,
            t.max_processing,
            t.clients,
            t.max_clients
        );
        let stages = asio_link_host::local_format!(
            "Блокировка {} мкс · Чтение WDM {} мкс · Запись WDM {} мкс · Выход {} мкс",
            "Lock wait {} µs · WDM read {} µs · WDM write {} µs · Output {} µs",
            t.graph_wait,
            t.wdm_read,
            t.wdm_write,
            t.output
        );
        let errors = asio_link_host::local_format!(
            "Превышения периода {} · Пропуски клиентов {} · Пики выхода > 0 дБ {}",
            "Period overruns {} · Missed client blocks {} · Output peaks > 0 dB {}",
            t.overruns,
            t.missed,
            t.overloads
        );
        (monitor, stages, errors)
    });
    refresh_text(w, 74, &stages);
    refresh_text(w, 73, &errors);
    refresh_text(w, 71, &monitor);
}

// Preserve the standalone driver's GUID and embedded auto-start profile
// byte for byte when a running instance only edits common preferences.
fn common_bytes(base: Option<&[u8]>, prefs: &Prefs) -> Vec<u8> {
    let mut bytes = base
        .map(Vec::from)
        .unwrap_or_else(|| Prefs::default().bytes(None, &[]));
    bytes[20..29].copy_from_slice(&prefs.stored_flags()[2..]);
    bytes
}
unsafe fn apply(w: HWND) -> Result<(), String> {
    let mut p = read(w)?;
    let choice = selected(w, 10);
    let (id, old) = app(|a| {
        let id = choice
            .checked_sub(1)
            .and_then(|i| a.drivers.get(i))
            .map(|d| d.id);
        (id, a.prefs.clone())
    });
    let (active, hosted) = app(|a| (a.live.is_some(), a.daw.is_some()));
    let path = file().map_err(|e| e.to_string())?;
    let disk = stored(&path).map_err(|e| e.to_string())?;
    let previous = disk.as_ref().map(|(_, b)| b.as_slice());
    let standalone = !active && !hosted;
    let change = app(|a| {
        live::daw_running(a)
            && id != a.driver
            && (id.is_some() || a.drivers.iter().any(|d| Some(d.id) == a.driver))
    });
    if change && id.is_none() {
        return Err(asio_link_host::tr!("Выберите ASIO-драйвер.", "Select an ASIO driver.").into());
    }

    if let Some((latest, _)) = &disk {
        let baseline = old.flags();
        let mut flags = p.flags();
        for (i, saved) in latest.flags().into_iter().enumerate().skip(1) {
            if flags[i] == baseline[i] {
                flags[i] = saved;
            }
        }
        p = Prefs::parse(p.hz, p.frames, p.inputs, p.outputs, flags).unwrap();
    }
    let bytes = if standalone {
        if id.is_none() && p.auto {
            return Err(
                asio_link_host::tr!("Выберите драйвер ASIO.", "Select an ASIO driver.").into(),
            );
        }
        let bytes = p.bytes(id, &app(|a| a.encode(false))?);
        if p.auto
            && previous != Some(bytes.as_slice())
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
                            "\nЕсли оба устройства ASIOVADPRO 01 доступны, они станут основными до остановки ASIO.",
                            "\nIf both ASIOVADPRO 01 devices are available, they will be the defaults until ASIO stops."
                        )
                    } else {
                        ""
                    }
                ),
            )
        {
            return Err(asio_link_host::tr!("Автозапуск отменён", "Auto start cancelled").into());
        }
        bytes
    } else {
        let b = common_bytes(previous, &p);
        p.auto = b[19] != 0;
        b
    };
    let was_login = disk.as_ref().is_some_and(|(s, _)| s.login);
    if was_login != p.login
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
    if previous != Some(bytes.as_slice()) {
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        lock.lock().map_err(|e| e.to_string())?;
        if stored(&path).map_err(|e| e.to_string())? != disk {
            return Err(asio_link_host::tr!(
                "Настройки изменились в другом окне. Повторите сохранение.",
                "Settings changed in another window. Save again."
            )
            .into());
        }
        if was_login != p.login {
            login(p.login)?;
        }
        if let Err(e) = profiles::replace(&path, &bytes) {
            if was_login != p.login {
                let _ = login(was_login);
            }
            return Err(e.to_string());
        }
        notify();
    }
    if let Some(target) = id.filter(|_| change) {
        app(|a| {
            a.live
                .as_mut()
                .ok_or_else(|| "ASIO".to_owned())?
                .select_driver(target)
        })?;
    }
    app(|a| {
        if active {
            a.prefs.use_shared(&p);
            a.sync_tabs();
            return;
        }
        if let Some(selected) = id.filter(|_| a.daw.is_some() && a.driver != id && !a.dirty()) {
            daw::restore(a, selected);
        }
        a.driver = id;
        a.channels = p.inputs.max(p.outputs);
        a.prefs = p;
        a.sync_tabs();
    });
    Ok(())
}
unsafe fn command(w: HWND, main: HWND, id: i32) -> Result<(), String> {
    if app(|a| a.switching) {
        return Ok(());
    }
    if matches!(id, 40..=42 | 50 | 55) && app(|a| live::daw_running(a)) {
        return Ok(());
    }
    let active = app(|a| a.live.is_some());
    match id {
        1 => {
            apply(w)?;
            if active {
                let flags = app(|a| a.prefs.flags());
                for (i, on) in flags.into_iter().enumerate().skip(1) {
                    check(w, flag_id(i), on);
                }
                let _ = InvalidateRect(Some(main), None, false);
                return Ok(());
            }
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
        57 => {
            if updates::available().is_some() {
                updates::open(w)
            } else {
                updates::start(main);
                update_controls(w);
            }
        }
        56 => about::show(w)?,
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
        if msg == WM_CTLCOLORSTATIC && WARNING.get() && GetDlgCtrlID(HWND(lp.0 as _)) == 70 {
            let _ = SetTextColor(HDC(wp.0 as _), color(0xffce56));
        }
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(w, GWLP_USERDATA, lp.0);
            check(w, 31, check_at_start());
            update_controls(w);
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
            if id == 10 && (wp.0 >> 16) as u32 == CBN_SELCHANGE {
                app(|a| {
                    if let Some(l) = a.live.as_mut() {
                        l.driver_error = None;
                    }
                });
                refresh(w);
                return 1;
            }
            if id == 15 && (wp.0 >> 16) as u32 == CBN_SELCHANGE {
                if let Err(e) = change_language(w, main, selected(w, 15) == 1) {
                    send(w, 15, CB_SETCURSEL, asio_link_host::english() as usize, 0);
                    alert(w, &e.to_string());
                }
                return 1;
            }
            if id == 31 && (wp.0 >> 16) as u32 == BN_CLICKED {
                if let Err(e) = save_update_setting(checked(w, 31)) {
                    check(w, 31, check_at_start());
                    alert(w, &e.to_string());
                } else {
                    notify();
                }
                return 1;
            }
            if (20..=30).contains(&id) || id == 32 {
                refresh(w);
                return 1;
            }
            if !matches!(id,1|2|40..=42|50..=57) {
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
    if auto && app(|a| a.drivers.iter().any(|d| Some(d.id) == a.driver)) {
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
pub unsafe fn choose_test_driver(main: HWND, index: usize) {
    let w = create(main).unwrap();
    assert!(IsWindowEnabled(GetDlgItem(Some(w), 10).unwrap()).as_bool());
    send(w, 10, CB_SETCURSEL, index + 1, 0);
    refresh(w);
    assert!(WARNING.get());
    command(w, main, 1).unwrap();
    refresh(w);
    for id in [1, 10, 50] {
        assert!(!IsWindowEnabled(GetDlgItem(Some(w), id).unwrap()).as_bool());
    }
    close();
}
#[cfg(test)]
pub unsafe fn managed_dialog_test(main: HWND) {
    let w = create(main).unwrap();
    let enabled = |id| IsWindowEnabled(GetDlgItem(Some(w), id).unwrap()).as_bool();
    assert!(enabled(10));
    for id in [11, 12, 13, 14, 20, 21, 40, 41, 42, 50, 55] {
        assert!(!enabled(id), "control {id}");
    }
    for id in [
        1, 2, 15, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 53, 54, 56, 57,
    ] {
        assert!(enabled(id), "control {id}");
    }
    let original = app(|a| {
        let t = &mut a.live.as_mut().unwrap().activity.timing;
        let old = *t;
        t.graph_wait = 201;
        t.wdm_read = 302;
        t.wdm_write = 403;
        t.output = 54;
        t.overruns = 75;
        t.missed = 86;
        t.overloads = 97;
        t.processing = 1234;
        t.max_processing = 5678;
        t.clients = 234;
        t.max_clients = 456;
        old
    });
    check(w, 27, true);
    refresh(w);
    check_idle_refresh(w);
    let mut buffer = [0u16; 128];
    let len = GetDlgItemTextW(w, 71, &mut buffer);
    let text = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(["1234", "5678", "234", "456"]
        .iter()
        .all(|v| text.contains(v)));
    let len = GetDlgItemTextW(w, 74, &mut buffer);
    let stages = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(["201", "302", "403", "54"]
        .iter()
        .all(|v| stages.contains(v)));
    let len = GetDlgItemTextW(w, 73, &mut buffer);
    let diagnostics = String::from_utf16_lossy(&buffer[..len as usize]);
    assert!(diagnostics.contains("75") && diagnostics.contains("86") && diagnostics.contains("97"));
    app(|a| a.live.as_mut().unwrap().activity.timing = original);
    assert!(WARNING.get());
    if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
        crate::tests::preview(w, PathBuf::from(path).with_file_name("managed.bmp"));
    }
    check(w, 27, false);
    refresh(w);
    assert!(!WARNING.get());
    for id in [40, 41, 42, 50, 55] {
        command(w, main, id).unwrap();
    }
    assert!(app(|a| live::daw_running(a)));
    close();
}
#[cfg(test)]
unsafe fn check_idle_refresh(w: HWND) {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    unsafe extern "system" fn observe(
        w: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        _: usize,
        data: usize,
    ) -> LRESULT {
        if matches!(
            msg,
            WM_SETTEXT | BM_SETCHECK | WM_ENABLE | CB_RESETCONTENT | CB_SETCURSEL
        ) {
            *(data as *mut usize) += 1;
        }
        DefSubclassProc(w, msg, wp, lp)
    }
    let mut writes = 0usize;
    let controls = [10, 11, 12, 13, 14, 15, 40, 41, 42, 50, 70, 71, 73, 74]
        .map(|id| GetDlgItem(Some(w), id).unwrap());
    for c in controls {
        assert!(SetWindowSubclass(c, Some(observe), 99, (&raw mut writes) as usize).as_bool());
    }
    SendMessageW(w, WM_TIMER, Some(WPARAM(72)), None);
    for c in controls {
        assert!(RemoveWindowSubclass(c, Some(observe), 99).as_bool());
    }
    assert_eq!(writes, 0, "timer rewrote unchanged settings");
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
        check_idle_refresh(w);
        let tabs = [32, 25, 26].map(|id| {
            let mut rect = RECT::default();
            GetWindowRect(GetDlgItem(Some(w), id).unwrap(), &mut rect).unwrap();
            rect
        });
        assert!(
            tabs.windows(2).all(|pair| pair[0].right < pair[1].left),
            "overlapping NETWORK / LOOPER / NETWORK 2 controls"
        );
        let shown = |id| {
            let mut s = [0u16; 128];
            let n = GetDlgItemTextW(w, id, &mut s) as usize;
            String::from_utf16_lossy(&s[..n])
        };
        assert_eq!(shown(10), "Выберите ASIO x64");
        assert_eq!(shown(70), "Выберите ASIO-драйвер.");
        assert_eq!(shown(57), "Проверить обновления");
        assert_eq!(shown(72), concat!("v", env!("CARGO_PKG_VERSION")));
        assert_eq!(shown(11), "По выбору драйвера");
        assert_eq!(shown(12), "По выбору драйвера");
        assert_eq!((shown(13), shown(14)), ("32".into(), "32".into()));
        if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
            let path = PathBuf::from(path);
            crate::tests::preview(w, path.with_file_name("tool.bmp"));
            asio_link_host::set_english(true);
            translate(w);
            refresh(w);
            crate::tests::preview(w, path.with_file_name("tool-en.bmp"));
            asio_link_host::set_english(false);
            translate(w);
            refresh(w);
        }
        let p = Prefs {
            inputs: 0,
            outputs: 64,
            frames: 2032,
            hz: 384000,
            strict: true,
            allow32: true,
            network: false,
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

#[test]
fn shared_settings_keep_host_and_standalone_audio_separate() {
    let guid = GUID::new().unwrap();
    let standalone = Prefs {
        auto: true,
        hz: 44100,
        frames: 128,
        inputs: 2,
        outputs: 8,
        ..Default::default()
    };
    let raw = standalone.bytes(Some(guid), empty_profile().bytes());
    let mut daw = Prefs {
        hz: 48000,
        frames: 256,
        wdm: false,
        net2: true,
        strict: true,
        ..Default::default()
    };
    let saved = common_bytes(Some(&raw), &daw);
    let (mut prefs, id) = Prefs::decode(&saved).unwrap();
    assert_eq!(id, Some(guid));
    assert_eq!(&saved[29..], &raw[29..]);
    assert!(prefs.auto && prefs.net2 && prefs.strict && prefs.wdm);
    assert_eq!(
        (prefs.hz, prefs.frames, prefs.inputs, prefs.outputs),
        (44100, 128, 2, 8)
    );
    prefs.looper = true;
    daw.use_shared(&prefs);
    assert!(daw.looper && !daw.wdm);
    assert_eq!(
        (daw.hz, daw.frames, daw.inputs, daw.outputs),
        (48000, 256, 32, 32)
    );
}
