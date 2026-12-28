//! Edit all eight bindings as one pending change. Listing endpoints reads
//! their properties only. A live graph is touched only after confirmation.
mod dialog;

use super::*;
use asio_link_host::{
    local_format, tr,
    wasapi::{self, Config, Endpoint, SLOTS},
};

pub(crate) use dialog::choose_devices;
// Keep direction order in sync with Config, the selector IDs and enumeration.
const CAPTURE: usize = 0;
const PLAYBACK: usize = 1;
type Slots = [Option<Endpoint>; SLOTS];

struct DeviceChoice {
    port: Endpoint,
    label: String,
    // A disconnected device can be kept in its current slot or removed.
    offline_slot: Option<usize>,
}

#[derive(Default)]
struct DeviceList {
    slots: Slots,
    choices: Vec<DeviceChoice>,
    notice: Option<&'static str>,
}

impl DeviceList {
    fn refresh(&mut self, result: Result<Vec<Endpoint>, String>) {
        self.notice = match &result {
            Err(_) => Some(tr!(WASAPI_ERROR)),
            Ok(devices) if devices.is_empty() => Some(tr!(WINDOWS_NO_DEVICES)),
            Ok(_) => None,
        };
        let mut devices = result.unwrap_or_default();
        let mut ids = std::collections::BTreeSet::new();
        devices.retain(|device| ids.insert(device.id.clone()));
        // Keep exact duplicates together for numbering even when case variants share a sort key.
        devices.sort_by_cached_key(|device| {
            (
                device.name.to_lowercase(),
                device.name.clone(),
                device.id.clone(),
            )
        });
        // A hardware width change affects which lanes may keep their
        // routes. An unknown format (rate 0) is only a stereo fallback.
        for selected in self.slots.iter_mut().flatten() {
            if let Some(current) = devices.iter().find(|port| port.id == selected.id) {
                if current.rate != 0 && current.channels != selected.channels {
                    selected.clone_from(current);
                }
            }
        }
        self.choices.clear();
        for group in devices.chunk_by(|first, second| first.name == second.name) {
            for (i, port) in group.iter().enumerate() {
                let mut label = if group.len() > 1 {
                    format!("#{}  {}", i + 1, port.name)
                } else {
                    port.name.clone()
                };
                // When the format is unknown, two channels is only a routing fallback.
                if port.rate != 0 {
                    let width = if port.channels == 1 {
                        tr!(WINDOWS_MONO)
                    } else {
                        tr!(WINDOWS_STEREO)
                    };
                    label.push_str(&format!("  ·  {width}  ·  "));
                    label.push_str(&local_format!(FMT_WINDOWS_RATE, port.rate));
                }
                self.choices.push(DeviceChoice {
                    port: port.clone(),
                    label,
                    offline_slot: None,
                });
            }
        }
        for (i, slot) in self.slots.iter().enumerate() {
            let Some(port) = slot else { continue };
            if !ids.contains(&port.id) {
                self.choices.push(DeviceChoice {
                    port: port.clone(),
                    label: format!("{}  ·  {}", tr!(WINDOWS_UNAVAILABLE), port.name),
                    offline_slot: Some(i),
                });
            }
        }
    }

    fn options(&self, slot: usize) -> impl Iterator<Item = &DeviceChoice> {
        self.choices.iter().filter(move |entry| {
            entry.offline_slot.is_none_or(|i| i == slot)
                && !self.slots.iter().enumerate().any(|(i, other)| {
                    i != slot && other.as_ref().is_some_and(|port| port.id == entry.port.id)
                })
        })
    }

    fn select(&mut self, slot: usize, index: usize) -> Result<bool, String> {
        // The first menu item clears the slot. The remaining items follow options().
        let selected = match index {
            0 => None,
            choice => Some(
                self.options(slot)
                    .nth(choice - 1)
                    .ok_or(tr!(WINDOWS_UNAVAILABLE))?
                    .port
                    .clone(),
            ),
        };
        let changed = self.slots[slot].as_ref().map(|port| &port.id)
            != selected.as_ref().map(|port| &port.id);
        if changed {
            self.slots[slot] = selected;
        }
        Ok(changed)
    }
}

struct DeviceDraft {
    original: Config,
    path: Option<PathBuf>,
    lists: [DeviceList; 2],
    exclusive_outputs: [bool; SLOTS],
}

impl DeviceDraft {
    fn new(model: &App) -> Self {
        Self {
            original: model.windows.clone(),
            path: model.path.clone(),
            lists: [&model.windows.inputs, &model.windows.outputs].map(|slots| DeviceList {
                slots: slots.clone(),
                ..Default::default()
            }),
            exclusive_outputs: model.windows.exclusive_outputs,
        }
    }

    fn select(&mut self, direction: usize, slot: usize, index: usize) -> Result<(), String> {
        if self.lists[direction].select(slot, index)? && direction == PLAYBACK {
            // Return to the saved mode if the user reselects an original device
            // before applying. Never transfer its permission to a different ID.
            self.exclusive_outputs[slot] =
                self.lists[PLAYBACK].slots[slot]
                    .as_ref()
                    .is_some_and(|port| {
                        self.original
                            .outputs
                            .iter()
                            .zip(self.original.exclusive_outputs)
                            .any(|(old, exclusive)| {
                                exclusive && old.as_ref().is_some_and(|e| e.id == port.id)
                            })
                    });
        }
        Ok(())
    }

    fn check(&self, model: &App) -> Result<(), String> {
        if model.switching || self.original != model.windows || self.path != model.path {
            return Err(tr!(SESSION_ENDED).into());
        }
        Ok(())
    }

    fn plan(&self, model: &App) -> Result<Config, String> {
        self.check(model)?;
        model.plan_windows(
            self.lists[CAPTURE].slots.clone(),
            self.lists[PLAYBACK].slots.clone(),
            self.exclusive_outputs,
        )
    }

    fn warning(&self, next: &Config) -> Option<String> {
        let mut warnings = Vec::new();
        if next
            .exclusive_outputs
            .iter()
            .enumerate()
            .any(|(i, &enabled)| {
                enabled
                    && (!self.original.exclusive_outputs[i]
                        || self.original.outputs[i].as_ref().map(|port| &port.id)
                            != next.outputs[i].as_ref().map(|port| &port.id))
            })
        {
            warnings.push(tr!(WINDOWS_EXCLUSIVE_CONFIRM));
        }
        if next.routes.len() < self.original.routes.len() {
            warnings.push(tr!(WINDOWS_REPLACE));
        }
        let changed = |old: &Slots, new: &Slots| {
            old.iter().zip(new).any(|(before, after)| {
                after
                    .as_ref()
                    .is_some_and(|port| before.as_ref().is_none_or(|old| old.id != port.id))
            })
        };
        if next.inputs.iter().any(Option::is_some)
            && next.outputs.iter().any(Option::is_some)
            && (changed(&self.original.inputs, &next.inputs)
                || changed(&self.original.outputs, &next.outputs))
        {
            warnings.push(tr!(WINDOWS_FEEDBACK));
        }
        (!warnings.is_empty()).then(|| {
            warnings.push(tr!(WINDOWS_CONFIRM));
            warnings.join("\n\n")
        })
    }
}

#[cfg(test)]
mod tests;
