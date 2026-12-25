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
pub fn saved_driver(a: &App) -> Option<GUID> {
    let bytes = fs::read(a.daw.as_ref()?.dir.join("driver")).ok()?;
    Some(GUID::from_u128(u128::from_le_bytes(bytes.try_into().ok()?)))
}
// Never silently adopt a standalone backend or one embedded in a recent ALP.
pub(super) fn restore_selected(a: &mut App, selected: Option<GUID>) -> bool {
    // The global recent profile can belong to another application. Only
    // this DAW's own saved session may reopen its microphones and outputs.
    if !a.dirty() && a.windows != Default::default() {
        a.clear_document();
    }
    a.driver = None;
    if let Some(id) = selected.filter(|id| a.drivers.iter().any(|d| d.id == *id)) {
        return restore(a, id) == Restoration::Ready;
    }
    false
}
pub(super) fn saved_snapshot(data: &[u8], id: GUID) -> Option<tool::Snapshot<'_>> {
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
        windows,
        ..
    }) = saved_snapshot(&data, id)
    else {
        return Restoration::Missing;
    };
    // A valid snapshot with a changed external profile still needs manual review.
    // Missing or damaged settings must instead return to driver selection.
    a.driver = Some(id);
    let path = profiles::saved_path(&session.path(id));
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
    let restored = match path {
        Ok(Some(path)) => profiles::load_session_file(a, &path, Some(profile)),
        Ok(None) => {
            a.restore_tool(profile);
            Ok(true)
        }
        Err(e) => Err(asio_link_host::local_format!(FMT_DAW_PROFILE, e = e)),
    };
    match restored {
        Ok(true) if windows.matches(&a.windows) => {}
        Err(e) => {
            // A broken link or profile must not replace the last known mix
            // with an empty graph when the user retries Start.
            a.restore_tool(profile);
            a.note = e;
            return Restoration::Review;
        }
        Ok(_) => {
            // Keep edits for review only if they belong to the same device.
            if a.driver != Some(id) {
                a.clear_document();
                a.driver = Some(id);
                a.channels = inputs.max(outputs);
                (a.prefs.inputs, a.prefs.outputs) = (inputs, outputs);
                a.restore_tool(profile);
            }
            a.note = asio_link_host::tr!(PROFILE_CHANGED_CLICK_START).into();
            return Restoration::Review;
        }
    }
    if a.drivers.iter().any(|entry| entry.id == id) {
        Restoration::Ready
    } else {
        Restoration::Missing
    }
}
pub(super) fn save(a: &App, wdm: bool) -> io::Result<()> {
    let (Some(d), Some(id)) = (&a.daw, a.driver) else {
        return Ok(());
    };
    let mut cfg = a.prefs.clone();
    cfg.auto = true;
    cfg.wdm = wdm;
    // Match host_snapshot: edits to a named file are not committed by Start.
    let windows = if a.path.is_some() {
        &a.saved_windows
    } else {
        &a.windows
    };
    fs::create_dir_all(&d.dir)?;
    profiles::replace(
        &d.snapshot(id),
        &cfg.session_bytes(
            Some(id),
            &a.host_snapshot().map_err(io::Error::other)?,
            windows,
        )?,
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
