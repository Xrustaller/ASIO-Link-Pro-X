use super::start_test_daw;
use crate::daw;
use asio_link_host::{invite::Invite, multi::Remote, probe::Probe};
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn invite(probe: &Probe) -> Invite {
    let stream = probe.stream();
    Invite {
        key: stream.add_peer(500).unwrap(),
        channels: stream.width() as u32,
        frames: stream.frames() as u32,
        rate: stream.rate(),
        profile: daw::direct(stream.width()),
    }
}

// Unlike the primary DAW, a secondary client reserves its pipe at
// CreateInstance. Replace that pipe before IASIO::init on the same COM object.
pub(super) fn first_init(exe: &Path) {
    for mode in ["secondary", "secondary_gap", "secondary_busy"] {
        let mut probe = Probe::new(daw::direct(32).main).unwrap();
        let first = invite(&probe);
        let ticket = first.publish(exe).unwrap();
        let (mut child, marker, deadline) = start_test_daw(exe, mode);
        let expect_failed_init = |child: &mut std::process::Child| {
            std::fs::remove_file(&marker).unwrap();
            while !marker.exists() {
                assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        assert_eq!(probe.stream().peer_status(first.key), Some(3));
        assert!(probe.request_buffer_size(512));
        probe.request_rate(44100);
        let (activity, mut previous) = probe.stream().poll_for_restart(None).unwrap();
        assert!(activity.reset && previous.is_some());
        drop(ticket);
        probe = probe.reopen(daw::direct(32).main).unwrap();
        if mode == "secondary_gap" {
            // No invitation is readable on the first attempt. The client
            // must reject stale queries, then allow init on the same object.
            drop(previous.take());
            expect_failed_init(&mut child);
        }
        let next = invite(&probe);
        let _ticket = next.publish(exe).unwrap();
        if let Some(old) = previous.as_mut() {
            // The old pipe stays open until the new session renders audio.
            old.replacement(next.rate as u32, next.frames);
        }
        if mode == "secondary_busy" {
            // A live previous pipe must not mask a failed replacement claim.
            let other = Remote::reserve(
                next.key,
                next.channels as usize,
                next.frames as usize,
                next.rate,
                &next.profile.main,
            )
            .unwrap();
            expect_failed_init(&mut child);
            assert_eq!(probe.stream().peer_status(next.key), Some(3));
            drop(other);
        }
        std::fs::remove_file(&marker).unwrap();
        while probe.stream().peer_status(next.key) != Some(1) {
            assert!(Instant::now() < deadline && child.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(probe.measure(2).unwrap()[32 + 7], 0.5, "{mode}");
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{mode}: client did not release its COM object");
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(child.wait().unwrap().success());
        assert_eq!(probe.stream().peer_status(next.key), Some(2));
    }
}
