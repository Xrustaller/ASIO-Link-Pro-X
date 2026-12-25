//! The Windows channels live outside the fixed-size OAS matrices. Each
//! endpoint keeps its pair of pins, even if a lower numbered slot is empty.
use super::*;
use asio_link_host::{
    tr,
    wasapi::{Endpoint, PortStatus, SLOTS},
};

pub(super) fn windows_group(group: u32) -> bool {
    matches!(group, WINDOWS_IN | WINDOWS_OUT)
}

fn ports(cfg: &WindowsAudio, group: u32) -> &[Option<Endpoint>; SLOTS] {
    if group == WINDOWS_IN {
        &cfg.inputs
    } else {
        &cfg.outputs
    }
}

impl App {
    pub(super) fn windows_count(&self, group: u32) -> u8 {
        ports(&self.windows, group)
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |i| ((i + 1) * 2) as u8)
    }

    pub fn windows_port(&self, Pin(group, channel): Pin) -> Option<&Endpoint> {
        if !windows_group(group) {
            return None;
        }
        let port = ports(&self.windows, group)
            .get(usize::from(channel / 2))?
            .as_ref()?;
        (usize::from(channel % 2) < port.channels).then(|| self.windows_names.lookup(port))
    }

    pub fn windows_status(&self, pin: Pin) -> Option<PortStatus> {
        self.windows_port(pin)?;
        let live = self.live.as_ref().filter(|l| l.started)?;
        let status = &live.windows_status;
        let slots = if pin.0 == WINDOWS_IN {
            &status.inputs
        } else {
            &status.outputs
        };
        slots.get(usize::from(pin.1 / 2)).copied()
    }

    pub(super) fn has_pin(&self, pin: Pin) -> bool {
        if windows_group(pin.0) {
            self.windows_port(pin).is_some()
        } else {
            pin.1 < self.count(pin.0)
        }
    }

    pub fn assign_windows(
        &mut self,
        group: u32,
        slot: usize,
        port: Option<Endpoint>,
    ) -> Result<(), String> {
        if !windows_group(group) || slot >= SLOTS || self.switching {
            return Err(tr!(SESSION_ENDED).into());
        }
        let mut next = self.windows.clone();
        let endpoints = if group == WINDOWS_IN {
            &mut next.inputs
        } else {
            &mut next.outputs
        };
        if let Some(new) = &port {
            if endpoints
                .iter()
                .enumerate()
                .any(|(i, other)| i != slot && other.as_ref().is_some_and(|p| p.id == new.id))
            {
                return Err(tr!(WINDOWS_DEVICE_IN_USE).into());
            }
        }
        let changed = endpoints[slot].as_ref().map(|p| &p.id) != port.as_ref().map(|p| &p.id);
        // Never send an old mix to a newly selected speaker, or feed a new
        // microphone to existing destinations without a routing gesture.
        let width = port.as_ref().map_or(0, |p| p.channels);
        endpoints[slot] = port;
        next.routes.retain(|r| {
            r.group != group
                || usize::from(r.row / 2) != slot
                || (!changed && usize::from(r.row % 2) < width)
        });
        if next == self.windows {
            return Ok(());
        }
        self.apply_windows(&next)?;
        self.push_undo(self.canonical(self.profile.bytes()));
        self.windows = next;
        self.refresh_controls();
        Ok(())
    }

    pub(super) fn apply_windows(&mut self, next: &WindowsAudio) -> Result<(), String> {
        if self.windows != *next {
            if self.windows.inputs != next.inputs || self.windows.outputs != next.outputs {
                self.windows_names.invalidate();
            }
            if let Some(live) = self.live.as_mut().filter(|l| l.started) {
                live.set_windows(next)?;
            }
        }
        Ok(())
    }

    // One edit can move a cable between Windows and a legacy rack. Keep the
    // old endpoints and OAS bytes together for rollback and a single Undo.
    pub(super) fn change_windows_route(&mut self, before: Option<Route>, after: Route) -> bool {
        let mut next = self.windows.clone();
        let mut profile = None;
        for r in before
            .map(|r| Route { level: -1, ..r })
            .into_iter()
            .chain([after])
        {
            if windows_group(r.group) {
                if !self.has_pin(Pin(r.group, r.row))
                    || r.bank > 1
                    || r.column >= 64
                    || !(-1..=256).contains(&r.level)
                {
                    return false;
                }
                next.routes.retain(|existing| ends(*existing) != ends(r));
                if r.level >= 0 {
                    next.routes.push(r);
                }
            } else if profile
                .get_or_insert_with(|| self.profile.clone())
                .set(r)
                .is_err()
            {
                return false;
            }
        }
        next.routes
            .sort_unstable_by_key(|r| (r.group, r.bank, r.row, r.column));
        if next == self.windows
            && profile
                .as_ref()
                .is_none_or(|p| p.bytes() == self.profile.bytes())
        {
            return true;
        }
        let result = if let Some(profile) = &profile {
            self.apply_mix(profile, &self.extra.clone(), &next)
        } else {
            self.apply_windows(&next)
        };
        if let Err(e) = result {
            self.note = e;
            return false;
        }
        self.push_undo(self.canonical(self.profile.bytes()));
        if let Some(profile) = profile {
            self.profile = profile;
        }
        self.windows = next;
        self.refresh_controls();
        if self.live.is_none() {
            self.measure();
        }
        true
    }

    pub(super) fn apply_mix(
        &mut self,
        profile: &Profile,
        extra: &[u8],
        next: &WindowsAudio,
    ) -> Result<(), String> {
        if profile.bytes() == self.profile.bytes() && extra == self.extra {
            return self.apply_windows(next);
        }
        if self.windows == *next {
            return self.apply_document(profile, extra);
        }
        self.check_document(profile, extra)?;
        if let Some(live) = &mut self.live {
            live.switch_mix(profile, next)?;
        }
        self.windows_names.invalidate();
        Ok(())
    }
}
