//! Explicit installer action. Run as the launching user, before COM or ASIO setup.
use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use windows::core::GUID;

pub fn run() -> io::Result<()> {
    let path = super::tool::file()?;
    reset(path.parent().unwrap(), || unsafe {
        super::tool::login(false).map_err(io::Error::other)
    })
}

fn host_key(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

fn driver_key(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

fn setting(name: &str, host: bool) -> bool {
    if host {
        return name == "driver"
            || name
                .strip_suffix(".bin")
                .or_else(|| name.strip_suffix(".path"))
                .is_some_and(driver_key);
    }
    matches!(
        name,
        "Tool.bin"
            | "Profiles.bin"
            | "Language.txt"
            | "Engine.txt"
            | "Updates.txt"
            | "RecordingFolder.bin"
    ) || name
        .strip_prefix("WindowsAudio-")
        .and_then(|s| s.strip_suffix(".bin"))
        .is_some_and(host_key)
        || name
            .strip_prefix("Client-")
            .and_then(|s| s.strip_suffix(".bin"))
            .and_then(|s| s.split_once('-'))
            .is_some_and(|(key, id)| host_key(key) && driver_key(id))
}

fn collect(root: &Path, rel: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let dir = root.join(rel);
    let meta = match fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_attributes() & 0x400 != 0 {
        return Err(io::Error::other("Unexpected settings junction"));
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let child = rel.join(&name);
        let ty = entry.file_type()?;
        if ty.is_file() && rel != Path::new("Hosts") && setting(s, !rel.as_os_str().is_empty()) {
            files.push(child);
        } else if ty.is_dir()
            && ((rel.as_os_str().is_empty() && s == "Hosts")
                || (rel == Path::new("Hosts") && host_key(s)))
        {
            collect(root, &child, files)?;
        }
    }
    Ok(())
}

fn reset(root: &Path, disable_startup: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut files = Vec::new();
    collect(root, Path::new(""), &mut files)?;
    if files.is_empty() {
        return disable_startup();
    }
    let backup = root.join(format!(
        "Backup-{:?}",
        GUID::new().map_err(io::Error::other)?
    ));
    fs::create_dir(&backup)?;
    let mut moved = 0;
    let result = (|| {
        for file in &files {
            let dst = backup.join(file);
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::rename(root.join(file), dst)?;
            moved += 1;
        }
        disable_startup()
    })();
    if result.is_err() {
        for file in files[..moved].iter().rev() {
            let dst = root.join(file);
            if !dst.try_exists().unwrap_or(true) {
                let _ = fs::rename(backup.join(file), dst);
            }
        }
    }
    result
}

#[test]
fn reset_preserves_profiles_and_rolls_back_on_error() {
    let root = std::env::temp_dir().join(format!("asio-reset-{:?}", GUID::new().unwrap()));
    let host = "Hosts/6af6546b8291e74b";
    fs::create_dir_all(root.join(host)).unwrap();
    let settings = [
        "Tool.bin",
        "Language.txt",
        "Profiles.bin",
        "RecordingFolder.bin",
        "Engine.txt",
        "Updates.txt",
        "Client-6af6546b8291e74b-0351302F-B1F1-4A5D-8613-787F77C20EA4.bin",
        "Hosts/6af6546b8291e74b/driver",
        "Hosts/6af6546b8291e74b/0351302F-B1F1-4A5D-8613-787F77C20EA4.path",
        "Hosts/6af6546b8291e74b/0351302F-B1F1-4A5D-8613-787F77C20EA4.bin",
    ];
    let keep = [
        "PATCH.OAS",
        "test.flac",
        "Client-other.bin",
        "Hosts/6af6546b8291e74b/test.oas",
    ];
    for file in settings.iter().chain(&keep) {
        fs::write(root.join(file), file.as_bytes()).unwrap();
    }
    assert!(reset(&root, || Err(io::Error::other("startup"))).is_err());
    for file in settings {
        assert_eq!(fs::read(root.join(file)).unwrap(), file.as_bytes());
    }
    reset(&root, || Ok(())).unwrap();
    let backup = fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir() && p.join("Tool.bin").is_file())
        .unwrap();
    for file in settings {
        assert!(!root.join(file).exists());
        assert_eq!(fs::read(backup.join(file)).unwrap(), file.as_bytes());
    }
    for file in keep {
        assert_eq!(fs::read(root.join(file)).unwrap(), file.as_bytes());
    }
    fs::remove_dir_all(root).unwrap();
}
