//! Per-application session ticket. Windows deletes it on last close.
//! No application is launched, and no existing profile is modified.
use crate::multi::Key;
use asio_link_core::oas::{Document, MAX_DOCUMENT_SIZE};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetPropW},
};

/// WM_APP + 1. Only a previously released primary can re-open its own window.
pub const RESUME_DAW: u32 = 0x8001;
// x64: the two message parameters carry the selected CLSID, never a pointer.
pub const START_DAW: u32 = 0x8010;
pub const START_DAW_WDM: u32 = 0x8011;
pub const CANCEL_DAW_SETUP: u32 = 0x8012;
pub const BEGIN_DAW_SETUP: u32 = 0x8013;
pub const DAW_DRIVER_HALF: u32 = 0x8014;
pub const CHOOSE_ASIO: usize = 2;
pub const CHOOSE_ASIO_WDM: usize = 3;
// Opt in via BEGIN_DAW_SETUP's LPARAM. Older mixers keep CHOOSE_ASIO[_WDM]
// set until they receive START and older DLLs do not recognize this state.
pub const PICKING_ASIO: usize = 4;
pub const SETUP_PROPERTY: PCWSTR = w!("AsioLinkProX.NeedsSetup");

/// Wire values are shared by the ASIO DLL and mixer, including older builds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupState {
    Opening,
    Failed,
    Choose { wdm: bool },
    Picking,
}

impl SetupState {
    pub fn code(self) -> usize {
        match self {
            Self::Opening => 0,
            Self::Failed => 1,
            Self::Choose { wdm: false } => CHOOSE_ASIO,
            Self::Choose { wdm: true } => CHOOSE_ASIO_WDM,
            Self::Picking => PICKING_ASIO,
        }
    }

    /// # Safety
    /// The window must belong to the DAW session being queried.
    pub unsafe fn read(win: HWND) -> Self {
        Self::from(GetPropW(win, SETUP_PROPERTY).0 as usize)
    }
}

impl From<usize> for SetupState {
    fn from(code: usize) -> Self {
        match code {
            0 => Self::Opening,
            CHOOSE_ASIO | CHOOSE_ASIO_WDM => Self::Choose {
                wdm: code == CHOOSE_ASIO_WDM,
            },
            PICKING_ASIO => Self::Picking,
            _ => Self::Failed,
        }
    }
}

#[test]
fn setup_protocol_preserves_legacy_codes_and_rejects_unknown_states() {
    use SetupState::*;
    for (code, state) in [
        (0, Opening),
        (1, Failed),
        (2, Choose { wdm: false }),
        (3, Choose { wdm: true }),
        (4, Picking),
    ] {
        assert_eq!(state.code(), code);
        assert_eq!(SetupState::from(code), state);
    }
    assert_eq!(SetupState::from(usize::MAX), Failed);
}

fn invalid() -> io::Error {
    io::Error::other(crate::tr!(INVALID_ASIO_SESSION))
}
fn target(app: &Path) -> io::Result<(PathBuf, String)> {
    let name = app
        .canonicalize()?
        .to_str()
        .ok_or_else(invalid)?
        .to_lowercase();
    let hash = name.as_bytes().iter().fold(0xcbf29ce484222325u64, |h, &v| {
        (h ^ v as u64).wrapping_mul(0x100000001b3)
    });
    let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(invalid)?)
        .join("AsioLinkRust")
        .join("Sessions");
    Ok((folder.join(format!("{hash:016x}.session")), name))
}
/// Same canonical executable identity as the live ticket, without its session key.
pub fn profile_key(app: &Path) -> io::Result<String> {
    Ok(target(app)?
        .0
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .into_owned())
}
pub struct Invite {
    pub key: Key,
    pub channels: u32,
    pub frames: u32,
    pub rate: f64,
    pub profile: Document,
}
pub struct Ticket {
    pub key: Key,
    pub name: String,
    _file: File,
    client: Option<(PathBuf, Vec<u8>)>,
}
impl Ticket {
    // Drop the delete-on-close file before publishing its replacement.
    pub fn into_client(self) -> Option<(PathBuf, Vec<u8>)> {
        self.client
    }
}
impl Invite {
    pub fn publish(&self, exe: &Path) -> io::Result<Ticket> {
        self.write(exe, None, || Ok(()))
    }
    pub fn publish_daw(&self, exe: &Path, pid: u32) -> io::Result<Ticket> {
        self.publish_daw_with(exe, pid, || Ok(()))
    }
    /// Reserve and write the ticket before committing the host's settings.
    /// A DAW polling for the invitation must not attach if the commit fails.
    pub fn publish_daw_with(
        &self,
        exe: &Path,
        pid: u32,
        commit: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Ticket> {
        self.write(exe, Some(pid), commit)
    }
    fn write(
        &self,
        exe: &Path,
        pid: Option<u32>,
        commit: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Ticket> {
        let (mut path, name) = target(exe)?;
        if let Some(pid) = pid {
            path.set_extension(format!("{pid}.daw"));
        }
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(1 | 4)
            .custom_flags(0x04000000)
            .open(path)?;
        // Windows enforces this lock on reads through other handles. The
        // primary driver retries while its mixer prepares the invitation.
        if pid.is_some() {
            f.try_lock()?;
        }
        f.write_all(b"ALPEER01")?;
        f.write_all(&self.key)?;
        f.write_all(&self.channels.to_le_bytes())?;
        f.write_all(&self.frames.to_le_bytes())?;
        f.write_all(&self.rate.to_le_bytes())?;
        let data = Document::compose(self.profile.main.bytes(), &self.profile.extra);
        f.write_all(&data)?;
        f.write_all(name.as_bytes())?;
        f.flush()?;
        if let Err(e) = commit() {
            // A reader may already hold a handle to the delete-on-close file.
            let _ = f.set_len(0);
            return Err(e);
        }
        if pid.is_some() {
            f.unlock()?;
        }
        Ok(Ticket {
            key: self.key,
            client: pid.is_none().then(|| (exe.to_owned(), data)),
            name: exe
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            _file: f,
        })
    }
    pub fn current() -> io::Result<Self> {
        Self::read(None)
    }
    pub fn daw() -> io::Result<Self> {
        Self::read(Some(std::process::id()))
    }
    fn read(pid: Option<u32>) -> io::Result<Self> {
        let (mut path, name) = target(&std::env::current_exe()?)?;
        if let Some(pid) = pid {
            path.set_extension(format!("{pid}.daw"));
        }
        let mut b = vec![];
        File::open(path)?
            .take((40 + MAX_DOCUMENT_SIZE + 1 + name.len()) as u64)
            .read_to_end(&mut b)?;
        let end = b.len().checked_sub(name.len()).ok_or_else(invalid)?;
        if !Document::supports_length(end.saturating_sub(40))
            || &b[..8] != b"ALPEER01"
            || &b[end..] != name.as_bytes()
        {
            return Err(invalid());
        }
        let channels = u32::from_le_bytes(b[24..28].try_into().unwrap());
        let frames = u32::from_le_bytes(b[28..32].try_into().unwrap());
        let rate = f64::from_le_bytes(b[32..40].try_into().unwrap());
        if !(1..=64).contains(&channels)
            || !(1..=65535).contains(&frames)
            || !rate.is_finite()
            || rate <= 0.
        {
            return Err(invalid());
        }
        Ok(Self {
            key: b[8..24].try_into().unwrap(),
            channels,
            frames,
            rate,
            profile: Document::parse(b[40..end].to_vec()).map_err(|_| invalid())?,
        })
    }
}

#[test]
fn primary_invitation_is_not_readable_until_settings_are_ready() {
    let exe = std::env::current_exe().unwrap();
    let pid = std::process::id();
    let invite = Invite {
        key: [17; 16],
        channels: 32,
        frames: 256,
        rate: 48000.,
        profile: Document {
            main: asio_link_core::oas::Profile::empty(),
            extra: vec![],
        },
    };
    let failed = invite.publish_daw_with(&exe, pid, || {
        assert!(Invite::daw().is_err());
        Err(io::ErrorKind::PermissionDenied.into())
    });
    assert_eq!(
        failed.err().unwrap().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(Invite::daw().is_err());
    let ticket = invite
        .publish_daw_with(&exe, pid, || {
            assert!(Invite::daw().is_err());
            Ok(())
        })
        .unwrap();
    assert_eq!(Invite::daw().unwrap().key, invite.key);
    drop(ticket);
    assert!(Invite::daw().is_err());
}
