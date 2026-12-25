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
