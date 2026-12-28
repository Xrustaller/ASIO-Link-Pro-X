//! Per-host, per-driver snapshots and external profile validation.
use super::*;

use std::io;

impl Session {
    pub(super) fn path(&self, id: GUID) -> PathBuf {
        self.dir.join(format!("{id:?}.path"))
    }

    pub(super) fn snapshot(&self, id: GUID) -> PathBuf {
        self.dir.join(format!("{id:?}.bin"))
    }
}

pub fn saved_driver(mixer: &App) -> Option<GUID> {
    let bytes = fs::read(mixer.daw.as_ref()?.dir.join("driver")).ok()?;
    Some(GUID::from_u128(u128::from_le_bytes(bytes.try_into().ok()?)))
}

// Never silently adopt a standalone backend or one embedded in a recent ALP.
pub(super) fn restore_selected(mixer: &mut App, selected: Option<GUID>) -> bool {
    // The global recent profile can belong to another application. Only
    // this DAW's own saved session may reopen its microphones and outputs.
    if !mixer.dirty() && mixer.windows != Default::default() {
        mixer.clear_document();
    }
    mixer.driver = None;
    if let Some(id) = selected.filter(|id| mixer.drivers.iter().any(|driver| driver.id == *id)) {
        return restore(mixer, id) == Restoration::Ready;
    }
    false
}

pub(super) fn saved_snapshot(snapshot_bytes: &[u8], id: GUID) -> Option<tool::Snapshot<'_>> {
    let snapshot = tool::Prefs::decode(snapshot_bytes)?;
    (snapshot.prefs.auto && snapshot.driver == Some(id)).then_some(snapshot)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Restoration {
    Missing,
    Review,
    Ready,
}

pub fn restore(mixer: &mut App, id: GUID) -> Restoration {
    let Some(session) = &mixer.daw else {
        return Restoration::Missing;
    };
    let Ok(snapshot_bytes) = fs::read(session.snapshot(id)) else {
        return Restoration::Missing;
    };
    let Some(tool::Snapshot {
        prefs: mut preferences,
        profile,
        windows,
        ..
    }) = saved_snapshot(&snapshot_bytes, id)
    else {
        return Restoration::Missing;
    };
    // A valid snapshot with a changed external profile still needs manual review.
    // Missing or damaged settings must instead return to driver selection.
    mixer.driver = Some(id);
    let path = profiles::saved_path(&session.path(id));
    if let Some(shared) = tool::shared() {
        preferences.use_shared(&shared);
    } else {
        preferences.auto = mixer.prefs.auto;
        preferences.login = mixer.prefs.login;
    }
    let (inputs, outputs) = (preferences.inputs, preferences.outputs);
    mixer.channels = inputs.max(outputs);
    mixer.prefs = preferences;
    mixer.clear_document();
    let restored = match path {
        Ok(Some(path)) => profiles::load_session_file(mixer, &path, Some(profile)),
        Ok(None) => {
            mixer.restore_tool(profile);
            Ok(true)
        }
        Err(error) => Err(asio_link_host::local_format!(FMT_DAW_PROFILE, e = error)),
    };
    match restored {
        Ok(true) if windows.matches(&mixer.windows) => {}
        Err(error) => {
            // A broken link or profile must not replace the last known mix
            // with an empty graph when the user retries Start.
            mixer.restore_tool(profile);
            mixer.note = error;
            return Restoration::Review;
        }
        Ok(_) => {
            // Keep edits for review only if they belong to the same device.
            if mixer.driver != Some(id) {
                mixer.clear_document();
                mixer.driver = Some(id);
                mixer.channels = inputs.max(outputs);
                (mixer.prefs.inputs, mixer.prefs.outputs) = (inputs, outputs);
                mixer.restore_tool(profile);
            }
            mixer.note = asio_link_host::tr!(PROFILE_CHANGED_CLICK_START).into();
            return Restoration::Review;
        }
    }
    if mixer.drivers.iter().any(|entry| entry.id == id) {
        Restoration::Ready
    } else {
        Restoration::Missing
    }
}

pub(super) fn save(mixer: &App, wdm: bool) -> io::Result<()> {
    let (Some(session), Some(id)) = (&mixer.daw, mixer.driver) else {
        return Ok(());
    };
    let mut preferences = mixer.prefs.clone();
    preferences.auto = true;
    preferences.wdm = wdm;
    // Match host_snapshot: edits to a named file are not committed by Start.
    let windows = if mixer.path.is_some() {
        &mixer.saved_windows
    } else {
        &mixer.windows
    };
    fs::create_dir_all(&session.dir)?;
    profiles::replace(
        &session.snapshot(id),
        &preferences.session_bytes(
            Some(id),
            &mixer.host_snapshot().map_err(io::Error::other)?,
            windows,
        )?,
    )?;
    // An ALP can name a different hardware driver. Keep that file untouched.
    if let Some(path) = mixer
        .path
        .as_ref()
        .filter(|_| mixer.profile_matches_driver())
    {
        profiles::save_client(&session.path(id), path)?
    } else if session.path(id).exists() {
        fs::remove_file(session.path(id))?
    }
    profiles::replace(&session.dir.join("driver"), &id.to_u128().to_le_bytes())
}

pub fn saved(mixer: &mut App) {
    if let Some(live) = &mixer.live {
        if live.primary.is_some() && !live.awaiting_return {
            if let Err(error) = save(mixer, live.wdm) {
                mixer.note = asio_link_host::local_format!(FMT_DAW_PROFILE, e = error)
            }
        }
    }
}
