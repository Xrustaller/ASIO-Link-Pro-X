use super::*;
pub(super) unsafe fn wait_flac(win: HWND) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while app(|a| a.finalizing.is_some()) {
        assert!(
            std::time::Instant::now() < deadline,
            "FLAC timer did not finish"
        );
        let mut msg = MSG::default();
        if PeekMessageW(&mut msg, Some(win), WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
            if msg.wParam.0 == devices::FINISH_TIMER {
                DispatchMessageW(&msg);
            }
        } else {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
#[inline(never)]
pub(super) unsafe fn close_during_sync(win: HWND) {
    use std::{sync::mpsc::sync_channel, time::Duration};
    let path = std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
    let (release, gate) = sync_channel(1);
    app(|a| {
        *a = App::new();
        let mut l = live::Live::simulated(empty_profile());
        l.jobs[0] = Some(
            l.mock()
                .record_with(&path, move |step| {
                    if step == asio_link_host::probe::RecordingIo::Sync {
                        gate.recv_timeout(Duration::from_secs(3)).unwrap();
                    }
                    Ok(())
                })
                .unwrap(),
        );
        l.pulse(64);
        a.live = Some(l);
    });
    let start = std::time::Instant::now();
    proc(win, WM_CLOSE, WPARAM(0), LPARAM(0));
    assert!(start.elapsed() < Duration::from_millis(250));
    assert!(IsWindow(Some(win)).as_bool());
    assert!(app(|a| a.finalizing.as_ref().unwrap().closing));
    release.send(()).unwrap();
    wait_flac(win);
    assert!(!IsWindow(Some(win)).as_bool());
    std::fs::remove_file(path).unwrap();
}
#[inline(never)]
pub(super) unsafe fn slow_recording(win: HWND) {
    use asio_link_host::probe::RecordingIo::{Sync, Write};
    use std::{
        sync::mpsc::sync_channel,
        time::{Duration, Instant},
    };
    let dir = std::env::var_os("ASIO_ONSET_DIR");
    let path = dir
        .as_ref()
        .map(|d| PathBuf::from(d).join("slow.flac"))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        });
    let (reached, wait) = sync_channel(2);
    let (release, gate) = sync_channel(2);
    app(|a| {
        a.probe = None;
        let mut l = live::Live::simulated(empty_profile());
        let mut first = true;
        l.jobs[0] = Some(
            l.mock()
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
            l.pulse(source);
        }
        a.live = Some(l);
    });
    assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), Write);
    let start = Instant::now();
    action(win, Action::Record);
    eprintln!("Stop recording during write: {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_millis(250));
    let responsive = || {
        assert_eq!(app(|a| recording(a)), Recording::Saving);
        let flow = app(|a| a.flow);
        action(win, Action::Flow);
        assert_ne!(flow, app(|a| a.flow));
        action(win, Action::Record);
        app(|a| {
            assert!(a.live.as_ref().unwrap().jobs[0].is_none());
            assert!(a.finalizing.is_some());
            a.live.as_mut().unwrap().pulse(67);
        });
    };
    responsive();
    release.send(()).unwrap();
    assert_eq!(wait.recv_timeout(Duration::from_secs(2)).unwrap(), Sync);
    responsive();
    release.send(()).unwrap();
    wait_flac(win);
    assert_eq!(app(|a| recording(a)), Recording::Idle);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
        3 * 256
    );
    if dir.is_none() {
        std::fs::remove_file(path).unwrap();
    }
    for failure in [Write, Sync] {
        let path =
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
        app(|a| {
            let l = a.live.as_mut().unwrap();
            l.jobs[0] = Some(
                l.mock()
                    .record_with(&path, move |stage| {
                        if stage == failure {
                            return Err(std::io::Error::other(format!("failure {stage:?}")));
                        }
                        Ok(())
                    })
                    .unwrap(),
            );
            l.pulse(64);
        });
        if failure == Write {
            let until = Instant::now() + Duration::from_secs(2);
            while app(|a| recording(a)) != Recording::Error {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
            live::tick(win, 71);
        } else {
            action(win, Action::Record);
        }
        wait_flac(win);
        app(|a| {
            assert_eq!(a.note, format!("FLAC · failure {failure:?}"));
            a.note.clear();
        });
        std::fs::remove_file(path).unwrap();
    }
    dropped_blocks_and_failed_sync(win);
    app(|a| a.live = None);
}

unsafe fn dropped_blocks_and_failed_sync(win: HWND) {
    use asio_link_host::probe::RecordingIo::{Sync, Write};
    use std::{sync::mpsc::sync_channel, time::Duration};
    let path = std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
    let (release, gate) = sync_channel(1);
    // Hold the first write until the callback has exhausted the recorder's
    // pool (at most 256 blocks). No disk timing or sleeps are involved.
    const SENT: u64 = 260;
    let lost = app(|a| {
        let l = a.live.as_mut().unwrap();
        let mut first = true;
        l.jobs[0] = Some(
            l.mock()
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
            l.pulse(64);
        }
        l.jobs[0].as_ref().unwrap().lost()
    });
    assert!(lost > 0 && lost < SENT);
    assert_eq!(app(|a| recording(a)), Recording::Drops);
    action(win, Action::Record);
    release.send(()).unwrap();
    wait_flac(win);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let samples = u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff;
    assert_eq!(samples, (SENT - lost) * 256);
    let warning = asio_link_host::local_format!(FMT_DROPPED_BLOCKS, lost);
    app(|a| {
        assert_eq!(recording(a), Recording::Idle);
        assert!(a.note.contains("failure Sync"), "{}", a.note);
        assert!(a.note.contains(&warning), "{} missing {warning}", a.note);
        a.note.clear();
    });
}

#[inline(never)]
pub(super) unsafe fn recording_stall(win: HWND) {
    let dir = std::env::var_os("ASIO_ONSET_DIR");
    let path = match &dir {
        Some(dir) => PathBuf::from(dir).join("stall.flac"),
        None => {
            std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()))
        }
    };
    app(|a| {
        a.probe = None;
        let mut l = live::Live::simulated(a.profile.clone());
        l.jobs[0] = Some(l.stream().record(&path).unwrap());
        for source in [64, 65, 66] {
            assert_eq!(l.pulse(source)[source - 32], 1.);
        }
        a.note.clear();
        a.live = Some(l);
    });
    live::tick(win, 71);
    app(|a| {
        assert_eq!(recording(a), Recording::Active);
        assert_eq!(a.live.as_ref().unwrap().activity.blocks, 3);
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    live::tick(win, 71);
    wait_flac(win);
    app(|a| {
        assert_eq!(recording(a), Recording::Idle);
        assert!(
            a.note.contains("Запись") && a.note.contains("нет блоков ASIO"),
            "{}",
            a.note
        );
        let l = a.live.as_mut().unwrap();
        assert!(l.started && l.waiting().is_none());
        assert_eq!(l.pulse(32)[32], 1.);
    });
    live::tick(win, 71);
    app(|a| {
        assert_eq!(a.live.as_ref().unwrap().activity.blocks, 1);
        assert_eq!(recording(a), Recording::Idle);
        a.live = None;
        a.note.clear();
    });
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    assert_eq!(
        u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
        3 * 256
    );
    if dir.is_none() {
        std::fs::remove_file(path).unwrap();
    }
}
