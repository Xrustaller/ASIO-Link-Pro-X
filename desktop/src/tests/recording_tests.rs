use super::*;
pub(super) unsafe fn wait_flac(window: HWND) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while app(|mixer| mixer.finalizing.is_some()) {
        assert!(
            std::time::Instant::now() < deadline,
            "FLAC timer did not finish"
        );
        let mut message = MSG::default();
        if PeekMessageW(&mut message, Some(window), WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
            if message.wParam.0 == devices::FINISH_TIMER {
                DispatchMessageW(&message);
            }
        } else {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[inline(never)]
pub(super) unsafe fn close_during_sync(window: HWND) {
    use std::{sync::mpsc::sync_channel, time::Duration};
    let path = std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
    let (release, gate) = sync_channel(1);
    app(|mixer| {
        *mixer = App::new();
        let mut live = live::Live::simulated(empty_profile());
        live.jobs[crate::live::RECORDING_JOB] = Some(
            live.mock()
                .record_with(&path, move |step| {
                    if step == asio_link_host::probe::RecordingIo::Sync {
                        gate.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                    Ok(())
                })
                .unwrap(),
        );
        live.pulse(64);
        mixer.live = Some(live);
    });
    let start = std::time::Instant::now();
    proc(window, WM_CLOSE, WPARAM(0), LPARAM(0));
    assert!(start.elapsed() < Duration::from_millis(250));
    assert!(IsWindow(Some(window)).as_bool());
    assert!(app(|mixer| mixer.finalizing.as_ref().unwrap().closing));
    release.send(()).unwrap();
    wait_flac(window);
    assert!(!IsWindow(Some(window)).as_bool());
    std::fs::remove_file(path).unwrap();
}

#[inline(never)]
pub(super) unsafe fn slow_recording(window: HWND) {
    use asio_link_host::probe::RecordingIo::{Sync, Write};
    use std::{
        sync::mpsc::sync_channel,
        time::{Duration, Instant},
    };
    let directory = std::env::var_os("ASIO_ONSET_DIR");
    let path = directory
        .as_ref()
        .map(|folder| PathBuf::from(folder).join("slow.flac"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        });
    let (reached, wait) = sync_channel(2);
    let (release, gate) = sync_channel(2);
    app(|mixer| {
        mixer.probe = None;
        let mut live = live::Live::simulated(empty_profile());
        let mut first = true;
        live.jobs[crate::live::RECORDING_JOB] = Some(
            live.mock()
                .record_with(&path, move |step| {
                    if first || step == Sync {
                        first = false;
                        reached.send(step).unwrap();
                        let _ = gate.recv_timeout(Duration::from_millis(800));
                    }
                    Ok(())
                })
                .unwrap(),
        );
        for source in [64, 65, 66] {
            live.pulse(source);
        }
        mixer.live = Some(live);
    });
    assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), Write);
    let start = Instant::now();
    action(window, Action::Record);
    eprintln!("Stop recording during write: {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_millis(250));
    let responsive = || {
        assert_eq!(app(|mixer| recording(mixer)), Recording::Saving);
        let flow = app(|mixer| mixer.flow);
        action(window, Action::Flow);
        assert_ne!(flow, app(|mixer| mixer.flow));
        action(window, Action::Record);
        app(|mixer| {
            assert!(mixer.live.as_ref().unwrap().jobs[crate::live::RECORDING_JOB].is_none());
            assert!(mixer.finalizing.is_some());
            mixer.live.as_mut().unwrap().pulse(67);
        });
    };
    responsive();
    release.send(()).unwrap();
    assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), Sync);
    responsive();
    release.send(()).unwrap();
    wait_flac(window);
    assert_eq!(app(|mixer| recording(mixer)), Recording::Idle);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
        3 * 256
    );
    if directory.is_none() {
        std::fs::remove_file(path).unwrap();
    }
    for failure in [Write, Sync] {
        let path =
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
        app(|mixer| {
            let live = mixer.live.as_mut().unwrap();
            live.jobs[crate::live::RECORDING_JOB] = Some(
                live.mock()
                    .record_with(&path, move |stage| {
                        if stage == failure {
                            return Err(std::io::Error::other(format!("failure {stage:?}")));
                        }
                        Ok(())
                    })
                    .unwrap(),
            );
            live.pulse(64);
        });
        if failure == Write {
            let until = Instant::now() + Duration::from_secs(2);
            while app(|mixer| recording(mixer)) != Recording::Error {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            live::tick(window, 71);
        } else {
            action(window, Action::Record);
        }
        wait_flac(window);
        app(|mixer| {
            assert_eq!(mixer.note, format!("FLAC · failure {failure:?}"));
            mixer.note.clear();
        });
        std::fs::remove_file(path).unwrap();
    }
    dropped_blocks_and_failed_sync(window);
    app(|mixer| mixer.live = None);
}

unsafe fn dropped_blocks_and_failed_sync(window: HWND) {
    use asio_link_host::probe::RecordingIo::{Sync, Write};
    use std::{sync::mpsc::sync_channel, time::Duration};
    let path = std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
    let (release, gate) = sync_channel(1);
    // Hold the first write until the callback has exhausted the recorder's
    // pool (at most 256 blocks). No disk timing or sleeps are involved.
    const SENT: u64 = 260;
    let lost = app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        let mut first = true;
        live.jobs[crate::live::RECORDING_JOB] = Some(
            live.mock()
                .record_with(&path, move |stage| match stage {
                    Write if first => {
                        first = false;
                        gate.recv_timeout(Duration::from_secs(5)).unwrap();
                        Ok(())
                    }
                    Write => Ok(()),
                    Sync => Err(std::io::Error::other("failure Sync")),
                })
                .unwrap(),
        );
        for _ in 0..SENT {
            live.pulse(64);
        }
        live.jobs[crate::live::RECORDING_JOB]
            .as_ref()
            .unwrap()
            .lost()
    });
    assert!(lost > 0 && lost < SENT);
    assert_eq!(app(|mixer| recording(mixer)), Recording::Drops);
    action(window, Action::Record);
    release.send(()).unwrap();
    wait_flac(window);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let samples = u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff;
    assert_eq!(samples, (SENT - lost) * 256);
    let warning = asio_link_host::local_format!(FMT_DROPPED_BLOCKS, lost);
    app(|mixer| {
        assert_eq!(recording(mixer), Recording::Idle);
        assert!(mixer.note.contains("failure Sync"), "{}", mixer.note);
        assert!(
            mixer.note.contains(&warning),
            "{} missing {warning}",
            mixer.note
        );
        mixer.note.clear();
    });
}

#[inline(never)]
pub(super) unsafe fn recording_stall(window: HWND) {
    let directory = std::env::var_os("ASIO_ONSET_DIR");
    let path = match &directory {
        Some(directory) => PathBuf::from(directory).join("stall.flac"),
        None => {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        }
    };
    app(|mixer| {
        mixer.probe = None;
        let mut live = live::Live::simulated(mixer.profile.clone());
        live.jobs[crate::live::RECORDING_JOB] = Some(live.stream().record(&path).unwrap());
        for source in [64, 65, 66] {
            assert_eq!(live.pulse(source)[source - 32], 1.);
        }
        mixer.note.clear();
        mixer.live = Some(live);
    });
    live::tick(window, 71);
    app(|mixer| {
        assert_eq!(recording(mixer), Recording::Active);
        assert_eq!(mixer.live.as_ref().unwrap().activity.blocks, 3);
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    live::tick(window, 71);
    wait_flac(window);
    app(|mixer| {
        assert_eq!(recording(mixer), Recording::Idle);
        assert!(
            mixer.note.contains("Запись") && mixer.note.contains("нет блоков ASIO"),
            "{}",
            mixer.note
        );
        let live = mixer.live.as_mut().unwrap();
        assert!(live.started && live.waiting().is_none());
        assert_eq!(live.pulse(32)[32], 1.);
    });
    live::tick(window, 71);
    app(|mixer| {
        assert_eq!(mixer.live.as_ref().unwrap().activity.blocks, 1);
        assert_eq!(recording(mixer), Recording::Idle);
        mixer.live = None;
        mixer.note.clear();
    });
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    assert_eq!(
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
        3 * 256
    );
    if directory.is_none() {
        std::fs::remove_file(path).unwrap();
    }
}
