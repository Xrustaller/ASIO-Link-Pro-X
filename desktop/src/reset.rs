//! Explicit installer action. Run as the launching user, before COM or ASIO setup.
use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use windows::{core::GUID, Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT};

pub fn run() -> io::Result<()> {
    let path = super::tool::file()?;
    reset(path.parent().unwrap(), || unsafe {
        super::tool::login(false).map_err(io::Error::other)
    })
}

// profile_key stores the host or profile hash as 16 hex digits.
fn is_profile_key(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

// Match the unbraced GUID layout 8-4-4-4-12 used in per-driver filenames.
fn is_driver_guid(name: &str) -> bool {
    name.len() == 36
        && name.bytes().enumerate().all(|(position, byte)| {
            if matches!(position, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn is_settings_file(name: &str, per_host: bool) -> bool {
    if per_host {
        return name == "driver"
            || name
                .strip_suffix(".bin")
                .or_else(|| name.strip_suffix(".path"))
                .is_some_and(is_driver_guid);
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
        .and_then(|stem| stem.strip_suffix(".bin"))
        .is_some_and(is_profile_key)
        || name
            .strip_prefix("Client-")
            .and_then(|stem| stem.strip_suffix(".bin"))
            .and_then(|stem| stem.split_once('-'))
            .is_some_and(|(key, id)| is_profile_key(key) && is_driver_guid(id))
}

fn collect_settings(root: &Path, relative: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let directory = root.join(relative);
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    // Never follow a junction out of the application settings directory.
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other("Unexpected settings junction"));
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(filename) = name.to_str() else {
            continue;
        };
        let child = relative.join(&name);
        let kind = entry.file_type()?;
        if kind.is_file()
            && relative != Path::new("Hosts")
            && is_settings_file(filename, !relative.as_os_str().is_empty())
        {
            files.push(child);
        } else if kind.is_dir()
            && ((relative.as_os_str().is_empty() && filename == "Hosts")
                || (relative == Path::new("Hosts") && is_profile_key(filename)))
        {
            collect_settings(root, &child, files)?;
        }
    }
    Ok(())
}

fn reset(root: &Path, disable_startup: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let mut files = Vec::new();
    collect_settings(root, Path::new(""), &mut files)?;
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
            let destination = backup.join(file);
            fs::create_dir_all(destination.parent().unwrap())?;
            fs::rename(root.join(file), destination)?;
            moved += 1;
        }
        disable_startup()
    })();
    // Restore just the files moved by this attempt. Preserve concurrent writes.
    if result.is_err() {
        for file in files[..moved].iter().rev() {
            let destination = root.join(file);
            if !destination.try_exists().unwrap_or(true) {
                let _ = fs::rename(backup.join(file), destination);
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
        .map(|entry| entry.path())
        .find(|path| path.is_dir() && path.join("Tool.bin").is_file())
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
