//! Native ASIO Link Pro X. Configuration belongs only to the Rust host.
mod preferences;
use preferences::{common_bytes, flag_id};
pub use preferences::{Prefs, Snapshot};
mod layout;
mod status;
use status::refresh;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub use tests::{choose_test_driver, dialog_roundtrip, managed_dialog_test};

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
            let Snapshot { prefs, .. } = Prefs::decode(&bytes)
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
    let Some(Snapshot {
        prefs,
        driver: id,
        profile,
    }) = Prefs::decode(&b)
    else {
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
        a.restore_tool(profile)
    }
    auto
}
pub(super) unsafe fn login(on: bool) -> Result<(), String> {
    let module = own_module().map_err(|e| e.to_string())?;
    let mut buf = vec![0u16; 32768];
    let len = GetModuleFileNameW(Some(module), &mut buf) as usize;
    if len == 0 || len >= buf.len() {
        return Err(io::Error::last_os_error().to_string());
    }
    let mut path = PathBuf::from(OsString::from_wide(&buf[..len]));
    if module != GetModuleHandleW(None).map_err(|e| e.to_string())? {
        path.set_file_name("ASIO Link Pro X.exe");
    }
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
        check(w, 33, embedded_enabled());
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
pub fn embedded_enabled() -> bool {
    file()
        .ok()
        .and_then(|p| std::fs::read(p.with_file_name("Engine.txt")).ok())
        .as_deref()
        == Some(b"1")
}
fn save_switch(name: &str, on: bool) -> io::Result<()> {
    let path = file()?.with_file_name(name);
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
    layout::translate(w);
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
        p.merge_unchanged(&old, latest);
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
        59 if app(|a| a.daw.is_none()) => {
            // Use the normal shutdown path for dirty profiles and pending FLAC writes.
            if app(|a| a.dirty()) {
                let _ = ShowWindow(main, SW_RESTORE);
            }
            let _ = PostMessageW(Some(main), WM_CLOSE, WPARAM(0), LPARAM(0));
            return Ok(());
        }
        // IDCANCEL is also sent by Escape. It must never exit the application.
        2 | 59 => {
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
            check(w, 33, embedded_enabled());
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
                layout::VAD_HEADER.into(),
                &HSTRING::from(format!("ASIOVADPRO {}   /   WDM", version.label())),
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
            if id == i32::from(theme::INFO_BUTTON) && (wp.0 >> 16) as u32 == BN_CLICKED {
                parameter::notice(
                    w,
                    asio_link_host::tr!("Режимы движка", "Engine modes"),
                    asio_link_host::tr!(
                        "Внутри DAW\n+ Экономит ресурсы процессора и память.\n− Зависание DAW может прервать весь звук.\n\nОтдельный процесс\n+ Другие маршруты могут работать при зависании DAW.\n− Требует больше ресурсов процессора и памяти.",
                        "Inside DAW\n+ Lower CPU and memory use.\n− A DAW freeze can interrupt all audio.\n\nSeparate process\n+ Other routes can keep working if the DAW freezes.\n− Higher CPU and memory use."
                    ),
                    false,
                );
                return 1;
            }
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
            if matches!(id, 31 | 33) && (wp.0 >> 16) as u32 == BN_CLICKED {
                let name = if id == 31 {
                    "Updates.txt"
                } else {
                    "Engine.txt"
                };
                if let Err(e) = save_switch(name, checked(w, id)) {
                    check(w, 31, check_at_start());
                    check(w, 33, embedded_enabled());
                    alert(w, &e.to_string());
                } else {
                    refresh(w);
                    notify();
                }
                return 1;
            }
            if (20..=30).contains(&id) || id == 32 {
                refresh(w);
                return 1;
            }
            if !matches!(id,1|2|40..=42|50..=57|59) {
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
    let data = layout::template();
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
