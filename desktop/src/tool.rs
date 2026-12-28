//! Native ASIO Link Pro X. Configuration belongs only to the Rust host.
mod preferences;
use preferences::{common_bytes, flag_id};
pub use preferences::{Prefs, Snapshot, WindowsBindings};
mod layout;
mod status;
use status::refresh;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub use tests::{choose_test_driver, dialog_roundtrip, managed_dialog_test};

use super::*;
use asio_link_host::{
    i18n::{self, Language, LANGUAGES},
    ToolConfig,
};
use std::cell::Cell;
use std::io;
use windows::core::GUID;
use windows::Win32::System::Registry::*;

// IDs are shared by the dialog template, WM_COMMAND and live refresh.
// Keep the contiguous ranges used for the ASIO selectors, flags and tests.
mod control {
    pub(super) const APPLY: i32 = 1;
    pub(super) const CANCEL: i32 = 2;

    pub(super) const DRIVER: i32 = 10;
    pub(super) const SAMPLE_RATE: i32 = 11;
    pub(super) const BUFFER_SIZE: i32 = 12;
    pub(super) const INPUTS: i32 = 13;
    pub(super) const OUTPUTS: i32 = 14;
    pub(super) const LANGUAGE: i32 = 15;

    pub(super) const WDM: i32 = 20;
    pub(super) const AUTO_START: i32 = 21;
    pub(super) const LOGIN: i32 = 22;
    pub(super) const MINIMIZED: i32 = 23;
    pub(super) const FOCUS: i32 = 24;
    pub(super) const LOOPER: i32 = 25;
    pub(super) const NETWORK2: i32 = 26;
    pub(super) const STRICT_CLOCK: i32 = 27;
    pub(super) const MATCH_FORMAT: i32 = 28;
    pub(super) const DEFAULT_DEVICE: i32 = 29;
    pub(super) const PCM32: i32 = 30;
    pub(super) const CHECK_UPDATES: i32 = 31;
    pub(super) const NETWORK: i32 = 32;
    pub(super) const EMBEDDED: i32 = 33;

    pub(super) const ASIO_TONE: i32 = 40;
    pub(super) const MONITOR_INPUT: i32 = 41;
    pub(super) const WDM_TONE: i32 = 42;

    pub(super) const INITIALIZE: i32 = 50;
    pub(super) const ASIO_PANEL: i32 = 53;
    pub(super) const WINDOWS_SOUND: i32 = 54;
    pub(super) const RESET: i32 = 55;
    pub(super) const ABOUT: i32 = 56;
    pub(super) const UPDATE: i32 = 57;
    pub(super) const EXIT: i32 = 59;
    pub(super) const WINDOWS_DEVICES: i32 = 60;

    pub(super) const STATUS: i32 = 70;
    pub(super) const TIMING: i32 = 71;
    pub(super) const VERSION: i32 = 72;
    pub(super) const COUNTERS: i32 = 73;
    pub(super) const STAGES: i32 = 74;
}

const STATUS_TIMER: usize = 72;
const STATUS_POLL_MS: u32 = 500;

// The zero entry in both lists asks the driver for its preferred value.
const SAMPLE_RATES_HZ: [u32; 13] = [
    0, 11025, 12000, 22050, 24000, 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000,
];
fn buffer_sizes() -> Vec<i32> {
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

fn read_saved_settings(path: &std::path::Path) -> io::Result<Option<(Prefs, Vec<u8>)>> {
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
    Some(read_saved_settings(&file().ok()?).ok()??.0)
}

pub fn load(model: &mut App, restore: bool) -> Option<WindowsBindings> {
    let bytes = std::fs::read(file().ok()?).ok()?;
    let Some(Snapshot {
        prefs,
        driver: id,
        profile,
        windows,
    }) = Prefs::decode(&bytes)
    else {
        model.note = asio_link_host::tr!(INVALID_TOOL_SETTINGS_AUTO_START_CANCELLED).into();
        return None;
    };
    let auto = restore && prefs.auto;
    model.driver = id;
    model.channels = prefs.inputs.max(prefs.outputs);
    model.prefs = prefs;
    if auto {
        model.restore_tool(profile)
    }
    auto.then_some(windows)
}

pub(super) unsafe fn login(on: bool) -> Result<(), String> {
    let module = own_module().map_err(|e| e.to_string())?;
    let mut module_path = vec![0u16; PATH_BUFFER_UNITS];
    let length = GetModuleFileNameW(Some(module), &mut module_path) as usize;
    if length == 0 || length >= module_path.len() {
        return Err(io::Error::last_os_error().to_string());
    }
    let mut path = PathBuf::from(OsString::from_wide(&module_path[..length]));
    if module != GetModuleHandleW(None).map_err(|e| e.to_string())? {
        path.set_file_name("ASIO Link Pro X.exe");
    }
    let value = format!("\"{}\" --startup", path.display());
    let bytes: Vec<u8> = value
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    // Reserve 260 UTF-16 units for the startup command, including the terminating NUL.
    const RUN_COMMAND_BYTES: usize = 260 * size_of::<u16>();
    if on && bytes.len() > RUN_COMMAND_BYTES {
        return Err(asio_link_host::tr!(EXE_PATH_TOO_LONG_FOR_WINDOWS_STARTUP).into());
    }
    let mut key = HKEY::default();
    RegCreateKeyExW(
        HKEY_CURRENT_USER,
        w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
        None,
        None,
        REG_OPTION_NON_VOLATILE,
        KEY_SET_VALUE,
        None,
        &mut key,
        None,
    )
    .ok()
    .map_err(|e| e.to_string())?;
    let result = if on {
        RegSetValueExW(key, w!("AsioLinkRust"), None, REG_SZ, Some(&bytes))
    } else {
        RegDeleteValueW(key, w!("AsioLinkRust"))
    };
    let _ = RegCloseKey(key);
    if !on && result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    result.ok().map_err(|e| e.to_string())
}

thread_local! {
    static CHANGED: u32 = unsafe { RegisterWindowMessageW(w!("ASIO.Link.Pro.X.SettingsChanged.1")) };
}
unsafe fn broadcast_settings_change() {
    let msg = CHANGED.with(|message| *message);
    if msg != 0 {
        let _ = PostMessageW(
            Some(HWND_BROADCAST),
            msg,
            WPARAM(std::process::id() as usize),
            LPARAM(0),
        );
    }
}

pub(super) fn settings_changed(msg: u32) -> bool {
    msg >= FIRST_REGISTERED_MESSAGE && CHANGED.with(|message| *message == msg)
}

pub unsafe fn sync(main: HWND, msg: u32, wp: WPARAM) -> bool {
    if !settings_changed(msg) {
        return false;
    }
    if wp.0 == std::process::id() as usize {
        return true;
    }
    let dialog_window = window();
    let lang = i18n::language();
    load_language();
    if let Some(shared) = shared() {
        let old = app(|model| {
            let old = model.prefs.flags();
            model.prefs.use_shared(&shared);
            model.sync_tabs();
            old
        });
        if !dialog_window.0.is_null() {
            for (i, on) in shared.flags().into_iter().enumerate().skip(1) {
                let id = flag_id(i);
                // Keep pending edits in other open settings windows.
                if is_checked(dialog_window, id) == old[i] {
                    set_checked(dialog_window, id, on);
                }
            }
        }
    }
    if !dialog_window.0.is_null() {
        set_checked(dialog_window, control::CHECK_UPDATES, check_at_start());
        set_checked(dialog_window, control::EMBEDDED, embedded_enabled());
        if lang != i18n::language() {
            translate(dialog_window);
        }
        refresh(dialog_window);
        let _ = InvalidateRect(Some(dialog_window), None, true);
    }
    let _ = InvalidateRect(Some(main), None, false);
    true
}

thread_local! {
    static WINDOW: Cell<HWND> = Cell::new(HWND::default());
}
pub fn window() -> HWND {
    WINDOW.with(Cell::get)
}

pub unsafe fn close() {
    let dialog_window = window();
    if !dialog_window.0.is_null() {
        let _ = DestroyWindow(dialog_window);
    }
}

pub unsafe fn load_language() {
    i18n::set_language(saved_language());
}

pub(super) unsafe fn saved_language() -> Language {
    // Per-user override takes precedence over the installer's machine default.
    let saved = file()
        .ok()
        .and_then(|path| std::fs::read_to_string(path.with_file_name("Language.txt")).ok());
    Language::preferred(saved.as_deref(), || {
        let mut buf = [0u16; 64];
        let mut size = size_of_val(&buf) as u32;
        if !RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"Software\ASIO Link Pro X"),
            w!("Language"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_ok()
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0)?;
        Some(String::from_utf16_lossy(&buf[..end]))
    })
}

pub fn check_at_start() -> bool {
    file()
        .ok()
        .and_then(|path| std::fs::read(path.with_file_name("Updates.txt")).ok())
        .as_deref()
        != Some(b"0")
}

pub fn embedded_enabled() -> bool {
    match file().and_then(|path| std::fs::read(path.with_file_name("Engine.txt"))) {
        Ok(value) => value == b"1",
        // Only a missing preference is a first run or reset. Keep isolation
        // if an existing setting cannot be read.
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

fn save_switch(name: &str, on: bool) -> io::Result<()> {
    let path = file()?.with_file_name(name);
    std::fs::create_dir_all(path.parent().unwrap())?;
    profiles::replace(&path, if on { b"1" } else { b"0" })
}

pub unsafe fn update_controls(dialog_window: HWND) {
    let (label, button, busy) = updates::labels();
    let _ = SetDlgItemTextW(dialog_window, control::VERSION, &HSTRING::from(label));
    let _ = SetDlgItemTextW(dialog_window, control::UPDATE, &HSTRING::from(button));
    if let Ok(button_handle) = GetDlgItem(Some(dialog_window), control::UPDATE) {
        let _ = EnableWindow(button_handle, !busy);
    }
}

unsafe fn translate(dialog_window: HWND) {
    update_controls(dialog_window);
    layout::translate(dialog_window);
    let pick = selected_index(dialog_window, control::DRIVER);
    driver_list(dialog_window, Some(pick));
    send_control_message(
        dialog_window,
        control::LANGUAGE,
        CB_SETCURSEL,
        i18n::language().index(),
        0,
    );
    for id in [control::SAMPLE_RATE, control::BUFFER_SIZE] {
        let current = selected_index(dialog_window, id);
        send_control_message(dialog_window, id, CB_DELETESTRING, 0, 0);
        let default_label = HSTRING::from(asio_link_host::tr!(DRIVER_DEFAULT));
        send_control_message(
            dialog_window,
            id,
            CB_INSERTSTRING,
            0,
            default_label.as_ptr() as isize,
        );
        send_control_message(dialog_window, id, CB_SETCURSEL, current, 0);
    }
}

unsafe fn change_language(dialog_window: HWND, main: HWND, index: usize) -> io::Result<()> {
    let language = Language::from_index(index).ok_or(io::ErrorKind::InvalidInput)?;
    let path = file()?.with_file_name("Language.txt");
    std::fs::create_dir_all(path.parent().unwrap())?;
    profiles::replace(&path, language.code().as_bytes())?;
    i18n::set_language(language);
    translate(dialog_window);
    broadcast_settings_change();
    refresh(dialog_window);
    let _ = InvalidateRect(Some(dialog_window), None, true);
    let _ = InvalidateRect(Some(main), None, false);
    Ok(())
}

unsafe fn send_control_message(
    dialog_window: HWND,
    id: i32,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    SendDlgItemMessageW(dialog_window, id, msg, WPARAM(wparam), LPARAM(lparam)).0
}

unsafe fn set_checked(dialog_window: HWND, id: i32, on: bool) {
    if is_checked(dialog_window, id) != on {
        send_control_message(dialog_window, id, BM_SETCHECK, on as usize, 0);
    }
}

unsafe fn selected_index(dialog_window: HWND, id: i32) -> usize {
    send_control_message(dialog_window, id, CB_GETCURSEL, 0, 0) as usize
}

unsafe fn is_checked(dialog_window: HWND, id: i32) -> bool {
    send_control_message(dialog_window, id, BM_GETCHECK, 0, 0) == 1
}

unsafe fn fill_combo(dialog_window: HWND, id: i32, list: Vec<String>, pick: usize) {
    send_control_message(dialog_window, id, CB_RESETCONTENT, 0, 0);
    for label in list {
        let value = HSTRING::from(label);
        send_control_message(dialog_window, id, CB_ADDSTRING, 0, value.as_ptr() as isize);
    }
    send_control_message(dialog_window, id, CB_SETCURSEL, pick, 0);
}

// Keep pending edits in the menu when the DAW confirms a driver on retry.
pub unsafe fn setup_finished() {
    let dialog_window = window();
    if !dialog_window.0.is_null() {
        set_checked(dialog_window, control::WDM, app(|model| model.prefs.wdm));
        driver_finished();
    }
}

pub unsafe fn driver_finished() {
    let dialog_window = window();
    if !dialog_window.0.is_null() {
        driver_list(dialog_window, None);
        refresh(dialog_window);
    }
}

unsafe fn driver_list(dialog_window: HWND, preserve: Option<usize>) {
    let (mut names, pick) = app(|model| {
        (
            model
                .drivers
                .iter()
                .map(|driver| driver.name.clone())
                .collect::<Vec<_>>(),
            model
                .drivers
                .iter()
                .position(|driver| {
                    Some(driver.id)
                        == model
                            .live
                            .as_ref()
                            .and_then(|session| session.requested_driver())
                            .or(model.driver)
                })
                .map_or(0, |i| i + 1),
        )
    });
    // Item zero is the prompt. Real driver indices start at one.
    names.insert(0, asio_link_host::tr!(SELECT_ASIO_X64).into());
    fill_combo(
        dialog_window,
        control::DRIVER,
        names,
        preserve.unwrap_or(pick),
    );
}

unsafe fn fill_settings(dialog_window: HWND, prefs: Prefs) {
    driver_list(dialog_window, None);
    let label = |value: i32| {
        if value == 0 {
            asio_link_host::tr!(DRIVER_DEFAULT).into()
        } else {
            value.to_string()
        }
    };
    fill_combo(
        dialog_window,
        control::SAMPLE_RATE,
        SAMPLE_RATES_HZ
            .iter()
            .map(|&rate| label(rate as i32))
            .collect(),
        SAMPLE_RATES_HZ
            .iter()
            .position(|&rate| rate == prefs.hz)
            .unwrap_or(0),
    );
    fill_combo(
        dialog_window,
        control::BUFFER_SIZE,
        buffer_sizes().into_iter().map(label).collect(),
        buffer_sizes()
            .iter()
            .position(|&frames| frames == prefs.frames)
            .unwrap_or(0),
    );
    for (id, channel_count) in [
        (control::INPUTS, prefs.inputs),
        (control::OUTPUTS, prefs.outputs),
    ] {
        fill_combo(
            dialog_window,
            id,
            (0..=64).map(|count| count.to_string()).collect(),
            channel_count,
        )
    }
    for (i, on) in prefs.flags().into_iter().enumerate() {
        set_checked(dialog_window, flag_id(i), on)
    }
    refresh(dialog_window)
}

unsafe fn read_settings(dialog_window: HWND) -> Result<Prefs, String> {
    let hz = *SAMPLE_RATES_HZ
        .get(selected_index(dialog_window, control::SAMPLE_RATE))
        .ok_or(asio_link_host::tr!(SAMPLE_RATE))?;
    let frames = *buffer_sizes()
        .get(selected_index(dialog_window, control::BUFFER_SIZE))
        .ok_or(asio_link_host::tr!(BUFFER))?;
    Prefs::parse(
        hz,
        frames,
        selected_index(dialog_window, control::INPUTS),
        selected_index(dialog_window, control::OUTPUTS),
        std::array::from_fn(|i| is_checked(dialog_window, flag_id(i))),
    )
    .ok_or(asio_link_host::tr!(SELECT_AT_LEAST_ONE_INPUT_OR_OUTPUT).into())
}

thread_local! { static WARNING: Cell<bool> = const {Cell::new(false)}; }

unsafe fn apply_settings(dialog_window: HWND) -> Result<(), String> {
    let mut prefs = read_settings(dialog_window)?;
    let choice = selected_index(dialog_window, control::DRIVER);
    let (id, old, driver_changed) = app(|model| {
        let id = choice
            .checked_sub(1)
            .and_then(|i| model.drivers.get(i))
            .map(|driver| driver.id);
        (id, model.prefs.clone(), id != model.driver)
    });
    let (active, hosted) = app(|model| (model.live.is_some(), model.daw.is_some()));
    let path = file().map_err(|e| e.to_string())?;
    let disk = read_saved_settings(&path).map_err(|e| e.to_string())?;
    let previous = disk
        .as_ref()
        .map(|(_, stored_bytes)| stored_bytes.as_slice());
    // Only an idle standalone session can replace the automatic startup profile.
    let standalone = !active && !hosted;
    let request_switch = app(|model| {
        live::daw_running(model)
            && id != model.driver
            && (id.is_some()
                || model
                    .drivers
                    .iter()
                    .any(|driver| Some(driver.id) == model.driver))
    });
    if request_switch && id.is_none() {
        return Err(asio_link_host::tr!(SELECT_ASIO_DRIVER_PROMPT).into());
    }

    // Only overwrite fields edited by this dialog. Other instances may have changed shared flags.
    if let Some((latest, _)) = &disk {
        prefs.merge_unchanged(&old, latest);
    }
    let bytes = if standalone {
        if id.is_none() && prefs.auto {
            return Err(asio_link_host::tr!(SELECT_AN_ASIO_DRIVER).into());
        }
        let bytes = app(|model| {
            prefs
                .session_bytes(id, &model.encode(false)?, &model.windows)
                .map_err(|e| e.to_string())
        })?;
        if prefs.auto
            && previous != Some(bytes.as_slice())
            && !confirm(
                dialog_window,
                &asio_link_host::local_format!(
                    FMT_START_ASIO_WITH_THE_CURRENT_ROUTES,
                    if prefs.wdm && prefs.format {
                        asio_link_host::tr!(THE_ASIOVADPRO_FORMAT_WILL_CHANGE)
                    } else {
                        ""
                    },
                    if prefs.wdm && prefs.default_audio {
                        asio_link_host::tr!(IF_BOTH_ASIOVADPRO_01_DEVICES_ARE_AVAILABLE)
                    } else {
                        ""
                    }
                ),
            )
        {
            return Err(asio_link_host::tr!(AUTO_START_CANCELLED).into());
        }
        bytes
    } else {
        let stored_bytes = common_bytes(previous, &prefs);
        prefs.auto = stored_bytes[preferences::AUTO_START_OFFSET] != 0;
        stored_bytes
    };
    let was_login = disk.as_ref().is_some_and(|(saved, _)| saved.login);
    if was_login != prefs.login
        && !confirm(
            dialog_window,
            if prefs.login {
                asio_link_host::tr!(START_ASIO_LINK_PRO_X_WITH_WINDOWS)
            } else {
                asio_link_host::tr!(REMOVE_ASIO_LINK_PRO_X_FROM_WINDOWS)
            },
        )
    {
        return Err(asio_link_host::tr!(CHANGES_CANCELLED).into());
    }
    // Recheck the file under lock because another instance may have saved
    // changes while the confirmation prompts were open.
    if previous != Some(bytes.as_slice()) {
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        lock.lock().map_err(|e| e.to_string())?;
        if read_saved_settings(&path).map_err(|e| e.to_string())? != disk {
            return Err(asio_link_host::tr!(SETTINGS_CHANGED_IN_ANOTHER_WINDOW_SAVE_AGAIN).into());
        }
        if was_login != prefs.login {
            login(prefs.login)?;
        }
        if let Err(e) = profiles::replace(&path, &bytes) {
            if was_login != prefs.login {
                let _ = login(was_login);
            }
            return Err(e.to_string());
        }
        broadcast_settings_change();
    }
    if let Some(target) = id.filter(|_| request_switch) {
        app(|model| {
            model
                .live
                .as_mut()
                .ok_or_else(|| "ASIO".to_owned())?
                .select_driver(target)
        })?;
    }
    let result = app(|model| {
        if !active {
            return apply_stopped(model, id, prefs);
        }
        model.prefs.use_shared(&prefs);
        model.sync_tabs();
        Ok(())
    });
    if !active && hosted && driver_changed {
        // A review can leave this dialog open. The next Apply must read the
        // restored format, not the controls of the previous driver.
        fill_settings(dialog_window, app(|model| model.prefs.clone()));
    }
    result
}

pub(super) fn apply_stopped(
    model: &mut App,
    id: Option<GUID>,
    mut prefs: Prefs,
) -> Result<(), String> {
    let mut result = Ok(());
    if let Some(selected) =
        id.filter(|_| model.daw.is_some() && model.driver != id && !model.dirty())
    {
        let previous = model.prefs.clone();
        let restored = daw::restore(model, selected);
        if restored != daw::Restoration::Missing {
            prefs.merge_driver_settings(&previous, &model.prefs);
        }
        if restored == daw::Restoration::Review {
            result = Err(model.note.clone());
        }
    }
    // The device chosen in this menu takes precedence over any external ALP.
    model.driver = id;
    model.channels = prefs.inputs.max(prefs.outputs);
    model.prefs = prefs;
    model.sync_tabs();
    result
}

unsafe fn command(dialog_window: HWND, main: HWND, id: i32) -> Result<(), String> {
    if app(|model| model.switching) {
        return Ok(());
    }
    if matches!(
        id,
        control::ASIO_TONE..=control::WDM_TONE | control::INITIALIZE | control::RESET
    ) && app(|model| live::daw_running(model))
    {
        return Ok(());
    }
    let active = app(|model| model.live.is_some());
    match id {
        control::APPLY => {
            apply_settings(dialog_window)?;
            if active {
                let flags = app(|model| model.prefs.flags());
                for (i, on) in flags.into_iter().enumerate().skip(1) {
                    set_checked(dialog_window, flag_id(i), on);
                }
                let _ = InvalidateRect(Some(main), None, false);
                return Ok(());
            }
            let _ = DestroyWindow(dialog_window);
            let _ = ShowWindow(main, SW_RESTORE);
            let _ = SetForegroundWindow(main);
            let _ = InvalidateRect(Some(main), None, false);
            return Ok(());
        }
        control::EXIT if app(|model| model.daw.is_none()) => {
            // Use the normal shutdown path for dirty profiles and pending FLAC writes.
            if app(|model| model.dirty()) {
                let _ = ShowWindow(main, SW_RESTORE);
            }
            let _ = PostMessageW(Some(main), WM_CLOSE, WPARAM(0), LPARAM(0));
            return Ok(());
        }
        // IDCANCEL is also sent by Escape. It must never exit the application.
        control::CANCEL | control::EXIT => {
            let _ = DestroyWindow(dialog_window);
            return Ok(());
        }
        control::INITIALIZE if !active => {
            apply_settings(dialog_window)?;
            let wdm = app(|model| model.prefs.wdm);
            live::launch(main, wdm, false, false);
        }
        control::INITIALIZE
            if app(|model| model.live.as_ref().is_some_and(|session| !session.started)) =>
        {
            live::stop(main)
        }
        control::ASIO_PANEL if active => {
            devices::control(|session| session.stream().panel().map_err(|e| format!("{e:?}")))?
        }
        control::WINDOWS_SOUND => devices::sound_panel()?,
        control::WINDOWS_DEVICES => devices::choose_devices(dialog_window)?,
        control::RESET if !active => {
            fill_settings(dialog_window, Prefs::default());
            send_control_message(dialog_window, control::DRIVER, CB_SETCURSEL, 0, 0);
        }
        control::UPDATE => {
            if updates::available().is_some() {
                updates::open(dialog_window)
            } else {
                updates::start(main);
                update_controls(dialog_window);
            }
        }
        control::ABOUT => about::show(dialog_window)?,
        control::ASIO_TONE..=control::WDM_TONE if active => {
            let on = is_checked(dialog_window, id);
            if on
                && !confirm(
                    dialog_window,
                    match id {
                        control::ASIO_TONE => asio_link_host::tr!(ENABLE_440_HZ_ASIO_TEST_TONE),
                        control::MONITOR_INPUT => {
                            asio_link_host::tr!(ROUTE_INPUTS_TO_OUTPUTS_FEEDBACK_IS_POSSIBLE)
                        }
                        _ => asio_link_host::tr!(ENABLE_880_HZ_WDM_TEST_TONE),
                    },
                )
            {
                return Ok(());
            }
            devices::control(|session| {
                if !session.started {
                    return Err(asio_link_host::tr!(START_ASIO_FIRST_NOTICE).into());
                }
                if id == control::WDM_TONE {
                    session.wave = if on {
                        Some(asio_link_host::warm::WaveTone::play(
                            session.stream().rate() as u32,
                        )?)
                    } else {
                        None
                    };
                } else {
                    let tone = if id == control::ASIO_TONE {
                        on
                    } else {
                        session.tone
                    };
                    let through = if id == control::MONITOR_INPUT {
                        on
                    } else {
                        session.through
                    };
                    session
                        .stream()
                        .test_signal(tone, through)
                        .map_err(|e| format!("{e:?}"))?;
                    session.tone = tone;
                    session.through = through;
                }
                Ok(())
            })?;
        }
        _ => (),
    }
    Ok(())
}

unsafe fn menu_theme(dialog_window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    if msg == WM_CTLCOLORSTATIC {
        // These IDs belong to this dialog only. Other dialogs use 100 for text.
        match GetDlgCtrlID(HWND(lp.0 as _)) {
            100..=106 => return Some(theme::control_brush(wp, 0x35485d, TEXT)),
            control::STATUS if WARNING.get() => {
                return Some(theme::control_brush(wp, theme::PANEL, 0xffce56))
            }
            _ => {}
        }
    }
    theme::handle(dialog_window, msg, wp, lp)
}

unsafe extern "system" fn dialog(dialog_window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if let Some(result) = menu_theme(dialog_window, msg, wp, lp) {
        return result;
    }
    match msg {
        WM_INITDIALOG => {
            SetWindowLongPtrW(dialog_window, GWLP_USERDATA, lp.0);
            set_checked(dialog_window, control::CHECK_UPDATES, check_at_start());
            set_checked(dialog_window, control::EMBEDDED, embedded_enabled());
            update_controls(dialog_window);
            fill_combo(
                dialog_window,
                control::LANGUAGE,
                LANGUAGES.iter().map(|&(_, name)| name.to_owned()).collect(),
                i18n::language().index(),
            );
            let version = vad_version::installed();
            let _ = SetDlgItemTextW(
                dialog_window,
                layout::VAD_HEADER,
                &HSTRING::from(format!("ASIOVADPRO {}   /   WDM", version.label())),
            );
            let mut prefs = app(|model| model.prefs.clone());
            let configuration = app(|model| prefs.config(model.channels));
            prefs.inputs = configuration.inputs;
            prefs.outputs = configuration.outputs;
            fill_settings(dialog_window, prefs);
            let _ = SetTimer(Some(dialog_window), STATUS_TIMER, STATUS_POLL_MS, None);
            1
        }
        WM_COMMAND => {
            let main = HWND(GetWindowLongPtrW(dialog_window, GWLP_USERDATA) as _);
            let id = command_id(wp);
            if id == i32::from(theme::INFO_BUTTON) && notification_code(wp) == BN_CLICKED {
                parameter::notice(
                    dialog_window,
                    asio_link_host::tr!(ENGINE_MODES),
                    asio_link_host::tr!(INSIDE_DAW_LOWER_CPU_AND_MEMORY_USE),
                    false,
                );
                return 1;
            }
            if id == control::DRIVER && notification_code(wp) == CBN_SELCHANGE {
                app(|model| {
                    if let Some(session) = model.live.as_mut() {
                        session.driver_error = None;
                    }
                });
                refresh(dialog_window);
                return 1;
            }
            if id == control::LANGUAGE && notification_code(wp) == CBN_SELCHANGE {
                if let Err(e) = change_language(
                    dialog_window,
                    main,
                    selected_index(dialog_window, control::LANGUAGE),
                ) {
                    send_control_message(
                        dialog_window,
                        control::LANGUAGE,
                        CB_SETCURSEL,
                        i18n::language().index(),
                        0,
                    );
                    alert(dialog_window, &e.to_string());
                }
                return 1;
            }
            if matches!(id, control::CHECK_UPDATES | control::EMBEDDED)
                && notification_code(wp) == BN_CLICKED
            {
                let name = if id == control::CHECK_UPDATES {
                    "Updates.txt"
                } else {
                    "Engine.txt"
                };
                if let Err(e) = save_switch(name, is_checked(dialog_window, id)) {
                    set_checked(dialog_window, control::CHECK_UPDATES, check_at_start());
                    set_checked(dialog_window, control::EMBEDDED, embedded_enabled());
                    alert(dialog_window, &e.to_string());
                } else {
                    refresh(dialog_window);
                    broadcast_settings_change();
                }
                return 1;
            }
            if (control::WDM..=control::PCM32).contains(&id) || id == control::NETWORK {
                refresh(dialog_window);
                return 1;
            }
            if !matches!(
                id,
                control::APPLY
                    | control::CANCEL
                    | control::ASIO_TONE..=control::WDM_TONE
                    | control::INITIALIZE..=control::UPDATE
                    | control::EXIT
                    | control::WINDOWS_DEVICES
            ) {
                return 0;
            }
            if let Err(e) = command(dialog_window, main, id) {
                alert(dialog_window, &e)
            }
            if IsWindow(Some(dialog_window)).as_bool() {
                refresh(dialog_window);
                let _ = InvalidateRect(Some(main), None, false);
            }
            1
        }
        WM_TIMER => {
            if !app(|model| model.switching) {
                refresh(dialog_window)
            }
            1
        }
        WM_CLOSE => {
            let _ = DestroyWindow(dialog_window);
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
    let dialog_window = CreateDialogIndirectParamW(
        None,
        data.as_ptr().cast(),
        None,
        Some(dialog),
        LPARAM(main.0 as isize),
    )?;
    WINDOW.with(|v| v.set(dialog_window));
    Ok(dialog_window)
}

pub unsafe fn show(main: HWND) {
    let mut dialog_window = window();
    if dialog_window.0.is_null() {
        match create(main) {
            Ok(h) => dialog_window = h,
            Err(e) => return alert(main, &e.to_string()),
        }
    }
    let _ = ShowWindow(dialog_window, SW_RESTORE);
    let _ = SetForegroundWindow(dialog_window);
}

pub unsafe fn prepare_start(main: HWND) -> bool {
    let dialog_window = window();
    if !dialog_window.0.is_null() {
        if let Err(e) = apply_settings(dialog_window) {
            alert(dialog_window, &e);
            return false;
        }
    }
    if !app(|model| {
        model
            .drivers
            .iter()
            .any(|driver| Some(driver.id) == model.driver)
    }) {
        show(main);
        return false;
    }
    close();
    true
}

pub unsafe fn startup(main: HWND, auto: bool) {
    let prefs = app(|model| model.prefs.clone());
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
    if auto
        && app(|model| {
            model
                .drivers
                .iter()
                .any(|entry| Some(entry.id) == model.driver)
        })
    {
        if !tray::available(main) {
            if let Ok(dialog_window) = create(main) {
                let _ = ShowWindow(dialog_window, SW_SHOWMINNOACTIVE);
            }
        }
        live::launch(main, prefs.wdm, true, true);
        if app(|model| model.live.is_none()) {
            let _ = ShowWindow(main, SW_RESTORE);
        }
    } else if prefs.minimized
        || !file().is_ok_and(|path| path.is_file())
        || app(|model| {
            !model
                .drivers
                .iter()
                .any(|entry| Some(entry.id) == model.driver)
        })
    {
        show(main)
    }
}
