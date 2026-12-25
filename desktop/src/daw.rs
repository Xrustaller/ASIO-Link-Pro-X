//! Primary ASIO session in either engine mode. All device/UI work stays off the DAW's callbacks.
use super::*;
use asio_link_core::oas::{Document, Route};
use asio_link_host::invite::{self, profile_key, Invite};
use std::{
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use windows::{core::GUID, Win32::System::Threading::*};
pub const TIMER: usize = 74;
mod startup;
pub(super) use startup::{poll_startup, waiting};
pub struct Session {
    pub pid: u32,
    owner: OwnedHandle,
    exe: PathBuf,
    dir: PathBuf,
    released: Option<Instant>,
    resume: bool,
    pending: Option<startup::Pending>,
}
impl Session {
    fn path(&self, id: GUID) -> PathBuf {
        self.dir.join(format!("{id:?}.path"))
    }
    fn snapshot(&self, id: GUID) -> PathBuf {
        self.dir.join(format!("{id:?}.bin"))
    }
}
pub unsafe fn load(a: &mut App, pid: u32) -> windows::core::Result<bool> {
    let handle = OpenProcess(
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        false,
        pid,
    )?;
    let owner = OwnedHandle::from_raw_handle(handle.0);
    let mut name = vec![0u16; 32768];
    let mut len = name.len() as u32;
    QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_FORMAT(0),
        PWSTR(name.as_mut_ptr()),
        &mut len,
    )?;
    let exe = PathBuf::from(OsString::from_wide(&name[..len as usize]));
    let key = profile_key(&exe).map_err(|_| windows::core::Error::from(E_FAIL))?;
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(E_FAIL)?)
        .join("AsioLinkRust")
        .join("Hosts")
        .join(key);
    a.daw = Some(Session {
        pid,
        owner,
        exe,
        dir,
        released: None,
        resume: false,
        pending: None,
    });
    tool::load(a, false);
    profiles::startup(a, None, false);
    Ok(restore_selected(a, saved_driver(a)))
}
pub fn saved_driver(a: &App) -> Option<GUID> {
    let bytes = fs::read(a.daw.as_ref()?.dir.join("driver")).ok()?;
    Some(GUID::from_u128(u128::from_le_bytes(bytes.try_into().ok()?)))
}
// Never silently adopt a standalone backend or one embedded in a recent ALP.
fn restore_selected(a: &mut App, selected: Option<GUID>) -> bool {
    a.driver = None;
    if let Some(id) = selected.filter(|id| a.drivers.iter().any(|d| d.id == *id)) {
        return restore(a, id) == Restoration::Ready;
    }
    false
}
pub unsafe fn needs_setup(win: HWND) {
    // Non-interactive failure: return to the DAW without waiting on a notice.
    let _ = SetPropW(
        win,
        w!("AsioLinkProX.NeedsSetup"),
        Some(HANDLE(1usize as _)),
    );
}
fn saved_snapshot(data: &[u8], id: GUID) -> Option<tool::Snapshot<'_>> {
    let snapshot = tool::Prefs::decode(data)?;
    (snapshot.prefs.auto && snapshot.driver == Some(id)).then_some(snapshot)
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Restoration {
    Missing,
    Review,
    Ready,
}

pub fn restore(a: &mut App, id: GUID) -> Restoration {
    let Some(session) = &a.daw else {
        return Restoration::Missing;
    };
    let Ok(data) = fs::read(session.snapshot(id)) else {
        return Restoration::Missing;
    };
    let Some(tool::Snapshot {
        prefs: mut cfg,
        profile,
        ..
    }) = saved_snapshot(&data, id)
    else {
        return Restoration::Missing;
    };
    // A valid snapshot with a changed external profile still needs manual review.
    // Missing or damaged settings must instead return to driver selection.
    a.driver = Some(id);
    let path = profiles::client_path(&session.path(id));
    if let Some(shared) = tool::shared() {
        cfg.use_shared(&shared);
    } else {
        cfg.auto = a.prefs.auto;
        cfg.login = a.prefs.login;
    }
    let (inputs, outputs) = (cfg.inputs, cfg.outputs);
    a.channels = inputs.max(outputs);
    a.prefs = cfg;
    a.clear_document();
    if let Some(path) = path {
        if let Err(e) = a.load(&path) {
            a.note = format!("{} · {e}", path.display());
            return Restoration::Review;
        }
        // The routing payload excludes the ALP driver and channel header.
        if a.driver != Some(id)
            || a.channels != inputs.max(outputs)
            || a.encode(false).as_deref().ok() != Some(profile)
        {
            a.note = asio_link_host::tr!(PROFILE_CHANGED_CLICK_START).into();
            return Restoration::Review;
        }
        // An unchanged ALP may belong to a DAW with asymmetric I/O.
        (a.prefs.inputs, a.prefs.outputs) = (inputs, outputs);
    } else {
        a.restore_tool(profile);
    }
    if a.drivers.iter().any(|entry| entry.id == id) {
        Restoration::Ready
    } else {
        Restoration::Missing
    }
}
fn save(a: &App, wdm: bool) -> io::Result<()> {
    let (Some(d), Some(id)) = (&a.daw, a.driver) else {
        return Ok(());
    };
    let mut cfg = a.prefs.clone();
    cfg.auto = true;
    cfg.wdm = wdm;
    fs::create_dir_all(&d.dir)?;
    profiles::replace(
        &d.snapshot(id),
        &cfg.bytes(Some(id), &a.host_snapshot().map_err(io::Error::other)?),
    )?;
    // An ALP can name a different hardware driver. Keep that file untouched.
    if let Some(path) = a.path.as_ref().filter(|_| a.profile_matches_driver()) {
        profiles::save_client(&d.path(id), path)?
    } else if d.path(id).exists() {
        fs::remove_file(d.path(id))?
    }
    profiles::replace(&d.dir.join("driver"), &id.to_u128().to_le_bytes())
}
pub fn saved(a: &mut App) {
    if let Some(l) = &a.live {
        if l.primary.is_some() && !l.awaiting_return {
            if let Err(e) = save(a, l.wdm) {
                a.note = asio_link_host::local_format!(FMT_DAW_PROFILE, e = e)
            }
        }
    }
}
pub fn direct(width: usize) -> Document {
    let mut main = asio_link_core::oas::Profile::empty();
    for i in 0..width as u8 {
        main.set(Route {
            group: 1,
            bank: 0,
            row: i,
            column: i,
            level: 256,
        })
        .unwrap();
    }
    Document {
        main,
        extra: Vec::new(),
    }
}
pub fn attach(a: &App, l: &mut live::Live) -> Result<(), String> {
    publish(a, l, true)
}
pub fn publish(a: &App, l: &mut live::Live, persist: bool) -> Result<(), String> {
    let Some(d) = &a.daw else { return Ok(()) };
    let s = l.stream();
    let key = s
        .add_realtime_daw_with_retries(
            a.prefs.hz == 0,
            a.prefs.frames == 0,
            20,
            Duration::from_millis(2),
        )
        .map_err(|e| asio_link_host::local_format!(FMT_ASIO_ERROR, e = e))?;
    let invite = Invite {
        key,
        rate: s.rate(),
        frames: s.frames() as u32,
        channels: s.width() as u32,
        profile: direct(s.width()),
    };
    if persist && !l.awaiting_return {
        save(a, l.wdm).map_err(|e| e.to_string())?;
    }
    let ticket = invite
        .publish_daw(&d.exe, d.pid)
        .map_err(|e| e.to_string())?;
    l.primary = Some(ticket);
    Ok(())
}
pub fn title() -> HSTRING {
    let mut caption = String::from(concat!("ASIO Link Pro X v", env!("CARGO_PKG_VERSION")));
    app(|a| {
        if let Some(name) = a.daw.as_ref().and_then(|d| d.exe.file_name()) {
            caption.push_str(" - ");
            caption.push_str(&name.to_string_lossy());
        }
    });
    HSTRING::from(caption)
}
pub unsafe fn startup(win: HWND, auto: bool, since: Instant) -> windows::core::Result<()> {
    if SetTimer(Some(win), TIMER, 250, None) == 0 {
        return Err(windows::core::Error::from_thread());
    }
    startup::start(win, auto, since)
}
unsafe fn show_mixer(win: HWND, auto: bool) {
    // A DAW may release its ASIO device whenever another window takes focus.
    let mode = app(|a| {
        if auto && a.prefs.minimized {
            if tray::available(win) {
                SW_HIDE
            } else {
                SW_SHOWMINNOACTIVE
            }
        } else if !auto || a.prefs.focus {
            SW_SHOWNORMAL
        } else {
            SW_SHOWNOACTIVATE
        }
    });
    let _ = ShowWindow(win, mode);
    if !auto {
        needs_setup(win);
    }
}
fn picker_state() -> usize {
    if app(|a| a.prefs.wdm) {
        invite::CHOOSE_ASIO_WDM
    } else {
        invite::CHOOSE_ASIO
    }
}
unsafe fn request_driver(win: HWND) -> windows::core::Result<()> {
    let state = picker_state();
    SetPropW(win, w!("AsioLinkProX.NeedsSetup"), Some(HANDLE(state as _)))
}
pub unsafe fn begin_setup(win: HWND, pid: usize, requested: usize) -> LRESULT {
    let prop = w!("AsioLinkProX.NeedsSetup");
    let state = GetPropW(win, prop).0 as usize;
    if !matches!(state, invite::CHOOSE_ASIO | invite::CHOOSE_ASIO_WDM)
        || !IsWindowEnabled(win).as_bool()
        || !app(|a| {
            a.daw.as_ref().is_some_and(|d| d.pid as usize == pid)
                && a.live.is_none()
                && !a.switching
        })
    {
        return LRESULT(0);
    }
    let menu = tool::window();
    if !menu.0.is_null() && !IsWindowEnabled(menu).as_bool() {
        return LRESULT(0);
    }
    if requested == invite::PICKING_ASIO
        && SetPropW(win, prop, Some(HANDLE(invite::PICKING_ASIO as _))).is_err()
    {
        return LRESULT(0);
    }
    if !menu.0.is_null() {
        let _ = EnableWindow(menu, false);
    }
    let _ = EnableWindow(win, false);
    LRESULT(picker_state() as isize)
}

pub fn driver_half(high: bool) -> LRESULT {
    let guid = app(|a| a.driver.map_or(0, |id| id.to_u128()));
    LRESULT(if high { guid >> 64 } else { guid } as isize)
}

unsafe fn launch_primary(win: HWND) {
    live::launch(win, app(|a| a.prefs.wdm), true, true);
    rearm_picker(win);
}
unsafe fn rearm_picker(win: HWND) {
    // launch signals failure before showing the error. Rearm only after dismissal.
    if app(|a| a.daw.is_some() && a.live.is_none()) {
        let _ = request_driver(win);
    }
}
pub unsafe fn first_choice(win: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
    let prop = w!("AsioLinkProX.NeedsSetup");
    if !matches!(
        GetPropW(win, prop).0 as usize,
        invite::CHOOSE_ASIO | invite::CHOOSE_ASIO_WDM | invite::PICKING_ASIO
    ) || IsWindowEnabled(win).as_bool()
        || !app(|a| a.daw.is_some() && a.live.is_none() && !a.switching)
    {
        return;
    }
    // Consume this choice before enabling windows that can pump messages.
    // A new BEGIN must not see the picker rearmed until its menu is ready.
    let _ = RemovePropW(win, prop);
    let _ = EnableWindow(win, true);
    let menu = tool::window();
    if !menu.0.is_null() {
        let _ = EnableWindow(menu, true);
    }
    let _ = ShowWindow(win, SW_SHOWNOACTIVATE);
    if msg == invite::CANCEL_DAW_SETUP {
        tool::show(win);
        let _ = request_driver(win);
        return;
    }
    let id = GUID::from_u128((wp.0 as u128) << 64 | lp.0 as u64 as u128);
    let wdm = msg == invite::START_DAW_WDM;
    // Both the mixer and the modal picker can hold stale device lists.
    if !refresh_catalog(id) {
        tool::driver_finished();
        tool::show(win);
        let _ = request_driver(win);
        return;
    }
    if app(|a| apply_choice(a, id, wdm)) {
        launch_primary(win);
    } else {
        needs_setup(win);
    }
    tool::setup_finished();
}

// Choosing the interface authorizes a first start, but does not confirm
// replacing a missing or externally modified profile with the loaded mix.
fn apply_choice(a: &mut App, id: GUID, wdm: bool) -> bool {
    let launch = a.dirty() || restore(a, id) != Restoration::Review;
    a.driver = Some(id);
    a.prefs.wdm = wdm;
    launch
}
fn refresh_catalog(id: GUID) -> bool {
    #[cfg(not(test))]
    let drivers = asio_link_host::catalog::drivers().unwrap_or_default();
    #[cfg(test)]
    let drivers = crate::tests::SETUP_DRIVERS.take();
    let found = drivers.iter().any(|d| d.id == id);
    app(|a| a.drivers = drivers);
    found
}
pub unsafe fn resume(win: HWND, pid: usize) {
    let restart = app(|a| {
        let Some(d) = a.daw.as_mut() else {
            return false;
        };
        if !d.resume
            || d.pid as usize != pid
            || a.switching
            || a.live.is_some()
            || WaitForSingleObject(HANDLE(d.owner.as_raw_handle()), 0) != WAIT_TIMEOUT
        {
            return false;
        }
        d.resume = false;
        true
    });
    if restart {
        launch_primary(win);
    }
}

pub unsafe fn tick(win: HWND) {
    let end = app(|a| {
        let d = a.daw.as_mut()?;
        if WaitForSingleObject(HANDLE(d.owner.as_raw_handle()), 0) == WAIT_OBJECT_0 {
            return Some(true);
        }
        let state = a.live.as_ref().and_then(|l| {
            l.primary
                .as_ref()
                .and_then(|t| l.stream().peer_status(t.key))
        });
        if state == Some(2) {
            return (d.released.get_or_insert_with(Instant::now).elapsed()
                >= Duration::from_secs(2))
            .then_some(false);
        }
        d.released = None;
        None
    });
    let Some(exited) = end else { return };
    let _ = KillTimer(Some(win), TIMER);
    // Let init return promptly even while a modal confirmation is open.
    needs_setup(win);
    if app(|a| a.live.is_some()) {
        live::stop(win)
    }
    if exited {
        app(|a| a.daw = None);
    }
    if app(|a| a.dirty()) {
        let _ = ShowWindow(win, SW_RESTORE);
    }
    if !close_window(win) && !exited {
        // Keep the unsaved document and process handle, not the hardware.
        app(|a| {
            if let Some(d) = a.daw.as_mut() {
                d.released = None;
                d.resume = true;
            }
        });
        let _ = RemovePropW(win, w!("AsioLinkProX.NeedsSetup"));
        let _ = SetTimer(Some(win), TIMER, 250, None);
    }
}

#[cfg(test)]
fn test_session() -> (App, PathBuf) {
    let dir = std::env::temp_dir().join(format!("asio-host-{:?}", GUID::new().unwrap()));
    fs::create_dir(&dir).unwrap();
    let pid = std::process::id();
    let owner = unsafe {
        OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap().0)
    };
    let mut a = App::new();
    a.source = None;
    a.daw = Some(Session {
        pid,
        owner,
        exe: std::env::current_exe().unwrap(),
        dir: dir.clone(),
        released: None,
        resume: false,
        pending: None,
    });
    (a, dir)
}

#[test]
fn only_wait_for_a_missing_driver_with_a_valid_saved_session() {
    let (mut a, dir) = test_session();
    let id = GUID::new().unwrap();
    let other = GUID::new().unwrap();
    let path = a.daw.as_ref().unwrap().snapshot(id);
    a.drivers = vec![asio_link_host::catalog::Entry {
        id: other,
        name: "Other".into(),
    }];
    a.driver = Some(other);
    assert_eq!(startup::missing_driver(&a), None);
    fs::write(dir.join("driver"), id.to_u128().to_le_bytes()).unwrap();
    assert_eq!(startup::missing_driver(&a), None);
    fs::write(&path, b"bad").unwrap();
    assert_eq!(startup::missing_driver(&a), None);
    a.prefs.auto = true;
    fs::write(
        &path,
        a.prefs.bytes(Some(other), &a.host_snapshot().unwrap()),
    )
    .unwrap();
    assert_eq!(startup::missing_driver(&a), None);
    a.driver = Some(id);
    save(&a, true).unwrap();
    assert!(!restore_selected(&mut a, Some(id)));
    assert_eq!(a.driver, None);
    assert_eq!(startup::missing_driver(&a), Some(id));
    a.drivers[0].id = id;
    assert_eq!(startup::missing_driver(&a), None);
    assert!(restore_selected(&mut a, Some(id)));
    fs::remove_file(path).unwrap();
    fs::remove_file(dir.join("driver")).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn restores_profile_by_driver() {
    let (mut a, dir) = test_session();
    let ids = [GUID::new().unwrap(), GUID::new().unwrap()];
    for (i, id) in ids.into_iter().enumerate() {
        a.drivers.push(asio_link_host::catalog::Entry {
            id,
            name: format!("Test {i}"),
        });
        a.driver = Some(id);
        assert!(!restore_selected(&mut a, None));
        assert_eq!(a.driver, None);
        assert!(!restore_selected(&mut a, Some(GUID::new().unwrap())));
        assert_eq!(a.driver, None);
        a.driver = Some(id);
        a.create_profile(&dir.join(format!("{i}.oas"))).unwrap();
        if i == 0 {
            a.map(2, 0, false);
            a.save_current().unwrap();
        }
        save(&a, i == 0).unwrap();
        let selected = saved_driver(&a);
        assert!(restore_selected(&mut a, selected));
        assert_eq!(a.driver, Some(id));
    }
    for (i, id) in ids.into_iter().enumerate() {
        assert_eq!(restore(&mut a, id), Restoration::Ready);
        assert_eq!(a.prefs.wdm, i == 0);
        assert_eq!(a.routes.is_empty(), i == 1);
        assert_eq!(a.path, Some(dir.join(format!("{i}.oas"))));
    }
    assert_eq!(restore(&mut a, ids[0]), Restoration::Ready);
    let saved = a.delay(2, 0);
    a.parameter(2, Some(0), 11.);
    save(&a, true).unwrap();
    assert_eq!(restore(&mut a, ids[0]), Restoration::Ready);
    assert_eq!(a.delay(2, 0), saved);
    fs::copy(dir.join("1.oas"), dir.join("0.oas")).unwrap();
    assert!(!restore_selected(&mut a, Some(ids[0])));
    assert!(
        a.driver.is_some(),
        "changed profile must still require review"
    );
    fs::remove_file(dir.join("1.oas")).unwrap();
    let original = fs::read(a.daw.as_ref().unwrap().snapshot(ids[1])).unwrap();
    assert!(!apply_choice(&mut a, ids[1], true));
    assert_eq!(a.driver, Some(ids[1]));
    let link = a.daw.as_ref().unwrap().path(ids[1]);
    assert_eq!(profiles::client_path(&link), Some(dir.join("1.oas")));
    let snapshot = a.daw.as_ref().unwrap().snapshot(ids[1]);
    assert_eq!(fs::read(&snapshot).unwrap(), original);
    fs::write(&snapshot, b"bad").unwrap();
    assert!(!restore_selected(&mut a, Some(ids[1])));
    assert_eq!(a.driver, None);
    fs::remove_file(snapshot).unwrap();
    assert!(!restore_selected(&mut a, Some(ids[1])));
    assert_eq!(a.driver, None);

    // ALP stores a single width, while the DAW remembers both directions.
    let path = dir.join("session.alp");
    a.driver = Some(ids[0]);
    a.channels = 32;
    a.prefs.inputs = 2;
    a.prefs.outputs = 32;
    a.save_copy(&path).unwrap();
    save(&a, true).unwrap();
    assert!(restore_selected(&mut a, Some(ids[0])));
    assert_eq!((a.prefs.inputs, a.prefs.outputs), (2, 32));
    let mut alp = fs::read(&path).unwrap();
    alp[44..48].copy_from_slice(&64u32.to_le_bytes());
    fs::write(&path, alp).unwrap();
    assert!(!restore_selected(&mut a, Some(ids[0])), "changed ALP width");
    assert_eq!(a.driver, Some(ids[0]));
    assert_eq!(a.channels, 64);
    assert_eq!(a.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    assert!(!apply_choice(&mut a, ids[0], false));
    assert_eq!(a.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    for item in fs::read_dir(&dir).unwrap() {
        fs::remove_file(item.unwrap().path()).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
