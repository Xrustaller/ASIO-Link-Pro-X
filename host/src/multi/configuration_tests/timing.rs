use super::*;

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
