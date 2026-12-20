//! Separate process for the primary ASIO host. All device/UI work stays off the DAW's callbacks.
use super::*;
use asio_link_core::oas::{Document, Route};
use asio_link_host::invite::{profile_key, Invite};
use std::{
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};
use windows::{core::GUID, Win32::System::Threading::*};
pub const TIMER: usize = 74;
pub struct Session {
    pub pid: u32,
    owner: OwnedHandle,
    exe: PathBuf,
    dir: PathBuf,
    released: Option<Instant>,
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
    let first = matches!(dir.join("driver").try_exists(), Ok(false));
    let selected = fs::read(dir.join("driver"))
        .ok()
        .and_then(|b| b.try_into().ok())
        .map(|b| GUID::from_u128(u128::from_le_bytes(b)));
    a.daw = Some(Session {
        pid,
        owner,
        exe,
        dir,
        released: None,
    });
    tool::load(a, false);
    let configured = a.driver;
    profiles::startup(a, None, false);
    Ok(match selected {
        Some(id) => restore(a, id),
        None => first && can_start_first_session(a, configured),
    })
}
// A DAW requesting ASIO init has already asked for audio. Reuse an explicitly
// selected backend, but don't implicitly change Windows audio policy or start
// a different device from an ALP file.
fn can_start_first_session(a: &App, configured: Option<GUID>) -> bool {
    a.note.is_empty()
        && configured == a.driver
        && a.drivers.iter().any(|entry| Some(entry.id) == configured)
        && !(a.prefs.wdm && (a.prefs.default_audio || a.prefs.format))
}
pub unsafe fn needs_setup(win: HWND) {
    // The DLL must never wait for the user to dismiss a dialog.
    let _ = SetPropW(
        win,
        w!("AsioLinkProX.NeedsSetup"),
        Some(HANDLE(1usize as _)),
    );
}
pub fn restore(a: &mut App, id: GUID) -> bool {
    a.driver = Some(id);
    let Some(session) = &a.daw else { return false };
    let Ok(data) = fs::read(session.snapshot(id)) else {
        return false;
    };
    let Some((mut cfg, Some(saved))) = tool::Prefs::decode(&data) else {
        return false;
    };
    if !cfg.auto || saved != id {
        return false;
    }
    let path = profiles::client_path(&session.path(id));
    if let Some(shared) = tool::shared() {
        cfg.use_shared(&shared);
    } else {
        cfg.auto = a.prefs.auto;
        cfg.login = a.prefs.login;
    }
    a.channels = cfg.inputs.max(cfg.outputs);
    a.prefs = cfg;
    a.clear_document();
    if let Some(path) = path {
        if let Err(e) = a.load(&path) {
            a.note = format!("{} · {e}", path.display());
            return false;
        }
        if a.driver != Some(id) || a.encode(false).as_deref().ok() != Some(&data[45..]) {
            a.note = asio_link_host::tr!(
                "Профиль изменён · нажмите «Старт»",
                "Profile changed · click Start"
            )
            .into();
            return false;
        }
    } else {
        a.restore_tool(&data[45..]);
    }
    a.drivers.iter().any(|entry| entry.id == id)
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
    if let Some(path) = &a.path {
        profiles::save_client(&d.path(id), path)?
    } else if d.path(id).exists() {
        fs::remove_file(d.path(id))?
    }
    profiles::replace(&d.dir.join("driver"), &id.to_u128().to_le_bytes())
}
pub fn saved(a: &mut App) {
    if let Some(l) = &a.live {
        if l.primary.is_some() {
            if let Err(e) = save(a, l.wdm) {
                a.note = asio_link_host::local_format!("Профиль DAW · {e}", "DAW profile · {e}")
            }
        }
    }
}
pub fn direct(width: usize) -> Document {
    let mut main = empty_profile();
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
    let timeout = (1000. * s.frames() as f64 / s.rate())
        .ceil()
        .clamp(1., 1000.) as u32;
    let mut retries = 20;
    let key = loop {
        match s.add_daw_configured(timeout, a.prefs.hz == 0, a.prefs.frames == 0) {
            Ok(k) => break k,
            Err(asio_link_host::Error::Busy) if retries > 0 => {
                retries -= 1;
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(e) => {
                return Err(asio_link_host::local_format!(
                    "Ошибка ASIO · {e:?}",
                    "ASIO error · {e:?}"
                ))
            }
        }
    };
    let invite = Invite {
        key,
        rate: s.rate(),
        frames: s.frames() as u32,
        channels: s.width() as u32,
        profile: direct(s.width()),
    };
    if persist {
        save(a, l.wdm).map_err(|e| e.to_string())?;
    }
    let ticket = invite
        .publish_daw(&d.exe, d.pid)
        .map_err(|e| e.to_string())?;
    l.primary = Some(ticket);
    Ok(())
}
pub fn title() -> HSTRING {
    let mut caption = String::from(concat!("ASIO Link Pro X ", env!("CARGO_PKG_VERSION")));
    app(|a| {
        if let Some(name) = a.daw.as_ref().and_then(|d| d.exe.file_name()) {
            caption.push_str(" - ");
            caption.push_str(&name.to_string_lossy());
        }
    });
    HSTRING::from(caption)
}
pub unsafe fn startup(win: HWND, auto: bool) -> windows::core::Result<()> {
    if SetTimer(Some(win), TIMER, 250, None) == 0 {
        return Err(windows::core::Error::from_thread());
    }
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
    if auto {
        live::launch(win, app(|a| a.prefs.wdm), true, true);
    } else {
        needs_setup(win);
        if app(|a| !a.drivers.iter().any(|entry| Some(entry.id) == a.driver)) {
            tool::show(win)
        }
    }
    Ok(())
}
pub unsafe fn tick(win: HWND) {
    let end = app(|a| {
        let Some(d) = &mut a.daw else { return false };
        if WaitForSingleObject(HANDLE(d.owner.as_raw_handle()), 0) == WAIT_OBJECT_0 {
            return true;
        }
        let state = a.live.as_ref().and_then(|l| {
            l.primary
                .as_ref()
                .and_then(|t| l.stream().peer_status(t.key))
        });
        if state == Some(2) {
            return d.released.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(2);
        }
        d.released = None;
        false
    });
    if end {
        let _ = KillTimer(Some(win), TIMER);
        if app(|a| a.live.is_some()) {
            live::stop(win)
        }
        app(|a| a.daw = None);
        if app(|a| a.dirty()) {
            let _ = ShowWindow(win, SW_RESTORE);
        }
        let _ = PostMessageW(Some(win), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

#[test]
fn restores_profile_by_driver() {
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
    });
    let ids = [GUID::new().unwrap(), GUID::new().unwrap()];
    for (i, id) in ids.into_iter().enumerate() {
        a.drivers.push(asio_link_host::catalog::Entry {
            id,
            name: format!("Test {i}"),
        });
        a.driver = Some(id);
        assert!(can_start_first_session(&a, Some(id)));
        assert!(!can_start_first_session(&a, None));
        a.prefs.wdm = true;
        a.prefs.default_audio = true;
        assert!(!can_start_first_session(&a, Some(id)));
        a.prefs.default_audio = false;
        a.create_profile(&dir.join(format!("{i}.oas"))).unwrap();
        if i == 0 {
            a.map(2, 0, false);
            a.save_current().unwrap();
        }
        save(&a, i == 0).unwrap();
    }
    for (i, id) in ids.into_iter().enumerate() {
        assert!(restore(&mut a, id));
        assert_eq!(a.prefs.wdm, i == 0);
        assert_eq!(a.routes.is_empty(), i == 1);
        assert_eq!(a.path, Some(dir.join(format!("{i}.oas"))));
    }
    assert!(restore(&mut a, ids[0]));
    let saved = a.delay(2, 0);
    a.parameter(2, Some(0), 11.);
    save(&a, true).unwrap();
    assert!(restore(&mut a, ids[0]));
    assert_eq!(a.delay(2, 0), saved);
    fs::copy(dir.join("1.oas"), dir.join("0.oas")).unwrap();
    assert!(!restore(&mut a, ids[0]));
    fs::remove_file(dir.join("1.oas")).unwrap();
    assert!(!restore(&mut a, ids[1]));
    for item in fs::read_dir(&dir).unwrap() {
        fs::remove_file(item.unwrap().path()).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
