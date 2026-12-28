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

fn connect(mixer: &mut App, from: Pin, to: Pin) {
    mixer.begin(from, None, (1, 1));
    mixer.drop_at(Some(to));
}

#[test]
fn windows_tab_batches_device_changes_and_never_uses_an_oas_rack() {
    let mut mixer = App::new();
    mixer.prefs.network = false;
    let original = mixer.encode(false).unwrap();
    assert!(mixer.tabs().next().is_none());
    let new = |prefix| std::array::from_fn(|slot| Some(device(&format!("{prefix}-{slot}"), 2)));
    let all = mixer
        .plan_windows(new("mic"), new("sink"), [false; SLOTS])
        .unwrap();
    assert!(mixer.tabs().next().is_none() && !mixer.dirty());
    mixer.accept_windows(all.clone()).unwrap();
    assert_eq!(mixer.undo.len(), 1);
    assert_eq!(mixer.tabs().collect::<Vec<_>>(), [(WINDOWS_TAB, "WASAPI")]);
    assert_eq!(
        (mixer.tab(), mixer.rack, mixer.preview),
        (WINDOWS_TAB, 4, None)
    );
    assert_eq!(mixer.encode(false).unwrap(), original);
    mixer.undo();
    assert!(mixer.tabs().next().is_none() && !mixer.dirty());
    mixer.accept_windows(all).unwrap();
    connect(&mut mixer, Pin(WINDOWS_IN, 6), Pin(HOST_IN, 14));
    connect(&mut mixer, Pin(HOST_OUT, 15), Pin(WINDOWS_OUT, 5));
    let before = mixer.windows.clone();
    let mut outputs = mixer.windows.outputs.clone();
    outputs[2] = Some(device("new sink", 1));
    let next = mixer
        .plan_windows(mixer.windows.inputs.clone(), outputs, [false; SLOTS])
        .unwrap();
    assert_eq!(next.routes, before.routes[..1]);
    mixer.accept_windows(next).unwrap();
    mixer.undo();
    assert_eq!(mixer.windows, before);
    mixer.accept_windows(Default::default()).unwrap();
    assert!(mixer.tabs().next().is_none());
    assert_eq!(mixer.tab(), 4);
    mixer.undo();
    assert_eq!(mixer.tab(), WINDOWS_TAB);
    assert_eq!(mixer.windows, before);
    assert_eq!(mixer.encode(false).unwrap(), original);
}

#[test]
fn windows_exclusive_edit_preserves_cables_and_requires_its_own_startup_binding() {
    let mut mixer = App::new();
    let mut flags = [false; SLOTS];
    flags[3] = true;
    let plan = |mixer: &App| {
        mixer.plan_windows(
            mixer.windows.inputs.clone(),
            mixer.windows.outputs.clone(),
            flags,
        )
    };
    assert!(plan(&mixer).is_err());
    mixer
        .assign_windows(WINDOWS_OUT, 3, Some(device("VR", 2)))
        .unwrap();
    connect(&mut mixer, Pin(HOST_OUT, 31), Pin(WINDOWS_OUT, 7));
    let shared = mixer.windows.clone();
    let profile = mixer.encode(false).unwrap();
    mixer.prefs.auto = true;
    let driver = Some(windows::core::GUID::new().unwrap());
    let bindings = |config| {
        let bytes = mixer.prefs.session_bytes(driver, &profile, config).unwrap();
        crate::tool::Prefs::decode(&bytes).unwrap().windows
    };
    let exclusive = plan(&mixer).unwrap();
    assert!(bindings(&shared).matches(&shared));
    assert!(bindings(&exclusive).matches(&exclusive));
    assert!(!bindings(&shared).matches(&exclusive));
    assert!(!bindings(&exclusive).matches(&shared));
    mixer.accept_windows(exclusive.clone()).unwrap();
    assert_eq!(mixer.windows.routes, shared.routes);
    assert_eq!(mixer.encode(false).unwrap(), profile);
    mixer
        .assign_windows(WINDOWS_OUT, 3, Some(device("replacement", 2)))
        .unwrap();
    assert_eq!(mixer.windows.exclusive_outputs, [false; SLOTS]);
    mixer.undo();
    assert_eq!(mixer.windows, exclusive);
    mixer.undo();
    assert_eq!(mixer.windows, shared);
}

#[test]
fn windows_tab_hides_cables_without_moving_the_main_channels() {
    let mut mixer = App::new();
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    mixer.show_pair(LOOPER_TAB).unwrap();
    mixer.show_pair(NETWORK2_TAB).unwrap();
    let bus = Pin(HOST_IN, 2);
    connect(&mut mixer, Pin(AUX_IN, 0), bus);
    let primary = mixer.encode(false).unwrap();
    mixer
        .assign_windows(WINDOWS_IN, 1, Some(device("mic", 1)))
        .unwrap();
    mixer.begin(bus, None, (0, 0));
    assert!(mixer.drag.take().unwrap().cable.is_none());
    connect(&mut mixer, Pin(WINDOWS_IN, 2), bus);
    let window = mixer.selected.unwrap();
    let depth = mixer.undo.len();
    let layout = Layout::for_client(1000, 628, 96);
    let host = layout.cell(bus, &mixer);
    for tab in [8, 6, 4, WINDOWS_TAB, 8, WINDOWS_TAB] {
        mixer.show_pair(tab).unwrap();
        assert_eq!(layout.cell(bus, &mixer), host);
        assert_eq!(mixer.tab(), tab);
        assert_eq!(mixer.encode(false).unwrap(), primary);
        assert_eq!(mixer.undo.len(), depth);
        assert_eq!(
            mixer
                .tab_routes()
                .filter(|(id, _)| *id == WINDOWS_TAB)
                .count(),
            1
        );
        assert_eq!(
            mixer.available_routes().any(|route| route == window),
            tab == WINDOWS_TAB
        );
        let controls = layout.controls(&mixer);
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
            .any(|control| control.1 == Action::Rack(WINDOWS_TAB) && control.2.ends_with("·   1")));
        assert_eq!(
            controls
                .iter()
                .any(|control| matches!(control.1, Action::Net(_))),
            matches!(tab, 4 | 8)
        );
        mixer.begin(bus, None, (0, 0));
        let cable = mixer.drag.take().unwrap().cable;
        assert_eq!(cable == Some(window), tab == WINDOWS_TAB);
        assert_eq!(cable.is_some(), matches!(tab, 8 | WINDOWS_TAB));
    }
    mixer.prepare_main_pair();
    assert_eq!((mixer.rack, mixer.tab()), (4, WINDOWS_TAB));
    assert_eq!(mixer.encode(false).unwrap(), primary);
}

#[test]
fn windows_routing_keeps_slot_identity_and_the_feed_when_monitoring() {
    let mut mixer = App::new();
    let empty = mixer.encode(false).unwrap();
    for slot in 0..SLOTS {
        mixer
            .assign_windows(WINDOWS_IN, slot, Some(device(&format!("mic-{slot}"), 1)))
            .unwrap();
        mixer
            .assign_windows(WINDOWS_OUT, slot, Some(device(&format!("out-{slot}"), 2)))
            .unwrap();
    }
    assert!(mixer.dirty() && mixer.routes.is_empty());
    assert!(mixer
        .assign_windows(WINDOWS_IN, 0, Some(device("mic-2", 1)))
        .is_err());
    assert!(mixer.assign_windows(WINDOWS_OUT, SLOTS, None).is_err());
    let microphone = Pin(WINDOWS_IN, 6);
    let monitor = Pin(WINDOWS_OUT, 7);
    connect(&mut mixer, Pin(WINDOWS_IN, 7), Pin(HOST_IN, 0));
    assert!(mixer.routes.is_empty());
    connect(&mut mixer, microphone, Pin(HOST_IN, 14));
    mixer.edit(120);
    connect(&mut mixer, microphone, monitor);
    connect(&mut mixer, Pin(HOST_OUT, 15), Pin(WINDOWS_OUT, 6));
    let before = mixer.windows.clone();
    assert_eq!(mixer.routes.len(), 3);
    assert_eq!(mixer.routes[0].level, 120);
    assert_eq!(ends(mixer.routes[1]), [monitor, Pin(HOST_IN, 14)]);
    assert_eq!(mixer.routes[1].level, 256);
    assert_eq!(
        ends(mixer.routes[2]),
        [Pin(WINDOWS_OUT, 6), Pin(HOST_OUT, 15)]
    );
    assert_eq!(mixer.encode(false).unwrap(), empty);
    mixer.assign_windows(WINDOWS_IN, 0, None).unwrap();
    assert!(mixer.windows_port(Pin(WINDOWS_IN, 0)).is_none());
    assert_eq!(mixer.windows_port(microphone).unwrap().id, "mic-3");
    assert_eq!(mixer.routes.len(), 3);
    mixer.undo();
    mixer
        .assign_windows(WINDOWS_OUT, 3, Some(device("replacement", 2)))
        .unwrap();
    assert_eq!(mixer.routes.len(), 1);
    mixer.undo();
    assert_eq!(mixer.windows, before);
    let cable = mixer.routes[1];
    mixer.begin(monitor, Some(cable), (4, 4));
    mixer.drop_at(Some(Pin(DRIVER_OUT, 1)));
    assert_eq!(mixer.windows.routes.len(), 2);
    assert_eq!(mixer.profile.routes().next().unwrap().group, DRIVER_OUT);
    mixer.undo();
    assert_eq!(mixer.windows, before);
    assert_eq!(mixer.encode(false).unwrap(), empty);
    mixer.selected = Some(cable);
    mixer.edit(-1);
    assert_eq!(mixer.windows.routes.len(), 2);
    mixer.undo();
    assert_eq!(mixer.windows, before);
}

#[test]
fn windows_failed_save_as_releases_the_new_name_and_preserves_the_original() {
    let path = std::env::temp_dir().join(format!("{:?}.oas", windows::core::GUID::new().unwrap()));
    let mut mixer = App::new();
    mixer.windows.inputs[0] = Some(device("invalid\0id", 1));
    assert!(mixer.save_copy(&path).is_err());
    assert!(!path.exists());
    assert!(mixer.path.is_none() && mixer.dirty());
    mixer.windows.inputs[0] = None;
    mixer.save_copy(&path).unwrap();
    assert!(mixer.save_copy(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), mixer.encode(false).unwrap());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn windows_bindings_are_local_revision_checked_and_do_not_change_oas_or_alp() {
    use std::fs;
    for ext in ["oas", "alp"] {
        let path =
            std::env::temp_dir().join(format!("{:?}.{ext}", windows::core::GUID::new().unwrap()));
        let copy = path.with_extension(format!("copy.{ext}"));
        let mut editor = App::new();
        editor.driver = Some(windows::core::GUID::new().unwrap());
        editor.save_copy(&path).unwrap();
        let original = fs::read(&path).unwrap();
        let mut other_editor = App::new();
        other_editor.load(&path).unwrap();
        editor
            .assign_windows(WINDOWS_IN, 3, Some(device("микрофон", 1)))
            .unwrap();
        editor
            .assign_windows(WINDOWS_OUT, 2, Some(device("наушники", 2)))
            .unwrap();
        connect(&mut editor, Pin(WINDOWS_IN, 6), Pin(HOST_IN, 0));
        connect(&mut editor, Pin(HOST_OUT, 0), Pin(WINDOWS_OUT, 4));
        editor.save_current().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!editor.dirty());
        other_editor
            .assign_windows(WINDOWS_IN, 0, Some(device("mic", 1)))
            .unwrap();
        assert!(other_editor.save_current().is_err());
        other_editor.load(&path).unwrap();
        assert_eq!(editor.windows, other_editor.windows);
        assert_eq!(editor.routes, other_editor.routes);
        assert!(!other_editor.dirty());
        let mut exclusive = editor.windows.clone();
        exclusive.exclusive_outputs[2] = true;
        editor.accept_windows(exclusive).unwrap();
        assert!(editor.dirty());
        editor.save_current().unwrap();
        assert!(!editor.dirty());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(other_editor.save_current().is_err());
        other_editor.load(&path).unwrap();
        assert_eq!(editor.windows, other_editor.windows);
        fs::copy(&path, &copy).unwrap();
        other_editor.load(&copy).unwrap();
        assert!(
            other_editor.routes.is_empty() && other_editor.windows == wasapi::Config::default()
        );
        fs::remove_file(&copy).unwrap();
        editor.save_copy(&copy).unwrap();
        other_editor.load(&copy).unwrap();
        assert_eq!(editor.windows, other_editor.windows);
        other_editor.parameter(SPEAKERS_IN, Some(0), 5.);
        other_editor.save_current().unwrap();
        editor.load(&copy).unwrap();
        assert_eq!(editor.windows, other_editor.windows);
        fs::write(&copy, &original).unwrap();
        other_editor.load(&copy).unwrap();
        assert!(other_editor.routes.is_empty());
        for profile_path in [&copy, &path] {
            crate::windows_store::save(profile_path, &original, &Default::default()).unwrap();
            fs::remove_file(profile_path).unwrap();
        }
    }
}

#[test]
#[ignore = "read-only Windows endpoint inventory, no activation or recording"]
fn windows_inventory() {
    for input in [true, false] {
        let ports = wasapi::list(input).unwrap();
        let mut ids = std::collections::BTreeSet::new();
        for endpoint in &ports {
            assert!(ids.insert(&endpoint.id) && !endpoint.id.is_empty());
            assert!((1..=2).contains(&endpoint.channels) && !endpoint.name.is_empty());
        }
        println!(
            "{}: {} endpoints, {} mono, {} stereo",
            if input { "capture" } else { "render" },
            ports.len(),
            ports
                .iter()
                .filter(|endpoint| endpoint.channels == 1)
                .count(),
            ports
                .iter()
                .filter(|endpoint| endpoint.channels == 2)
                .count()
        );
    }
}

#[test]
#[ignore = "render four synthetic input and output slots without opening devices"]
fn windows_preview() {
    let Some(path) = std::env::var_os("ASIO_PREVIEW") else {
        return;
    };
    let mut mixer = App::new();
    // Keep the simulated session independent of the local driver catalog.
    let id = windows::core::GUID::from_u128(1);
    mixer.drivers = vec![asio_link_host::catalog::Entry {
        id,
        name: "USB ASIO Interface".into(),
    }];
    mixer.driver = Some(id);
    for (slot, (microphone, output)) in [
        ("USB Microphone", "Headphones"),
        ("Wireless Headset", "HDMI Monitor"),
        ("Line In", "Studio USB"),
        ("Streaming Mic", "Speakers"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut input = device(microphone, if slot == 2 { 2 } else { 1 });
        input.name = microphone.into();
        let mut sink = device(output, 2);
        sink.name = output.into();
        mixer.assign_windows(WINDOWS_IN, slot, Some(input)).unwrap();
        mixer.assign_windows(WINDOWS_OUT, slot, Some(sink)).unwrap();
        // Each device has two pins. Space its preview routes eight HOST channels apart.
        connect(
            &mut mixer,
            Pin(WINDOWS_IN, slot as u8 * 2),
            Pin(HOST_IN, slot as u8 * 8),
        );
        connect(
            &mut mixer,
            Pin(HOST_OUT, slot as u8 * 8),
            Pin(WINDOWS_OUT, slot as u8 * 2),
        );
        connect(
            &mut mixer,
            Pin(HOST_OUT, slot as u8 * 8 + 1),
            Pin(WINDOWS_OUT, slot as u8 * 2 + 1),
        );
    }
    let mut live = live::Live::simulated(mixer.profile.clone());
    for slot in 0..SLOTS {
        let mut status = PortStatus {
            online: true,
            channels: 2,
            rate: 48000,
            latency_ms: 33,
            peaks: [0.24 + 0.12 * slot as f32, 0.18 + 0.14 * slot as f32],
            ..Default::default()
        };
        live.windows_status.outputs[slot] = status;
        status.channels = mixer.windows.inputs[slot].as_ref().unwrap().channels;
        live.windows_status.inputs[slot] = status;
    }
    mixer.live = Some(live);
    mixer.selected = None;
    mixer.prefs.network = true;
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    mixer.show_pair(WINDOWS_TAB).unwrap();
    STATE.with(|state| *state.borrow_mut() = Some(mixer));
    unsafe {
        let window = create_window().unwrap();
        let path = PathBuf::from(path);
        localized_preview(window, path.clone());
        app(|mixer| mixer.show_pair(NETWORK_TAB).unwrap());
        preview(window, path.with_file_name("hidden.bmp"));
        DestroyWindow(window).unwrap();
    }
    STATE.with(|state| *state.borrow_mut() = None);
}
