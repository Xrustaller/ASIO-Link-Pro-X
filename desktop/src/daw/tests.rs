//! Saved session and driver selection regressions.
use super::*;

use setup::apply_choice;

fn test_session() -> (App, PathBuf) {
    let dir = std::env::temp_dir().join(format!("asio-host-{:?}", GUID::new().unwrap()));
    fs::create_dir(&dir).unwrap();
    let pid = std::process::id();
    let owner = unsafe {
        OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap().0)
    };
    let mut a = App::new();
    a.source = None;
    a.daw = Some(Session {
        pid,
        owner,
        exe: std::env::current_exe().unwrap(),
        dir: dir.clone(),
        released: None,
        resume: false,
        pending: None,
    });
    (a, dir)
}

#[test]
fn only_wait_for_a_missing_driver_with_a_valid_saved_session() {
    let (mut a, dir) = test_session();
    let id = GUID::new().unwrap();
    let other = GUID::new().unwrap();
    let path = a.daw.as_ref().unwrap().snapshot(id);
    a.drivers = vec![asio_link_host::catalog::Entry {
        id: other,
        name: "Other".into(),
    }];
    a.driver = Some(other);
    assert_eq!(startup::missing_driver(&a), None);
    fs::write(dir.join("driver"), id.to_u128().to_le_bytes()).unwrap();
    assert_eq!(startup::missing_driver(&a), None);
    fs::write(&path, b"bad").unwrap();
    assert_eq!(startup::missing_driver(&a), None);
    a.prefs.auto = true;
    fs::write(
        &path,
        a.prefs.bytes(Some(other), &a.host_snapshot().unwrap()),
    )
    .unwrap();
    assert_eq!(startup::missing_driver(&a), None);
    a.driver = Some(id);
    save(&a, true).unwrap();
    assert!(!restore_selected(&mut a, Some(id)));
    assert_eq!(a.driver, None);
    assert_eq!(startup::missing_driver(&a), Some(id));
    a.drivers[0].id = id;
    assert_eq!(startup::missing_driver(&a), None);
    assert!(restore_selected(&mut a, Some(id)));
    fs::remove_file(path).unwrap();
    fs::remove_file(dir.join("driver")).unwrap();
    fs::remove_dir(dir).unwrap();
}

fn recent_alp_before_driver_choice() -> (App, PathBuf, GUID) {
    let (mut a, dir) = test_session();
    let id = GUID::new().unwrap();
    a.drivers.push(asio_link_host::catalog::Entry {
        id,
        name: "DAW".into(),
    });
    a.driver = Some(id);
    a.create_profile(&dir.join("daw.oas")).unwrap();
    a.map(2, 0, false);
    a.save_current().unwrap();
    save(&a, true).unwrap();

    // DAW startup opens the most recent profile before clearing its driver.
    let recent = dir.join("recent.alp");
    a.clear_document();
    a.driver = Some(GUID::new().unwrap());
    a.channels = 32;
    a.save_copy(&recent).unwrap();
    a.load(&recent).unwrap();
    assert!(!restore_selected(&mut a, None));
    assert_eq!(a.driver, None);
    assert!(a.routes.is_empty());
    (a, dir, id)
}

#[test]
fn first_driver_choice_restores_daw_routes_after_clearing_alp_driver() {
    let (mut a, dir, id) = recent_alp_before_driver_choice();
    assert!(apply_choice(&mut a, id, false));
    assert_eq!(a.path, Some(dir.join("daw.oas")));
    assert_eq!(a.driver, Some(id));
    assert!(!a.routes.is_empty());
    assert!(!a.dirty());
    assert!(!a.prefs.wdm);

    // Clearing the driver must not bypass review of a missing DAW profile.
    a.load(&dir.join("recent.alp")).unwrap();
    assert!(!restore_selected(&mut a, None));
    fs::remove_file(dir.join("daw.oas")).unwrap();
    assert!(!apply_choice(&mut a, id, true));
    remove_test_session(dir);
}

#[test]
fn first_driver_choice_preserves_unsaved_alp_routes_and_width() {
    let (mut a, dir, id) = recent_alp_before_driver_choice();
    let recent = dir.join("recent.alp");
    a.map(2, 0, false);
    let edited = a.encode(false).unwrap();
    assert!(apply_choice(&mut a, id, false));
    assert_eq!(a.path.as_ref(), Some(&recent));
    assert_eq!(a.encode(false).unwrap(), edited);

    a.load(&recent).unwrap();
    assert!(!restore_selected(&mut a, None));
    a.channels = 64;
    assert!(apply_choice(&mut a, id, false));
    assert_eq!(a.path, Some(recent));
    assert_eq!(a.channels, 64);
    assert!(a.routes.is_empty());
    remove_test_session(dir);
}

fn remove_test_session(dir: PathBuf) {
    for item in fs::read_dir(&dir).unwrap() {
        fs::remove_file(item.unwrap().path()).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

fn settings_driver_session(ext: &str, inputs: usize, outputs: usize) -> (App, PathBuf, GUID) {
    let (mut a, dir) = test_session();
    let id = GUID::new().unwrap();
    let previous = GUID::new().unwrap();
    for driver in [previous, id] {
        a.drivers.push(asio_link_host::catalog::Entry {
            id: driver,
            name: format!("{driver:?}"),
        });
    }
    a.driver = Some(id);
    a.prefs.hz = 44100;
    a.prefs.frames = 128;
    (a.prefs.inputs, a.prefs.outputs) = (inputs, outputs);
    a.channels = inputs.max(outputs);
    a.map(2, 0, false);
    a.save_copy(&dir.join(format!("target.{ext}"))).unwrap();
    save(&a, false).unwrap();

    a.clear_document();
    a.driver = Some(previous);
    a.prefs.hz = 48000;
    a.prefs.frames = 256;
    (a.prefs.inputs, a.prefs.outputs) = (outputs, inputs);
    a.prefs.wdm = true;
    (a, dir, id)
}

#[test]
fn unavailable_linked_profile_keeps_the_last_saved_mix_for_review() {
    let (mut a, dir, id) = settings_driver_session("oas", 2, 32);
    let path = dir.join("target.oas");
    let saved = fs::read(&path).unwrap();
    let link = a.daw.as_ref().unwrap().path(id);
    fs::remove_file(&path).unwrap();
    for damaged in [false, true] {
        if damaged {
            fs::write(&path, b"incomplete").unwrap();
        }
        assert!(!restore_selected(&mut a, Some(id)));
        assert_eq!(a.driver, Some(id));
        assert!(a.path.is_none() && !a.dirty());
        assert!(a.note.contains("target.oas"));
        assert_eq!(profiles::client_path(&link), Some(path.clone()));
        assert!(a.encode(false).unwrap() == saved, "saved mix was lost");
    }
    fs::write(&path, saved).unwrap();
    assert!(restore_selected(&mut a, Some(id)));
    assert_eq!(a.path, Some(path));
    remove_test_session(dir);
}

#[test]
fn reviewing_a_changed_alp_keeps_the_daw_device_and_asymmetric_layout() {
    let (mut a, dir, id) = settings_driver_session("alp", 2, 32);
    let path = dir.join("target.alp");
    let mut alp = fs::read(&path).unwrap();
    let foreign = a.driver.unwrap();
    alp[8..44].copy_from_slice(format!("{foreign:?}").as_bytes());
    alp[44..48].copy_from_slice(&64u32.to_le_bytes());
    fs::write(&path, &alp).unwrap();
    assert!(!restore_selected(&mut a, Some(id)));
    assert_eq!(a.driver, Some(id));
    assert_eq!((a.prefs.inputs, a.prefs.outputs, a.channels), (2, 32, 32));
    assert!(a.path.is_none() && !a.routes.is_empty());
    assert_eq!(fs::read(&path).unwrap(), alp);
    assert_eq!(saved_driver(&a), Some(id));

    // Editing the routes of the correct device still requires a review,
    // without replacing its two hardware input channels with 32.
    let mut editor = App::new();
    editor.driver = Some(id);
    editor.channels = 32;
    fs::write(&path, editor.encode(true).unwrap()).unwrap();
    assert!(!restore_selected(&mut a, Some(id)));
    assert_eq!(a.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    assert_eq!(a.driver, Some(id));
    assert_eq!((a.prefs.inputs, a.prefs.outputs, a.channels), (2, 32, 32));
    assert!(a.routes.is_empty());
    assert!(!a.dirty());
    remove_test_session(dir);
}

#[test]
fn first_daw_choice_does_not_open_another_applications_windows_devices() {
    let (mut a, dir) = test_session();
    let id = GUID::new().unwrap();
    a.drivers.push(asio_link_host::catalog::Entry {
        id,
        name: "ASIO".into(),
    });
    a.assign_windows(WINDOWS_IN, 0, Some(microphone("recent")))
        .unwrap();
    a.map(2, 0, false);
    let path = dir.join("recent.oas");
    a.save_copy(&path).unwrap();
    assert!(!restore_selected(&mut a, None));
    assert!(apply_choice(&mut a, id, true));
    assert!(a.path.is_none() && a.routes.is_empty() && !a.dirty());
    assert_eq!(a.windows, Default::default());
    // The global file and its bindings remain available through explicit Open.
    a.load(&path).unwrap();
    assert_eq!(a.windows.inputs[0], Some(microphone("recent")));
    a.assign_windows(WINDOWS_IN, 0, None).unwrap();
    a.save_current().unwrap();
    remove_test_session(dir);
}

fn microphone(id: &str) -> asio_link_host::wasapi::Endpoint {
    asio_link_host::wasapi::Endpoint {
        id: id.into(),
        name: "USB".into(),
        channels: 1,
        rate: 48000,
    }
}

#[test]
fn daw_reviews_changed_windows_devices_even_when_the_external_mix_is_identical() {
    for ext in ["oas", "alp"] {
        let (mut a, dir, id) = settings_driver_session(ext, 2, 32);
        let path = dir.join(format!("target.{ext}"));
        let bytes = fs::read(&path).unwrap();
        let mut editor = App::new();
        editor.load(&path).unwrap();
        editor
            .assign_windows(WINDOWS_IN, 0, Some(microphone("A")))
            .unwrap();
        editor.save_current().unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!restore_selected(&mut a, Some(id)));
        assert_eq!(a.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
        assert_eq!(a.windows, editor.windows);
        assert_eq!(a.driver, Some(id));
        assert_eq!((a.prefs.inputs, a.prefs.outputs), (2, 32));
        save(&a, true).unwrap();
        assert!(restore_selected(&mut a, Some(id)));
        // Starting a named profile with unsaved edits keeps its saved identity.
        a.assign_windows(WINDOWS_IN, 0, Some(microphone("B")))
            .unwrap();
        save(&a, true).unwrap();
        assert!(restore_selected(&mut a, Some(id)));
        assert_eq!(a.windows, editor.windows);
        editor
            .assign_windows(WINDOWS_IN, 0, Some(microphone("B")))
            .unwrap();
        editor.save_current().unwrap();
        assert_eq!(restore(&mut a, id), Restoration::Review);
        assert_eq!(a.windows, editor.windows);
        save(&a, true).unwrap();
        fs::remove_file(a.daw.as_ref().unwrap().path(id)).unwrap();
        assert_eq!(restore(&mut a, id), Restoration::Review);
        assert_eq!(a.windows, Default::default());
        editor.assign_windows(WINDOWS_IN, 0, None).unwrap();
        editor.save_current().unwrap();
        remove_test_session(dir);
    }
}

#[test]
fn settings_driver_choice_restores_target_format_and_preserves_shared_edits() {
    for (inputs, outputs) in [(2, 32), (32, 2)] {
        let (mut a, dir, id) = settings_driver_session("oas", inputs, outputs);
        let mut menu = a.prefs.clone();
        menu.focus = true;
        menu.network = false;
        tool::apply_stopped(&mut a, Some(id), menu).unwrap();
        assert_eq!(a.driver, Some(id));
        assert_eq!(a.path, Some(dir.join("target.oas")));
        assert!(!a.routes.is_empty());
        assert_eq!((a.prefs.inputs, a.prefs.outputs), (inputs, outputs));
        assert_eq!((a.prefs.hz, a.prefs.frames), (44100, 128));
        assert!(!a.prefs.wdm);
        assert!(a.prefs.focus && !a.prefs.network);
        remove_test_session(dir);
    }
}

#[test]
fn settings_driver_choice_keeps_explicit_format_changes_and_unsaved_routes() {
    let (mut a, dir, id) = settings_driver_session("alp", 2, 32);
    let mut menu = a.prefs.clone();
    menu.frames = 512;
    menu.inputs = 8;
    menu.outputs = 64;
    tool::apply_stopped(&mut a, Some(id), menu).unwrap();
    assert_eq!((a.prefs.hz, a.prefs.frames), (44100, 512));
    assert_eq!((a.prefs.inputs, a.prefs.outputs), (8, 64));
    assert_eq!(a.channels, 64);
    assert!(a.dirty());

    a.clear_document();
    a.driver = Some(GUID::new().unwrap());
    a.map(2, 0, false);
    let edits = a.encode(false).unwrap();
    let menu = a.prefs.clone();
    tool::apply_stopped(&mut a, Some(id), menu.clone()).unwrap();
    assert!(a.dirty() && a.path.is_none());
    assert_eq!(a.encode(false).unwrap(), edits);
    assert_eq!(a.prefs, menu);
    remove_test_session(dir);
}

#[test]
fn settings_driver_choice_keeps_a_valid_one_way_layout() {
    let (mut a, dir, id) = settings_driver_session("oas", 0, 32);
    a.prefs.outputs = 32;
    a.prefs.wdm = false;
    let mut menu = a.prefs.clone();
    menu.outputs = 0;
    menu.wdm = true;
    tool::apply_stopped(&mut a, Some(id), menu).unwrap();
    assert_eq!((a.prefs.inputs, a.prefs.outputs), (32, 0));
    assert_eq!(a.channels, 32);
    assert!(a.prefs.wdm);
    remove_test_session(dir);
}

#[test]
fn settings_driver_choice_requires_review_before_starting_with_a_missing_or_foreign_alp() {
    for missing in [true, false] {
        let (mut a, dir, id) = settings_driver_session("alp", 32, 2);
        let path = dir.join("target.alp");
        let original = fs::read(&path).unwrap();
        if missing {
            fs::remove_file(&path).unwrap();
        } else {
            let mut foreign = original.clone();
            foreign[8..44].copy_from_slice(format!("{:?}", a.driver.unwrap()).as_bytes());
            fs::write(&path, foreign).unwrap();
        }
        let disk = fs::read(&path).ok();
        let menu = a.prefs.clone();
        assert!(tool::apply_stopped(&mut a, Some(id), menu).is_err());
        assert!(!a.note.is_empty());
        assert_eq!(a.driver, Some(id));
        assert_eq!(fs::read(&path).ok(), disk);
        fs::write(&path, original).unwrap();
        a.load(&path).unwrap();
        let reviewed = a.prefs.clone();
        tool::apply_stopped(&mut a, Some(id), reviewed).unwrap();
        assert_eq!(a.path, Some(path));
        assert!(!a.dirty());
        remove_test_session(dir);
    }
}

#[test]
fn corrupt_profile_link_needs_review_but_an_embedded_session_does_not() {
    let (mut a, dir) = test_session();
    let id = GUID::new().unwrap();
    a.drivers.push(asio_link_host::catalog::Entry {
        id,
        name: "Test".into(),
    });
    a.driver = Some(id);
    a.map(2, 0, false);
    let routes = a.routes.clone();
    assert!(!routes.is_empty());
    save(&a, true).unwrap();
    let link = a.daw.as_ref().unwrap().path(id);
    assert!(!link.exists());
    assert_eq!(restore(&mut a, id), Restoration::Ready);
    assert_eq!(a.routes, routes);

    let path = dir.join("external.oas");
    a.save_copy(&path).unwrap();
    profiles::save_client(&link, &path).unwrap();
    let valid = fs::read(&link).unwrap();
    assert_eq!(restore(&mut a, id), Restoration::Ready);
    let duplicate = [valid.as_slice(), &[0, 0], valid.as_slice()].concat();
    for data in [vec![1], vec![], vec![b'x', 0], duplicate] {
        fs::write(&link, &data).unwrap();
        a.note.clear();
        assert_eq!(restore(&mut a, id), Restoration::Review);
        assert!(!a.note.is_empty());
        assert_eq!(a.routes, routes);
        assert_eq!(a.path, None);
        assert_eq!(fs::read(&link).unwrap(), data);
    }
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    assert_eq!(restore(&mut a, id), Restoration::Review);
    fs::remove_dir(&link).unwrap();
    fs::write(&link, valid).unwrap();
    assert_eq!(restore(&mut a, id), Restoration::Ready);
    assert_eq!(a.path, Some(path));
    remove_test_session(dir);
}

#[test]
fn restores_profile_by_driver() {
    let (mut a, dir) = test_session();
    let ids = [GUID::new().unwrap(), GUID::new().unwrap()];
    for (i, id) in ids.into_iter().enumerate() {
        a.drivers.push(asio_link_host::catalog::Entry {
            id,
            name: format!("Test {i}"),
        });
        a.driver = Some(id);
        assert!(!restore_selected(&mut a, None));
        assert_eq!(a.driver, None);
        assert!(!restore_selected(&mut a, Some(GUID::new().unwrap())));
        assert_eq!(a.driver, None);
        a.driver = Some(id);
        a.create_profile(&dir.join(format!("{i}.oas"))).unwrap();
        if i == 0 {
            a.map(2, 0, false);
            a.save_current().unwrap();
        }
        save(&a, i == 0).unwrap();
        let selected = saved_driver(&a);
        assert!(restore_selected(&mut a, selected));
        assert_eq!(a.driver, Some(id));
    }
    for (i, id) in ids.into_iter().enumerate() {
        assert_eq!(restore(&mut a, id), Restoration::Ready);
        assert_eq!(a.prefs.wdm, i == 0);
        assert_eq!(a.routes.is_empty(), i == 1);
        assert_eq!(a.path, Some(dir.join(format!("{i}.oas"))));
    }
    assert_eq!(restore(&mut a, ids[0]), Restoration::Ready);
    let saved = a.delay(2, 0);
    a.parameter(2, Some(0), 11.);
    save(&a, true).unwrap();
    assert_eq!(restore(&mut a, ids[0]), Restoration::Ready);
    assert_eq!(a.delay(2, 0), saved);
    fs::copy(dir.join("1.oas"), dir.join("0.oas")).unwrap();
    assert!(!restore_selected(&mut a, Some(ids[0])));
    assert!(
        a.driver.is_some(),
        "changed profile must still require review"
    );
    fs::remove_file(dir.join("1.oas")).unwrap();
    let original = fs::read(a.daw.as_ref().unwrap().snapshot(ids[1])).unwrap();
    assert!(!apply_choice(&mut a, ids[1], true));
    assert_eq!(a.driver, Some(ids[1]));
    let link = a.daw.as_ref().unwrap().path(ids[1]);
    assert_eq!(profiles::client_path(&link), Some(dir.join("1.oas")));
    let snapshot = a.daw.as_ref().unwrap().snapshot(ids[1]);
    assert_eq!(fs::read(&snapshot).unwrap(), original);
    fs::write(&snapshot, b"bad").unwrap();
    assert!(!restore_selected(&mut a, Some(ids[1])));
    assert_eq!(a.driver, None);
    fs::remove_file(snapshot).unwrap();
    assert!(!restore_selected(&mut a, Some(ids[1])));
    assert_eq!(a.driver, None);

    // ALP stores a single width, while the DAW remembers both directions.
    let path = dir.join("session.alp");
    a.driver = Some(ids[0]);
    a.channels = 32;
    a.prefs.inputs = 2;
    a.prefs.outputs = 32;
    a.save_copy(&path).unwrap();
    save(&a, true).unwrap();
    assert!(restore_selected(&mut a, Some(ids[0])));
    assert_eq!((a.prefs.inputs, a.prefs.outputs), (2, 32));
    let mut alp = fs::read(&path).unwrap();
    alp[44..48].copy_from_slice(&64u32.to_le_bytes());
    fs::write(&path, alp).unwrap();
    assert!(!restore_selected(&mut a, Some(ids[0])), "changed ALP width");
    assert_eq!(a.driver, Some(ids[0]));
    assert_eq!(a.channels, 64);
    assert_eq!(a.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    assert!(!apply_choice(&mut a, ids[0], false));
    assert_eq!(a.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    remove_test_session(dir);
}
