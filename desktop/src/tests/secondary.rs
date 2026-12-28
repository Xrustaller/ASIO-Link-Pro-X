use super::TestDaw;
use crate::daw;
use asio_link_host::{invite::Invite, multi::Remote, probe::Probe};
use std::path::Path;

const CLIENT_TIMEOUT_MS: u32 = 500;

fn invite(probe: &Probe) -> Invite {
    let stream = probe.stream();
    Invite {
        key: stream.add_peer(CLIENT_TIMEOUT_MS).unwrap(),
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
        let mut child = TestDaw::start(exe, mode);
        assert_eq!(probe.stream().peer_status(first.key), Some(3));
        assert!(probe.request_buffer_size(512));
        probe.request_rate(44100);
        let (activity, mut pending_reset) = probe.stream().poll_for_restart(None).unwrap();
        assert!(activity.reset && pending_reset.is_some());
        drop(ticket);
        probe = probe.reopen(daw::direct(32).main).unwrap();
        if mode == "secondary_gap" {
            // No invitation is readable on the first attempt. The client
            // must reject stale queries, then allow init on the same object.
            drop(pending_reset.take());
            child.next_marker();
        }
        let next = invite(&probe);
        let _ticket = next.publish(exe).unwrap();
        if let Some(reset) = pending_reset.as_mut() {
            // The old pipe stays open until the new session renders audio.
            reset.replacement(next.rate as u32, next.frames);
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
            child.next_marker();
            assert_eq!(probe.stream().peer_status(next.key), Some(3));
            drop(other);
        }
        child.acknowledge();
        child.wait_until("secondary client start", 2, || {
            probe.stream().peer_status(next.key) == Some(1)
        });
        assert_eq!(probe.measure(2).unwrap()[32 + 7], 0.5, "{mode}");
        child.finish();
        assert_eq!(probe.stream().peer_status(next.key), Some(2));
    }
}
