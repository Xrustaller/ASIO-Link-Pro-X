use super::*;
use asio_link_host::wasapi::{self, Endpoint, PortStatus, SLOTS};

fn device(id: &str, channels: usize) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: format!("USB · {id}"),
        channels,
        rate: 48000,
    }
}

fn connect(a: &mut App, from: Pin, to: Pin) {
    a.begin(from, None, (1, 1));
    a.drop_at(Some(to));
}

#[test]
fn windows_tab_batches_device_changes_and_never_uses_an_oas_rack() {
    let mut a = App::new();
    a.prefs.network = false;
    let original = a.encode(false).unwrap();
    assert!(a.tabs().next().is_none());
    let new = |prefix| std::array::from_fn(|i| Some(device(&format!("{prefix}-{i}"), 2)));
    let all = a
        .plan_windows(new("mic"), new("sink"), [false; SLOTS])
        .unwrap();
    assert!(a.tabs().next().is_none() && !a.dirty());
    a.accept_windows(all.clone()).unwrap();
    assert_eq!(a.undo.len(), 1);
    assert_eq!(a.tabs().collect::<Vec<_>>(), [(WINDOWS_TAB, "WASAPI")]);
    assert_eq!((a.tab(), a.rack, a.preview), (WINDOWS_TAB, 4, None));
    assert_eq!(a.encode(false).unwrap(), original);
    a.undo();
    assert!(a.tabs().next().is_none() && !a.dirty());
    a.accept_windows(all).unwrap();
    connect(&mut a, Pin(WINDOWS_IN, 6), Pin(6, 14));
    connect(&mut a, Pin(7, 15), Pin(WINDOWS_OUT, 5));
    let before = a.windows.clone();
    let mut outputs = a.windows.outputs.clone();
    outputs[2] = Some(device("new sink", 1));
    let next = a
        .plan_windows(a.windows.inputs.clone(), outputs, [false; SLOTS])
        .unwrap();
    assert_eq!(next.routes, before.routes[..1]);
    a.accept_windows(next).unwrap();
    a.undo();
    assert_eq!(a.windows, before);
    a.accept_windows(Default::default()).unwrap();
    assert!(a.tabs().next().is_none());
    assert_eq!(a.tab(), 4);
    a.undo();
    assert_eq!(a.tab(), WINDOWS_TAB);
    assert_eq!(a.windows, before);
    assert_eq!(a.encode(false).unwrap(), original);
}

#[test]
fn windows_exclusive_edit_preserves_cables_and_requires_its_own_startup_binding() {
    let mut a = App::new();
    let mut flags = [false; SLOTS];
    flags[3] = true;
    let plan = |a: &App| a.plan_windows(a.windows.inputs.clone(), a.windows.outputs.clone(), flags);
    assert!(plan(&a).is_err());
    a.assign_windows(WINDOWS_OUT, 3, Some(device("VR", 2)))
        .unwrap();
    connect(&mut a, Pin(7, 31), Pin(WINDOWS_OUT, 7));
    let shared = a.windows.clone();
    let profile = a.encode(false).unwrap();
    a.prefs.auto = true;
    let driver = Some(windows::core::GUID::new().unwrap());
    let bindings = |cfg| {
        let bytes = a.prefs.session_bytes(driver, &profile, cfg).unwrap();
        crate::tool::Prefs::decode(&bytes).unwrap().windows
    };
    let exclusive = plan(&a).unwrap();
    assert!(bindings(&shared).matches(&shared));
    assert!(bindings(&exclusive).matches(&exclusive));
    assert!(!bindings(&shared).matches(&exclusive));
    assert!(!bindings(&exclusive).matches(&shared));
    a.accept_windows(exclusive.clone()).unwrap();
    assert_eq!(a.windows.routes, shared.routes);
    assert_eq!(a.encode(false).unwrap(), profile);
    a.assign_windows(WINDOWS_OUT, 3, Some(device("replacement", 2)))
        .unwrap();
    assert_eq!(a.windows.exclusive_outputs, [false; SLOTS]);
    a.undo();
    assert_eq!(a.windows, exclusive);
    a.undo();
    assert_eq!(a.windows, shared);
}

#[test]
fn windows_tab_hides_cables_without_moving_the_main_channels() {
    let mut a = App::new();
    a.prefs.looper = true;
    a.prefs.net2 = true;
    a.show_pair(6).unwrap();
    a.show_pair(8).unwrap();
    let bus = Pin(6, 2);
    connect(&mut a, Pin(4, 0), bus);
    let primary = a.encode(false).unwrap();
    a.assign_windows(WINDOWS_IN, 1, Some(device("mic", 1)))
        .unwrap();
    a.begin(bus, None, (0, 0));
    assert!(a.drag.take().unwrap().cable.is_none());
    connect(&mut a, Pin(WINDOWS_IN, 2), bus);
    let win = a.selected.unwrap();
    let depth = a.undo.len();
    let layout = Layout::for_client(1000, 628, 96);
    let host = layout.cell(bus, &a);
    for tab in [8, 6, 4, WINDOWS_TAB, 8, WINDOWS_TAB] {
        a.show_pair(tab).unwrap();
        assert_eq!(layout.cell(bus, &a), host);
        assert_eq!(a.tab(), tab);
        assert_eq!(a.encode(false).unwrap(), primary);
        assert_eq!(a.undo.len(), depth);
        assert_eq!(
            a.tab_routes().filter(|(id, _)| *id == WINDOWS_TAB).count(),
            1
        );
        assert_eq!(a.available_routes().any(|r| r == win), tab == WINDOWS_TAB);
        let controls = layout.controls(&a);
        let tabs: Vec<_> = controls
            .iter()
            .filter_map(|row| match row.1 {
                Action::Rack(id) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(tabs, TAB_IDS);
        assert!(controls
            .iter()
            .any(|c| c.1 == Action::Rack(WINDOWS_TAB) && c.2.ends_with("·   1")));
        assert_eq!(
            controls.iter().any(|c| matches!(c.1, Action::Net(_))),
            matches!(tab, 4 | 8)
        );
        a.begin(bus, None, (0, 0));
        let cable = a.drag.take().unwrap().cable;
        assert_eq!(cable == Some(win), tab == WINDOWS_TAB);
        assert_eq!(cable.is_some(), matches!(tab, 8 | WINDOWS_TAB));
    }
    a.prepare_main_pair();
    assert_eq!((a.rack, a.tab()), (4, WINDOWS_TAB));
    assert_eq!(a.encode(false).unwrap(), primary);
}

#[test]
fn windows_routing_keeps_slot_identity_and_the_feed_when_monitoring() {
    let mut a = App::new();
    let empty = a.encode(false).unwrap();
    for i in 0..SLOTS {
        a.assign_windows(WINDOWS_IN, i, Some(device(&format!("mic-{i}"), 1)))
            .unwrap();
        a.assign_windows(WINDOWS_OUT, i, Some(device(&format!("out-{i}"), 2)))
            .unwrap();
    }
    assert!(a.dirty() && a.routes.is_empty());
    assert!(a
        .assign_windows(WINDOWS_IN, 0, Some(device("mic-2", 1)))
        .is_err());
    assert!(a.assign_windows(WINDOWS_OUT, SLOTS, None).is_err());
    let mic = Pin(WINDOWS_IN, 6);
    let monitor = Pin(WINDOWS_OUT, 7);
    connect(&mut a, Pin(WINDOWS_IN, 7), Pin(6, 0));
    assert!(a.routes.is_empty());
    connect(&mut a, mic, Pin(6, 14));
    a.edit(120);
    connect(&mut a, mic, monitor);
    connect(&mut a, Pin(7, 15), Pin(WINDOWS_OUT, 6));
    let before = a.windows.clone();
    assert_eq!(a.routes.len(), 3);
    assert_eq!(a.routes[0].level, 120);
    assert_eq!(ends(a.routes[1]), [monitor, Pin(6, 14)]);
    assert_eq!(a.routes[1].level, 256);
    assert_eq!(ends(a.routes[2]), [Pin(WINDOWS_OUT, 6), Pin(7, 15)]);
    assert_eq!(a.encode(false).unwrap(), empty);
    a.assign_windows(WINDOWS_IN, 0, None).unwrap();
    assert!(a.windows_port(Pin(WINDOWS_IN, 0)).is_none());
    assert_eq!(a.windows_port(mic).unwrap().id, "mic-3");
    assert_eq!(a.routes.len(), 3);
    a.undo();
    a.assign_windows(WINDOWS_OUT, 3, Some(device("replacement", 2)))
        .unwrap();
    assert_eq!(a.routes.len(), 1);
    a.undo();
    assert_eq!(a.windows, before);
    let cable = a.routes[1];
    a.begin(monitor, Some(cable), (4, 4));
    a.drop_at(Some(Pin(DRIVER_OUT, 1)));
    assert_eq!(a.windows.routes.len(), 2);
    assert_eq!(a.profile.routes().next().unwrap().group, DRIVER_OUT);
    a.undo();
    assert_eq!(a.windows, before);
    assert_eq!(a.encode(false).unwrap(), empty);
    a.selected = Some(cable);
    a.edit(-1);
    assert_eq!(a.windows.routes.len(), 2);
    a.undo();
    assert_eq!(a.windows, before);
}

#[test]
fn windows_failed_save_as_releases_the_new_name_and_preserves_the_original() {
    let path = std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
    let mut a = App::new();
    a.windows.inputs[0] = Some(device("invalid\0id", 1));
    assert!(a.save_copy(&path).is_err());
    assert!(!path.exists());
    assert!(a.path.is_none() && a.dirty());
    a.windows.inputs[0] = None;
    a.save_copy(&path).unwrap();
    assert!(a.save_copy(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), a.encode(false).unwrap());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn windows_bindings_are_local_revision_checked_and_do_not_change_oas_or_alp() {
    use std::fs;
    for ext in ["oas", "alp"] {
        let path =
            std::env::temp_dir().join(format!("{:?}.{ext}", windows::core::GUID::new().unwrap()));
        let copy = path.with_extension(format!("copy.{ext}"));
        let mut a = App::new();
        a.driver = Some(windows::core::GUID::new().unwrap());
        a.save_copy(&path).unwrap();
        let original = fs::read(&path).unwrap();
        let mut b = App::new();
        b.load(&path).unwrap();
        a.assign_windows(WINDOWS_IN, 3, Some(device("микрофон", 1)))
            .unwrap();
        a.assign_windows(WINDOWS_OUT, 2, Some(device("наушники", 2)))
            .unwrap();
        connect(&mut a, Pin(WINDOWS_IN, 6), Pin(6, 0));
        connect(&mut a, Pin(7, 0), Pin(WINDOWS_OUT, 4));
        a.save_current().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!a.dirty());
        b.assign_windows(WINDOWS_IN, 0, Some(device("mic", 1)))
            .unwrap();
        assert!(b.save_current().is_err());
        b.load(&path).unwrap();
        assert_eq!(a.windows, b.windows);
        assert_eq!(a.routes, b.routes);
        assert!(!b.dirty());
        let mut exclusive = a.windows.clone();
        exclusive.exclusive_outputs[2] = true;
        a.accept_windows(exclusive).unwrap();
        assert!(a.dirty());
        a.save_current().unwrap();
        assert!(!a.dirty());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(b.save_current().is_err());
        b.load(&path).unwrap();
        assert_eq!(a.windows, b.windows);
        fs::copy(&path, &copy).unwrap();
        b.load(&copy).unwrap();
        assert!(b.routes.is_empty() && b.windows == wasapi::Config::default());
        fs::remove_file(&copy).unwrap();
        a.save_copy(&copy).unwrap();
        b.load(&copy).unwrap();
        assert_eq!(a.windows, b.windows);
        b.parameter(2, Some(0), 5.);
        b.save_current().unwrap();
        a.load(&copy).unwrap();
        assert_eq!(a.windows, b.windows);
        fs::write(&copy, &original).unwrap();
        b.load(&copy).unwrap();
        assert!(b.routes.is_empty());
        for p in [&copy, &path] {
            crate::windows_store::save(p, &original, &Default::default()).unwrap();
            fs::remove_file(p).unwrap();
        }
    }
}

#[test]
#[ignore = "read-only Windows endpoint inventory, no activation or recording"]
fn windows_inventory() {
    for input in [true, false] {
        let ports = wasapi::list(input).unwrap();
        let mut ids = std::collections::BTreeSet::new();
        for p in &ports {
            assert!(ids.insert(&p.id) && !p.id.is_empty());
            assert!((1..=2).contains(&p.channels) && !p.name.is_empty());
        }
        println!(
            "{}: {} endpoints, {} mono, {} stereo",
            if input { "capture" } else { "render" },
            ports.len(),
            ports.iter().filter(|p| p.channels == 1).count(),
            ports.iter().filter(|p| p.channels == 2).count()
        );
    }
}

#[test]
#[ignore = "render four synthetic input and output slots without opening devices"]
fn windows_preview() {
    let Some(path) = std::env::var_os("ASIO_PREVIEW") else {
        return;
    };
    let mut a = App::new();
    // Keep the simulated session independent of the local driver catalog.
    let id = windows::core::GUID::from_u128(1);
    a.drivers = vec![asio_link_host::catalog::Entry {
        id,
        name: "USB ASIO Interface".into(),
    }];
    a.driver = Some(id);
    for (i, (mic, output)) in [
        ("USB Microphone", "Headphones"),
        ("Wireless Headset", "HDMI Monitor"),
        ("Line In", "Studio USB"),
        ("Streaming Mic", "Speakers"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = device(mic, if i == 2 { 2 } else { 1 });
        input.name = mic.into();
        let mut sink = device(output, 2);
        sink.name = output.into();
        a.assign_windows(WINDOWS_IN, i, Some(input)).unwrap();
        a.assign_windows(WINDOWS_OUT, i, Some(sink)).unwrap();
        connect(&mut a, Pin(WINDOWS_IN, i as u8 * 2), Pin(6, i as u8 * 8));
        connect(&mut a, Pin(7, i as u8 * 8), Pin(WINDOWS_OUT, i as u8 * 2));
        connect(
            &mut a,
            Pin(7, i as u8 * 8 + 1),
            Pin(WINDOWS_OUT, i as u8 * 2 + 1),
        );
    }
    let mut live = live::Live::simulated(a.profile.clone());
    for i in 0..SLOTS {
        let mut status = PortStatus {
            online: true,
            channels: 2,
            rate: 48000,
            latency_ms: 33,
            drops: 0,
            peaks: [0.24 + 0.12 * i as f32, 0.18 + 0.14 * i as f32],
        };
        live.windows_status.outputs[i] = status;
        status.channels = a.windows.inputs[i].as_ref().unwrap().channels;
        live.windows_status.inputs[i] = status;
    }
    a.live = Some(live);
    a.selected = None;
    a.prefs.network = true;
    a.prefs.looper = true;
    a.prefs.net2 = true;
    a.show_pair(WINDOWS_TAB).unwrap();
    STATE.with(|s| *s.borrow_mut() = Some(a));
    unsafe {
        let win = create_window().unwrap();
        let path = PathBuf::from(path);
        localized_preview(win, path.clone());
        app(|a| a.show_pair(4).unwrap());
        preview(win, path.with_file_name("hidden.bmp"));
        DestroyWindow(win).unwrap();
    }
    STATE.with(|s| *s.borrow_mut() = None);
}
