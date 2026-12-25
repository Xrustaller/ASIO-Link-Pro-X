use super::*;
use asio_link_host::{
    tr,
    wasapi::{self, Config, Endpoint, SLOTS},
};

fn slots(a: &App) -> Vec<(u32, usize, String)> {
    let mut rows = Vec::new();
    for (group, title) in [
        (WINDOWS_IN, tr!(WINDOWS_MIC)),
        (WINDOWS_OUT, tr!(WINDOWS_SPEAKER)),
    ] {
        if group == WINDOWS_OUT {
            rows.push((0, 0, String::new()));
        }
        for i in 0..SLOTS {
            let pin = Pin(group, 2 * i as u8);
            let name = a
                .windows_port(pin)
                .map_or(tr!(WINDOWS_FREE_SLOT), |p| p.name.as_str());
            rows.push((group, i, format!("{title} {}  ·  {name}", i + 1)));
        }
    }
    rows
}

fn label(p: &Endpoint) -> String {
    let width = if p.channels == 1 { "Mono" } else { "Stereo" };
    if p.rate == 0 {
        format!("{}  ·  {width}", p.name)
    } else {
        format!("{}  ·  {width}  ·  {} Hz", p.name, p.rate)
    }
}

fn candidates(cfg: &Config, input: bool, slot: usize, mut devices: Vec<Endpoint>) -> Vec<Endpoint> {
    let selected = if input { &cfg.inputs } else { &cfg.outputs };
    devices.retain(|d| {
        !selected
            .iter()
            .enumerate()
            .any(|(i, other)| i != slot && other.as_ref().is_some_and(|p| p.id == d.id))
    });
    devices.sort_by_cached_key(|d| d.name.to_lowercase());
    devices
}

pub(super) unsafe fn choose_device(win: HWND) -> Result<(), String> {
    let rows = app(|a| slots(a));
    let Some(index) = menu(win, rows.iter().map(|(_, _, s)| s.clone()).collect()) else {
        return Ok(());
    };
    let Some(&(group @ (WINDOWS_IN | WINDOWS_OUT), slot, _)) = rows.get(index) else {
        return Ok(());
    };
    let input = group == WINDOWS_IN;
    let original = app(|a| a.windows.clone());
    let (here, opposite) = if input {
        (&original.inputs, &original.outputs)
    } else {
        (&original.outputs, &original.inputs)
    };
    let previous = here[slot].as_ref();
    // List outside the model borrow. COM may pump window messages. A broken
    // audio service must not prevent removing an unavailable endpoint.
    let devices = match wasapi::list(input) {
        Ok(devices) => candidates(&original, input, slot, devices),
        Err(_) if previous.is_some() => vec![],
        Err(e) => return Err(e),
    };
    if devices.is_empty() && previous.is_none() {
        return Err(tr!(WINDOWS_NO_DEVICES).into());
    }
    let mut choices: Vec<_> = devices
        .iter()
        .map(|p| {
            let marker = if previous.is_some_and(|prev| prev.id == p.id) {
                "✓  "
            } else {
                ""
            };
            format!("{marker}{}", label(p))
        })
        .collect();
    let remove = previous.map(|_| {
        if !choices.is_empty() {
            choices.push(String::new());
        }
        choices.push(tr!(DISCONNECT).into());
        choices.len() - 1
    });
    let Some(selected) = menu(win, choices) else {
        return Ok(());
    };
    let next = if Some(selected) == remove {
        None
    } else {
        Some(devices.get(selected).ok_or(tr!(SESSION_ENDED))?.clone())
    };
    let replacing = previous.map(|p| &p.id) != next.as_ref().map(|p| &p.id);
    if replacing
        && original
            .routes
            .iter()
            .any(|r| r.group == group && usize::from(r.row / 2) == slot)
        && !confirm(win, tr!(WINDOWS_REPLACE))
    {
        return Ok(());
    }
    if replacing
        && next.is_some()
        && opposite.iter().any(Option::is_some)
        && !confirm(win, tr!(WINDOWS_FEEDBACK))
    {
        return Ok(());
    }
    app(|a| {
        if a.windows != original || a.switching {
            return Err(tr!(SESSION_ENDED).into());
        }
        a.assign_windows(group, slot, next)
    })
}

#[test]
fn menu_keeps_four_stable_slots_in_each_direction() {
    let port = |id: &str| Endpoint {
        id: id.into(),
        name: "USB".into(),
        channels: 2,
        rate: 48000,
    };
    let mut a = App::new();
    a.windows.inputs[2] = Some(port("C"));
    let rows = slots(&a);
    assert_eq!(rows.len(), 9);
    assert_eq!(rows[2].0, WINDOWS_IN);
    assert!(rows[2].2.contains("USB"));
    assert_eq!((rows[8].0, rows[8].1), (WINDOWS_OUT, 3));
    let list = vec![port("C"), port("D")];
    assert_eq!(candidates(&a.windows, true, 1, list.clone()), [port("D")]);
    assert_eq!(candidates(&a.windows, true, 2, list.clone()), list);
    assert_eq!(candidates(&a.windows, false, 0, list.clone()), list);
}
