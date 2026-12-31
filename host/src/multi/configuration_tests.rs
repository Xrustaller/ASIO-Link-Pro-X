use super::*;

mod deadlines;
mod routing;
mod timing;

fn empty_profile() -> Profile {
    Profile::parse(crate::tests::profile_fixture(0xff)).unwrap()
}

fn return_profile() -> Profile {
    let mut profile = empty_profile();
    // Channel 1 from HOST OUT to MIX and LOOPER OUT.
    for group in [3, 5] {
        profile
            .set(asio_link_core::oas::Route {
                group,
                bank: 1,
                row: 0,
                column: 0,
                level: crate::UNITY_GAIN,
            })
            .unwrap();
    }
    profile
}

fn direct_profile(channels: usize) -> Profile {
    use asio_link_core::oas::Route;
    let mut profile = empty_profile();
    for channel in 0..channels as u8 {
        profile
            .set(Route {
                group: 1,
                bank: 0,
                row: channel,
                column: channel,
                level: crate::UNITY_GAIN,
            })
            .unwrap();
    }
    profile
}

#[test]
fn asio_control_wakes_and_close_never_publish_an_incomplete_return() {
    let mut peer = Peer::new(2, 32, 48000., Some(0)).unwrap();
    let mut remote = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
    peer.publish(&[1.; 64], None, Callback::default(), None);
    peer.notify(1 << crate::asio_message::LATENCIES_CHANGED);
    assert!(!remote
        .process_asio_until(|| false, |_, _| unreachable!())
        .unwrap());
    assert_eq!(
        remote.take_notices(),
        1 << crate::asio_message::LATENCIES_CHANGED
    );
    assert_eq!(remote.take_events(), (0, 0, 0));
    assert!(!remote
        .process_asio_until(|| true, |_, _| unreachable!())
        .unwrap());
    let result = remote.process_asio_until(
        || false,
        |_, audio| {
            let ClientAudio::Direct(_, mut dst) = audio else {
                panic!("identity route")
            };
            dst.write(1, &[1.; 32]);
            peer.pipe.put(CLOSED, 1);
        },
    );
    assert_eq!(result, Err(Error::Init));
    assert_eq!(peer.pipe.get(FINISHED), 0);
}

#[test]
fn repeated_format_changes_replace_payload_and_preserve_pending_notices() {
    let peer = Peer::new(2, 32, 48000., None).unwrap();
    let daw = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
    peer.notify(1 << 6);
    peer.replaced(44100, 512);
    peer.replaced(96000, 128);
    assert_eq!(daw.take_events(), (1 << 6 | 1 << 3, 96000, 128));
    peer.replaced(44100, 512);
    peer.replaced(48000, 32);
    assert_eq!(daw.take_events(), (1 << 3, 0, 0));
    assert_eq!(daw.take_events(), (0, 0, 0));
}

#[test]
fn closing_during_render_preserves_the_last_driver_notice_without_returning_audio() {
    for replacement in [
        None,
        Some((48000, 32)),
        Some((48000, 64)),
        Some((96000, 32)),
        Some((96000, 64)),
    ] {
        let mut peer = Peer::new(2, 32, 48000., None).unwrap();
        let mut daw = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
        peer.publish(&[0.5; 64], None, Callback::default(), None);
        let finished = daw.pipe.get(FINISHED);
        let result = daw.process(move |_, _, output| {
            output.fill(0.75);
            if let Some((rate, frames)) = replacement {
                peer.replaced(rate, frames);
            }
            drop(peer);
        });
        assert_eq!(daw.pipe.get(FINISHED), finished);
        if let Some((rate, frames)) = replacement {
            assert_eq!(result, Ok(false));
            let hz = if rate == 48000 { 0 } else { rate };
            let size = if frames == 32 { 0 } else { frames as i32 };
            assert_eq!(daw.take_events(), (1 << 3, hz, size));
        } else {
            assert_eq!(result, Err(Error::Init));
        }
        assert_eq!(daw.take_events(), (0, 0, 0));
        assert_eq!(
            daw.process(|_, _, _| panic!("closed stream")),
            Err(Error::Init)
        );
    }
}

#[test]
fn crashed_client_releases_exclusive_ownership() {
    const CHILD: &str = "ASIO_TEST_PEER_OWNER";
    let profile = direct_profile(2);
    if let Ok(arg) = std::env::var(CHILD) {
        let (key, mode) = arg.split_once(':').unwrap();
        let key = u128::from_str_radix(key, 16).unwrap().to_le_bytes();
        let attempt = Remote::reserve(key, 2, 64, 48000., &profile);
        if mode == "busy" {
            assert!(matches!(attempt, Err(Error::Busy)));
        } else {
            let mut client = attempt.unwrap();
            client.enable().unwrap();
            if mode == "paused" {
                client.pause();
            }
            // Exit without unwinding or running the client's Drop.
            std::process::exit(42);
        }
        return;
    }

    let mut peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    let key = peer.key;
    let child = |mode: &str| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "multi::configuration_tests::crashed_client_releases_exclusive_ownership",
            ])
            .env(CHILD, format!("{:032x}:{mode}", u128::from_le_bytes(key)))
            .output()
            .unwrap();
        let expected = if mode == "busy" { 0 } else { 42 };
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
    };
    let connect = || Remote::open(key, 2, 64, 48000., &profile).unwrap();
    let mut remote = connect();
    let mut out = [0.; 128];
    peer.publish(&[0.75; 128], None, Callback::default(), None);
    assert!(remote
        .process(|_, src, dst| dst.copy_from_slice(src))
        .unwrap());
    assert!(!peer.collect(Instant::now(), &mut out, None, None));
    assert_eq!(out, [0.75; 128]);
    child("busy");
    remote.pause();
    child("busy");
    drop(remote);
    assert_eq!(peer.state(), 2);

    child("running");
    assert_eq!(peer.state(), 1);
    // The failed client's unfinished request must not replay the 0.75 bank.
    peer.publish(&[0.5; 128], None, Callback::default(), None);
    let mut replacement = connect();
    out.fill(0.);
    assert!(peer.collect(Instant::now(), &mut out, None, None));
    assert_eq!(out, [0.; 128]);
    peer.publish(&[0.25; 128], None, Callback::default(), None);
    assert!(replacement
        .process(|_, src, dst| dst.copy_from_slice(src))
        .unwrap());
    assert!(!peer.collect(Instant::now(), &mut out, None, None));
    assert_eq!(out, [0.25; 128]);
    drop(replacement);
    child("paused");
    assert_eq!(peer.state(), 3);
    drop(connect());
    assert_eq!(peer.state(), 2);

    // The host can also reap a dead peer before its replacement starts.
    let now = Instant::now();
    let due =
        |peer: &mut Peer, check_time| Peer::owner_check_due(std::slice::from_mut(peer), check_time);
    for (i, mode) in ["running", "paused"].into_iter().enumerate() {
        child(mode);
        peer.publish(&[0.5; 128], None, Callback::default(), None);
        assert_eq!(
            peer.collect(Instant::now(), &mut out, None, None),
            mode == "running"
        );
        let check_time = now + Duration::from_secs(i as u64);
        assert_eq!(due(&mut peer, check_time), Some(key));
        let owner = ClientOwner::acquire(key).unwrap();
        owner.disconnect_if_abandoned(&mut peer);
        assert_eq!(peer.state(), 2);
        // A crash must stop consuming the callback budget and counting misses.
        peer.publish(&[0.5; 128], None, Callback::default(), None);
        assert!(!peer.collect(Instant::now(), &mut out, None, None));
        drop(owner);
    }
    // A replacement may win the race between selecting a key and probing it.
    child("paused");
    let check_time = now + Duration::from_secs(2);
    assert_eq!(due(&mut peer, check_time), Some(key));
    let mut active = connect();
    assert!(matches!(ClientOwner::acquire(key), Err(Error::Busy)));
    assert_eq!(peer.state(), 1);
    active.pause();
    assert_eq!(due(&mut peer, check_time), None);
    assert!(matches!(ClientOwner::acquire(key), Err(Error::Busy)));
    assert_eq!(peer.state(), 3);
}

#[test]
fn legacy_clients_remain_exclusive_and_interrupted_handoffs_can_resume() {
    let peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    let profile = direct_profile(2);
    let reserve = || Remote::reserve(peer.key, 2, 64, 48000., &profile);
    drop(reserve().unwrap());
    for state in [1, 3] {
        peer.pipe.put(CLAIM, state);
        assert!(matches!(reserve(), Err(Error::Busy)));
        assert_eq!(peer.state(), state);
    }
    for flags in [CANCELLED, CANCELLED | OWNER_EVENT] {
        peer.pipe.put(CLAIM, CLAIM_HANDOFF);
        peer.pipe.put(CLIENT_FLAGS, flags);
        drop(reserve().unwrap());
        assert_eq!(peer.state(), 2);
        assert_eq!(peer.pipe.get(CLIENT_FLAGS), CANCELLED);
    }
}

#[test]
fn pause_discards_only_unprocessed_returns() {
    let profile = return_profile();
    for frames in [64, 128, 256] {
        let mut peer = Peer::new(32, frames, 48000., Some(0)).unwrap();
        let key = peer.key;
        let connect = || {
            let mut remote = Remote::reserve(key, 32, frames, 48000., &profile).unwrap();
            remote.set_looper(&profile).unwrap();
            remote.enable().unwrap();
            remote
        };
        let mut daw = connect();
        let input = vec![0.; 32 * frames];
        let loop_in = vec![0.; 64 * frames];
        for (sequence, sample, completed) in [
            (1, Some(0.75), 1),
            (2, None, 1),
            (3, None, 1),
            (4, Some(0.25), 4),
            (5, Some(0.5), 5),
        ] {
            peer.publish(&input, None, Callback::default(), Some(&loop_in));
            if let Some(value) = sample {
                assert!(daw
                    .process(|block, _, out| {
                        assert_eq!(block.sequence, sequence);
                        out[0] = value
                    })
                    .unwrap());
            }
            match sequence {
                2 | 4 => {
                    for _ in 0..2 {
                        daw.pause();
                        daw.enable().unwrap();
                    }
                }
                3 => {
                    drop(daw);
                    daw = connect();
                }
                _ => {}
            }
            // The destination already contains another client's contribution.
            let mut out = vec![0.125; input.len()];
            let mut mix = out.clone();
            let mut mask = u32::MAX;
            let mut looping = vec![0.125; loop_in.len()];
            let missed = peer.collect(
                Instant::now(),
                &mut out,
                Some(Capture {
                    samples: &mut mix,
                    channel_mask: &mut mask,
                }),
                Some(&mut looping),
            );
            assert_eq!(
                [out[0], mix[0], looping[0]],
                [0.125 + sample.unwrap_or(0.); 3],
                "block {sequence}"
            );
            assert_eq!(missed, sample.is_none());
            assert_eq!(peer.completed(), completed);
        }
    }
}

#[test]
fn embedded_primary_preserves_timing_progress_and_other_clients() {
    let mut peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    peer.primary = true;
    let mut remote = Remote::reserve(peer.key, 2, 64, 48000., &direct_profile(2)).unwrap();
    peer.local = Some(Box::new(|block, input, output| {
        assert_eq!(
            (block.half, block.direct, block.timestamp, block.position),
            (1, 1, 987, 64)
        );
        if input[0] == 0. {
            return false;
        }
        for (out, sample) in output.iter_mut().zip(input) {
            *out += sample;
        }
        true
    }));
    let meta = Callback {
        half: 1,
        direct: 1,
        stamp: 987,
        position: 64,
    };
    let mut dst = [0.125; 128];
    assert!(!peer.render_local(meta, &[0.5; 128], &mut dst));
    assert_eq!(peer.completed(), 0);
    remote.enable().unwrap();
    assert!(!peer.render_local(meta, &[0.5; 128], &mut dst));
    assert!(peer.render_local(meta, &[0.; 128], &mut dst));
    assert_eq!(peer.completed(), 1);
    assert_eq!(peer.pipe.get(REQUEST), 0);
    remote.pause();
    assert!(!peer.render_local(meta, &[0.5; 128], &mut dst));
    assert_eq!(dst, [0.625; 128]);
    assert_eq!(peer.completed(), 1);
}

#[test]
fn supported_sizes_and_rates() {
    let mut capabilities = Capabilities {
        min: 64,
        max: 1024,
        step: -1,
        rates: 1 << RATES.iter().position(|&rate| rate == 48000).unwrap(),
    };
    assert!(
        capabilities.supports(48000.)
            && !capabilities.supports(44100.)
            && !capabilities.supports(f64::NAN)
    );
    assert!(capabilities.accepts(256) && !capabilities.accepts(257) && !capabilities.accepts(2048));
    capabilities.step = 16;
    assert!(capabilities.accepts(80) && !capabilities.accepts(81));
}

#[test]
fn missed_returns_exclude_paused_and_reject_stale_audio() {
    let mut peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    let mut out = [0.; 128];
    let mut mix = [0.; 32 * 64];
    for (claim, finish, miss) in [
        (0, false, false),
        (1, false, true),
        (1, true, true),
        (1, true, false),
        (2, false, false),
    ] {
        peer.pipe.put(CLAIM, claim);
        peer.publish(&[0.; 128], None, Callback::default(), None);
        if finish {
            peer.pipe.send(peer.pipe.output_offset(), &[0.5; 128]);
            peer.pipe.send(peer.pipe.mix_offset(), &[0.25; 64]);
            peer.pipe
                .put(CLIENT_FLAGS, HAS_CAPTURE_MASK | (1 << CAPTURE_MASK_SHIFT));
            peer.pipe.put(FINISHED, peer.sequence);
        }
        let mut mask = 0;
        let capture = Some(Capture {
            samples: &mut mix,
            channel_mask: &mut mask,
        });
        assert_eq!(peer.collect(Instant::now(), &mut out, capture, None), miss);
        assert_eq!(mask, u32::from(finish && !miss));
    }
    assert_eq!(out, [0.5; 128]);
    assert_eq!(mix[0], 0.25);
}

#[test]
fn separate_counts_and_rejected_change() {
    let mut peer = Peer::new(16, 64, 48000., Some(20)).unwrap();
    peer.primary = true;
    peer.widths(8, 16);
    peer.capabilities(Capabilities {
        min: 64,
        max: 512,
        step: -1,
        rates: 0,
    });
    let pipe = Pipe::open(peer.key, 16, 64, 48000., false).unwrap();
    assert_eq!(pipe.get(WIDTHS), 8 << 32 | 16);
    pipe.put(CLAIM, CLAIM_PAUSED);
    for (size, allowed, ok) in [(128, false, false), (123, true, false), (128, true, true)] {
        pipe.put(CHANGE, PENDING | (48000 << 32) | size);
        assert_eq!(peer.change(allowed), ok.then_some((48000, size as i32)));
        assert_eq!(pipe.get(CHANGE), if ok { BUSY } else { DECLINED });
    }
}
