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
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GetPropW, WM_APP},
    },
};

/// Only a previously released primary can re-open its own window.
pub const RESUME_DAW: u32 = WM_APP + 1;
// x64: the two message parameters carry the selected CLSID, never a pointer.
pub const START_DAW: u32 = WM_APP + 0x10;
pub const START_DAW_WDM: u32 = WM_APP + 0x11;
pub const CANCEL_DAW_SETUP: u32 = WM_APP + 0x12;
pub const BEGIN_DAW_SETUP: u32 = WM_APP + 0x13;
pub const DAW_DRIVER_HALF: u32 = WM_APP + 0x14;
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
    pub unsafe fn read(window: HWND) -> Self {
        Self::from(GetPropW(window, SETUP_PROPERTY).0 as usize)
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

// ALPEER01: magic, key, channel count, block size, rate. The variable
// length OAS document is followed by the canonical path of the recipient.
const TICKET_MAGIC: &[u8; 8] = b"ALPEER01";
const CHANNELS_OFFSET: usize = TICKET_MAGIC.len() + size_of::<Key>();
const FRAMES_OFFSET: usize = CHANNELS_OFFSET + size_of::<u32>();
const RATE_OFFSET: usize = FRAMES_OFFSET + size_of::<u32>();
const PROFILE_OFFSET: usize = RATE_OFFSET + size_of::<f64>();

// Win32 flags passed through std::os::windows::fs::OpenOptionsExt.
const FILE_SHARE_READ: u32 = 0x0001;
const FILE_SHARE_DELETE: u32 = 0x0004;
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

fn invalid_ticket() -> io::Error {
    io::Error::other(crate::tr!(INVALID_ASIO_SESSION))
}

fn session_path(app: &Path) -> io::Result<(PathBuf, String)> {
    let name = app
        .canonicalize()?
        .to_str()
        .ok_or_else(invalid_ticket)?
        .to_lowercase();
    // Keep the FNV-1a path hash stable. It also keys existing per-DAW profiles.
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let hash = name
        .as_bytes()
        .iter()
        .fold(FNV_OFFSET_BASIS, |hash, &byte| {
            (hash ^ byte as u64).wrapping_mul(FNV_PRIME)
        });
    let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(invalid_ticket)?)
        .join("AsioLinkRust")
        .join("Sessions");
    Ok((folder.join(format!("{hash:016x}.session")), name))
}

/// Same canonical executable identity as the live ticket, without its session key.
pub fn profile_key(app: &Path) -> io::Result<String> {
    Ok(session_path(app)?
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
        let (mut path, name) = session_path(exe)?;
        if let Some(pid) = pid {
            path.set_extension(format!("{pid}.daw"));
        }
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(path)?;
        // Windows enforces this lock on reads through other handles. The
        // primary driver retries while its mixer prepares the invitation.
        if pid.is_some() {
            file.try_lock()?;
        }
        file.write_all(TICKET_MAGIC)?;
        file.write_all(&self.key)?;
        file.write_all(&self.channels.to_le_bytes())?;
        file.write_all(&self.frames.to_le_bytes())?;
        file.write_all(&self.rate.to_le_bytes())?;
        let profile_bytes = Document::compose(self.profile.main.bytes(), &self.profile.extra);
        file.write_all(&profile_bytes)?;
        file.write_all(name.as_bytes())?;
        file.flush()?;
        if let Err(error) = commit() {
            // A reader may already hold a handle to the delete-on-close file.
            let _ = file.set_len(0);
            return Err(error);
        }
        if pid.is_some() {
            file.unlock()?;
        }
        Ok(Ticket {
            key: self.key,
            client: pid.is_none().then(|| (exe.to_owned(), profile_bytes)),
            name: exe
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            _file: file,
        })
    }

    pub fn current() -> io::Result<Self> {
        Self::read(None)
    }

    pub fn daw() -> io::Result<Self> {
        Self::read(Some(std::process::id()))
    }

    fn read(pid: Option<u32>) -> io::Result<Self> {
        let (mut path, name) = session_path(&std::env::current_exe()?)?;
        if let Some(pid) = pid {
            path.set_extension(format!("{pid}.daw"));
        }
        let mut bytes = vec![];
        // Read one extra byte so an oversized ticket cannot look valid after truncation.
        File::open(path)?
            .take((PROFILE_OFFSET + MAX_DOCUMENT_SIZE + 1 + name.len()) as u64)
            .read_to_end(&mut bytes)?;
        let profile_end = bytes
            .len()
            .checked_sub(name.len())
            .ok_or_else(invalid_ticket)?;
        if !Document::supports_length(profile_end.saturating_sub(PROFILE_OFFSET))
            || &bytes[..TICKET_MAGIC.len()] != TICKET_MAGIC
            || &bytes[profile_end..] != name.as_bytes()
        {
            return Err(invalid_ticket());
        }
        let channels =
            u32::from_le_bytes(bytes[CHANNELS_OFFSET..FRAMES_OFFSET].try_into().unwrap());
        let frames = u32::from_le_bytes(bytes[FRAMES_OFFSET..RATE_OFFSET].try_into().unwrap());
        let rate = f64::from_le_bytes(bytes[RATE_OFFSET..PROFILE_OFFSET].try_into().unwrap());
        if !(1..=64).contains(&channels)
            || !(1..=65535).contains(&frames)
            || !rate.is_finite()
            || rate <= 0.
        {
            return Err(invalid_ticket());
        }
        Ok(Self {
            key: bytes[TICKET_MAGIC.len()..CHANNELS_OFFSET]
                .try_into()
                .unwrap(),
            channels,
            frames,
            rate,
            profile: Document::parse(bytes[PROFILE_OFFSET..profile_end].to_vec())
                .map_err(|_| invalid_ticket())?,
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
