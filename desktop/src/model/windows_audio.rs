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

const PINS_PER_SLOT: u8 = 2;

fn ports(config: &WindowsAudio, group: u32) -> &[Option<Endpoint>; SLOTS] {
    if group == WINDOWS_IN {
        &config.inputs
    } else {
        &config.outputs
    }
}

impl App {
    pub(super) fn windows_count(&self, group: u32) -> u8 {
        ports(&self.windows, group)
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |slot| ((slot + 1) * usize::from(PINS_PER_SLOT)) as u8)
    }

    pub fn windows_port(&self, Pin(group, channel): Pin) -> Option<&Endpoint> {
        if !windows_group(group) {
            return None;
        }
        let port = ports(&self.windows, group)
            .get(usize::from(channel / PINS_PER_SLOT))?
            .as_ref()?;
        (usize::from(channel % PINS_PER_SLOT) < port.channels)
            .then(|| self.windows_names.lookup(port))
    }

    pub fn windows_status(&self, pin: Pin) -> Option<PortStatus> {
        self.windows_port(pin)?;
        let live = self.live.as_ref().filter(|live| live.started)?;
        let status = &live.windows_status;
        let slots = if pin.0 == WINDOWS_IN {
            &status.inputs
        } else {
            &status.outputs
        };
        slots.get(usize::from(pin.1 / PINS_PER_SLOT)).copied()
    }

    pub(super) fn has_pin(&self, pin: Pin) -> bool {
        if windows_group(pin.0) {
            self.windows_port(pin).is_some()
        } else {
            pin.1 < self.count(pin.0)
        }
    }

    pub fn has_windows(&self) -> bool {
        self.windows
            .inputs
            .iter()
            .chain(&self.windows.outputs)
            .any(Option::is_some)
    }

    /// Keep a cable only when its original endpoint and channel still exist
    /// in that slot. Moving a device cannot transfer an unrelated mix to it.
    pub fn plan_windows(
        &self,
        inputs: [Option<Endpoint>; SLOTS],
        outputs: [Option<Endpoint>; SLOTS],
        exclusive_outputs: [bool; SLOTS],
    ) -> Result<WindowsAudio, String> {
        if outputs
            .iter()
            .zip(exclusive_outputs)
            .any(|(port, exclusive)| exclusive && port.is_none())
        {
            return Err(tr!(WINDOWS_BAD_SETTINGS).into());
        }
        for slots in [&inputs, &outputs] {
            for (slot, device) in slots.iter().enumerate() {
                let Some(device) = device else { continue };
                if device.id.is_empty() || !(1..=2).contains(&device.channels) {
                    return Err(tr!(WINDOWS_BAD_SETTINGS).into());
                }
                if slots[..slot]
                    .iter()
                    .flatten()
                    .any(|other| other.id == device.id)
                {
                    return Err(tr!(WINDOWS_DEVICE_IN_USE).into());
                }
            }
        }
        let mut next = WindowsAudio {
            inputs,
            outputs,
            exclusive_outputs,
            routes: vec![],
        };
        next.routes = self
            .windows
            .routes
            .iter()
            .copied()
            .filter(|route| {
                let slot = usize::from(route.row / PINS_PER_SLOT);
                let before = ports(&self.windows, route.group)
                    .get(slot)
                    .and_then(Option::as_ref);
                let after = ports(&next, route.group).get(slot).and_then(Option::as_ref);
                before.zip(after).is_some_and(|(old, new)| {
                    old.id == new.id && usize::from(route.row % PINS_PER_SLOT) < new.channels
                })
            })
            .collect();
        Ok(next)
    }

    pub fn accept_windows(&mut self, next: WindowsAudio) -> Result<(), String> {
        if self.switching {
            return Err(tr!(SESSION_ENDED).into());
        }
        if next != self.windows {
            self.apply_windows(&next)?;
            self.push_undo(self.canonical(self.profile.bytes()));
            self.windows = next;
            self.refresh_controls();
        }
        if self.has_windows() {
            self.show_pair(WINDOWS_TAB)?;
        } else {
            self.sync_tabs();
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn assign_windows(
        &mut self,
        group: u32,
        slot: usize,
        port: Option<Endpoint>,
    ) -> Result<(), String> {
        let mut inputs = self.windows.inputs.clone();
        let mut outputs = self.windows.outputs.clone();
        let mut exclusive_outputs = self.windows.exclusive_outputs;
        let slots = match group {
            WINDOWS_IN => &mut inputs,
            WINDOWS_OUT => &mut outputs,
            _ => return Err(tr!(SESSION_ENDED).into()),
        };
        let current = slots.get_mut(slot).ok_or(tr!(SESSION_ENDED))?;
        if group == WINDOWS_OUT
            && current.as_ref().map(|endpoint| &endpoint.id)
                != port.as_ref().map(|endpoint| &endpoint.id)
        {
            exclusive_outputs[slot] = false;
        }
        *current = port;
        self.accept_windows(self.plan_windows(inputs, outputs, exclusive_outputs)?)
    }

    pub(super) fn apply_windows(&mut self, next: &WindowsAudio) -> Result<(), String> {
        if self.windows != *next {
            if self.windows.inputs != next.inputs || self.windows.outputs != next.outputs {
                self.windows_names.invalidate();
            }
            if let Some(live) = self.live.as_mut().filter(|live| live.started) {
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
        for route in before
            .map(|route| Route {
                level: DISCONNECTED,
                ..route
            })
            .into_iter()
            .chain([after])
        {
            if windows_group(route.group) {
                if !self.has_pin(Pin(route.group, route.row))
                    || route.bank > 1
                    || route.column >= 64
                    || !(DISCONNECTED..=UNITY).contains(&route.level)
                {
                    return false;
                }
                next.routes
                    .retain(|existing| ends(*existing) != ends(route));
                if route.level >= 0 {
                    next.routes.push(route);
                }
            } else if profile
                .get_or_insert_with(|| self.profile.clone())
                .set(route)
                .is_err()
            {
                return false;
            }
        }
        next.routes
            .sort_unstable_by_key(|route| (route.group, route.bank, route.row, route.column));
        if next == self.windows
            && profile
                .as_ref()
                .is_none_or(|updated| updated.bytes() == self.profile.bytes())
        {
            return true;
        }
        let result = if let Some(profile) = &profile {
            self.apply_mix(profile, &self.extra.clone(), &next)
        } else {
            self.apply_windows(&next)
        };
        if let Err(error) = result {
            self.note = error;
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
