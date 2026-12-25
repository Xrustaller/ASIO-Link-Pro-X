//! Edit all eight bindings as one pending change. Listing endpoints reads
//! their properties only. A live graph is touched only after confirmation.
mod dialog;

use super::*;
use asio_link_host::{
    local_format, tr,
    wasapi::{self, Config, Endpoint, SLOTS},
};

pub(crate) use dialog::choose_devices;
type Slots = [Option<Endpoint>; SLOTS];

struct Choice {
    port: Endpoint,
    label: String,
    // A disconnected device can be kept in its current slot or removed.
    offline_slot: Option<usize>,
}

#[derive(Default)]
struct List {
    slots: Slots,
    choices: Vec<Choice>,
    notice: Option<&'static str>,
}

impl List {
    fn refresh(&mut self, result: Result<Vec<Endpoint>, String>) {
        self.notice = match &result {
            Err(_) => Some(tr!(WASAPI_ERROR)),
            Ok(devices) if devices.is_empty() => Some(tr!(WINDOWS_NO_DEVICES)),
            Ok(_) => None,
        };
        let mut devices = result.unwrap_or_default();
        let mut ids = std::collections::BTreeSet::new();
        devices.retain(|d| ids.insert(d.id.clone()));
        devices.sort_by_cached_key(|d| (d.name.to_lowercase(), d.id.clone()));
        // A hardware width change affects which lanes may keep their
        // routes. An unknown format (rate 0) is only a stereo fallback.
        for selected in self.slots.iter_mut().flatten() {
            if let Some(current) = devices.iter().find(|p| p.id == selected.id) {
                if current.rate != 0 && current.channels != selected.channels {
                    selected.clone_from(current);
                }
            }
        }
        self.choices.clear();
        for group in devices.chunk_by(|a, b| a.name == b.name) {
            for (i, port) in group.iter().enumerate() {
                let mut label = if group.len() > 1 {
                    format!("#{}  {}", i + 1, port.name)
                } else {
                    port.name.clone()
                };
                let width = if port.channels == 1 {
                    tr!(WINDOWS_MONO)
                } else {
                    tr!(WINDOWS_STEREO)
                };
                label.push_str(&format!("  ·  {width}"));
                if port.rate != 0 {
                    label.push_str("  ·  ");
                    label.push_str(&local_format!(FMT_WINDOWS_RATE, port.rate));
                }
                self.choices.push(Choice {
                    port: port.clone(),
                    label,
                    offline_slot: None,
                });
            }
        }
        for (i, slot) in self.slots.iter().enumerate() {
            let Some(port) = slot else { continue };
            if !ids.contains(&port.id) {
                self.choices.push(Choice {
                    port: port.clone(),
                    label: format!("{}  ·  {}", tr!(WINDOWS_UNAVAILABLE), port.name),
                    offline_slot: Some(i),
                });
            }
        }
    }

    fn options(&self, slot: usize) -> impl Iterator<Item = &Choice> {
        self.choices.iter().filter(move |entry| {
            entry.offline_slot.is_none_or(|i| i == slot)
                && !self.slots.iter().enumerate().any(|(i, other)| {
                    i != slot && other.as_ref().is_some_and(|p| p.id == entry.port.id)
                })
        })
    }

    fn select(&mut self, slot: usize, index: usize) -> Result<(), String> {
        let selected = match index {
            0 => None,
            n => Some(
                self.options(slot)
                    .nth(n - 1)
                    .ok_or(tr!(WINDOWS_UNAVAILABLE))?
                    .port
                    .clone(),
            ),
        };
        if self.slots[slot].as_ref().map(|p| &p.id) != selected.as_ref().map(|p| &p.id) {
            self.slots[slot] = selected;
        }
        Ok(())
    }
}

struct Draft {
    original: Config,
    path: Option<PathBuf>,
    lists: [List; 2],
}

impl Draft {
    fn new(a: &App) -> Self {
        Self {
            original: a.windows.clone(),
            path: a.path.clone(),
            lists: [&a.windows.inputs, &a.windows.outputs].map(|slots| List {
                slots: slots.clone(),
                ..Default::default()
            }),
        }
    }

    fn check(&self, a: &App) -> Result<(), String> {
        if a.switching || self.original != a.windows || self.path != a.path {
            return Err(tr!(SESSION_ENDED).into());
        }
        Ok(())
    }

    fn plan(&self, a: &App) -> Result<Config, String> {
        self.check(a)?;
        a.plan_windows(self.lists[0].slots.clone(), self.lists[1].slots.clone())
    }

    fn warning(&self, next: &Config) -> Option<String> {
        let mut warnings = Vec::new();
        if next.routes.len() < self.original.routes.len() {
            warnings.push(tr!(WINDOWS_REPLACE));
        }
        let changed = |old: &Slots, new: &Slots| {
            old.iter().zip(new).any(|(a, b)| {
                b.as_ref()
                    .is_some_and(|p| a.as_ref().is_none_or(|old| old.id != p.id))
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
