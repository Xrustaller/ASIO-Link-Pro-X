use super::*;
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
#[ignore = "local timing, no audio devices"]
fn measure_direct_roundtrip() {
    for (channels, frames) in [(32, 64), (32, 256), (64, 256)] {
        let mut peer = Peer::new(channels, frames, 48000., Some(0)).unwrap();
        peer.primary = true;
        let mut remote = Remote::open(
            peer.key,
            channels,
            frames,
            48000.,
            &direct_profile(channels),
        )
        .unwrap();
        let input = vec![0.25; channels * frames];
        let mut output = vec![0.; input.len()];
        let mut capture = vec![0.; 32 * frames];
        let mut mask = u32::MAX;
        let mut times = [0; 9];
        // Nine trials per stage. Index 4 after sorting is the median.
        let mut stage_ns = [[0u128; 9]; 3];
        for (trial, time) in times.iter_mut().enumerate() {
            let start = Instant::now();
            for block in 0..512 {
                let before_publish = Instant::now();
                peer.publish(
                    &input,
                    None,
                    Callback {
                        half: block % 2,
                        direct: 1,
                        ..Default::default()
                    },
                    None,
                );
                let before_process = Instant::now();
                assert!(remote
                    .process(|_, src, dst| dst.copy_from_slice(src))
                    .unwrap());
                let before_collect = Instant::now();
                assert!(!peer.collect(
                    start,
                    &mut output,
                    Some(Capture {
                        samples: &mut capture,
                        channel_mask: &mut mask
                    }),
                    None
                ));
                let after_collect = Instant::now();
                stage_ns[0][trial] += (before_process - before_publish).as_nanos();
                stage_ns[1][trial] += (before_collect - before_process).as_nanos();
                stage_ns[2][trial] += (after_collect - before_collect).as_nanos();
            }
            *time = start.elapsed().as_nanos() / 512;
        }
        assert!(output.iter().all(|&x| x == 0.25 * 512. * 9.));
        assert!(capture.iter().all(|&x| x == 0.));
        times.sort_unstable();
        println!(
            "{channels} channels x {frames}: {} ns/block [publish, process, collect] {:?}",
            times[4],
            stage_ns.map(|mut stage_times| {
                stage_times.sort();
                stage_times[4] / 512
            })
        );
    }
}

#[test]
#[ignore = "local timing of an additional ASIO client without audio devices"]
fn measure_mix_roundtrip() {
    for frames in [64, 256, 512] {
        for lanes in [2, 32] {
            let mut profile = direct_profile(32);
            for channel in 0..lanes {
                profile
                    .set(asio_link_core::oas::Route {
                        group: 3,
                        bank: 1,
                        row: channel,
                        column: channel,
                        level: crate::UNITY_GAIN,
                    })
                    .unwrap();
            }
            let mut peer = Peer::new(32, frames, 48000., Some(0)).unwrap();
            let mut remote = Remote::open(peer.key, 32, frames, 48000., &profile).unwrap();
            let input = vec![0.25; 32 * frames];
            let mut output = vec![0.; input.len()];
            let mut mix = output.clone();
            let mut times = [0; 9];
            let repeats = 65536 / frames;
            for time in &mut times {
                let start = Instant::now();
                for _ in 0..repeats {
                    peer.publish(&input, None, Callback::default(), None);
                    assert!(remote
                        .process(|_, src, dst| dst.copy_from_slice(src))
                        .unwrap());
                    assert!(!peer.collect(
                        start,
                        &mut output,
                        Some(Capture {
                            samples: &mut mix,
                            channel_mask: &mut 0,
                        }),
                        None
                    ));
                }
                *time = start.elapsed().as_nanos() / repeats as u128;
                let split = usize::from(lanes) * frames;
                assert_eq!(&mix[..split], &input[..split]);
                assert!(mix[split..].iter().all(|&x| x == 0.));
            }
            times.sort_unstable();
            println!("32,{frames},mix{lanes},{}", times[4]);
        }
    }
}

#[test]
fn passthrough_requires_exact_routes_and_no_looper() {
    use asio_link_core::oas::Route;
    let peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    let reserve = |routing: &Profile| Remote::reserve(peer.key, 2, 64, 48000., routing).unwrap();
    for (group, bank, level) in [
        (1, 0, 128),
        (1, 0, -1),
        (1, 1, 256),
        (2, 0, 256),
        (2, 1, 256),
        (3, 0, 256),
        (3, 1, 256),
    ] {
        let mut profile = direct_profile(2);
        profile
            .set(Route {
                group,
                bank,
                row: 0,
                column: 0,
                level,
            })
            .unwrap();
        assert!(!reserve(&profile).passthrough);
    }
    let mut remote = reserve(&direct_profile(2));
    assert!(remote.passthrough);
    remote.set_looper(&return_profile()).unwrap();
    assert!(!remote.passthrough);
}

#[test]
fn passthrough_matches_full_mix_bit_for_bit() {
    for channels in [2, 32, 64] {
        let frames = 64;
        let input: Vec<_> = (0..channels * frames)
            .map(|i| {
                [
                    -0.,
                    0.,
                    -1.5,
                    0.125,
                    f64::from_bits(1),
                    f64::INFINITY,
                    f64::NAN,
                ][i % 7]
            })
            .collect();
        let run = |fast| {
            let mut peer = Peer::new(channels, frames, 48000., Some(0)).unwrap();
            let mut remote = Remote::open(
                peer.key,
                channels,
                frames,
                48000.,
                &direct_profile(channels),
            )
            .unwrap();
            assert!(remote.passthrough);
            remote.passthrough = fast;
            let mut bits = Vec::new();
            let speakers = vec![0.75; 32 * frames];
            for half in 0..2 {
                peer.publish(
                    &input,
                    Some(&speakers),
                    Callback {
                        half,
                        direct: 1,
                        ..Default::default()
                    },
                    None,
                );
                assert!(remote
                    .process(|_, src, dst| {
                        bits.extend(src.iter().map(|x| x.to_bits()));
                        dst.copy_from_slice(&input);
                    })
                    .unwrap());
                let pipe = &peer.pipe;
                bits.extend((pipe.output_offset()..pipe.loop_in_offset()).map(|i| pipe.get(i)));
            }
            bits
        };
        assert_eq!(run(true), run(false));
    }
}

#[test]
fn direct_and_routed_returns_share_no_stale_audio() {
    use asio_link_core::oas::Route;
    const BLOCK_FRAMES: usize = 64;
    let mut peer = Peer::new(32, BLOCK_FRAMES, 48000., Some(0)).unwrap();
    let input: Vec<_> = (0..32 * BLOCK_FRAMES)
        .map(|i| [-0., 0.125, -0.75, 1.5][i % 4])
        .collect();
    let speakers = vec![0.25; 32 * BLOCK_FRAMES];
    let loop_in = vec![0.5; LOOP_CHANNELS * BLOCK_FRAMES];
    let bits = |xs: &[f64]| xs.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    for routed in [true, false, true] {
        let mut profile = direct_profile(32);
        let mut route = |group, bank| {
            profile
                .set(Route {
                    group,
                    bank,
                    row: 0,
                    column: 0,
                    level: crate::UNITY_GAIN,
                })
                .unwrap()
        };
        if routed {
            route(2, 0);
            route(3, 1);
            route(4, 0);
            route(5, 1);
        }
        let mut remote = Remote::reserve(peer.key, 32, BLOCK_FRAMES, 48000., &profile).unwrap();
        if routed {
            remote.set_looper(&profile).unwrap();
        }
        remote.enable().unwrap();
        for half in 0..2 {
            let wdm = (routed && half == 0).then_some(speakers.as_slice());
            peer.publish(
                &input,
                wdm,
                Callback {
                    half,
                    direct: 1,
                    ..Default::default()
                },
                Some(&loop_in),
            );
            let mut expected = input.clone();
            for (i, x) in expected.iter_mut().enumerate() {
                *x += if i < BLOCK_FRAMES && wdm.is_some() {
                    0.25
                } else {
                    0.
                };
                if routed && i < BLOCK_FRAMES {
                    *x += 0.5;
                }
            }
            assert!(remote
                .process(|_, src, dst| {
                    assert_eq!(bits(src), bits(&expected));
                    dst.copy_from_slice(src);
                    dst[1] = -0.;
                })
                .unwrap());
            expected[1] = 0.;
            let mut output = vec![0.; 32 * BLOCK_FRAMES];
            peer.pipe
                .receive(peer.pipe.output_offset(), &mut output, false);
            assert_eq!(bits(&output), bits(&expected));
            output.fill(0.125);
            let mut capture = vec![0.125; 32 * BLOCK_FRAMES];
            let mut mask = u32::MAX;
            let mut feedback = vec![0.; LOOP_CHANNELS * BLOCK_FRAMES];
            assert!(!peer.collect(
                Instant::now(),
                &mut output,
                Some(Capture {
                    samples: &mut capture,
                    channel_mask: &mut mask
                }),
                Some(&mut feedback)
            ));
            for i in 0..32 * BLOCK_FRAMES {
                assert_eq!(output[i].to_bits(), (0.125 + expected[i]).to_bits());
                let sample = if routed && i < BLOCK_FRAMES {
                    expected[i]
                } else {
                    0.
                };
                assert_eq!(capture[i].to_bits(), (0.125 + sample).to_bits());
                assert_eq!(feedback[i].to_bits(), sample.to_bits());
            }
        }
    }
}

#[test]
fn shared_mix_clears_once_and_skips_only_confirmed_silent_returns() {
    const BLOCK_FRAMES: usize = 64;
    let mut peer = Peer::new(32, BLOCK_FRAMES, 48000., Some(0)).unwrap();
    let mut direct = Peer::new(32, BLOCK_FRAMES, 48000., Some(0)).unwrap();
    let mut passthrough =
        Remote::open(direct.key, 32, BLOCK_FRAMES, 48000., &direct_profile(32)).unwrap();
    let mut routed = Remote::open(peer.key, 32, BLOCK_FRAMES, 48000., &return_profile()).unwrap();
    let input = [0.; 32 * BLOCK_FRAMES];
    let mut output = input;
    let mut mix = [0.75; 32 * BLOCK_FRAMES];
    for (block, contributions) in [0, 2, 0, 1].into_iter().enumerate() {
        let mut mask = 0;
        let prior = mix;
        direct.publish(&input, None, Callback::default(), None);
        assert!(passthrough.process(|_, _, _| {}).unwrap());
        assert!(!direct.collect(
            Instant::now(),
            &mut output,
            Some(Capture {
                samples: &mut mix,
                channel_mask: &mut mask
            }),
            None
        ));
        assert_eq!(mask, 0);
        assert_eq!(mix, prior);
        for i in 0..contributions {
            peer.publish(&input, None, Callback::default(), None);
            assert!(routed.process(|_, _, out| out[0] = 0.125).unwrap());
            assert!(!peer.collect(
                Instant::now(),
                &mut output,
                Some(Capture {
                    samples: &mut mix,
                    channel_mask: &mut mask
                }),
                None
            ));
            assert_eq!(mask, 1);
            assert_eq!(mix[0], 0.125 * (i + 1) as f64, "block {block}");
            assert!(mix[1..].iter().all(|&x| x == 0.));
        }
    }
    // Replace a direct client with one that really routes to MIX. Activation
    // cannot inherit the prior client's silent bank hint.
    drop(passthrough);
    let mut next = Remote::open(direct.key, 32, BLOCK_FRAMES, 48000., &return_profile()).unwrap();
    direct.publish(&input, None, Callback::default(), None);
    assert!(next.process(|_, _, out| out[0] = 0.5).unwrap());
    let mut mask = 0;
    assert!(!direct.collect(
        Instant::now(),
        &mut output,
        Some(Capture {
            samples: &mut mix,
            channel_mask: &mut mask
        }),
        None
    ));
    assert_eq!(mask, 1);
    assert_eq!(mix[0], 0.5);
}

#[test]
fn mix_returns_union_both_banks_and_preserve_legacy_clients() {
    const FRAMES: usize = 64;
    let make_peer = |routes: &[(u8, u8)]| {
        let mut profile = direct_profile(2);
        for &(bank, row) in routes {
            profile
                .set(asio_link_core::oas::Route {
                    group: 3,
                    bank,
                    row,
                    column: 0,
                    level: crate::UNITY_GAIN,
                })
                .unwrap();
        }
        let peer = Peer::new(2, FRAMES, 48000., Some(0)).unwrap();
        // A previous owner left audio in every MIX channel.
        peer.pipe.send(peer.pipe.mix_offset(), &[0.75; 32 * FRAMES]);
        let remote = Remote::open(peer.key, 2, FRAMES, 48000., &profile).unwrap();
        (peer, remote)
    };
    let mut first = make_peer(&[(0, 0), (1, 31)]);
    let mut second = make_peer(&[(1, 30), (1, 31)]);
    first.0.to_input = true;
    let mut mix = [0.75; 32 * FRAMES];
    for (include_first, legacy) in [(true, false), (false, false), (true, true)] {
        let mut mask = 0;
        let mut collect = |(peer, remote): &mut (Peer, Remote)| {
            peer.publish(&[0.125; 2 * FRAMES], None, Callback::default(), None);
            assert!(remote.process(|_, _, out| out.fill(0.25)).unwrap());
            // A legacy host reads every plane even on the first return.
            let mut raw = [0.; 32 * FRAMES];
            peer.pipe.receive(peer.pipe.mix_offset(), &mut raw, false);
            assert!(raw[FRAMES..30 * FRAMES].iter().all(|&x| x == 0.));
            if legacy {
                // Emulate the flags a legacy client publishes after writing.
                peer.pipe.put(CLIENT_FLAGS, OWNER_EVENT);
            }
            let capture = Some(Capture {
                samples: &mut mix,
                channel_mask: &mut mask,
            });
            let mut out = [0.; 2 * FRAMES];
            if peer.to_input {
                assert!(!peer.collect_input(Instant::now(), &mut out, capture, None, true));
            } else {
                assert!(!peer.collect(Instant::now(), &mut out, capture, None));
            }
        };
        if include_first {
            collect(&mut first);
        }
        collect(&mut second);
        let expected = if legacy {
            u32::MAX
        } else {
            0xc000_0000 | u32::from(include_first)
        };
        assert_eq!(mask, expected);
        for (i, lane) in mix.as_chunks::<FRAMES>().0.iter().enumerate() {
            let sample = match i {
                0 if include_first => 0.125,
                31 if include_first => 0.5,
                30 | 31 => 0.25,
                _ => 0.,
            };
            assert_eq!(lane, &[sample; FRAMES]);
        }
    }
}

#[test]
fn routed_silent_capture_clears_previous_owner_without_losing_speakers() {
    use asio_link_core::oas::Route;
    const BLOCK_FRAMES: usize = 64;
    let mut peer = Peer::new(32, BLOCK_FRAMES, 48000., Some(0)).unwrap();
    let mut profile = direct_profile(32);
    profile
        .set(Route {
            group: 2,
            bank: 0,
            row: 0,
            column: 0,
            level: crate::UNITY_GAIN,
        })
        .unwrap();
    let mut client = Remote::reserve(peer.key, 32, BLOCK_FRAMES, 48000., &profile).unwrap();
    client.set_looper(&return_profile()).unwrap();
    client.enable().unwrap();
    let first = peer.pipe.mix_offset();
    peer.pipe.send(first, &[0.75; 32 * BLOCK_FRAMES]);
    let mut mix = [0.125; 32 * BLOCK_FRAMES];
    for half in 0..2 {
        assert_eq!(peer.pipe.get(CLIENT_FLAGS) & SILENT_CAPTURE, 0);
        peer.publish(
            &[0.; 32 * BLOCK_FRAMES],
            Some(&[0.25; 32 * BLOCK_FRAMES]),
            Callback {
                half,
                ..Default::default()
            },
            Some(&[0.; LOOP_CHANNELS * BLOCK_FRAMES]),
        );
        assert!(client
            .process(|_, src, dst| dst.copy_from_slice(src))
            .unwrap());
        assert_ne!(peer.pipe.get(CLIENT_FLAGS) & SILENT_CAPTURE, 0);
        // A host without SILENT_CAPTURE support reads the bank regardless.
        assert!((first..first + mix.len()).all(|i| peer.pipe.get(i) == 0));
        let mut mask = 0;
        let mut output = [0.; 32 * BLOCK_FRAMES];
        assert!(!peer.collect(
            Instant::now(),
            &mut output,
            Some(Capture {
                samples: &mut mix,
                channel_mask: &mut mask,
            }),
            None,
        ));
        assert_eq!(mask, 0);
        assert!(mix.iter().all(|&x| x == 0.125));
        assert!(output[..BLOCK_FRAMES].iter().all(|&x| x == 0.25));
        client.pause();
        client.enable().unwrap();
    }
}

#[test]
fn only_short_realtime_waits_get_a_bounded_wake_margin() {
    for (remaining, delay) in [
        (0, 0),
        (500, 500),
        (501, 201),
        (2000, 1700),
        (2999, 2699),
        (3000, 3000),
        (5000, 5000),
    ] {
        assert_eq!(
            timer_delay(Duration::from_micros(remaining), false),
            Duration::from_micros(delay)
        );
    }
}

#[test]
fn published_return_does_not_need_the_following_event() {
    // Use a full timer wait with no early wake-up. The client was
    // preempted between FINISHED and SetEvent while we armed the timer.
    let peer = Peer::new(2, 1024, 48000., None).unwrap();
    let pipe = &peer.pipe;
    pipe.put(CLAIM, CLAIM_ACTIVE);
    pipe.put(FINISHED, 1);
    let waiting = &peer.return_wait;
    assert!(waiting.wait(pipe, 1, Instant::now(), false, 0));
    assert!(waiting.wait(pipe, 1, Instant::now(), true, 0));
    let expired = Instant::now() - Duration::from_secs(1);
    assert!(!waiting.wait(pipe, 1, expired, false, 0));
}

#[test]
fn delayed_done_event_cannot_acknowledge_the_next_block() {
    let mut peer = Peer::new(2, 32, 48000., None).unwrap();
    let mut client = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
    let mut output = [0.; 64];
    let publish = |peer: &mut Peer, value| {
        peer.publish(&[value; 64], None, Callback::default(), None);
    };
    let respond = |client: &mut Remote| {
        assert!(client
            .process(|_, input, out| out.copy_from_slice(input))
            .unwrap());
    };

    publish(&mut peer, 0.75);
    respond(&mut client);
    // FINISHED can be consumed without draining the corresponding event.
    assert!(!peer.collect(Instant::now(), &mut output, None, None));
    assert_eq!(output, [0.75; 64]);
    output.fill(0.);
    publish(&mut peer, 0.5);
    assert!(peer.collect(Instant::now(), &mut output, None, None));
    assert_eq!(output, [0.; 64]);
    respond(&mut client);
    publish(&mut peer, 0.25);
    respond(&mut client);
    assert!(!peer.collect(Instant::now(), &mut output, None, None));
    assert_eq!(output, [0.25; 64]);
}

#[test]
fn submillisecond_returns_without_a_timer_use_the_original_deadline() {
    let peer = Peer::new(2, 64, 96000., None).unwrap();
    let pipe = &peer.pipe;
    let budget = return_budget(64, 96000.);
    let fallback = ReturnWait::Realtime {
        budget,
        timer: None,
    };
    // The client publishes FINISHED before signalling the auto-reset event.
    // A sub-ms timeout must still observe that publication without a timer.
    pipe.put(CLAIM, CLAIM_ACTIVE);
    pipe.put(FINISHED, 1);
    assert!(fallback.wait(pipe, 1, Instant::now(), false, 0));
    assert!(fallback.wait(pipe, 1, Instant::now(), true, 0));

    pipe.put(CLAIM, CLAIM_PAUSED);
    assert!(!fallback.wait(pipe, 1, Instant::now(), false, 0));
    pipe.put(CLAIM, CLAIM_ACTIVE);
    assert!(!fallback.wait(pipe, 2, Instant::now(), true, 0));
    signal(&pipe.done);
    assert!(!fallback.wait(pipe, 2, Instant::now() - budget, true, 0));
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&pipe.done), 0) },
        WAIT_OBJECT_0
    );
}

#[test]
fn short_timer_advance_is_scoped_to_the_late_peer_and_resets_on_return() {
    for (us, expected) in [
        (0, 0),
        (29, 29),
        (30, 30),
        (31, 30),
        (330, 30),
        (333, 33),
        (500, 200),
        (501, 201),
        (3000, 3000),
    ] {
        assert_eq!(
            timer_delay(Duration::from_micros(us), true),
            Duration::from_micros(expected)
        );
    }
    let mut peer = Peer::new(2, 64, 96000., None).unwrap();
    let mut client = Remote::open(peer.key, 2, 64, 96000., &direct_profile(2)).unwrap();
    let mut output = [0.; 128];
    assert!(!peer.missed_last_return);
    peer.publish(&[0.; 128], None, Callback::default(), None);
    assert!(peer.collect(
        Instant::now() - Duration::from_secs(1),
        &mut output,
        None,
        None
    ));
    assert!(peer.missed_last_return);
    assert!(client.process(|_, _, dst| dst.fill(1.)).unwrap());
    peer.publish(&[0.; 128], None, Callback::default(), None);
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
        windows::Win32::Foundation::WAIT_TIMEOUT
    );
    assert!(client.process(|_, _, dst| dst.fill(0.25)).unwrap());
    assert!(!peer.collect(Instant::now(), &mut output, None, None));
    assert!(!peer.missed_last_return);
    assert_eq!(output, [0.25; 128]);
}

#[test]
fn late_input_never_replays_or_starves_a_ready_primary() {
    let profile = direct_profile(2);
    let mut input = Peer::new(2, 64, 96000., None).unwrap();
    input.to_input = true;
    let mut source = Remote::open(input.key, 2, 64, 96000., &profile).unwrap();
    let mut primary = Peer::new(2, 64, 96000., None).unwrap();
    primary.primary = true;
    let mut daw = Remote::open(primary.key, 2, 64, 96000., &profile).unwrap();
    let expired = Instant::now() - Duration::from_secs(1);
    for i in 0..5 {
        let mut mix = [0.; 128];
        mix[0] = 0.5;
        input.publish(&mix, None, Callback::default(), None);
        if i == 4 {
            assert!(source.process(|_, _, out| out[64] = 0.25).unwrap());
        }
        assert_eq!(
            input.collect_input(expired, &mut mix, None, None, true),
            i != 4
        );
        primary.publish(&mix, None, Callback::default(), None);
        assert!(daw.process(|_, src, out| out.copy_from_slice(src)).unwrap());
        let mut out = [0.; 128];
        assert!(!primary.collect(expired, &mut out, None, None));
        assert_eq!([out[0], out[64]], [0.5, if i == 4 { 0.25 } else { 0. }]);
        if i == 2 {
            // Advance during primary work. The next request gets the full budget.
            assert!(source.process(|_, _, out| out[64] = 1.).unwrap());
        }
        input.check_input_recovery(expired);
        assert_eq!(input.input_misses, [1, 2, 0, 1, 0][i]);
        if matches!(i, 0 | 1 | 3) {
            assert!(source.process(|_, _, out| out[64] = 1.).unwrap());
        }
    }
    input.input_misses = 2;
    source.pause();
    let mut mix = [0.; 128];
    input.publish(&mix, None, Callback::default(), None);
    assert!(!input.collect_input(expired, &mut mix, None, None, true));
    assert_eq!(input.input_misses, 0);
    source.enable().unwrap();
    input.publish(&mix, None, Callback::default(), None);
    assert!(input.collect_input(expired, &mut mix, None, None, false));
    assert_eq!(input.input_misses, 0);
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
fn primary_slot_checks_are_bounded_and_reset_on_a_new_request() {
    let mut peer = Peer::new(2, 32, 48000., None).unwrap();
    peer.primary = true;
    let mut daw = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
    let mut output = [0.; 64];
    let expired = Instant::now() - Duration::from_secs(1);
    let meta = Callback::default();
    peer.publish(&[0.75; 64], None, meta, None);
    assert!(peer.collect(expired, &mut output, None, None));
    let sequence = peer.sequence;
    let input = [0.25; 64];
    signal(&peer.pipe.done);
    // Keep the admission window open independently of test scheduling.
    let start = Instant::now() + Duration::from_secs(1);
    for pass in 1..=64 {
        peer.publish(&input, None, meta, None);
        peer.retry_primary(start, &input, meta);
        assert_eq!(peer.busy_checks, pass.min(3));
        assert_eq!(peer.sequence, sequence);
        assert!(peer.collect(Instant::now(), &mut output, None, None));
    }
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
        WAIT_OBJECT_0
    );
    // An exhausted polling allowance must not prevent an immediate retry
    // if the old request finishes during the following callback.
    peer.publish(&input, None, meta, None);
    assert!(daw.process(|_, _, out| out.fill(0.75)).unwrap());
    peer.retry_primary(start, &input, meta);
    assert_eq!(peer.sequence, sequence + 1);
    assert_eq!(peer.busy_checks, 0);
    assert!(daw.process(|_, src, out| out.copy_from_slice(src)).unwrap());
    assert!(!peer.collect(expired, &mut output, None, None));
    assert_eq!(output, input);
}

#[test]
fn slot_checks_respect_the_original_cutoff_and_long_buffers() {
    let peer = Peer::new(2, 32, 48000., None).unwrap();
    peer.pipe.put(CLAIM, CLAIM_ACTIVE);
    let mut checks = 0;
    let short = return_budget(32, 48000.);
    let long = return_budget(256, 48000.);
    let past = Instant::now() - Duration::from_secs(1);
    let future = Instant::now() + Duration::from_secs(1);
    assert!(!deadline::slot_released(
        &peer.pipe,
        1,
        short,
        past,
        &mut checks
    ));
    assert!(!deadline::slot_released(
        &peer.pipe,
        1,
        long,
        future,
        &mut checks
    ));
    assert_eq!(checks, 0);
    peer.pipe.put(CLAIM, CLAIM_PAUSED);
    assert!(!deadline::slot_released(
        &peer.pipe,
        1,
        short,
        future,
        &mut checks
    ));
}

#[test]
fn primary_catching_up_during_a_block_gets_only_the_current_input() {
    let mut peer = Peer::new(2, 64, 96000., None).unwrap();
    peer.primary = true;
    let mut daw = Remote::open(peer.key, 2, 64, 96000., &direct_profile(2)).unwrap();
    let expired = Instant::now() - Duration::from_secs(2);
    let mut out = [0.125; 128];
    peer.publish(&[0.75; 128], None, Callback::default(), None);
    assert!(peer.collect(expired, &mut out, None, None));

    let meta = Callback {
        half: 1,
        direct: 1,
        stamp: 812,
        position: 64,
    };
    let input = [0.25; 128];
    peer.publish(&input, None, meta, None);
    peer.retry_primary(Instant::now(), &input, meta);
    assert_eq!(peer.sequence, 1);
    assert!(daw.process(|_, src, dst| dst.copy_from_slice(src)).unwrap());

    // Use a generous test budget so scheduling cannot decide eligibility.
    peer.return_wait = ReturnWait::Realtime {
        budget: Duration::from_secs(1),
        timer: None,
    };
    peer.retry_primary(Instant::now() - Duration::from_millis(101), &input, meta);
    assert_eq!(peer.sequence, 1);
    peer.retry_primary(Instant::now(), &input, meta);
    assert_eq!(peer.sequence, 2);
    assert!(daw
        .process(|block, src, dst| {
            assert_eq!(
                (block.half, block.direct, block.timestamp, block.position),
                (1, 1, 812, 64)
            );
            assert_eq!(src, input);
            dst.copy_from_slice(src);
        })
        .unwrap());
    peer.retry_primary(Instant::now(), &input, meta);
    assert_eq!(peer.sequence, 2);
    assert!(!peer.collect(expired, &mut out, None, None));
    assert_eq!(out, [0.375; 128]);
}

#[test]
fn primary_retry_respects_cancellation_and_the_shared_deadline() {
    let mut peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    let mut daw = Remote::open(peer.key, 2, 64, 48000., &direct_profile(2)).unwrap();
    let meta = Callback::default();
    let mut out = [0.125; 128];
    let input = [0.5; 128];
    let expired = Instant::now() - Duration::from_secs(2);
    for cancelled in [true, false] {
        peer.return_wait = ReturnWait::Fixed(Duration::ZERO);
        peer.primary = true;
        peer.publish(&input, None, meta, None);
        assert!(peer.collect(expired, &mut out, None, None));
        peer.publish(&input, None, meta, None);
        let sequence = peer.sequence;
        if cancelled {
            daw.pause();
            daw.enable().unwrap();
        } else {
            assert!(daw.process(|_, _, dst| dst.fill(0.75)).unwrap());
        }
        peer.retry_primary(Instant::now(), &input, meta);
        assert_eq!(peer.sequence, sequence);
        peer.return_wait = ReturnWait::Realtime {
            budget: Duration::from_secs(1),
            timer: None,
        };
        peer.primary = false;
        peer.retry_primary(Instant::now(), &input, meta);
        assert_eq!(peer.sequence, sequence);
        peer.primary = true;
        peer.retry_primary(Instant::now(), &input, meta);
        assert_eq!(peer.sequence, sequence + u64::from(!cancelled));
        signal(&peer.pipe.done);
        assert!(peer.collect(expired, &mut out, None, None));
        assert_eq!(out, [0.125; 128]);
        assert_eq!(
            unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
            WAIT_OBJECT_0
        );
    }
}

#[test]
fn stalled_primary_does_not_count_pause_or_disconnect_as_another_miss() {
    let profile = direct_profile(2);
    for disconnect in [false, true] {
        let mut peer = Peer::new(2, 64, 48000., None).unwrap();
        peer.primary = true;
        let mut daw = Some(Remote::open(peer.key, 2, 64, 48000., &profile).unwrap());
        let mut out = [0.125; 128];
        let expired = Instant::now() - Duration::from_secs(1);
        peer.publish(&[0.75; 128], None, Callback::default(), None);
        assert!(peer.collect(expired, &mut out, None, None));
        let outstanding = peer.sequence;

        // No more requests or waits while the primary owns the only slot.
        signal(&peer.pipe.done);
        for _ in 0..32 {
            peer.publish(&[0.5; 128], None, Callback::default(), None);
            assert!(peer.collect(Instant::now(), &mut out, None, None));
            assert_eq!(peer.sequence, outstanding);
        }
        assert_eq!(
            unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
            WAIT_OBJECT_0
        );

        // The client stops between the busy-slot check and collection.
        peer.publish(&[0.5; 128], None, Callback::default(), None);
        if disconnect {
            daw = None;
        } else {
            daw.as_mut().unwrap().pause();
        }
        assert!(!peer.collect(Instant::now(), &mut out, None, None));
        assert!(!peer.missed_last_return);
        assert_eq!(out, [0.125; 128]);

        let mut daw =
            daw.unwrap_or_else(|| Remote::reserve(peer.key, 2, 64, 48000., &profile).unwrap());
        daw.enable().unwrap();
        peer.publish(&[0.25; 128], None, Callback::default(), None);
        assert!(daw.process(|_, src, dst| dst.copy_from_slice(src)).unwrap());
        assert!(!peer.collect(expired, &mut out, None, None));
        assert_eq!(out, [0.375; 128]);
    }
}

#[test]
fn stalled_input_never_waits_again_for_an_unpublished_block() {
    let mut input = Peer::new(2, 256, 48000., None).unwrap();
    input.to_input = true;
    let mut remote = Remote::open(input.key, 2, 256, 48000., &direct_profile(2)).unwrap();
    let mut mix = [0.; 512];
    input.publish(&mix, None, Callback::default(), None);
    let sequence = input.sequence;
    let expired = Instant::now() - Duration::from_secs(1);
    assert!(input.collect_input(expired, &mut mix, None, None, true));

    // A live deadline and a stale auto-reset event make any accidental wait
    // observable without relying on elapsed time or scheduler precision.
    signal(&input.pipe.done);
    for _ in 0..32 {
        input.publish(&mix, None, Callback::default(), None);
        assert_eq!(input.sequence, sequence);
        assert!(input.collect_input(Instant::now(), &mut mix, None, None, true));
        input.check_input_recovery(Instant::now());
    }
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&input.pipe.done), 0) },
        WAIT_OBJECT_0
    );
    assert!(remote.process(|_, _, out| out.fill(1.)).unwrap());
    input.check_input_recovery(Instant::now());
    assert_eq!(input.input_misses, 0);
    assert!(mix.iter().all(|&x| x == 0.));
    input.publish(&mix, None, Callback::default(), None);
    assert!(remote.process(|_, _, out| out.fill(0.25)).unwrap());
    assert!(!input.collect_input(expired, &mut mix, None, None, true));
    assert!(mix.iter().all(|&x| x == 0.25));
}

#[test]
fn recovery_probe_for_fresh_requests_shares_the_original_deadline() {
    let expired = Instant::now() - Duration::from_secs(1);
    for (rate, frames, interval) in [(96000., 64, 16u8), (48000., 256, 8)] {
        let mut input = Peer::new(2, frames, rate, None).unwrap();
        input.to_input = true;
        let mut remote = Remote::open(input.key, 2, frames, rate, &direct_profile(2)).unwrap();
        let mut mix = vec![0.; frames * 2];
        input.publish(&mix, None, Callback::default(), None);
        assert!(input.collect_input(expired, &mut mix, None, None, true));
        // A late return between callbacks frees the slot but must never
        // extend the next block's deadline or enter its mix.
        for i in 0..=interval * 2 {
            assert!(remote.process(|_, _, out| out.fill(1.)).unwrap());
            input.publish(&mix, None, Callback::default(), None);
            assert!(input.collect_input(expired, &mut mix, None, None, true));
            signal(&input.pipe.done);
            input.check_input_recovery(expired);
            assert_eq!(input.sequence, u64::from(i) + 2);
            assert_eq!(input.input_misses, deadline::INPUT_BACKOFF + i % interval);
            assert_eq!(
                unsafe { WaitForSingleObject(handle(&input.pipe.done), 0) },
                WAIT_OBJECT_0
            );
        }
        assert!(mix.iter().all(|&x| x == 0.));
    }
}

#[test]
fn realtime_peers_share_the_callback_budget() {
    for rate in [44100., 48000., 96000.] {
        for frames in [64, 128, 256, 512] {
            let period = Duration::from_secs_f64(frames as f64 / rate);
            let budget = return_budget(frames, rate);
            assert!(budget >= period / 2 && budget <= period - period / 5);
            let mut peer = Peer::new(2, frames, rate, None).unwrap();
            let mut audio = vec![0.; 2 * frames];
            peer.pipe.put(CLAIM, CLAIM_ACTIVE);
            peer.publish(&audio, None, Callback::default(), None);
            // Even a signalled event must not renew an exhausted deadline.
            signal(&peer.pipe.done);
            assert!(peer.collect(Instant::now() - period, &mut audio, None, None));
            assert_eq!(
                unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
                WAIT_OBJECT_0
            );
        }
    }
}

#[test]
#[ignore = "local timing with simulated microphone, DAW and WDM"]
fn measure_daw_margin() {
    use crate::probe::Probe;
    let paced = std::env::var_os("ASIO_BENCH_PACED").is_some();
    for (rate, frames) in [
        (96000, 64),
        (48000, 64),
        (96000, 128),
        (48000, 128),
        (44100, 128),
        (96000, 256),
        (48000, 256),
    ] {
        let period = Duration::from_secs_f64(frames as f64 / rate as f64);
        for stalled in [true, false] {
            let mut bytes = direct_profile(32).bytes().to_vec();
            for record in bytes
                .as_chunks_mut::<{ asio_link_core::oas::RECORD_SIZE }>()
                .0
            {
                record[asio_link_core::oas::METADATA..].fill(0);
            }
            let probe = Probe::configured(Profile::parse(bytes).unwrap(), rate, frames).unwrap();
            let key = probe.stream().add_realtime_daw(false, false).unwrap();
            let remote = Remote::open(key, 32, frames, rate as f64, &direct_profile(32)).unwrap();
            let samples = std::env::var("ASIO_BENCH_BLOCKS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(100)
                .clamp(100, 10000);
            let mut metrics = Vec::with_capacity(samples);
            let mut lost = 0;
            let mut before = probe.stream().poll().unwrap().timing;
            std::thread::scope(|scope| {
                let mut probe = probe;
                let mut late = Some(remote);
                if !stalled {
                    let mut client = late.take().unwrap();
                    scope.spawn(move || {
                        while client
                            .process(|_, input, out| {
                                let start = Instant::now();
                                // Simulate a DAW consuming 40% of its period.
                                while start.elapsed() < period * 2 / 5 {
                                    std::hint::spin_loop();
                                }
                                out[0] = input[0] * 0.5;
                            })
                            .is_ok()
                        {}
                    });
                }
                for i in 0..samples + 5 {
                    let start = Instant::now();
                    let result = probe.measure(0).unwrap();
                    let timing = probe.stream().poll().unwrap().timing;
                    if i >= 5 {
                        // The probe places DRIVER OUT immediately after 32 HOST IN channels.
                        if !stalled && result[32] != 0.5 {
                            lost += 1;
                            assert!(
                                timing.missed > before.missed,
                                "unexpected mic return {}",
                                result[32]
                            );
                        }
                        let tail = timing.wdm_write + timing.output;
                        metrics.push((
                            timing.processing,
                            tail,
                            timing.missed - before.missed,
                            timing.overruns - before.overruns,
                        ));
                    }
                    before = timing;
                    if let Some(client) = &mut late {
                        // Acknowledge only after the callback, so each block waits.
                        assert!(client.process(|_, _, _| {}).unwrap());
                    }
                    if late.is_none() || paced {
                        std::thread::sleep(period.saturating_sub(start.elapsed()));
                    }
                }
                probe.stream().remove_peer(key).unwrap();
            });
            metrics.sort_unstable();
            // Spare microseconds after the whole callback at p95.
            let mut tails: Vec<_> = metrics.iter().map(|timing| timing.1).collect();
            tails.sort_unstable();
            let p95 = (samples * 95).div_ceil(100) - 1;
            let tail = tails[p95];
            let margin = period.as_micros() as i64 - metrics[p95].0 as i64;
            let missed: u64 = metrics.iter().map(|timing| timing.2).sum();
            let overruns: u64 = metrics.iter().map(|timing| timing.3).sum();
            if stalled {
                assert_eq!(missed, samples as u64);
            } else {
                assert_eq!(lost, missed);
            }
            println!("MARGIN {rate} {frames} {stalled} {margin} {tail} {missed} {overruns}");
        }
    }
}

#[test]
#[ignore = "local timing, no audio devices"]
fn measure_peer_deadlines() {
    let profile = return_profile();
    for rate in [44100., 48000., 96000.] {
        for frames in [64, 128, 256, 512] {
            let period = Duration::from_secs_f64(frames as f64 / rate);
            for count in [1, 3] {
                let mut peers = Vec::new();
                let mut workers = Vec::new();
                let new_peer = |index| {
                    let timeout = std::env::var_os("ASIO_BENCH_LEGACY").map(|_| {
                        let period_ms = period.as_secs_f64() * 1000.;
                        if index == 0 {
                            period_ms.ceil() as u32
                        } else {
                            period_ms.floor().max(1.) as u32
                        }
                    });
                    Peer::new(32, frames, rate, timeout).unwrap()
                };
                for index in 0..count {
                    let peer = new_peer(index);
                    let mut remote = Remote::open(peer.key, 32, frames, rate, &profile).unwrap();
                    workers.push(std::thread::spawn(move || {
                        while remote.process(|_, _, out| out[0] = 0.125).is_ok() {}
                    }));
                    peers.push(peer);
                }
                let src = vec![0.; 32 * frames];
                let mut dst = src.clone();
                let mut misses = 0;
                // Ignore the first five callbacks while worker threads start.
                for i in 0..105 {
                    let start = Instant::now();
                    for peer in &mut peers {
                        peer.publish(&src, None, Callback::default(), None);
                    }
                    for peer in &mut peers {
                        if peer.collect(start, &mut dst, None, None) && i >= 5 {
                            misses += 1;
                        }
                    }
                    std::thread::sleep(period.saturating_sub(start.elapsed()));
                }
                // Stop responding, releasing each slot only after the deadline.
                drop(peers);
                for worker in workers {
                    worker.join().unwrap();
                }
                let mut peers = Vec::new();
                for index in 0..count {
                    let peer = new_peer(index);
                    peer.pipe.put(CLAIM, CLAIM_ACTIVE);
                    peers.push(peer);
                }
                let mut times = Vec::new();
                for _ in 0..21 {
                    let start = Instant::now();
                    for peer in &mut peers {
                        peer.publish(&src, None, Callback::default(), None);
                    }
                    for peer in &mut peers {
                        assert!(peer.collect(start, &mut dst, None, None));
                        peer.pipe.put(FINISHED, peer.sequence);
                    }
                    times.push(start.elapsed());
                }
                times.sort();
                println!(
                    "BENCH {rate} {frames} {count} {} {} {} {} {misses}",
                    period.as_micros(),
                    times[10].as_micros(), // median of 21 trials
                    times[19].as_micros(), // nearest-rank p95
                    times.iter().filter(|&&elapsed| elapsed >= period).count()
                );
            }
        }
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
fn replacing_a_looper_client_during_publish_never_replays_its_feedback() {
    let profile = return_profile();
    for next_profile in [direct_profile(32), return_profile()] {
        let mut peer = Peer::new(32, 64, 48000., Some(0)).unwrap();
        let mut old = Remote::reserve(peer.key, 32, 64, 48000., &profile).unwrap();
        old.set_looper(&profile).unwrap();
        old.enable().unwrap();
        let input = vec![0.; 32 * 64];
        let mut out = input.clone();
        let mut feedback = vec![0.; LOOP_CHANNELS * 64];
        peer.publish(&input, None, Callback::default(), Some(&feedback));
        assert!(old.process(|_, _, dst| dst.fill(0.75)).unwrap());
        assert!(!peer.collect(Instant::now(), &mut out, None, Some(&mut feedback)));
        assert_eq!(feedback[0], 0.75);

        peer.publish(&input, None, Callback::default(), Some(&feedback));
        // Model the switch between the host sampling HAS_LOOPER and publishing
        // REQUEST. The replacement sees the previous sequence during enable.
        let request = peer.pipe.get(REQUEST);
        peer.pipe.put(REQUEST, peer.pipe.get(FINISHED));
        drop(old);
        let mut new = Remote::open(peer.key, 32, 64, 48000., &next_profile).unwrap();
        peer.pipe.put(REQUEST, request);
        assert_eq!(peer.pipe.get(LOOP_ACTIVE), 1);
        assert!(new.process(|_, _, dst| dst.fill(0.25)).unwrap());

        out.fill(0.);
        feedback.fill(0.125); // An independent client's contribution.
        assert!(!peer.collect(Instant::now(), &mut out, None, Some(&mut feedback)));
        assert!(out.iter().all(|&x| x == 0.25));
        assert_eq!(feedback[0], 0.125);
        assert!(feedback.iter().all(|&x| x == 0.125));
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
