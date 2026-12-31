use super::*;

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
        assert!(!reserve(&profile).mix.passthrough);
    }
    let mut remote = reserve(&direct_profile(2));
    assert!(remote.mix.passthrough);
    remote.set_looper(&return_profile()).unwrap();
    assert!(!remote.mix.passthrough);
}

#[test]
fn passthrough_matches_full_mix_bit_for_bit() {
    #[derive(Clone, Copy)]
    enum Transfer {
        FullMix,
        Planar,
        PerChannel,
    }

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
        let run = |transfer| {
            let mut peer = Peer::new(channels, frames, 48000., Some(0)).unwrap();
            let mut remote = Remote::open(
                peer.key,
                channels,
                frames,
                48000.,
                &direct_profile(channels),
            )
            .unwrap();
            assert!(remote.mix.passthrough);
            remote.mix.passthrough = !matches!(transfer, Transfer::FullMix);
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
                if matches!(transfer, Transfer::PerChannel) {
                    let mut samples = vec![0.; frames];
                    let processed = remote.process_asio_until(
                        || false,
                        |_, audio| {
                            let ClientAudio::Direct(src, mut dst) = audio else {
                                panic!("identity route")
                            };
                            for (channel, plane) in input.chunks_exact(frames).enumerate() {
                                src.read(channel, &mut samples);
                                bits.extend(samples.iter().map(|x| x.to_bits()));
                                dst.write(channel, plane);
                            }
                        },
                    );
                    assert!(processed.unwrap());
                } else {
                    assert!(remote
                        .process(|_, src, dst| {
                            bits.extend(src.iter().map(|x| x.to_bits()));
                            dst.copy_from_slice(&input);
                        })
                        .unwrap());
                }
                let pipe = &peer.pipe;
                bits.extend((pipe.output_offset()..pipe.loop_in_offset()).map(|i| pipe.get(i)));
            }
            bits
        };
        let full = run(Transfer::FullMix);
        assert_eq!(run(Transfer::Planar), full);
        assert_eq!(run(Transfer::PerChannel), full);
    }
}

#[test]
fn returning_to_direct_io_clears_the_entire_previous_planar_return() {
    const FRAMES: usize = 8;
    let mut peer = Peer::new(2, FRAMES, 48000., Some(0)).unwrap();
    let mut client = Remote::open(peer.key, 2, FRAMES, 48000., &direct_profile(2)).unwrap();
    let input = [0.25; 2 * FRAMES];
    let mut feedback = [0.; LOOP_CHANNELS * FRAMES];

    // Both direct calls write only channel 1. The planar callback in between
    // also writes channel 2, which must be silent again on the third block.
    for loop_requested in [false, true, false] {
        peer.publish(&input, None, Callback::default(), None);
        if loop_requested {
            // The host may have read HAS_LOOPER from the previous owner.
            peer.pipe.put(LOOP_ACTIVE, 1);
            peer.pipe
                .send(peer.pipe.loop_out_offset(), &[1.; LOOP_CHANNELS * FRAMES]);
        }
        let processed = client.process_asio_until(
            || false,
            |_, audio| match audio {
                ClientAudio::Direct(source, mut output) => {
                    assert!(!loop_requested);
                    let mut samples = [0.; FRAMES];
                    source.read(0, &mut samples);
                    output.write(0, &samples);
                }
                ClientAudio::Mixed(source, output) => {
                    assert!(loop_requested);
                    output.copy_from_slice(source);
                }
            },
        );
        assert!(processed.unwrap());
        let mut output = [0.; 2 * FRAMES];
        assert!(!peer.collect(Instant::now(), &mut output, None, Some(&mut feedback)));
        assert_eq!(&output[..FRAMES], &[0.25; FRAMES]);
        let second_channel = if loop_requested { 0.25 } else { 0. };
        assert_eq!(&output[FRAMES..], &[second_channel; FRAMES]);
        assert_eq!(feedback, [0.; LOOP_CHANNELS * FRAMES]);
    }
}

#[test]
fn direct_asio_silences_omitted_outputs_across_blocks_and_owners() {
    const FRAMES: usize = 8;
    for channels in [2, 32, 64] {
        let mut peer = Peer::new(channels, FRAMES, 48000., Some(0)).unwrap();
        let mut input = vec![0.25; channels * FRAMES];
        let last = (channels - 1) * FRAMES;
        input[last..].copy_from_slice(&[-0., 0., -1.5, 0.125, f64::from_bits(1), 0.5, 1., -0.5]);
        let mut expected = input[last..].to_vec();
        expected[0] = 0.;
        let first = peer.pipe.output_offset();
        peer.pipe.send(first, &input);
        for _owner in 0..2 {
            let mut remote = Remote::open(
                peer.key,
                channels,
                FRAMES,
                48000.,
                &direct_profile(channels),
            )
            .unwrap();
            for (index, target) in [Some(channels - 1), None, Some(0), Some(0)]
                .into_iter()
                .enumerate()
            {
                let half = index % 2;
                peer.publish(
                    &input,
                    None,
                    Callback {
                        half,
                        ..Default::default()
                    },
                    None,
                );
                assert!(remote
                    .process_asio_until(
                        || false,
                        |block, audio| {
                            let ClientAudio::Direct(src, mut dst) = audio else {
                                panic!("identity route")
                            };
                            assert_eq!(block.half, half as i32);
                            let mut samples = [0.; FRAMES];
                            src.read(channels - 1, &mut samples);
                            assert_eq!(samples[0].to_bits(), 0);
                            if let Some(channel) = target {
                                samples[1] = -0.;
                                dst.write(channel, &samples);
                            }
                        }
                    )
                    .unwrap());
                for pos in 0..input.len() {
                    let value = if Some(pos / FRAMES) == target {
                        expected[pos % FRAMES]
                    } else {
                        0.
                    };
                    assert_eq!(peer.pipe.get(first + pos), value.to_bits());
                }
                assert!(!peer.collect(Instant::now(), &mut vec![0.; input.len()], None, None));
            }
        }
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
            let copy = |src: &[f64], dst: &mut [f64]| {
                assert_eq!(bits(src), bits(&expected));
                dst.copy_from_slice(src);
                dst[1] = -0.;
            };
            if routed && half == 1 {
                assert!(remote
                    .process_asio_until(
                        || false,
                        |_, audio| {
                            let ClientAudio::Mixed(src, dst) = audio else {
                                panic!("LOOPER must run")
                            };
                            copy(src, dst);
                        }
                    )
                    .unwrap());
            } else {
                assert!(remote.process(|_, src, dst| copy(src, dst)).unwrap());
            }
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
