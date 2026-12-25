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
    let path = match path {
        Ok(path) => path,
        Err(e) => {
            a.restore_tool(profile);
            a.note = asio_link_host::local_format!(FMT_DAW_PROFILE, e = e);
            return Restoration::Review;
        }
    };
    if let Some(path) = path {
        if let Err(e) = a.load(&path) {
            // A removable or damaged profile must not replace the last
            // known mix with an empty graph when the user retries Start.
            a.restore_tool(profile);
            a.note = format!("{} · {e}", path.display());
            return Restoration::Review;
        }
        // The routing payload excludes the ALP driver and channel header.
        // Never offer another device's routes or driver as the DAW's own.
        if a.driver != Some(id) {
            a.clear_document();
            a.driver = Some(id);
            a.channels = inputs.max(outputs);
            (a.prefs.inputs, a.prefs.outputs) = (inputs, outputs);
            a.restore_tool(profile);
            a.note = asio_link_host::tr!(PROFILE_CHANGED_CLICK_START).into();
            return Restoration::Review;
        }
        let same_width = a.channels == inputs.max(outputs);
        if same_width {
            (a.prefs.inputs, a.prefs.outputs) = (inputs, outputs);
        }
        if !same_width || a.encode(false).as_deref().ok() != Some(profile) {
            a.note = asio_link_host::tr!(PROFILE_CHANGED_CLICK_START).into();
            return Restoration::Review;
        }
    } else {
        a.restore_tool(profile);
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
