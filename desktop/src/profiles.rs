use super::*;
use std::{
    fs,
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    path::Path,
};
use windows::core::GUID;

#[derive(Default)]
pub struct Library {
    pub paths: Vec<PathBuf>,
    last: Option<usize>,
}
fn index() -> io::Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::Error::other("LOCALAPPDATA"))?)
            .join("AsioLinkRust")
            .join("Profiles.bin"),
    )
}
/// Keep an original-format copy on the first save with hardware routing.
/// Never overwrite a backup from another session or a different revision.
pub fn backup_legacy(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    let mut backup = PathBuf::from(name);
    match create(&backup, bytes) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            backup.set_extension(format!("{:?}.bak", GUID::new().map_err(io::Error::other)?));
            create(&backup, bytes)
        }
        result => result,
    }
}
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(
        path,
        |file| file.write_all(bytes),
        |tmp| fs::rename(tmp, path),
    )
}
pub fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    create_with(path, bytes, || Ok(()))
}
pub fn create_with(
    path: &Path,
    bytes: &[u8],
    finalize: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::Storage::FileSystem::MoveFileW;
    use windows::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO,
        FILE_SHARE_DELETE,
    };
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    if name.encode_wide().any(|c| c == 0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    stage(
        path,
        |file| file.write_all(bytes),
        |tmp| {
            // MoveFileW never replaces a competing save. Resolve the common
            // directory once, including Windows' extended prefix for long paths.
            let from = fs::canonicalize(tmp)?;
            let to = from.with_file_name(name);
            // Block readers and competing writers until the local bindings
            // have also been committed. Roll back by handle, never by name.
            let guard = fs::OpenOptions::new()
                .read(true)
                .access_mode(DELETE.0)
                .share_mode(FILE_SHARE_DELETE.0)
                .open(&from)?;
            unsafe {
                MoveFileW(
                    &HSTRING::from(from.as_os_str()),
                    &HSTRING::from(to.as_os_str()),
                )?;
            }
            if let Err(e) = finalize() {
                let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
                unsafe {
                    SetFileInformationByHandle(
                        windows::Win32::Foundation::HANDLE(guard.as_raw_handle()),
                        FileDispositionInfo,
                        std::ptr::from_ref(&info).cast(),
                        size_of::<FILE_DISPOSITION_INFO>() as u32,
                    )?;
                }
                return Err(e);
            }
            Ok(())
        },
    )
}
fn stage(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> io::Result<()>,
    publish: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = path.with_file_name(format!(
        ".asio-{:?}.tmp",
        GUID::new().map_err(io::Error::other)?
    ));
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    let result = write(&mut f).and_then(|_| f.sync_all());
    drop(f);
    let result = result.and_then(|_| publish(&tmp));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn wide(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}
fn paths(data: &[u8]) -> io::Result<Vec<PathBuf>> {
    if !data.len().is_multiple_of(2) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let units: Vec<_> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    units
        .split(|&v| v == 0)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let p = PathBuf::from(OsString::from_wide(s));
            if p.is_absolute() {
                Ok(p)
            } else {
                Err(io::ErrorKind::InvalidData.into())
            }
        })
        .collect()
}
fn same(a: &Path, b: &Path) -> bool {
    a == b
        || a.as_os_str().to_string_lossy().to_lowercase()
            == b.as_os_str().to_string_lossy().to_lowercase()
}
impl Library {
    fn read(path: &Path) -> io::Result<Self> {
        let b = match fs::read(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            b => b?,
        };
        if b.len() < 12 || &b[..8] != b"ALPROF01" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let last = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
        let paths = paths(&b[12..])?;
        if last >= paths.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            paths,
            last: Some(last),
        })
    }
    fn select(&mut self, path: &Path, file: &Path) -> io::Result<()> {
        let path = std::path::absolute(path)?;
        fs::create_dir_all(file.parent().unwrap())?;
        // The index itself is replaced atomically. Lock a stable sibling so
        // every process reads the latest revision before adding its selection.
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(file.with_extension("lock"))?;
        lock.lock()?;
        let mut next = Self::read(file)?;
        let i = next
            .paths
            .iter()
            .position(|p| same(p, &path))
            .unwrap_or(next.paths.len());
        if i == next.paths.len() {
            next.paths.push(path)
        } else {
            next.paths[i] = path
        }
        next.last = Some(i);
        let mut b = b"ALPROF01".to_vec();
        b.extend((i as u32).to_le_bytes());
        for p in &next.paths {
            b.extend(wide(p));
            b.extend([0, 0]);
        }
        replace(file, &b)?;
        *self = next;
        Ok(())
    }
    fn items(&self, current: Option<&Path>) -> Vec<String> {
        let mut items = vec![asio_link_host::tr!(CREATE).into(), String::new()];
        for p in &self.paths {
            let duplicate = self
                .paths
                .iter()
                .any(|q| q != p && q.file_name() == p.file_name());
            let name = if duplicate {
                p.display().to_string()
            } else {
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            };
            items.push(if current.is_some_and(|q| same(q, p)) {
                format!("✓  {name}")
            } else {
                name
            });
        }
        if !self.paths.is_empty() {
            items.push(String::new())
        }
        items.push(asio_link_host::tr!(OPEN).into());
        items
    }
}
pub fn remember(a: &mut App) {
    if let Some(path) = &a.path {
        if let Err(e) = index().and_then(|file| a.profiles.select(path, &file)) {
            a.note = asio_link_host::local_format!(FMT_PROFILE_LIST, e = e)
        }
    }
}
pub fn startup(a: &mut App, file: Option<OsString>, auto: Option<tool::WindowsBindings>) -> bool {
    restore(a, file, auto, index().and_then(|p| Library::read(&p)))
}

/// Load a remembered file and report whether it matches the session's
/// device, width and (when available) saved routes. Explicit Open uses App::load.
pub(super) fn load_session_file(
    a: &mut App,
    path: &Path,
    routes: Option<&[u8]>,
) -> Result<bool, String> {
    let device = (a.driver, a.channels);
    let layout = (a.prefs.inputs, a.prefs.outputs);
    a.load(path)
        .map_err(|e| format!("{} · {e}", path.display()))?;
    if (a.driver, a.channels) != device {
        return Ok(false);
    }
    // ALP stores one width. The matching device supplies both counts even
    // when the user has edited the routes or disabled automatic startup.
    (a.prefs.inputs, a.prefs.outputs) = layout;
    Ok(routes.is_none_or(|saved| a.encode(false).as_deref().ok() == Some(saved)))
}

fn restore(
    a: &mut App,
    file: Option<OsString>,
    auto: Option<tool::WindowsBindings>,
    library: io::Result<Library>,
) -> bool {
    match library {
        Ok(lib) => a.profiles = lib,
        Err(e) => {
            a.note = asio_link_host::local_format!(FMT_PROFILE_LIST, e = e);
            // An explicit file can still be opened without the recent list.
            if file.is_none() {
                return false;
            }
        }
    }
    if let Some(path) = file {
        match a.load(&PathBuf::from(path)) {
            Ok(()) => remember(a),
            Err(e) => a.note = e,
        }
        return false;
    }
    let restored = if let Some(i) = a.profiles.last {
        let path = a.profiles.paths[i].clone();
        let snapshot = auto.map(|_| a.encode(false).unwrap());
        load_session_file(a, &path, snapshot.as_deref())
    } else {
        // A missing recent list leaves only the embedded routes, with no
        // way to re-establish a previous Windows device selection.
        Ok(true)
    };
    match restored {
        Ok(matches) => {
            if let Some(windows) = auto {
                if matches && windows.matches(&a.windows) {
                    return true;
                }
                a.note = asio_link_host::tr!(PROFILE_CHANGED_AUTO_START_CANCELLED).into();
            }
        }
        Err(e) => {
            if auto.is_some() {
                a.clear_document()
            }
            a.note = e;
        }
    }
    false
}
pub unsafe fn choose(win: HWND) {
    if let Ok(latest) = index().and_then(|path| Library::read(&path)) {
        app(|a| a.profiles = latest);
    }
    let items = app(|a| a.profiles.items(a.path.as_deref()));
    let last = items.len() - 1;
    let (l, w, h) = layout(win);
    let Some((r, _, _, _)) = app(|a| l.controls(a).into_iter().find(|c| c.1 == Action::Profiles))
    else {
        return;
    };
    let mut pt = POINT {
        x: r.0 * w / l.w,
        y: (r.3 + 2) * h / l.h,
    };
    let _ = ClientToScreen(win, &mut pt);
    let Some(i) = theme::popup_at(win, items, pt) else {
        return;
    };
    if i == 0 {
        if app(|a| a.live.is_some()) {
            alert(
                win,
                asio_link_host::tr!(STOP_ASIO_TO_CREATE_AN_EMPTY_PROFILE),
            );
            return;
        }
        file(win, Action::Create);
        return;
    }
    if i == last {
        file(win, Action::Open);
        return;
    }
    let path = app(|a| a.profiles.paths.get(i.saturating_sub(2)).cloned());
    let Some(path) = path else { return };
    if app(|a| a.path.as_ref().is_some_and(|p| same(p, &path))) || !discard(win) {
        return;
    }
    if let Err(e) = app(|a| {
        a.load(&path).map(|_| {
            remember(a);
            daw::saved(a);
        })
    }) {
        alert(win, &e)
    }
}

pub fn client_file(exe: &Path, id: GUID) -> io::Result<PathBuf> {
    let key = asio_link_host::invite::profile_key(exe)?;
    Ok(index()?.with_file_name(format!("Client-{key}-{id:?}.bin")))
}
pub fn recording_dir() -> Option<PathBuf> {
    let file = index().ok()?.with_file_name("RecordingFolder.bin");
    client_path(&file).filter(|dir| dir.is_dir())
}
pub fn remember_recording(path: &Path) {
    if let (Ok(file), Some(folder)) = (index(), path.parent()) {
        let _ = save_client(&file.with_file_name("RecordingFolder.bin"), folder);
    }
}
pub fn client_path(file: &Path) -> Option<PathBuf> {
    saved_path(file).ok().flatten()
}
/// A session without a link uses its embedded routes. An unreadable link
/// must not silently turn a file-backed session into an embedded one.
pub(crate) fn saved_path(file: &Path) -> io::Result<Option<PathBuf>> {
    let bytes = match fs::read(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let mut entries = paths(&bytes)?;
    if entries.len() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(entries.pop())
}
pub fn save_client(file: &Path, path: &Path) -> io::Result<()> {
    fs::create_dir_all(file.parent().unwrap())?;
    replace(file, &wide(path))
}

#[cfg(test)]
pub fn roundtrip() {
    let root = std::env::temp_dir().join(format!("asio-{:?}", GUID::new().unwrap()));
    let file = root.join("Profiles.bin");
    let one = root.join("Профиль 1.OAS");
    let two = root.join("Другая папка").join("Профиль 1.OAS");
    let mut a = App::new();
    assert!(!restore(&mut a, None, None, Library::read(&file)));
    assert!(a.routes.is_empty() && !a.dirty() && a.source.is_none());
    assert_eq!(
        a.profiles.items(None),
        ["Создать", "", asio_link_host::tr!(OPEN)]
    );
    fs::create_dir_all(two.parent().unwrap()).unwrap();
    a.create_profile(&one).unwrap();
    a.profiles.select(&one, &file).unwrap();
    a.map(2, 0, false);
    assert!(!a.routes.is_empty());
    a.save_current().unwrap();
    let saved = a.encode(false).unwrap();
    assert!(!a.dirty());
    assert!(a.create_profile(&one).is_err());
    assert_eq!(a.encode(false).unwrap(), saved);
    a.create_profile(&two).unwrap();
    assert!(a.routes.is_empty() && !a.dirty() && a.undo.is_empty());
    a.profiles.select(&two, &file).unwrap();
    a.load(&one).unwrap();
    a.profiles.select(&one, &file).unwrap();
    let exe = std::env::current_exe().unwrap();
    let id = GUID::new().unwrap();
    // Client identity combines the canonical executable and physical driver.
    assert_eq!(client_file(&exe, id).ok(), client_file(&exe, id).ok());
    assert_ne!(
        client_file(&exe, id).unwrap(),
        client_file(&exe, GUID::new().unwrap()).unwrap()
    );
    let mut again = App::new();
    assert!(!restore(&mut again, None, None, Library::read(&file)));
    assert_eq!(again.path.as_ref(), Some(&one));
    assert_eq!(again.encode(false).unwrap(), saved);
    let items = again.profiles.items(again.path.as_deref());
    assert_eq!(items.len(), 6);
    assert!(items[2].starts_with("✓") && items[3].contains("Другая папка"));
    assert_eq!(&items[4..], ["", "Открыть…"]);
    let key = root.join("client.bin");
    save_client(&key, &one).unwrap();
    assert_eq!(client_path(&key), Some(one.clone()));
    let mut empty = App::new();
    let auto = Some(tool::WindowsBindings::default());
    assert!(!restore(&mut empty, None, auto, Library::read(&file)));
    assert!(empty.note.contains("автозапуск"));
    let mut same = App::new();
    same.restore_tool(&saved);
    assert!(restore(&mut same, None, auto, Library::read(&file)));
    assert_eq!(same.path.as_ref(), Some(&one));
    fs::write(&one, b"changed").unwrap();
    assert!(again.save_current().is_err());
    assert_eq!(fs::read(&one).unwrap(), b"changed");
    fs::remove_file(&one).unwrap();
    let mut missing = App::new();
    assert!(!restore(&mut missing, None, None, Library::read(&file)));
    assert!(missing.path.is_none() && missing.routes.is_empty() && !missing.note.is_empty());
    fs::remove_file(two).unwrap();
    fs::remove_file(file.with_extension("lock")).unwrap();
    fs::remove_file(file).unwrap();
    fs::remove_file(key).unwrap();
    fs::remove_dir(root.join("Другая папка")).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn failed_writes_do_not_publish_partial_profiles_or_overwrite_backups() {
    let dir = std::env::temp_dir().join(format!("asio-{:?}", GUID::new().unwrap()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("Карта.oas");
    let failed = stage(
        &path,
        |file| {
            file.write_all(b"partial")?;
            assert!(!path.exists());
            Err(io::ErrorKind::StorageFull.into())
        },
        |_| panic!("incomplete file published"),
    );
    assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    create(&path, b"saved").unwrap();
    assert_eq!(
        create(&path, b"conflict").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&path).unwrap(), b"saved");
    backup_legacy(&path, b"first").unwrap();
    backup_legacy(&path, b"next").unwrap();
    assert_eq!(fs::read(path.with_extension("oas.bak")).unwrap(), b"first");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    for entry in fs::read_dir(&dir).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

#[test]
fn standalone_auto_start_distinguishes_an_unreadable_index_from_a_missing_one() {
    let mut a = App::new();
    let auto = Some(tool::WindowsBindings::default());
    assert!(restore(&mut a, None, auto, Ok(Library::default())));
    for kind in [io::ErrorKind::InvalidData, io::ErrorKind::PermissionDenied] {
        a.note.clear();
        assert!(!restore(&mut a, None, auto, Err(kind.into())));
        assert!(!a.note.is_empty());
    }
}

#[cfg(test)]
const ASYMMETRIC_LAYOUTS: [(usize, usize); 4] = [(2, 32), (32, 2), (0, 32), (32, 0)];

#[test]
fn recent_alp_preserves_device_layout_without_automatic_start() {
    let path = std::env::temp_dir().join(format!("{:?}.alp", GUID::new().unwrap()));
    let mut saved = App::new();
    saved.driver = Some(GUID::new().unwrap());
    saved.channels = 32;
    saved.map(2, 0, false);
    saved.save_copy(&path).unwrap();
    let open = |driver, layout: (usize, usize), auto: bool| {
        let mut a = App::new();
        a.driver = driver;
        (a.prefs.inputs, a.prefs.outputs) = layout;
        a.channels = layout.0.max(layout.1);
        let library = Library {
            paths: vec![path.clone()],
            last: Some(0),
        };
        // The current routes differ. No case should start ASIO here.
        assert!(!restore(
            &mut a,
            None,
            auto.then(tool::WindowsBindings::default),
            Ok(library)
        ));
        assert_eq!(a.driver, saved.driver);
        assert_eq!(a.routes, saved.routes);
        assert!(!a.dirty());
        (a.prefs.inputs, a.prefs.outputs)
    };
    for pair in ASYMMETRIC_LAYOUTS {
        assert_eq!(open(saved.driver, pair, false), pair);
        assert_eq!(open(saved.driver, pair, true), pair);
    }
    assert_eq!(open(Some(GUID::new().unwrap()), (2, 32), false), (32, 32));
    assert_eq!(open(saved.driver, (2, 64), false), (32, 32));
    fs::remove_file(path).unwrap();
}

#[test]
fn standalone_auto_start_checks_windows_routes_even_if_oas_bytes_are_unchanged() {
    let path = std::env::temp_dir().join(format!("{:?}.oas", GUID::new().unwrap()));
    let mut editor = App::new();
    editor.driver = Some(GUID::new().unwrap());
    editor.prefs.auto = true;
    let port = asio_link_host::wasapi::Endpoint {
        id: "headphones".into(),
        name: "USB".into(),
        channels: 2,
        rate: 48000,
    };
    editor.assign_windows(WINDOWS_OUT, 2, Some(port)).unwrap();
    editor.save_copy(&path).unwrap();
    let mix = editor.encode(false).unwrap();
    let bytes = editor
        .prefs
        .session_bytes(editor.driver, &mix, &editor.windows)
        .unwrap();
    let snapshot = tool::Prefs::decode(&bytes).unwrap();
    let start = |recent: bool, windows| {
        let mut a = App::new();
        a.driver = snapshot.driver;
        a.restore_tool(snapshot.profile);
        let library = Library {
            paths: vec![path.clone()],
            last: recent.then_some(0),
        };
        let accepted = restore(&mut a, None, Some(windows), Ok(library));
        if !accepted {
            assert_eq!(
                a.note,
                asio_link_host::tr!(PROFILE_CHANGED_AUTO_START_CANCELLED)
            );
        }
        accepted
    };
    assert!(start(true, snapshot.windows));
    assert!(!start(false, snapshot.windows));
    assert!(!start(true, Default::default()));
    editor.begin(Pin(7, 0), None, (0, 0));
    editor.drop_at(Some(Pin(WINDOWS_OUT, 4)));
    editor.save_current().unwrap();
    assert_eq!(fs::read(&path).unwrap(), mix);
    assert!(!start(true, snapshot.windows));
    editor.assign_windows(WINDOWS_OUT, 2, None).unwrap();
    editor.save_current().unwrap();
    assert!(!start(true, snapshot.windows));
    assert!(start(true, Default::default()));
    fs::remove_file(path).unwrap();
}

#[test]
fn standalone_auto_start_preserves_asymmetric_alp_channels() {
    let path = std::env::temp_dir().join(format!("{:?}.alp", GUID::new().unwrap()));
    let mut session = App::new();
    session.driver = Some(GUID::new().unwrap());
    session.channels = 32;
    session.map(2, 0, false);
    session.save_copy(&path).unwrap();
    let saved = session.encode(false).unwrap();
    let restored = ASYMMETRIC_LAYOUTS.map(|(inputs, outputs)| {
        let mut a = App::new();
        a.driver = session.driver;
        a.channels = session.channels;
        (a.prefs.inputs, a.prefs.outputs) = (inputs, outputs);
        a.restore_tool(&saved);
        let library = Library {
            paths: vec![path.clone()],
            last: Some(0),
        };
        assert!(restore(&mut a, None, Some(Default::default()), Ok(library)));
        assert_eq!(a.path.as_ref(), Some(&path));
        assert_eq!(a.channels, 32);
        assert!(!a.dirty());
        (a.prefs.inputs, a.prefs.outputs)
    });
    fs::remove_file(path).unwrap();
    assert_eq!(restored, ASYMMETRIC_LAYOUTS);
}

#[test]
fn concurrent_profile_selection() {
    const NAMES: [&str; 3] = ["base.oas", "A.oas", "B.oas"];
    if let Some(dir) = std::env::var_os("ASIO_TEST_PROFILE_WRITER_DIR") {
        let root = PathBuf::from(dir);
        let file = root.join("Profiles.bin");
        let mut a = App::new();
        if let Ok(name) = std::env::var("ASIO_TEST_PROFILE_WRITER_NAME") {
            // Both processes start with the same revision of the index.
            restore(
                &mut a,
                None,
                None,
                Library::read(&root.join("snapshot.bin")),
            );
            assert_eq!(a.path, Some(root.join(NAMES[0])));
            let path = root.join(name);
            a.load(&path).unwrap();
            a.profiles.select(&path, &file).unwrap();
        } else {
            restore(&mut a, None, None, Library::read(&file));
            assert_eq!(a.profiles.paths.len(), 3);
            for name in NAMES {
                assert!(a.profiles.paths.contains(&root.join(name)));
            }
            assert!(NAMES[1..]
                .iter()
                .any(|name| a.path.as_ref() == Some(&root.join(name))));
        }
        return;
    }
    let root = std::env::temp_dir().join(format!("asio-{:?}", GUID::new().unwrap()));
    let file = root.join("Profiles.bin");
    let snapshot = root.join("snapshot.bin");
    fs::create_dir(&root).unwrap();
    for name in NAMES {
        fs::write(root.join(name), empty_profile().bytes()).unwrap();
    }
    Library::default()
        .select(&root.join(NAMES[0]), &file)
        .unwrap();
    fs::copy(&file, &snapshot).unwrap();
    for write in [true, false] {
        let mut instances = ["A.oas", "B.oas"].map(|name| {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "profiles::concurrent_profile_selection",
                    "--nocapture",
                ])
                .stdout(std::process::Stdio::null())
                .env("ASIO_TEST_PROFILE_WRITER_DIR", &root);
            if write {
                child.env("ASIO_TEST_PROFILE_WRITER_NAME", name);
            }
            child.spawn().unwrap()
        });
        for instance in &mut instances {
            assert!(instance.wait().unwrap().success());
        }
    }
    let mut lib = Library::read(&file).unwrap();
    lib.select(&root.join("a.OAS"), &file).unwrap();
    let saved = Library::read(&file).unwrap();
    assert_eq!(saved.paths.len(), 3);
    assert_eq!(saved.paths[saved.last.unwrap()], root.join("a.OAS"));
    for name in NAMES {
        fs::remove_file(root.join(name)).unwrap();
    }
    for path in [snapshot, file.with_extension("lock"), file] {
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(root).unwrap();
}
