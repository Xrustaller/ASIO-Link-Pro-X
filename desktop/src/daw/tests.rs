//! Saved session and driver selection regressions.
use super::*;

use setup::apply_choice;

fn test_session() -> (App, PathBuf) {
    let session_dir = std::env::temp_dir().join(format!("asio-host-{:?}", GUID::new().unwrap()));
    fs::create_dir(&session_dir).unwrap();
    let pid = std::process::id();
    let owner = unsafe {
        OwnedHandle::from_raw_handle(OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap().0)
    };
    let mut mixer = App::new();
    mixer.source = None;
    mixer.daw = Some(Session {
        pid,
        owner,
        exe: std::env::current_exe().unwrap(),
        dir: session_dir.clone(),
        released: None,
        resume: false,
        pending: None,
    });
    (mixer, session_dir)
}

#[test]
fn only_wait_for_a_missing_driver_with_a_valid_saved_session() {
    let (mut mixer, session_dir) = test_session();
    let id = GUID::new().unwrap();
    let other = GUID::new().unwrap();
    let path = mixer.daw.as_ref().unwrap().snapshot(id);
    mixer.drivers = vec![asio_link_host::catalog::Entry {
        id: other,
        name: "Other".into(),
    }];
    mixer.driver = Some(other);
    assert_eq!(startup::missing_driver(&mixer), None);
    fs::write(session_dir.join("driver"), id.to_u128().to_le_bytes()).unwrap();
    assert_eq!(startup::missing_driver(&mixer), None);
    fs::write(&path, b"bad").unwrap();
    assert_eq!(startup::missing_driver(&mixer), None);
    mixer.prefs.auto = true;
    fs::write(
        &path,
        mixer
            .prefs
            .bytes(Some(other), &mixer.host_snapshot().unwrap()),
    )
    .unwrap();
    assert_eq!(startup::missing_driver(&mixer), None);
    mixer.driver = Some(id);
    save(&mixer, true).unwrap();
    assert!(!restore_selected(&mut mixer, Some(id)));
    assert_eq!(mixer.driver, None);
    assert_eq!(startup::missing_driver(&mixer), Some(id));
    mixer.drivers[0].id = id;
    assert_eq!(startup::missing_driver(&mixer), None);
    assert!(restore_selected(&mut mixer, Some(id)));
    fs::remove_file(path).unwrap();
    fs::remove_file(session_dir.join("driver")).unwrap();
    fs::remove_dir(session_dir).unwrap();
}

fn recent_alp_before_driver_choice() -> (App, PathBuf, GUID) {
    let (mut mixer, session_dir) = test_session();
    let id = GUID::new().unwrap();
    mixer.drivers.push(asio_link_host::catalog::Entry {
        id,
        name: "DAW".into(),
    });
    mixer.driver = Some(id);
    mixer.create_profile(&session_dir.join("daw.oas")).unwrap();
    mixer.map(2, 0, false);
    mixer.save_current().unwrap();
    save(&mixer, true).unwrap();

    // DAW startup opens the most recent profile before clearing its driver.
    let recent = session_dir.join("recent.alp");
    mixer.clear_document();
    mixer.driver = Some(GUID::new().unwrap());
    mixer.channels = 32;
    mixer.save_copy(&recent).unwrap();
    mixer.load(&recent).unwrap();
    assert!(!restore_selected(&mut mixer, None));
    assert_eq!(mixer.driver, None);
    assert!(mixer.routes.is_empty());
    (mixer, session_dir, id)
}

#[test]
fn first_driver_choice_restores_daw_routes_after_clearing_alp_driver() {
    let (mut mixer, session_dir, id) = recent_alp_before_driver_choice();
    assert!(apply_choice(&mut mixer, id, false));
    assert_eq!(mixer.path, Some(session_dir.join("daw.oas")));
    assert_eq!(mixer.driver, Some(id));
    assert!(!mixer.routes.is_empty());
    assert!(!mixer.dirty());
    assert!(!mixer.prefs.wdm);

    // Clearing the driver must not bypass review of a missing DAW profile.
    mixer.load(&session_dir.join("recent.alp")).unwrap();
    assert!(!restore_selected(&mut mixer, None));
    fs::remove_file(session_dir.join("daw.oas")).unwrap();
    assert!(!apply_choice(&mut mixer, id, true));
    remove_test_session(session_dir);
}

#[test]
fn first_driver_choice_preserves_unsaved_alp_routes_and_width() {
    let (mut mixer, session_dir, id) = recent_alp_before_driver_choice();
    let recent = session_dir.join("recent.alp");
    mixer.map(2, 0, false);
    let edited = mixer.encode(false).unwrap();
    assert!(apply_choice(&mut mixer, id, false));
    assert_eq!(mixer.path.as_ref(), Some(&recent));
    assert_eq!(mixer.encode(false).unwrap(), edited);

    mixer.load(&recent).unwrap();
    assert!(!restore_selected(&mut mixer, None));
    mixer.channels = 64;
    assert!(apply_choice(&mut mixer, id, false));
    assert_eq!(mixer.path, Some(recent));
    assert_eq!(mixer.channels, 64);
    assert!(mixer.routes.is_empty());
    remove_test_session(session_dir);
}

fn remove_test_session(session_dir: PathBuf) {
    for item in fs::read_dir(&session_dir).unwrap() {
        fs::remove_file(item.unwrap().path()).unwrap();
    }
    fs::remove_dir(session_dir).unwrap();
}

fn settings_driver_session(extension: &str, inputs: usize, outputs: usize) -> (App, PathBuf, GUID) {
    let (mut mixer, session_dir) = test_session();
    let id = GUID::new().unwrap();
    let previous = GUID::new().unwrap();
    for driver in [previous, id] {
        mixer.drivers.push(asio_link_host::catalog::Entry {
            id: driver,
            name: format!("{driver:?}"),
        });
    }
    mixer.driver = Some(id);
    mixer.prefs.hz = 44100;
    mixer.prefs.frames = 128;
    (mixer.prefs.inputs, mixer.prefs.outputs) = (inputs, outputs);
    mixer.channels = inputs.max(outputs);
    mixer.map(2, 0, false);
    mixer
        .save_copy(&session_dir.join(format!("target.{extension}")))
        .unwrap();
    save(&mixer, false).unwrap();

    mixer.clear_document();
    mixer.driver = Some(previous);
    mixer.prefs.hz = 48000;
    mixer.prefs.frames = 256;
    (mixer.prefs.inputs, mixer.prefs.outputs) = (outputs, inputs);
    mixer.prefs.wdm = true;
    (mixer, session_dir, id)
}

#[test]
fn unavailable_linked_profile_keeps_the_last_saved_mix_for_review() {
    let (mut mixer, session_dir, id) = settings_driver_session("oas", 2, 32);
    let path = session_dir.join("target.oas");
    let saved = fs::read(&path).unwrap();
    let link = mixer.daw.as_ref().unwrap().path(id);
    fs::remove_file(&path).unwrap();
    for damaged in [false, true] {
        if damaged {
            fs::write(&path, b"incomplete").unwrap();
        }
        assert!(!restore_selected(&mut mixer, Some(id)));
        assert_eq!(mixer.driver, Some(id));
        assert!(mixer.path.is_none() && !mixer.dirty());
        assert!(mixer.note.contains("target.oas"));
        assert_eq!(profiles::client_path(&link), Some(path.clone()));
        assert!(mixer.encode(false).unwrap() == saved, "saved mix was lost");
    }
    fs::write(&path, saved).unwrap();
    assert!(restore_selected(&mut mixer, Some(id)));
    assert_eq!(mixer.path, Some(path));
    remove_test_session(session_dir);
}

#[test]
fn reviewing_a_changed_alp_keeps_the_daw_device_and_asymmetric_layout() {
    let (mut mixer, session_dir, id) = settings_driver_session("alp", 2, 32);
    let path = session_dir.join("target.alp");
    let mut alp = fs::read(&path).unwrap();
    let foreign = mixer.driver.unwrap();
    alp[8..44].copy_from_slice(format!("{foreign:?}").as_bytes());
    alp[44..48].copy_from_slice(&64u32.to_le_bytes());
    fs::write(&path, &alp).unwrap();
    assert!(!restore_selected(&mut mixer, Some(id)));
    assert_eq!(mixer.driver, Some(id));
    assert_eq!(
        (mixer.prefs.inputs, mixer.prefs.outputs, mixer.channels),
        (2, 32, 32)
    );
    assert!(mixer.path.is_none() && !mixer.routes.is_empty());
    assert_eq!(fs::read(&path).unwrap(), alp);
    assert_eq!(saved_driver(&mixer), Some(id));

    // Editing the routes of the correct device still requires a review,
    // without replacing its two hardware input channels with 32.
    let mut editor = App::new();
    editor.driver = Some(id);
    editor.channels = 32;
    fs::write(&path, editor.encode(true).unwrap()).unwrap();
    assert!(!restore_selected(&mut mixer, Some(id)));
    assert_eq!(mixer.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    assert_eq!(mixer.driver, Some(id));
    assert_eq!(
        (mixer.prefs.inputs, mixer.prefs.outputs, mixer.channels),
        (2, 32, 32)
    );
    assert!(mixer.routes.is_empty());
    assert!(!mixer.dirty());
    remove_test_session(session_dir);
}

#[test]
fn first_daw_choice_does_not_open_another_applications_windows_devices() {
    let (mut mixer, session_dir) = test_session();
    let id = GUID::new().unwrap();
    mixer.drivers.push(asio_link_host::catalog::Entry {
        id,
        name: "ASIO".into(),
    });
    mixer
        .assign_windows(WINDOWS_IN, 0, Some(microphone("recent")))
        .unwrap();
    mixer.map(2, 0, false);
    let path = session_dir.join("recent.oas");
    mixer.save_copy(&path).unwrap();
    assert!(!restore_selected(&mut mixer, None));
    assert!(apply_choice(&mut mixer, id, true));
    assert!(mixer.path.is_none() && mixer.routes.is_empty() && !mixer.dirty());
    assert_eq!(mixer.windows, Default::default());
    // The global file and its bindings remain available through explicit Open.
    mixer.load(&path).unwrap();
    assert_eq!(mixer.windows.inputs[0], Some(microphone("recent")));
    mixer.assign_windows(WINDOWS_IN, 0, None).unwrap();
    mixer.save_current().unwrap();
    remove_test_session(session_dir);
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
    for extension in ["oas", "alp"] {
        let (mut mixer, session_dir, id) = settings_driver_session(extension, 2, 32);
        let path = session_dir.join(format!("target.{extension}"));
        let bytes = fs::read(&path).unwrap();
        let mut editor = App::new();
        editor.load(&path).unwrap();
        editor
            .assign_windows(WINDOWS_IN, 0, Some(microphone("A")))
            .unwrap();
        editor.save_current().unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!restore_selected(&mut mixer, Some(id)));
        assert_eq!(mixer.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
        assert_eq!(mixer.windows, editor.windows);
        assert_eq!(mixer.driver, Some(id));
        assert_eq!((mixer.prefs.inputs, mixer.prefs.outputs), (2, 32));
        save(&mixer, true).unwrap();
        assert!(restore_selected(&mut mixer, Some(id)));
        // Starting a named profile with unsaved edits keeps its saved identity.
        mixer
            .assign_windows(WINDOWS_IN, 0, Some(microphone("B")))
            .unwrap();
        save(&mixer, true).unwrap();
        assert!(restore_selected(&mut mixer, Some(id)));
        assert_eq!(mixer.windows, editor.windows);
        editor
            .assign_windows(WINDOWS_IN, 0, Some(microphone("B")))
            .unwrap();
        editor.save_current().unwrap();
        assert_eq!(restore(&mut mixer, id), Restoration::Review);
        assert_eq!(mixer.windows, editor.windows);
        save(&mixer, true).unwrap();
        fs::remove_file(mixer.daw.as_ref().unwrap().path(id)).unwrap();
        assert_eq!(restore(&mut mixer, id), Restoration::Review);
        assert_eq!(mixer.windows, Default::default());
        editor.assign_windows(WINDOWS_IN, 0, None).unwrap();
        editor.save_current().unwrap();
        remove_test_session(session_dir);
    }
}

#[test]
fn settings_driver_choice_restores_target_format_and_preserves_shared_edits() {
    for (inputs, outputs) in [(2, 32), (32, 2)] {
        let (mut mixer, session_dir, id) = settings_driver_session("oas", inputs, outputs);
        let mut menu = mixer.prefs.clone();
        menu.focus = true;
        menu.network = false;
        tool::apply_stopped(&mut mixer, Some(id), menu).unwrap();
        assert_eq!(mixer.driver, Some(id));
        assert_eq!(mixer.path, Some(session_dir.join("target.oas")));
        assert!(!mixer.routes.is_empty());
        assert_eq!((mixer.prefs.inputs, mixer.prefs.outputs), (inputs, outputs));
        assert_eq!((mixer.prefs.hz, mixer.prefs.frames), (44100, 128));
        assert!(!mixer.prefs.wdm);
        assert!(mixer.prefs.focus && !mixer.prefs.network);
        remove_test_session(session_dir);
    }
}

#[test]
fn settings_driver_choice_keeps_explicit_format_changes_and_unsaved_routes() {
    let (mut mixer, session_dir, id) = settings_driver_session("alp", 2, 32);
    let mut menu = mixer.prefs.clone();
    menu.frames = 512;
    menu.inputs = 8;
    menu.outputs = 64;
    tool::apply_stopped(&mut mixer, Some(id), menu).unwrap();
    assert_eq!((mixer.prefs.hz, mixer.prefs.frames), (44100, 512));
    assert_eq!((mixer.prefs.inputs, mixer.prefs.outputs), (8, 64));
    assert_eq!(mixer.channels, 64);
    assert!(mixer.dirty());

    mixer.clear_document();
    mixer.driver = Some(GUID::new().unwrap());
    mixer.map(2, 0, false);
    let edits = mixer.encode(false).unwrap();
    let menu = mixer.prefs.clone();
    tool::apply_stopped(&mut mixer, Some(id), menu.clone()).unwrap();
    assert!(mixer.dirty() && mixer.path.is_none());
    assert_eq!(mixer.encode(false).unwrap(), edits);
    assert_eq!(mixer.prefs, menu);
    remove_test_session(session_dir);
}

#[test]
fn settings_driver_choice_keeps_a_valid_one_way_layout() {
    let (mut mixer, session_dir, id) = settings_driver_session("oas", 0, 32);
    mixer.prefs.outputs = 32;
    mixer.prefs.wdm = false;
    let mut menu = mixer.prefs.clone();
    menu.outputs = 0;
    menu.wdm = true;
    tool::apply_stopped(&mut mixer, Some(id), menu).unwrap();
    assert_eq!((mixer.prefs.inputs, mixer.prefs.outputs), (32, 0));
    assert_eq!(mixer.channels, 32);
    assert!(mixer.prefs.wdm);
    remove_test_session(session_dir);
}

#[test]
fn settings_driver_choice_requires_review_before_starting_with_a_missing_or_foreign_alp() {
    for missing in [true, false] {
        let (mut mixer, session_dir, id) = settings_driver_session("alp", 32, 2);
        let path = session_dir.join("target.alp");
        let original = fs::read(&path).unwrap();
        if missing {
            fs::remove_file(&path).unwrap();
        } else {
            let mut foreign = original.clone();
            foreign[8..44].copy_from_slice(format!("{:?}", mixer.driver.unwrap()).as_bytes());
            fs::write(&path, foreign).unwrap();
        }
        let disk = fs::read(&path).ok();
        let menu = mixer.prefs.clone();
        assert!(tool::apply_stopped(&mut mixer, Some(id), menu).is_err());
        assert!(!mixer.note.is_empty());
        assert_eq!(mixer.driver, Some(id));
        assert_eq!(fs::read(&path).ok(), disk);
        fs::write(&path, original).unwrap();
        mixer.load(&path).unwrap();
        let reviewed = mixer.prefs.clone();
        tool::apply_stopped(&mut mixer, Some(id), reviewed).unwrap();
        assert_eq!(mixer.path, Some(path));
        assert!(!mixer.dirty());
        remove_test_session(session_dir);
    }
}

#[test]
fn corrupt_profile_link_needs_review_but_an_embedded_session_does_not() {
    let (mut mixer, session_dir) = test_session();
    let id = GUID::new().unwrap();
    mixer.drivers.push(asio_link_host::catalog::Entry {
        id,
        name: "Test".into(),
    });
    mixer.driver = Some(id);
    mixer.map(2, 0, false);
    let routes = mixer.routes.clone();
    assert!(!routes.is_empty());
    save(&mixer, true).unwrap();
    let link = mixer.daw.as_ref().unwrap().path(id);
    assert!(!link.exists());
    assert_eq!(restore(&mut mixer, id), Restoration::Ready);
    assert_eq!(mixer.routes, routes);

    let path = session_dir.join("external.oas");
    mixer.save_copy(&path).unwrap();
    profiles::save_client(&link, &path).unwrap();
    let valid = fs::read(&link).unwrap();
    assert_eq!(restore(&mut mixer, id), Restoration::Ready);
    let duplicate = [valid.as_slice(), &[0, 0], valid.as_slice()].concat();
    for link_bytes in [vec![1], vec![], vec![b'x', 0], duplicate] {
        fs::write(&link, &link_bytes).unwrap();
        mixer.note.clear();
        assert_eq!(restore(&mut mixer, id), Restoration::Review);
        assert!(!mixer.note.is_empty());
        assert_eq!(mixer.routes, routes);
        assert_eq!(mixer.path, None);
        assert_eq!(fs::read(&link).unwrap(), link_bytes);
    }
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    assert_eq!(restore(&mut mixer, id), Restoration::Review);
    fs::remove_dir(&link).unwrap();
    fs::write(&link, valid).unwrap();
    assert_eq!(restore(&mut mixer, id), Restoration::Ready);
    assert_eq!(mixer.path, Some(path));
    remove_test_session(session_dir);
}

#[test]
fn restores_profile_by_driver() {
    let (mut mixer, session_dir) = test_session();
    let driver_ids = [GUID::new().unwrap(), GUID::new().unwrap()];
    for (driver_index, id) in driver_ids.into_iter().enumerate() {
        mixer.drivers.push(asio_link_host::catalog::Entry {
            id,
            name: format!("Test {driver_index}"),
        });
        mixer.driver = Some(id);
        assert!(!restore_selected(&mut mixer, None));
        assert_eq!(mixer.driver, None);
        assert!(!restore_selected(&mut mixer, Some(GUID::new().unwrap())));
        assert_eq!(mixer.driver, None);
        mixer.driver = Some(id);
        mixer
            .create_profile(&session_dir.join(format!("{driver_index}.oas")))
            .unwrap();
        if driver_index == 0 {
            mixer.map(2, 0, false);
            mixer.save_current().unwrap();
        }
        save(&mixer, driver_index == 0).unwrap();
        let selected = saved_driver(&mixer);
        assert!(restore_selected(&mut mixer, selected));
        assert_eq!(mixer.driver, Some(id));
    }
    for (driver_index, id) in driver_ids.into_iter().enumerate() {
        assert_eq!(restore(&mut mixer, id), Restoration::Ready);
        assert_eq!(mixer.prefs.wdm, driver_index == 0);
        assert_eq!(mixer.routes.is_empty(), driver_index == 1);
        assert_eq!(
            mixer.path,
            Some(session_dir.join(format!("{driver_index}.oas")))
        );
    }
    assert_eq!(restore(&mut mixer, driver_ids[0]), Restoration::Ready);
    let saved = mixer.delay(SPEAKERS_IN, 0);
    mixer.parameter(SPEAKERS_IN, Some(0), 11.);
    save(&mixer, true).unwrap();
    assert_eq!(restore(&mut mixer, driver_ids[0]), Restoration::Ready);
    assert_eq!(mixer.delay(SPEAKERS_IN, 0), saved);
    fs::copy(session_dir.join("1.oas"), session_dir.join("0.oas")).unwrap();
    assert!(!restore_selected(&mut mixer, Some(driver_ids[0])));
    assert!(
        mixer.driver.is_some(),
        "changed profile must still require review"
    );
    fs::remove_file(session_dir.join("1.oas")).unwrap();
    let original = fs::read(mixer.daw.as_ref().unwrap().snapshot(driver_ids[1])).unwrap();
    assert!(!apply_choice(&mut mixer, driver_ids[1], true));
    assert_eq!(mixer.driver, Some(driver_ids[1]));
    let link = mixer.daw.as_ref().unwrap().path(driver_ids[1]);
    assert_eq!(
        profiles::client_path(&link),
        Some(session_dir.join("1.oas"))
    );
    let snapshot = mixer.daw.as_ref().unwrap().snapshot(driver_ids[1]);
    assert_eq!(fs::read(&snapshot).unwrap(), original);
    fs::write(&snapshot, b"bad").unwrap();
    assert!(!restore_selected(&mut mixer, Some(driver_ids[1])));
    assert_eq!(mixer.driver, None);
    fs::remove_file(snapshot).unwrap();
    assert!(!restore_selected(&mut mixer, Some(driver_ids[1])));
    assert_eq!(mixer.driver, None);

    // ALP stores a single width, while the DAW remembers both directions.
    let path = session_dir.join("session.alp");
    mixer.driver = Some(driver_ids[0]);
    mixer.channels = 32;
    mixer.prefs.inputs = 2;
    mixer.prefs.outputs = 32;
    mixer.save_copy(&path).unwrap();
    save(&mixer, true).unwrap();
    assert!(restore_selected(&mut mixer, Some(driver_ids[0])));
    assert_eq!((mixer.prefs.inputs, mixer.prefs.outputs), (2, 32));
    let mut alp = fs::read(&path).unwrap();
    alp[44..48].copy_from_slice(&64u32.to_le_bytes());
    fs::write(&path, alp).unwrap();
    assert!(
        !restore_selected(&mut mixer, Some(driver_ids[0])),
        "changed ALP width"
    );
    assert_eq!(mixer.driver, Some(driver_ids[0]));
    assert_eq!(mixer.channels, 64);
    assert_eq!(mixer.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    assert!(!apply_choice(&mut mixer, driver_ids[0], false));
    assert_eq!(mixer.note, asio_link_host::tr!(PROFILE_CHANGED_CLICK_START));
    remove_test_session(session_dir);
}
