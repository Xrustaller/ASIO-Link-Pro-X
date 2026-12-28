use asio_link_core::{wdm::*, LegacyDeviceLayout};

// The fake driver deliberately uses the wire offsets rather than importing
// them from the decoder. Moving a field in production must fail these tests.
const RECORD_BYTES: usize = 0x8128;
const FORMAT_BYTES: usize = 18; // WAVEFORMATEX
const REQUEST_FORMATS: usize = 0x64;
const STATUS: usize = 0x188;
const PACKET_ERROR: usize = 0x1c8;
const SPEAKER_FORMATS: usize = 0x24c;
const MIX_FORMATS: usize = 0x36c;
const SPEAKER_ACTIVE: usize = 0x48c;
const MIX_ACTIVE: usize = 0x4cc;
const FORMAT_CHANGED: usize = 0x50c;

#[test]
fn packet_reference() {
    for line in include_str!("wdm.txt").lines() {
        let mut fields = line.split_whitespace();
        let direction = if fields.next() == Some("write") {
            Direction::Write
        } else {
            Direction::Read
        };
        let mut next_number = || fields.next().unwrap().parse::<u32>().unwrap();
        let count = next_number();
        let connected = next_number() != 0;
        let flag = next_number();
        let mode = next_number();
        let offsets: Vec<_> = (0..count as i32).map(|index| index - 8).collect();
        let mut packet = Packet::new(
            LegacyDeviceLayout::from_settings(count, 32 / count).unwrap(),
            1024,
        )
        .unwrap();
        let request = Request {
            direction,
            frames: 256,
            rate: 48000,
            timestamp: 0x1122334455667788,
            flag,
            mode,
            strict: true,
            offsets: &offsets,
        };
        let mut called = false;
        let outcome = packet
            .exchange(request, connected, |_| {
                called = true;
                Some(RESPONSE)
            })
            .unwrap();
        let deferred = direction == Direction::Read && flag != 0 && mode == 0;
        assert_eq!(called, connected && !deferred);
        assert_eq!(
            outcome,
            if !connected {
                Outcome::Missing
            } else if deferred {
                Outcome::Deferred
            } else {
                Outcome::Complete
            }
        );
        let mut expected = [0u8; HEADER];
        for part in fields {
            let (index, value) = part.split_once(':').unwrap();
            let offset = index.parse::<usize>().unwrap() * 4;
            expected[offset..offset + 4]
                .copy_from_slice(&value.parse::<u32>().unwrap().to_le_bytes());
        }
        assert_eq!(&packet.bytes()[..HEADER], &expected, "{}", line);
    }
}

#[test]
fn response_codes() {
    let mut packet = Packet::new(LegacyDeviceLayout::SixteenStereo, 1024).unwrap();
    let request = || Request {
        direction: Direction::Write,
        frames: 256,
        rate: 48000,
        timestamp: 1,
        flag: 0,
        mode: 0,
        strict: false,
        offsets: &[0; 16],
    };
    assert_eq!(
        packet.exchange(request(), true, |_| None),
        Ok(Outcome::Failed)
    );
    assert_eq!(packet.status(15), Some(0x80000064));
    assert_eq!(
        packet.exchange(request(), true, |reply| {
            reply[PACKET_ERROR] = 5;
            Some(RESPONSE)
        }),
        Ok(Outcome::Reported(5))
    );
    assert_eq!(packet.status(0), Some(0x80000066));
    assert_eq!(
        packet.exchange(request(), true, |reply| {
            reply[PACKET_ERROR] = 0;
            reply[FORMAT_CHANGED] = 1;
            Some(0)
        }),
        Ok(Outcome::Short)
    );
    assert!(packet.changed());
    packet
        .exchange(request(), false, |_| unreachable!())
        .unwrap();
    assert!(!packet.changed());
}

#[test]
fn latency_frames_preserve_sign_and_truncate() {
    use asio_link_core::oas::Profile;
    let mut raw = empty_profile().bytes().to_vec();
    const FIRST_DELAY: usize = 0x80a8;
    const LAST_DELAY: usize = FIRST_DELAY + 15 * size_of::<f64>();
    for record in raw.as_chunks_mut::<RECORD_BYTES>().0 {
        record[FIRST_DELAY..FIRST_DELAY + 8].copy_from_slice(&25f64.to_le_bytes());
        record[LAST_DELAY..LAST_DELAY + 8].copy_from_slice(&(-1.25f64).to_le_bytes());
    }
    let profile = Profile::parse(raw.clone()).unwrap();
    let speakers = profile.wdm_offsets(2, 44100).unwrap();
    let mix = profile.wdm_offsets(3, 44100).unwrap();
    // Read and write advance in opposite directions. Fractional frames truncate toward zero.
    assert_eq!(
        (speakers[0], mix[0], speakers[15], mix[15]),
        (-1102, 1102, 55, -55)
    );
    let first_speaker = RECORD_BYTES + FIRST_DELAY;
    raw[first_speaker..first_speaker + 8].copy_from_slice(&f64::NAN.to_le_bytes());
    assert!(Profile::parse(raw).unwrap().wdm_offsets(2, 48000).is_none());
}

fn empty_profile() -> asio_link_core::oas::Profile {
    let mut raw = vec![0u8; 5 * RECORD_BYTES];
    for (i, record) in raw.as_chunks_mut::<RECORD_BYTES>().0.iter_mut().enumerate() {
        for (dst, val) in record.as_chunks_mut::<4>().0.iter_mut().zip([
            0x404a7f_u32,
            RECORD_BYTES as u32,
            i as u32 + 1,
            256,
        ]) {
            dst.copy_from_slice(&val.to_le_bytes());
        }
    }
    asio_link_core::oas::Profile::parse(raw).unwrap()
}

// Synthetic driver reply. Every active endpoint exposes interleaved PCM16.
fn pcm_reply(packet: &mut [u8], devices: usize, active: usize) -> Option<usize> {
    pcm_reply_bits(packet, devices, active, 16)
}

fn pcm_reply_bits(packet: &mut [u8], devices: usize, active: usize, bits: u8) -> Option<usize> {
    let channels = 32 / devices;
    let stride = channels * usize::from(bits / 8);
    for i in 0..devices {
        let running = u8::from(i < active);
        packet[STATUS + 4 * i] = running;
        for (base, flags) in [(SPEAKER_FORMATS, SPEAKER_ACTIVE), (MIX_FORMATS, MIX_ACTIVE)] {
            packet[flags + 4 * i] = running;
            let pos = base + FORMAT_BYTES * i;
            let wave_format = &mut packet[pos..pos + FORMAT_BYTES];
            wave_format[0] = 1;
            wave_format[2] = channels as u8;
            wave_format[4..8].copy_from_slice(&48000u32.to_le_bytes());
            wave_format[8..12].copy_from_slice(&(48000 * stride as u32).to_le_bytes());
            wave_format[12] = stride as u8;
            wave_format[14] = bits;
        }
    }
    Some(RESPONSE)
}

#[test]
fn silent_shared_mix_keeps_format_negotiation_and_first_pulse() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let mut bus = Bus::new(layout, &empty_profile(), 4, 48000, 32).unwrap();
        bus.use_native_packets();
        bus.shared_speakers(true);
        let mut mix = [0.; 128];
        mix[0] = 1.;
        let mut host = [0.; 128];
        let mut driver = [0.; 128];
        for (i, (active, signal)) in [
            (0, false),
            (0, false),
            (1, true),
            (1, false),
            (0, false),
            (devices, true),
            (devices, false),
        ]
        .into_iter()
        .enumerate()
        {
            let stamp = i as u64;
            assert_eq!(
                bus.read(&mut host, &mut driver, stamp, |buffer| pcm_reply(
                    buffer, devices, active
                ))
                .unwrap(),
                Outcome::Complete
            );
            let shared = signal.then_some(mix.as_slice());
            let result = bus
                .write_shared(&host, &driver, shared, stamp, |buffer| {
                    let expected = if signal { 32767_i16 } else { 0 };
                    assert_eq!(&buffer[HEADER..HEADER + 2], &expected.to_le_bytes());
                    assert!(buffer[HEADER + 2..].iter().all(|&buffer| buffer == 0));
                    pcm_reply(buffer, devices, active)
                })
                .unwrap();
            assert_eq!(result, Outcome::Complete);
            assert_eq!(bus.capture_peaks()[0], if signal { 1. } else { 0. });
            if !signal {
                assert!(bus.capture_samples().iter().all(|s| s.to_bits() == 0));
            }
        }
    }
}

#[test]
fn shared_mix_moves_across_device_boundaries_without_stale_samples() {
    use asio_link_core::{oas::Route, wdm::Routing};
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let channels_per_device = 32 / devices;
        let mut bus = Bus::new(layout, &empty_profile(), 4, 48000, 32).unwrap();
        bus.use_native_packets();
        bus.shared_speakers(true);
        let mut host = [0.; 128];
        let mut driver = [0.; 128];
        bus.read(&mut host, &mut driver, 0, |buffer| {
            pcm_reply(buffer, devices, devices)
        })
        .unwrap();
        driver[0] = 1.;
        for (i, dst) in [31, 0, 7, 8, 29, 1].into_iter().enumerate() {
            let mut profile = empty_profile();
            profile
                .set(Route {
                    group: 3,
                    bank: 1,
                    row: dst,
                    column: 0,
                    level: 256,
                })
                .unwrap();
            bus.swap_routing(&mut Routing::prepare(&profile, 48000).unwrap())
                .unwrap();
            let dst = dst as usize;
            // The device slab reserves four bytes per sample, but this
            // PCM16 reply packs the two-byte samples at the start of it.
            let offset = dst / channels_per_device * channels_per_device * 4 * 4
                + dst % channels_per_device * 2;
            let outcome = bus
                .write(&host, &driver, i as u64 + 1, |buffer| {
                    let mut expected = [0u8; 128 * 4];
                    expected[offset..offset + 2].copy_from_slice(&32767_i16.to_le_bytes());
                    assert_eq!(&buffer[HEADER..], &expected);
                    pcm_reply(buffer, devices, devices)
                })
                .unwrap();
            assert_eq!(outcome, Outcome::Complete);
            assert_eq!(bus.capture_samples()[dst * 4], 1.);
            assert_eq!(bus.capture_peaks()[dst], 1.);
        }
    }
}

#[test]
fn sparse_mix_combines_both_banks_and_clears_the_previous_peer_return() {
    use asio_link_core::oas::Route;
    let mut profile = empty_profile();
    for (bank, row, column) in [(0, 5, 1), (1, 6, 1), (0, 31, 0), (1, 31, 0)] {
        profile
            .set(Route {
                group: 3,
                bank,
                row,
                column,
                level: 256,
            })
            .unwrap();
    }
    const FRAMES: usize = 7;
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let channels_per_device = 32 / devices;
        for bits in [16, 24, 32] {
            let mut bus = Bus::new(layout, &profile, FRAMES, 48000, 32).unwrap();
            bus.use_native_packets();
            bus.shared_speakers(true);
            let reply = |buffer: &mut [u8]| pcm_reply_bits(buffer, devices, devices, bits);
            let mut host = [0.; 2 * FRAMES];
            let mut driver = [0.; 2 * FRAMES];
            bus.read(&mut host, &mut driver, 0, reply).unwrap();
            host[FRAMES - 1] = 0.75;
            driver[FRAMES - 1] = 0.5;
            host[2 * FRAMES - 1] = 1.;
            driver[2 * FRAMES - 1] = 1.;
            let mut peer = [0.; 32 * FRAMES];
            peer[17 * FRAMES - 1] = 1.;
            for enabled in [false, true, false] {
                let mut packet = [0u8; FRAMES * 128];
                let mut samples = [0.; FRAMES * 32];
                let mut peaks = [0.; 32];
                let width = usize::from(bits / 8);
                for ch in [5, 6, 16, 31] {
                    if ch == 16 && !enabled {
                        continue;
                    }
                    let offset = ch / channels_per_device * channels_per_device * FRAMES * 4
                        + ((FRAMES - 1) * channels_per_device + ch % channels_per_device) * width;
                    packet[offset..offset + width]
                        .copy_from_slice(&i32::MAX.to_le_bytes()[4 - width..]);
                    samples[(ch + 1) * FRAMES - 1] = 1.;
                    peaks[ch] = if ch == 31 { 1.25 } else { 1. };
                }
                let outcome = bus
                    .write_shared(&host, &driver, enabled.then_some(&peer), 1, |buffer| {
                        assert_eq!(&buffer[HEADER..], &packet);
                        reply(buffer)
                    })
                    .unwrap();
                assert_eq!(outcome, Outcome::Complete);
                assert_eq!(bus.capture_samples(), samples);
                assert_eq!(bus.capture_peaks(), &peaks);

                // Poison every unmarked lane, including local destinations.
                // A masked return must still produce exactly the same packet.
                let mut sparse = [0.75; 32 * FRAMES];
                sparse[16 * FRAMES..17 * FRAMES].copy_from_slice(&peer[16 * FRAMES..17 * FRAMES]);
                let shared = SharedCapture {
                    samples: &sparse,
                    channel_mask: if enabled { 1 << 16 } else { 0 },
                };
                let masked = bus
                    .write_masked(&host, &driver, Some(shared), 2, |buffer| {
                        assert_eq!(&buffer[HEADER..], &packet);
                        reply(buffer)
                    })
                    .unwrap();
                assert_eq!(masked, Outcome::Complete);
                assert!(bus
                    .capture_samples()
                    .iter()
                    .zip(samples)
                    .all(|(a, b)| a.to_bits() == b.to_bits()));
                assert_eq!(
                    bus.capture_peaks().map(f32::to_bits),
                    peaks.map(f32::to_bits)
                );
            }
        }
    }
}

#[test]
fn mix_sums_each_local_bank_before_adding_the_masked_return() {
    use asio_link_core::oas::Route;

    const FRAMES: usize = 5;
    let host = [0.5, -0., -0.5, f64::NAN, 1.5];
    // At 2^53 a quarter sample rounds away. The large pair must cancel
    // inside HOST OUT before the half-gain HOST IN contribution is added.
    let large = (1_u64 << 53) as f64;
    let driver = [
        [0., -0., 0.75, f64::INFINITY, 0.75],
        [large, -0., 0., 0., 0.],
        [-large, -0., 0., 0., 0.],
    ];
    let mut peer = [f64::NAN; 32 * FRAMES];
    peer[..FRAMES].copy_from_slice(&[0.125, 0., 0.25, 0., -0.25]);
    let mut profile = empty_profile();
    for (bank, row, column, level) in [
        (0, 0, 0, 128),
        (1, 0, 0, 256),
        (0, 7, 0, 256),
        (1, 8, 0, 256),
        (1, 31, 31, 256), // No such source in the supplied block.
    ] {
        profile
            .set(Route {
                group: 3,
                bank,
                row,
                column,
                level,
            })
            .unwrap();
    }
    let mut bus = Bus::new(
        LegacyDeviceLayout::SixteenStereo,
        &profile,
        FRAMES,
        48000,
        32,
    )
    .unwrap();
    bus.use_native_packets();
    let reply = |packet: &mut [u8]| pcm_reply(packet, 16, 16);
    bus.read(&mut [], &mut [], 0, reply).unwrap();
    for fan_in in [false, true] {
        if fan_in {
            for column in [1, 2] {
                profile
                    .set(Route {
                        group: 3,
                        bank: 1,
                        row: 0,
                        column,
                        level: 256,
                    })
                    .unwrap();
            }
            bus.swap_routing(&mut Routing::prepare(&profile, 48000).unwrap())
                .unwrap();
        }
        for enabled in [false, true] {
            let shared = enabled.then_some(SharedCapture {
                samples: &peer,
                channel_mask: 1,
            });
            let result = bus
                .write_masked(&host, driver.as_flattened(), shared, 1, reply)
                .unwrap();
            assert_eq!(result, Outcome::Complete);
            let mut expected = [[0.0_f64; FRAMES]; 32];
            expected[0] = if enabled {
                [0.375, 0., 0.75, 0., 1.]
            } else {
                [0.25, -0., 0.5, 0., 1.]
            };
            expected[7] = [0.5, 0., -0.5, 0., 1.];
            expected[8] = [0., 0., 0.75, 1., 0.75];
            let mut peaks = [0.0_f32; 32];
            peaks[0] = if enabled { 1.25 } else { 1.5 };
            peaks[7] = 1.5;
            peaks[8] = f32::INFINITY;
            assert_eq!(bus.capture_peaks(), &peaks);
            for (lane, samples) in bus
                .capture_samples()
                .as_chunks::<FRAMES>()
                .0
                .iter()
                .zip(expected)
            {
                assert_eq!(lane.map(f64::to_bits), samples.map(f64::to_bits));
            }
        }
        // A muted group keeps its routes and must keep negotiating MIX.
        // Restoring unity must deliver the very first block again.
        let mut muted = profile.bytes().to_vec();
        let gain = 2 * RECORD_BYTES + asio_link_core::oas::GROUP_GAIN;
        muted[gain..gain + 4].fill(0);
        let muted = asio_link_core::oas::Profile::parse(muted).unwrap();
        let mut routes = Routing::prepare(&muted, 48000).unwrap();
        bus.swap_routing(&mut routes).unwrap();
        let result = bus.write(&host, driver.as_flattened(), 2, reply).unwrap();
        assert_eq!(result, Outcome::Complete);
        assert!(bus.capture_samples().iter().all(|&x| x == 0.));
        assert_eq!(bus.capture_peaks(), &[0.; 32]);
        bus.swap_routing(&mut routes).unwrap();
        bus.write(&host, driver.as_flattened(), 3, reply).unwrap();
        assert_eq!(bus.capture_samples()[0], 0.25);
    }
}

#[test]
fn shortening_the_host_out_mix_never_reuses_old_samples() {
    use asio_link_core::oas::Route;

    let mut bus = Bus::new(
        LegacyDeviceLayout::FourEightChannel,
        &empty_profile(),
        2,
        48000,
        32,
    )
    .unwrap();
    bus.use_native_packets();
    let reply = |packet: &mut [u8]| pcm_reply(packet, 4, 4);
    bus.read(&mut [], &mut [], 0, reply).unwrap();

    // Both banks need the last MIX channel at first. After the change,
    // HOST IN still feeds it, but the HOST OUT scratch ends at channel 1.
    for destination in [31, 0] {
        let mut profile = empty_profile();
        for (bank, row, level) in [(0, 31, 256), (1, destination, 128)] {
            profile
                .set(Route {
                    group: 3,
                    bank,
                    row,
                    column: 0,
                    level,
                })
                .unwrap();
        }
        bus.swap_routing(&mut Routing::prepare(&profile, 48000).unwrap())
            .unwrap();
        bus.write(&[0.25, 0.], &[1., -1.], 1, reply).unwrap();
        let last = if destination == 31 {
            [0.75, -0.5]
        } else {
            [0.25, 0.]
        };
        assert_eq!(&bus.capture_samples()[62..], &last);
        assert_eq!(bus.capture_peaks()[31], last[0] as f32);
    }
    assert_eq!(&bus.capture_samples()[..2], &[0.5, -0.5]);
}

#[test]
fn single_bank_mix_matches_two_banks_through_route_and_format_changes() {
    use asio_link_core::oas::Route;

    let host = [-0., 0.125, -1.5, 0.5, f64::NAN];
    let driver = [-0., -0.75, 0.25, 1.5, 0.5];
    let peer = [0.125; 32 * 5];
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let make_bus = || {
            let mut bus = Bus::new(layout, &empty_profile(), host.len(), 48000, 32).unwrap();
            bus.use_native_packets();
            bus.shared_speakers(true);
            bus
        };
        let mut bus = make_bus();
        let mut reference = make_bus();
        // Start with nonzero scratch, then switch banks without recreating the bus.
        for enabled in [[true, true], [true, false], [false, true], [false, false]] {
            let mut profile = empty_profile();
            for (bank, connected) in enabled.into_iter().enumerate() {
                if connected {
                    profile
                        .set(Route {
                            group: 3,
                            bank: bank as u8,
                            row: 31,
                            column: 0,
                            level: 256,
                        })
                        .unwrap();
                }
            }
            bus.swap_routing(&mut Routing::prepare(&profile, 48000).unwrap())
                .unwrap();
            // Source 32 is absent. Non-unity routes force both matrices to
            // render without contributing a sample to the reference sum.
            for bank in 0..2 {
                profile
                    .set(Route {
                        group: 3,
                        bank,
                        row: 31,
                        column: 31,
                        level: 128,
                    })
                    .unwrap();
            }
            reference
                .swap_routing(&mut Routing::prepare(&profile, 48000).unwrap())
                .unwrap();
            for (bits, active, with_peer) in [
                (16, devices, false),
                (24, devices, true),
                (32, 1, false),
                (32, 0, true),
                (32, devices, true),
                (32, devices, false),
            ] {
                let write = |bus: &mut Bus| {
                    let mut packet = vec![];
                    let outcome = bus
                        .write_shared(&host, &driver, with_peer.then_some(&peer), 0, |buf| {
                            packet.extend_from_slice(buf);
                            if active == 0 {
                                None
                            } else {
                                pcm_reply_bits(buf, devices, active, bits)
                            }
                        })
                        .unwrap();
                    (
                        packet,
                        outcome,
                        bus.capture_samples()
                            .iter()
                            .map(|x| x.to_bits())
                            .collect::<Vec<_>>(),
                        bus.capture_peaks().map(f32::to_bits),
                    )
                };
                assert_eq!(write(&mut bus), write(&mut reference));
            }
        }
    }
}

#[test]
fn empty_mix_banks_still_reject_partial_channels() {
    let mut bus = Bus::new(
        LegacyDeviceLayout::SixteenStereo,
        &empty_profile(),
        4,
        48000,
        32,
    )
    .unwrap();
    for (host, driver) in [(3, 4), (4, 3)] {
        assert_eq!(
            bus.write(&[0.; 4][..host], &[0.; 4][..driver], 0, |_| unreachable!()),
            Err("Partial channel")
        );
    }
}

#[test]
#[ignore = "WDM capture timing with in-memory format negotiation"]
fn measure_sparse_capture() {
    use asio_link_core::oas::Route;
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        for frames in [64, 256, 512] {
            let samples = vec![0.25; frames * 32];
            for (case, mask, peer) in [
                ("idle", 0u32, false),
                ("first", 3, false),
                ("last", 3 << 30, false),
                ("spread", 0xc000_0321, false),
                ("all", u32::MAX, false),
                ("peer", 3, true),
            ] {
                let mut profile = empty_profile();
                for i in (0..32).filter(|i| mask & (1u32 << i) != 0) {
                    profile
                        .set(Route {
                            group: 3,
                            bank: 1,
                            row: i,
                            column: i,
                            level: 256,
                        })
                        .unwrap();
                }
                let mut bus = Bus::new(layout, &profile, frames, 48000, 32).unwrap();
                bus.use_native_packets();
                bus.shared_speakers(true);
                let shared = peer.then_some(samples.as_slice());
                let repeats = 32768 / frames;
                let mut times = [0; 9];
                let mut stamp = 0;
                for time in &mut times {
                    let start = std::time::Instant::now();
                    for _ in 0..repeats {
                        let result = bus
                            .write_shared(&samples, &samples, shared, stamp, |buffer| {
                                std::hint::black_box(&buffer[HEADER..]);
                                pcm_reply(buffer, devices, devices)
                            })
                            .unwrap();
                        assert_eq!(result, Outcome::Complete);
                        stamp += 1;
                    }
                    *time = start.elapsed().as_nanos() / repeats as u128;
                }
                for (i, &peak) in bus.capture_peaks().iter().enumerate() {
                    let local = if mask & (1u32 << i) != 0 { 0.25 } else { 0. };
                    assert_eq!(peak, local + if peer { 0.25 } else { 0. });
                }
                times.sort_unstable();
                println!(
                    "{devices} devices, {frames} frames, {case}, {} ns/write",
                    times[4]
                );
            }
        }
    }
}

#[test]
fn inactive_endpoints_resume_on_the_first_negotiated_block() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let mut bus = mic_bus_for(true, layout);
        bus.shared_speakers(true);
        let mut shared = [0.; 128];
        shared[0] = -1.5;
        shared[124] = 0.75;
        for (block, active) in [devices, 1, 0, 0, 1, devices].into_iter().enumerate() {
            let mut host = [0.; 128];
            let mut driver = [0.; 128];
            driver[16] = 0.5;
            let result = bus
                .read(&mut host, &mut driver, block as u64, |buffer| {
                    buffer[HEADER..HEADER + 2].copy_from_slice(&32767i16.to_le_bytes());
                    pcm_reply(buffer, devices, active)
                })
                .unwrap();
            assert_eq!(result, Outcome::Complete);
            assert_eq!(host[0], if active == 0 { 0. } else { 1. });
            assert_eq!(bus.speaker_samples()[0], host[0]);
            let result = bus
                .write_shared(&host, &driver, Some(&shared), block as u64, |buffer| {
                    let end = HEADER + active * (32 / devices) * 4 * 4;
                    assert!(buffer[end..].iter().all(|&x| x == 0));
                    if active > 0 {
                        assert_eq!(&buffer[HEADER..HEADER + 2], &(-32767i16).to_le_bytes());
                    }
                    pcm_reply(buffer, devices, active)
                })
                .unwrap();
            assert_eq!(result, Outcome::Complete);
            assert_eq!(bus.capture_peaks()[0], if active > 0 { 1.5 } else { 0. });
            assert_eq!(bus.capture_samples()[0], if active > 0 { -1. } else { 0. });
            assert_eq!(
                bus.capture_samples()[8],
                if active * (32 / devices) > 2 { 0.5 } else { 0. }
            );
            assert_eq!(
                bus.capture_samples()[124],
                if active == devices { 0.75 } else { 0. }
            );
            assert_eq!(
                bus.capture_peaks()[31],
                if active == devices { 0.75 } else { 0. }
            );
        }
        assert_eq!(bus.monitor().runs[0].starts, 2);
        assert_eq!(bus.monitor().runs[0].first, Some(0));
    }
}

#[test]
fn failed_partial_mix_preserves_samples_and_resumes_without_stale_audio() {
    let mut bus = mic_bus(true);
    let mut host = [0.; 128];
    let mut driver = [0.; 128];
    let mut shared = [0.; 128];
    shared[0] = 0.125;
    shared[8] = 0.25;
    shared[124] = -1.5;
    driver[16] = 0.5;
    bus.read(&mut host, &mut driver, 0, |buffer| pcm_reply(buffer, 16, 1))
        .unwrap();
    assert_eq!(
        bus.write_shared(&host, &driver, Some(&shared), 0, |_| None)
            .unwrap(),
        Outcome::Failed
    );
    assert_eq!(bus.capture_samples()[0], 0.125);
    assert_eq!(bus.capture_samples()[8], 0.75);
    assert_eq!(bus.capture_samples()[124], -1.);
    assert_eq!(bus.capture_peaks(), &[0.; 32]);
    bus.read(&mut host, &mut driver, 1, |buffer| {
        pcm_reply(buffer, 16, 16)
    })
    .unwrap();
    driver[16] = -0.5;
    bus.write(&host, &driver, 1, |buffer| {
        assert_eq!(
            &buffer[HEADER + 32..HEADER + 34],
            &(-16383i16).to_le_bytes()
        );
        assert!(buffer[HEADER + 34..].iter().all(|&x| x == 0));
        pcm_reply(buffer, 16, 16)
    })
    .unwrap();
    assert_eq!(bus.capture_samples()[8], -0.5);
    assert_eq!(bus.capture_samples()[124], 0.);
    assert_eq!(bus.capture_peaks()[2], 0.5);
}

#[test]
#[ignore = "local WDM timing with synthetic packets"]
fn measure_wdm_activity() {
    use std::{hint::black_box, time::Instant};
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        for frames in [64, 256] {
            let mut bus = Bus::new(layout, &empty_profile(), frames, 48000, 32).unwrap();
            bus.use_native_packets();
            bus.shared_speakers(true);
            let mut host = vec![0.; 32 * frames];
            let mut driver = host.clone();
            let shared = vec![0.25; 32 * frames];
            for active in [0, 1, devices] {
                let mut times = [0; 9];
                for t in &mut times {
                    let start = Instant::now();
                    for block in 0..128 {
                        bus.read(&mut host, &mut driver, block, |buffer| {
                            pcm_reply(buffer, devices, active)
                        })
                        .unwrap();
                        bus.write_shared(&host, &driver, Some(&shared), block, |buffer| {
                            pcm_reply(black_box(buffer), devices, active)
                        })
                        .unwrap();
                        black_box(&bus);
                    }
                    *t = start.elapsed().as_nanos() / 128;
                }
                times.sort_unstable();
                println!("WDM {devices} {frames} {active} {}", times[4]);
            }
        }
    }
}

#[test]
#[ignore = "offline duplex timing with changing PCM16, PCM24 and PCM32 packets"]
fn measure_wdm_formats() {
    use std::{hint::black_box, time::Instant};
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        for frames in [64, 256] {
            let sample_count = 32 * frames;
            let mut host = vec![0.; sample_count];
            let mut driver = vec![0.; sample_count];
            let signal: Vec<_> = (0..sample_count + 128)
                .map(|i| (i % 251) as f64 / 100. - 1.25)
                .collect();
            let bytes: Vec<_> = (0..4 * sample_count + 128)
                .map(|i| (i * 37) as u8)
                .collect();
            for bits in [16, 24, 32] {
                let mut bus = Bus::new(layout, &empty_profile(), frames, 48000, 32).unwrap();
                bus.use_native_packets();
                bus.shared_speakers(true);
                let mut times = [0; 9];
                for t in &mut times {
                    let start = Instant::now();
                    for block in 0..128 {
                        bus.read(&mut host, &mut driver, block as u64, |buffer| {
                            buffer[HEADER..HEADER + 4 * sample_count]
                                .copy_from_slice(&bytes[block..block + 4 * sample_count]);
                            pcm_reply_bits(buffer, devices, devices, bits)
                        })
                        .unwrap();
                        bus.write_shared(
                            &host,
                            &driver,
                            Some(&signal[block..block + sample_count]),
                            block as u64,
                            |buffer| pcm_reply_bits(black_box(buffer), devices, devices, bits),
                        )
                        .unwrap();
                        black_box(&bus);
                    }
                    *t = start.elapsed().as_nanos() / 128;
                }
                assert!(bus.capture_peaks().iter().all(|&x| x > 0.));
                assert_eq!(bus.monitor().invalid_formats, 0);
                times.sort_unstable();
                println!("PCM{bits} {devices} {frames} {} ns/duplex", times[4]);
            }
        }
    }
}

#[test]
fn delay_update_requires_unchanged_routes_and_record_order() {
    use asio_link_core::oas::Profile;
    let mut raw = empty_profile().bytes().to_vec();
    raw.rotate_left(RECORD_BYTES * 2);
    let profile = Profile::parse(raw.clone()).unwrap();
    for block in raw.as_chunks_mut::<RECORD_BYTES>().0 {
        if matches!(block[8], 2 | 3) {
            block[0x80a8..].fill(1);
        }
    }
    assert!(profile.matches_except_wdm_delays(&Profile::parse(raw.clone()).unwrap()));
    for index in [
        12,
        16,
        0x80a7,
        RECORD_BYTES + 0x80a8,
        3 * RECORD_BYTES - 1,
        4 * RECORD_BYTES - 1,
    ] {
        let mut changed = raw.clone();
        changed[index] ^= 1;
        assert!(!profile.matches_except_wdm_delays(&Profile::parse(changed).unwrap()));
    }
    raw.rotate_left(RECORD_BYTES);
    assert!(!profile.matches_except_wdm_delays(&Profile::parse(raw).unwrap()));
}

fn mic_bus(speakers: bool) -> Bus {
    mic_bus_for(speakers, LegacyDeviceLayout::SixteenStereo)
}

fn mic_bus_for(speakers: bool, layout: LegacyDeviceLayout) -> Bus {
    use asio_link_core::oas::Route;
    let mut profile = empty_profile();
    for c in 0..2 {
        profile
            .set(Route {
                group: 3,
                bank: 1,
                row: 2 + c,
                column: 4 + c,
                level: 256,
            })
            .unwrap();
    }
    if speakers {
        profile
            .set(Route {
                group: 2,
                bank: 0,
                row: 0,
                column: 0,
                level: 256,
            })
            .unwrap();
    }
    let mut bus = Bus::new(layout, &profile, 4, 48000, 32).unwrap();
    bus.use_native_packets();
    bus
}

// Active MIX 02, WAVE_FORMAT_EXTENSIBLE with packed 24-bit stereo.
fn mix_reply(buffer: &mut [u8], hz: u32) -> Option<usize> {
    buffer[MIX_ACTIVE + 4..MIX_ACTIVE + 8].copy_from_slice(&1u32.to_le_bytes());
    let pos = MIX_FORMATS + FORMAT_BYTES;
    buffer[pos..pos + FORMAT_BYTES]
        .copy_from_slice(&[0xfe, 0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 0, 24, 0, 22, 0]);
    buffer[pos + 4..pos + 8].copy_from_slice(&hz.to_le_bytes());
    buffer[pos + 8..pos + 12].copy_from_slice(&(hz * 6).to_le_bytes());
    buffer[STATUS + 4..STATUS + 8]
        .copy_from_slice(&(if hz == 48000 { 1u32 } else { 0x80000000 }).to_le_bytes());
    Some(RESPONSE)
}

#[test]
fn native_out_5_6_to_mix_02_survives_speaker_failure_and_format_change() {
    let mut bus = mic_bus(true);
    let mut out = [0.; 128];
    out[16] = 0.5;
    out[20] = -0.5;
    for block in 0..4 {
        let read = bus
            .read(&mut [0.; 128], &mut [0.; 128], block, |buffer| {
                assert_eq!((buffer[8], buffer[12], buffer[16]), (1, 1, 0));
                if block == 1 {
                    return None;
                }
                mix_reply(buffer, 48000)
            })
            .unwrap();
        assert_eq!(
            read,
            if block == 1 {
                Outcome::Failed
            } else {
                Outcome::Complete
            }
        );
        bus.write(&[0.; 128], &out, block, |buffer| {
            assert_eq!((buffer[8], buffer[12], buffer[16]), (1, 1, 1));
            assert_eq!(
                &buffer[REQUEST_FORMATS + FORMAT_BYTES..REQUEST_FORMATS + 2 * FORMAT_BYTES],
                &buffer[MIX_FORMATS + FORMAT_BYTES..MIX_FORMATS + 2 * FORMAT_BYTES]
            );
            assert_eq!(
                &buffer[HEADER + 32..HEADER + 38],
                &[255, 255, 63, 0, 0, 192]
            );
            assert!(buffer[HEADER..HEADER + 32]
                .iter()
                .chain(&buffer[HEADER + 38..])
                .all(|x| *x == 0));
            mix_reply(buffer, if block == 2 { 44100 } else { 48000 })
        })
        .unwrap();
        assert_eq!(bus.capture_samples()[8], if block == 2 { 0. } else { 0.5 });
        assert_eq!(
            bus.monitor().mix_mismatched_hz[1],
            (block == 2).then_some(44100)
        );
    }
    assert_eq!(bus.monitor().failed_reads, 1);
}

#[test]
fn native_mix_only_queries_before_first_write_and_recovers() {
    let mut bus = mic_bus(false);
    for block in 0..3 {
        assert_eq!(
            bus.read(&mut [0.; 128], &mut [0.; 128], block, |buffer| {
                assert_eq!(block, 0);
                assert_eq!((buffer[8], buffer[12], buffer[16]), (0, 0, 2));
                mix_reply(buffer, 48000)
            })
            .unwrap(),
            if block == 0 {
                Outcome::Complete
            } else {
                Outcome::Deferred
            }
        );
        let result = bus
            .write(&[0.; 128], &[0.5; 128], block, |buffer| {
                assert_eq!((buffer[8], buffer[12], buffer[16]), (1, 0, 1));
                assert_ne!(buffer[HEADER + 32], 0);
                if block == 1 {
                    return None;
                }
                mix_reply(buffer, 48000)
            })
            .unwrap();
        assert_eq!(
            result,
            if block == 1 {
                Outcome::Failed
            } else {
                Outcome::Complete
            }
        );
    }
    assert_eq!(bus.monitor().failed_writes, 1);
    assert_eq!(bus.capture_samples()[8], 0.5);
}

#[test]
fn mix_only_refresh_requeries_formats_without_clearing_write_errors() {
    let mut bus = mic_bus(false);
    transfer(&mut bus, Direction::Read, |buffer| mix_reply(buffer, 48000));
    transfer(&mut bus, Direction::Write, |buffer| {
        buffer[FORMAT_CHANGED] = 1;
        mix_reply(buffer, 48000)
    });
    assert_eq!(
        transfer(&mut bus, Direction::Read, |_| unreachable!()),
        Outcome::Deferred
    );
    assert_eq!(
        transfer(&mut bus, Direction::Write, reported),
        Outcome::Reported(1)
    );

    // The format notice and failed write reached the same service poll.
    assert!(bus.take_clock_reset());
    bus.refresh_formats();
    assert!(bus.has_transfer_errors());
    assert_eq!(bus.monitor().streams[1][1].code, 0x80000066);
    let query = transfer(&mut bus, Direction::Read, |buffer| {
        assert_eq!((buffer[8], buffer[12], buffer[16]), (0, 0, 2));
        pcm_reply(buffer, 16, 2)
    });
    assert_eq!(query, Outcome::Complete);
    assert!(bus.has_transfer_errors());

    // MIX 02 changed from packed PCM24 to PCM16. Only this successful
    // write can clear the pending write fault.
    let mut out = [0.; 128];
    out[16] = 1.;
    bus.write(&[0.; 128], &out, 1, |buffer| {
        assert_eq!(buffer[REQUEST_FORMATS + FORMAT_BYTES + 14], 16);
        assert_eq!(&buffer[HEADER + 32..HEADER + 34], &i16::MAX.to_le_bytes());
        pcm_reply(buffer, 16, 2)
    })
    .unwrap();
    assert!(!bus.has_transfer_errors());
    assert_eq!(bus.monitor().failed_writes, 1);
    assert_eq!(
        transfer(&mut bus, Direction::Read, |_| unreachable!()),
        Outcome::Deferred
    );
}

#[test]
fn mix_only_requeries_format_before_first_pulse_on_reconnect() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let (devices, lanes) = layout.settings();
        let devices = devices as usize;
        let lanes = lanes as usize;
        let mut bus = mic_bus_for(false, layout);
        for bits in [24, 16, 32] {
            let query = transfer(&mut bus, Direction::Read, |buffer| {
                assert_eq!((buffer[8], buffer[12], buffer[16]), (0, 0, 2));
                assert!(buffer[REQUEST_FORMATS..STATUS].iter().all(|&b| b == 0));
                assert!(buffer[SPEAKER_FORMATS..].iter().all(|&b| b == 0));
                pcm_reply_bits(buffer, devices, devices, bits)
            });
            assert_eq!(query, Outcome::Complete);
            let mut out = [0.; 128];
            out[16] = 1.;
            bus.write(&[0.; 128], &out, 1, |buffer| {
                // DRIVER OUT 5 -> MIX lane 3, either the second stereo pair
                // or the third interleaved sample in the first 8-channel group.
                let width = usize::from(bits / 8);
                let device = 2 / lanes;
                let offset = HEADER + device * lanes * 4 * 4 + (2 % lanes) * width;
                assert_eq!(buffer[REQUEST_FORMATS + device * FORMAT_BYTES + 14], bits);
                assert_eq!(
                    &buffer[offset..offset + width],
                    &[0xff, 0xff, 0xff, 0x7f][4 - width..]
                );
                pcm_reply_bits(buffer, devices, devices, bits)
            })
            .unwrap();
            assert_eq!(bus.capture_samples()[8], 1.);
            assert_eq!(bus.capture_peaks()[2], 1.);
            assert_eq!(
                transfer(&mut bus, Direction::Read, |_| unreachable!()),
                Outcome::Deferred
            );
            bus.reset_transport();
            assert!(bus.capture_samples().iter().all(|&s| s == 0.));
            assert_eq!(bus.capture_peaks(), &[0.; 32]);
        }
    }
}

#[test]
fn failed_query_after_reconnect_cannot_reuse_the_old_mix_format() {
    let mut bus = mic_bus(false);
    transfer(&mut bus, Direction::Read, |buffer| mix_reply(buffer, 48000));
    bus.reset_transport();
    assert!(!bus.has_transfer_errors());
    assert_eq!(
        transfer(&mut bus, Direction::Read, |_| None),
        Outcome::Failed
    );
    assert!(bus.has_transfer_errors());
    assert!(!bus.disconnected());

    // The failed query did not establish the new port's bit depth. Send
    // silence until a successful response advertises its PCM format.
    let mut out = [0.; 128];
    out[16] = 1.;
    bus.write(&[0.; 128], &out, 1, |buffer| {
        assert!(buffer[REQUEST_FORMATS..STATUS].iter().all(|&b| b == 0));
        assert!(buffer[HEADER..].iter().all(|&b| b == 0));
        pcm_reply(buffer, 16, 2)
    })
    .unwrap();
    assert!(bus.has_transfer_errors());
    assert_eq!(
        transfer(&mut bus, Direction::Read, |_| unreachable!()),
        Outcome::Deferred
    );
    bus.write(&[0.; 128], &out, 2, |buffer| {
        assert_eq!(&buffer[HEADER + 32..HEADER + 34], &i16::MAX.to_le_bytes());
        pcm_reply(buffer, 16, 2)
    })
    .unwrap();
    assert!(!bus.has_transfer_errors());
}

#[test]
fn reconnect_clears_live_state_but_keeps_session_totals_and_clock_settings() {
    let mut bus = mic_bus(false);
    bus.shared_speakers(true);
    bus.strict_clock = true;
    let mut profile = empty_profile();
    profile.set_wdm_delay(2, 0, 1.).unwrap();
    profile.set_wdm_delay(3, 0, 2.).unwrap();
    bus.set_delays(Delays::prepare(&profile, 48000).unwrap())
        .unwrap();

    for direction in [Direction::Read, Direction::Write] {
        transfer(&mut bus, direction, |_| None);
        transfer(&mut bus, direction, |buffer| {
            pcm_reply(buffer, 16, 3);
            buffer[FORMAT_CHANGED] = 1;
            buffer[HEADER..HEADER + 2].copy_from_slice(&32767i16.to_le_bytes());
            for base in [SPEAKER_FORMATS, MIX_FORMATS] {
                let rate = base + FORMAT_BYTES + 4;
                buffer[rate..rate + 4].copy_from_slice(&44100u32.to_le_bytes());
            }
            Some(RESPONSE)
        });
    }
    let before = bus.monitor();
    assert_eq!(bus.speaker_samples()[0], 1.);
    assert_ne!(bus.decoded_speakers(), 0);
    assert_eq!(before.mismatched_hz[1], Some(44100));
    assert_eq!(before.mix_mismatched_hz[1], Some(44100));
    assert!(before.invalid_formats > 0);

    bus.reset_transport();
    bus.reset_transport();
    let after = bus.monitor();
    assert_eq!((after.failed_reads, after.failed_writes), (1, 1));
    assert_eq!(after.invalid_formats, before.invalid_formats);
    assert_eq!(after.devices, 16);
    assert_eq!(after.runs[0].starts, 1);
    assert_eq!(after.runs[2].silent_runs, 1);
    assert!(after
        .runs
        .iter()
        .all(|r| !r.running && r.first.is_none() && r.frames == 0));
    assert!(after
        .streams
        .iter()
        .flatten()
        .all(|s| s.code == 0 && s.latency_ms(48000., 0.).is_none()));
    assert_eq!(after.mismatched_hz, [None; 16]);
    assert_eq!(after.mix_mismatched_hz, [None; 16]);
    assert!(bus.speaker_samples().iter().all(|&s| s == 0.));
    assert_eq!(bus.decoded_speakers(), 0);
    assert!(!bus.take_clock_reset());

    transfer(&mut bus, Direction::Read, |buffer| {
        assert_eq!((buffer[8], buffer[12], buffer[16]), (1, 1, 0));
        assert_eq!(buffer[0x60], 1);
        assert_eq!(&buffer[0x20..0x24], &(-48i32).to_le_bytes());
        buffer[HEADER..HEADER + 2].copy_from_slice(&32767i16.to_le_bytes());
        buffer[FORMAT_CHANGED] = 1;
        pcm_reply(buffer, 16, 1)
    });
    assert!(bus.take_clock_reset());
    assert_eq!(bus.monitor().runs[0].first, Some(0));
    assert_eq!(bus.monitor().runs[0].starts, 2);
    transfer(&mut bus, Direction::Write, |buffer| {
        assert_eq!(&buffer[0x20..0x24], &96i32.to_le_bytes());
        pcm_reply(buffer, 16, 1)
    });
}

#[test]
fn reconnect_starts_a_fresh_failure_window_in_both_directions() {
    let mut bus = mic_bus(true);
    for _ in 0..24_000 {
        transfer(&mut bus, Direction::Read, |_| None);
        transfer(&mut bus, Direction::Write, reported);
    }
    assert!(bus.disconnected());
    bus.reset_transport();
    assert!(!bus.disconnected());
    assert!(!bus.has_transfer_errors());
    transfer(&mut bus, Direction::Read, |_| None);
    transfer(&mut bus, Direction::Write, reported);
    assert!(bus.has_transfer_errors());
    assert!(!bus.disconnected());
    assert_eq!(bus.monitor().failed_reads, 24_001);
    assert_eq!(bus.monitor().failed_writes, 24_001);
    transfer(&mut bus, Direction::Read, |_| Some(RESPONSE));
    assert!(bus.has_transfer_errors());
    transfer(&mut bus, Direction::Write, |_| Some(RESPONSE));
    assert!(!bus.has_transfer_errors());
}

#[test]
fn mix_only_delivers_the_first_pulse_when_routes_resume_after_idle() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let channels_per_device = 32 / devices;
        let mut bus = mic_bus_for(false, layout);
        let mut routes = Routing::prepare(&empty_profile(), 48000).unwrap();
        for cycle in 0..2 {
            bus.swap_routing(&mut routes).unwrap();
            let mut idle_queries = 0;
            for _ in 0..3 {
                transfer(&mut bus, Direction::Read, |buffer| {
                    idle_queries += 1;
                    assert_eq!((buffer[8], buffer[12], buffer[16]), (0, 0, 2));
                    pcm_reply(buffer, devices, 0)
                });
                assert_eq!(
                    transfer(&mut bus, Direction::Write, |_| unreachable!()),
                    Outcome::Deferred
                );
            }
            assert_eq!(idle_queries, 3);
            // Windows opens the destination as the first MIX route is enabled.
            bus.swap_routing(&mut routes).unwrap();
            let query = transfer(&mut bus, Direction::Read, |buffer| {
                assert_eq!((buffer[8], buffer[12], buffer[16]), (0, 0, 2));
                pcm_reply(buffer, devices, 2)
            });
            let mut driver = [0.; 128];
            driver[16] = 1.;
            bus.write(&[0.; 128], &driver, 0, |buffer| {
                // DRIVER OUT 5 -> MIX lane 3, interleaved PCM16.
                let offset = HEADER
                    + (2 / channels_per_device) * channels_per_device * 4 * 4
                    + (2 % channels_per_device) * 2;
                assert_eq!(
                    &buffer[offset..offset + 2],
                    &32767i16.to_le_bytes(),
                    "{layout:?}, activation {cycle}, query {query:?}"
                );
                pcm_reply(buffer, devices, 2)
            })
            .unwrap();
            assert_eq!(query, Outcome::Complete);
            assert_eq!(bus.capture_peaks()[2], 1.);
            assert_eq!(
                transfer(&mut bus, Direction::Read, |_| unreachable!()),
                Outcome::Deferred
            );
            transfer(&mut bus, Direction::Write, |buffer| {
                pcm_reply(buffer, devices, 2)
            });
            assert_eq!(bus.capture_peaks()[2], 0.);
        }
    }
}

#[test]
fn mix_rate_warning_never_masks_a_failed_paused_or_disabled_write() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let slot = 2 / (32 / devices);
        let reply = |buffer: &mut [u8], code: u32| {
            pcm_reply(buffer, devices, 2);
            let status = STATUS + 4 * slot;
            buffer[status..status + 4].copy_from_slice(&code.to_le_bytes());
            let wave_format = &mut buffer[MIX_FORMATS + FORMAT_BYTES * slot..];
            wave_format[4..8].copy_from_slice(&44100u32.to_le_bytes());
            let bytes_per_second = 44100 * u32::from(wave_format[12]);
            wave_format[8..12].copy_from_slice(&bytes_per_second.to_le_bytes());
            Some(RESPONSE)
        };
        let mut bus = mic_bus_for(false, layout);
        transfer(&mut bus, Direction::Read, |buffer| {
            pcm_reply(buffer, devices, 2)
        });
        for (outcome, code) in [
            (Outcome::Failed, 0x80000064),
            (Outcome::Short, 0x80000065),
            (Outcome::Reported(1), 0x80000066),
            (Outcome::Complete, 2),
            (Outcome::Complete, 4),
            (Outcome::Complete, 5),
            (Outcome::Deferred, 0),
        ] {
            // MIX-only writes negotiate the next format without reading SPEAKERS.
            transfer(&mut bus, Direction::Write, |buffer| {
                reply(buffer, 0x80000000)
            });
            assert_eq!(bus.monitor().mix_mismatched_hz[slot], Some(44100));
            assert_eq!(
                transfer(&mut bus, Direction::Read, |_| unreachable!()),
                Outcome::Deferred
            );
            if outcome == Outcome::Deferred {
                let mut idle = Routing::prepare(&empty_profile(), 48000).unwrap();
                bus.swap_routing(&mut idle).unwrap();
            }
            let result = transfer(&mut bus, Direction::Write, |buffer| match outcome {
                Outcome::Failed => None,
                Outcome::Short => Some(RESPONSE - 1),
                Outcome::Reported(_) => reported(buffer),
                Outcome::Complete => reply(buffer, code),
                _ => unreachable!(),
            });
            assert_eq!(result, outcome);
            let monitor = bus.monitor();
            assert_eq!(monitor.streams[1][slot].code, code);
            assert_eq!(
                monitor.mix_mismatched_hz[slot], None,
                "{layout:?} {code:#x}"
            );
        }
        assert_eq!(bus.monitor().failed_writes, 3);
    }
}

#[test]
fn interrupted_speakers_clear_live_status_and_restart_onset_without_losing_mix() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        for (outcome, code) in [
            (Outcome::Deferred, 3),
            (Outcome::Failed, 0x80000064),
            (Outcome::Short, 0x80000065),
            (Outcome::Reported(1), 0x80000066),
        ] {
            let mut bus = mic_bus_for(false, layout);
            bus.shared_speakers(true);
            transfer(&mut bus, Direction::Read, |buffer| {
                pcm_reply(buffer, devices, 2);
                let rate_offset = SPEAKER_FORMATS + FORMAT_BYTES + 4;
                buffer[rate_offset..rate_offset + 4].copy_from_slice(&44100u32.to_le_bytes());
                Some(RESPONSE)
            });
            let before = bus.monitor();
            assert!(before.runs[0].running);
            assert_eq!(before.mismatched_hz[1], Some(44100));

            // Removing the final shared client leaves only the local MIX route.
            let deferred = outcome == Outcome::Deferred;
            bus.shared_speakers(!deferred);
            for block in 1..=2 {
                let result = transfer(&mut bus, Direction::Read, |buffer| match outcome {
                    Outcome::Failed => None,
                    Outcome::Short => Some(RESPONSE - 1),
                    Outcome::Reported(_) => reported(buffer),
                    _ => unreachable!(),
                });
                assert_eq!(result, outcome);
                let monitor = bus.monitor();
                assert_eq!(monitor.streams[0][1].code, code);
                assert_eq!(monitor.mismatched_hz[1], None, "{layout:?} {outcome:?}");
                assert!(!monitor.runs[0].running);
                assert_eq!(monitor.runs[0].silent_runs, 1);
                assert_eq!(monitor.failed_reads, if deferred { 0 } else { block });

                let mut driver = [0.; 128];
                driver[16] = 0.5;
                bus.write(&[0.; 128], &driver, block, |buffer| {
                    pcm_reply(buffer, devices, 2)
                })
                .unwrap();
                assert_eq!(bus.capture_samples()[8], 0.5);
            }
            bus.shared_speakers(true);
            transfer(&mut bus, Direction::Read, |buffer| {
                buffer[HEADER..HEADER + 2].copy_from_slice(&32767i16.to_le_bytes());
                pcm_reply(buffer, devices, 2)
            });
            let resumed = bus.monitor().runs[0];
            assert_eq!(resumed.starts, 2);
            assert_eq!(resumed.first, Some(0));
        }
    }
}

#[test]
fn clock_reset_is_latched_and_transient_errors_are_not_disconnects() {
    let mut bus = mic_bus(true);
    let mut input = vec![0.; 32 * 4];
    let mut output = input.clone();
    bus.read(&mut input, &mut output, 0, |buffer| {
        buffer[FORMAT_CHANGED] = 1;
        Some(RESPONSE)
    })
    .unwrap();
    bus.read(&mut input, &mut output, 1, |_| Some(RESPONSE))
        .unwrap();
    assert!(bus.take_clock_reset());
    assert!(!bus.take_clock_reset());
    bus.read(&mut input, &mut output, 2, |_| None).unwrap();
    assert!(!bus.disconnected());
    for i in 3..24_002 {
        bus.read(&mut input, &mut output, i, |_| None).unwrap();
    }
    assert!(bus.disconnected());
    bus.read(&mut input, &mut output, 24_002, |_| Some(RESPONSE))
        .unwrap();
    assert!(!bus.disconnected());
}

#[test]
fn mix_silences_nan_in_pcm_without_muting_adjacent_samples() {
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let devices = layout.settings().0 as usize;
        let channels_per_device = 32 / devices;
        // mic_bus_for routes DRIVER OUT 5/6 to zero-based MIX lanes 2/3.
        let device = 2 / channels_per_device;
        for width in [3, 4, 2] {
            let stride = channels_per_device * width;
            let reply = |buffer: &mut [u8]| {
                pcm_reply(buffer, devices, devices);
                let wave_format = &mut buffer[MIX_FORMATS + FORMAT_BYTES * device..];
                wave_format[8..12].copy_from_slice(&(48000 * stride as u32).to_le_bytes());
                wave_format[12] = stride as u8;
                wave_format[14] = (8 * width) as u8;
                Some(RESPONSE)
            };
            let mut bus = mic_bus_for(false, layout);
            bus.read(&mut [0.; 128], &mut [0.; 128], 0, reply).unwrap();
            let mut driver = [0.; 128];
            driver[16] = f64::NAN;
            driver[17] = 0.5;
            driver[20] = 0.5;
            bus.write(&[0.; 128], &driver, 0, |buffer| {
                let start = HEADER
                    + device * channels_per_device * 4 * 4
                    + (2 % channels_per_device) * width;
                let pcm = &buffer[start..];
                let half = &0x3fff_ffff_i32.to_le_bytes()[4 - width..];
                assert_eq!(
                    &pcm[..width],
                    &[0; 4][..width],
                    "{layout:?} PCM{}",
                    8 * width
                );
                assert_eq!(&pcm[width..2 * width], half);
                assert_eq!(&pcm[stride..stride + width], half);
                reply(buffer)
            })
            .unwrap();
            assert_eq!(&bus.capture_samples()[8..10], &[0., 0.5]);
            assert_eq!(&bus.capture_peaks()[2..4], &[0.5, 0.5]);
        }
    }
}

#[test]
fn mix_reports_overload_before_clamping_only_on_delivered_channels() {
    let mut bus = mic_bus(false);
    bus.read(&mut [0.; 128], &mut [0.; 128], 0, |buffer| {
        mix_reply(buffer, 48000)
    })
    .unwrap();
    let mut driver = [0.; 128];
    driver[16] = -1.5;
    driver[20] = 1.;
    bus.write(&[0.; 128], &driver, 0, |buffer| mix_reply(buffer, 48000))
        .unwrap();
    assert_eq!(bus.capture_samples()[8], -1.);
    assert_eq!(&bus.capture_peaks()[2..4], &[1.5, 1.]);
    bus.write(&[0.; 128], &driver, 0, |_| None).unwrap();
    assert_eq!(bus.capture_peaks(), &[0.; 32]);
}

fn transfer(
    bus: &mut Bus,
    direction: Direction,
    reply: impl FnOnce(&mut [u8]) -> Option<usize>,
) -> Outcome {
    match direction {
        Direction::Read => bus.read(&mut [0.; 128], &mut [0.; 128], 0, reply),
        Direction::Write => bus.write(&[0.; 128], &[0.; 128], 0, reply),
    }
    .unwrap()
}

fn reported(buffer: &mut [u8]) -> Option<usize> {
    buffer[PACKET_ERROR..PACKET_ERROR + 4].copy_from_slice(&1u32.to_le_bytes());
    Some(RESPONSE)
}

#[test]
fn sustained_packet_errors_accumulate_per_direction() {
    for direction in [Direction::Read, Direction::Write] {
        let other = if direction == Direction::Read {
            Direction::Write
        } else {
            Direction::Read
        };
        for layout in [
            LegacyDeviceLayout::SixteenStereo,
            LegacyDeviceLayout::FourEightChannel,
        ] {
            for alternate in [false, true] {
                let mut bus = mic_bus_for(true, layout);
                for i in 1..=36_000 {
                    let missing = alternate && i % 2 == 0;
                    let outcome = transfer(&mut bus, direction, |buffer| {
                        if missing {
                            None
                        } else {
                            reported(buffer)
                        }
                    });
                    assert_eq!(
                        outcome,
                        if missing {
                            Outcome::Failed
                        } else {
                            Outcome::Reported(1)
                        }
                    );
                    // Successful transfers in the opposite direction cannot hide a fault.
                    assert_eq!(
                        transfer(&mut bus, other, |_| Some(RESPONSE)),
                        Outcome::Complete
                    );
                    assert_eq!(
                        bus.disconnected(),
                        i >= 24_000,
                        "{direction:?}, alternate={alternate}, block {i}"
                    );
                }
                assert_eq!(
                    transfer(&mut bus, direction, |_| Some(RESPONSE)),
                    Outcome::Complete
                );
                assert!(!bus.disconnected());
            }
        }
    }
}

#[test]
fn disabling_mix_clears_the_write_fault() {
    let mut bus = mic_bus(true);
    for _ in 0..24_000 {
        transfer(&mut bus, Direction::Write, reported);
    }
    assert!(bus.disconnected());
    let mut idle = Routing::prepare(&empty_profile(), 48000).unwrap();
    bus.swap_routing(&mut idle).unwrap();
    assert_eq!(
        transfer(&mut bus, Direction::Write, |_| unreachable!()),
        Outcome::Deferred
    );
    assert!(!bus.disconnected());
}

#[test]
fn device_status_and_isolated_packet_errors_do_not_restart_audio() {
    for direction in [Direction::Read, Direction::Write] {
        let mut bus = mic_bus(true);
        assert_eq!(
            transfer(&mut bus, direction, reported),
            Outcome::Reported(1)
        );
        assert_eq!(
            transfer(&mut bus, direction, |_| Some(RESPONSE)),
            Outcome::Complete
        );
        for code in [
            0u32, 2, 3, 4, 5, 0x80000000, 0x80000003, 0x80000067, 0x80000068,
        ] {
            for _ in 0..24_001 {
                let outcome = transfer(&mut bus, direction, |buffer| {
                    if code == 0x80000000 {
                        mix_reply(buffer, 44100);
                        buffer[SPEAKER_ACTIVE] = 1;
                        buffer[SPEAKER_FORMATS + 4..SPEAKER_FORMATS + 8]
                            .copy_from_slice(&44100u32.to_le_bytes());
                    }
                    buffer[STATUS..STATUS + 4].copy_from_slice(&code.to_le_bytes());
                    Some(RESPONSE)
                });
                assert_eq!(outcome, Outcome::Complete);
            }
            assert!(!bus.disconnected(), "{direction:?}, status {code:#x}");
        }
    }
}

// Short tails and unaligned partial groups exercise the complete PCM length.
#[test]
fn speakers_keep_the_very_first_nonzero_byte_and_clear_retired_channels() {
    use asio_link_core::oas::Route;
    for layout in [
        LegacyDeviceLayout::SixteenStereo,
        LegacyDeviceLayout::FourEightChannel,
    ] {
        let device_count = layout.settings().0 as usize;
        let channels_per_device = 32 / device_count;
        for bits in [16u8, 24, 32] {
            let sample_bytes = usize::from(bits / 8);
            for frames in [1, 3, 7, 32, 63, 256] {
                let mut profile = empty_profile();
                let mut host = vec![-0.; 32 * frames];
                let mut driver = vec![-0.; 32 * frames];
                for channel in 0..32 {
                    profile
                        .set(Route {
                            group: 2,
                            bank: 0,
                            row: channel,
                            column: channel,
                            level: 256,
                        })
                        .unwrap();
                }
                let mut bus = Bus::new(layout, &profile, frames, 48000, 32).unwrap();
                bus.use_native_packets();
                bus.shared_speakers(true);
                for channels in (1..=channels_per_device).rev() {
                    let stride = channels * sample_bytes;
                    let reply = |buffer: &mut [u8]| {
                        let outcome = pcm_reply_bits(buffer, device_count, device_count, bits);
                        for j in 0..device_count {
                            let wave_format =
                                &mut buffer[SPEAKER_FORMATS + FORMAT_BYTES * j..][..FORMAT_BYTES];
                            wave_format[2] = channels as u8;
                            wave_format[12] = stride as u8;
                            wave_format[8..12]
                                .copy_from_slice(&(48000 * stride as u32).to_le_bytes());
                        }
                        outcome
                    };
                    host.fill(-0.);
                    bus.read(&mut host, &mut driver, 0, |buffer| {
                        buffer[HEADER..].fill(0x10);
                        pcm_reply_bits(buffer, device_count, device_count, bits)
                    })
                    .unwrap();
                    assert!(bus.speaker_samples().iter().all(|&x| x > 0.));
                    assert_eq!(bus.decoded_speakers(), u32::MAX);
                    // A narrower group leaves stale lanes and nonzero packet padding.
                    host.fill(-0.);
                    bus.read(&mut host, &mut driver, 1, |buffer| {
                        for bank in
                            buffer[HEADER..].chunks_exact_mut(channels_per_device * frames * 4)
                        {
                            bank[stride * frames..].fill(0xff);
                        }
                        reply(buffer)
                    })
                    .unwrap();
                    assert!(bus
                        .speaker_samples()
                        .iter()
                        .chain(&host)
                        .chain(&driver)
                        .all(|x| x.to_bits() == 0));
                    assert_eq!(bus.decoded_speakers(), 0);
                    bus.read(&mut host, &mut driver, 2, |buffer| {
                        pcm_reply_bits(buffer, device_count, 0, bits)
                    })
                    .unwrap();
                    assert_eq!(bus.decoded_speakers(), 0);
                    bus.read(&mut host, &mut driver, 3, reply).unwrap();
                    assert_eq!(bus.decoded_speakers(), 0);
                    assert!(bus.monitor().runs[..device_count]
                        .iter()
                        .all(|r| r.first.is_none() && r.running));
                    let last_device = device_count - 1;
                    for byte_offset in [stride * frames - 1, stride * (frames / 2), 0] {
                        host.fill(-0.);
                        bus.read(&mut host, &mut driver, 4, |buffer| {
                            buffer[HEADER
                                + last_device * channels_per_device * frames * 4
                                + byte_offset] = 1;
                            reply(buffer)
                        })
                        .unwrap();
                        let lane = last_device * channels_per_device
                            + (byte_offset % stride) / sample_bytes;
                        let frame = byte_offset / stride;
                        assert_eq!(
                            bus.decoded_speakers(),
                            ((1_u32 << channels) - 1) << (last_device * channels_per_device)
                        );
                        for (i, &sample) in bus.speaker_samples().iter().enumerate() {
                            assert_eq!(sample != 0., i == lane * frames + frame);
                            assert_eq!(sample.to_bits(), host[i].to_bits());
                        }
                        assert_eq!(
                            bus.monitor().runs[last_device].first,
                            Some((2 * frames - 1) as u64)
                        );
                    }
                    assert_ne!(
                        bus.read(&mut host, &mut driver, 5, |_| None).unwrap(),
                        Outcome::Complete
                    );
                    assert!(bus.speaker_samples().iter().all(|x| x.to_bits() == 0));
                    assert_eq!(bus.decoded_speakers(), 0);
                }
            }
        }
    }
}
