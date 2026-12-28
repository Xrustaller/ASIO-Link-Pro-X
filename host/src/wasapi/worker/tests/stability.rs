use super::*;
use asio_link_core::pcm::{Channel, Format};

#[test]
fn render_stall_does_not_splice_pre_gap_audio_into_a_trimmed_queue() {
    for (hz, frames) in [(48_000, 480), (44_100, 441)] {
        let port = Port::new(&endpoint("usb", 1), Access::Shared, RATE, 64);
        let mut stream = Stream::new(&port.shared, false);
        stream.opened(hz, 1, 10).unwrap();
        let queue = &port.shared.queue;
        let mut packet = vec![0.; frames];
        for _ in 0..25 {
            assert!(queue.push(64, |_| [0.75, 0.]));
        }
        stream.render(&mut packet).unwrap();
        assert!(queue.primed() && packet[frames - 1] > 0.5);

        // The ASIO producer keeps writing for 100 ms while render stalls.
        // This triggers a trim on read, not an overflow on write.
        for _ in 0..75 {
            assert!(queue.push(64, |_| [0.; 2]));
        }
        assert!(queue.primed() && queue.fill() > 3 * queue.target());
        assert_eq!(queue.events().total(), 0);
        stream.render(&mut packet).unwrap();
        assert!(packet.iter().all(|&x| x == 0.), "old audio at {hz} Hz");
        for _ in 0..5 {
            for _ in 0..8 {
                assert!(queue.push(64, |_| [-0.5, 0.]));
            }
            stream.render(&mut packet).unwrap();
        }
        assert!(packet[frames - 1] < -0.4, "no recovery at {hz} Hz");
        let status = port.take_status();
        assert_eq!(status.drops, 1);
        assert_eq!(status.events.trims, 1);
        assert!(status.online);
    }
}

#[test]
fn capture_gap_preserves_headroom_and_drains_only_the_interrupted_tail() {
    let port = Port::new(&endpoint("mic", 1), Access::Capture, RATE, 64);
    let mut stream = Stream::new(&port.shared, true);
    stream.opened(RATE, 1, 10).unwrap();
    let queue = &port.shared.queue;
    let initial = port.take_status().latency_ms;
    for step in [1, 2] {
        let target = queue.target();
        assert!(queue.push(target + 63, |_| [1.; 2]));
        assert!(queue.pop(target, |_, _| {}));
        assert!(!queue.pop(64, |_, _| panic!()));
        assert_eq!(queue.fill(), 0);
        stream.discontinuity().unwrap();
        assert_eq!(queue.target(), target);
        stream.capture(&[0.; FRAMES]).unwrap();
        // Each starvation adds 4 ms at 48 kHz.
        assert_eq!(queue.target(), queue.base + step * 192);
        let status = port.take_status();
        assert_eq!(status.latency_ms, initial + step as u32 * 4);
        assert_eq!(status.events.underruns, step as u64);
        assert_eq!(status.events.discontinuities, step as u64);
        assert_eq!(status.drops, 2 * step as u64);
        assert!(queue.push(queue.target(), |_| [0.; 2]));
        assert!(queue.pop(queue.fill(), |_, samples| assert_eq!(samples, [0.; 2])));
    }
    // No silent growth, no permanent penalty after a healthy run.
    for _ in 0..24_000 {
        stream.observe_packet(FRAMES).unwrap();
    }
    assert_eq!(queue.target(), queue.base);
    assert_eq!(port.take_status().latency_ms, initial);
}

#[test]
fn reserve_ignores_isolated_bursts_and_caps_long_transfers() {
    let queue = Queue::new(RATE, 64);
    let mut reserve = Reserve::default();
    let rate = RATE as usize;
    for packet_frames in [480, 1_440, 480] {
        assert!(!reserve.observe(&queue, rate, packet_frames, false));
    }
    for _ in 0..30 {
        reserve.observe(&queue, rate, 4_800, true);
    }
    for _ in 0..600 {
        reserve.observe(&queue, rate, 4_800, false);
        assert_eq!(queue.target(), queue.base + rate * 60 / 1000);
    }
    queue.reset();
    assert_eq!(queue.target(), queue.base);
}

#[test]
fn worker_errors_isolate_failed_ports_and_reject_stale_render_writes() {
    for input in [true, false] {
        let access = if input {
            Access::Capture
        } else {
            Access::Shared
        };
        let port = Port::new(&endpoint("usb", 2), access, RATE, 64);
        let queue = &port.shared.queue;
        let failed = run_session(&port.shared, input, |stream| {
            stream.opened(RATE, 2, 10)?;
            assert!(queue.push(queue.base, |_| [0.75; 2]));
            Err("unplugged".into())
        });
        assert!(failed.is_err() && !port.take_status().online);
        let mut lane = [1.; 128];
        let mut peaks = [0.; 2];
        port.send(&lane, &mut peaks);
        assert_eq!(queue.fill(), queue.base);
        port.receive(&mut lane, &mut peaks);
        assert_eq!(lane, [0.; 128]);
        assert_eq!(peaks, [0.; 2]);
        let stale = queue.writer();
        run_session(&port.shared, input, |stream| {
            stream.opened(44_100, 1, 10)?;
            assert!(port.take_status().online);
            assert!(!queue.push_at(stale, 64, |_| panic!()));
            assert_eq!(queue.fill(), 0);
            assert!(queue.push(queue.base, |_| [0.125; 2]));
            assert!(queue.pop(queue.base, |_, p| assert_eq!(p, [0.125; 2])));
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn long_packets_with_opposing_clocks_keep_both_monitor_paths_continuous() {
    const BLOCK: usize = 64;
    const HZ: [u32; 2] = [44_100, 48_000];
    const PACKET: [usize; 2] = [882, 480]; // 20 ms and 10 ms
    const TONE: [f64; 2] = [223., 139.];
    let pcm = Channel {
        format: Format::I24,
        stride: 3,
    };
    let mut config = Config::default();
    for slot in [0, 1] {
        config.inputs[slot] = Some(endpoint(&format!("in{slot}"), 1));
        config.outputs[slot] = Some(endpoint(&format!("out{slot}"), 1));
        for group in [WINDOWS_IN, WINDOWS_OUT] {
            config
                .routes
                .push(route(group, 0, 2 * slot as u8, slot as u8, 256));
        }
    }
    let mut rack = Rack::prepare(&config, Devices::default(), BLOCK, |e, access| {
        Ok(Arc::new(Port::new(e, access, RATE, BLOCK)))
    })
    .unwrap()
    .unwrap();
    let devices = rack.devices.clone();
    let mut streams = [0usize, 1, 2, 3].map(|i| {
        let ports = if i < 2 {
            &devices.inputs
        } else {
            &devices.outputs
        };
        let mut stream = Stream::new(&ports[i % 2].as_ref().unwrap().shared, i < 2);
        stream.opened(HZ[i % 2], 1, 10).unwrap();
        stream
    });
    let initial = devices.status();
    let mut packets = [0usize; 4];
    let mut data = [0f32; PACKET[0]];
    let mut last = [None::<f32>; 2];
    let mut cycles = [0usize; 2];
    let mut observed = [0usize; 2];

    // The four endpoints exchange data only through the ASIO callback.
    // Schedule each by absolute sample position and jitter only its delivery.
    for block in 1..=20 * RATE as usize / BLOCK {
        let now = (block * BLOCK) as f64 / f64::from(RATE);
        for (i, stream) in streams.iter_mut().enumerate() {
            let slot = i % 2;
            let packet_index = packets[i];
            let size = PACKET[slot];
            let rate = f64::from(HZ[slot]);
            let ppm = [-850., 150., 850., -200.][i];
            let phase_us = [235., 700., 1730., 1300.][i];
            // Repeatable ±810 μs jitter. Different strides stagger the devices.
            let jitter_us = ((packet_index * [7, 11, 17, 19][i] % 31) as f64 - 15.) * 54.;
            let due_secs = ((packet_index + 1) * size) as f64 / (rate * (1. + ppm * 1e-6));
            if due_secs + (phase_us + jitter_us) * 1e-6 > now {
                continue;
            }
            packets[i] += 1;
            let samples = &mut data[..size];
            let sign = [1., -1.][slot];
            if i < 2 {
                let step = std::f64::consts::TAU * TONE[slot] / rate;
                for (j, x) in samples.iter_mut().enumerate() {
                    *x =
                        sign * (0.4 + 0.1 * (step * (packet_index * size + j) as f64).sin()) as f32;
                }
                stream.capture(samples).unwrap();
            } else {
                samples.fill(f32::NAN);
                stream.render(samples).unwrap();
                if now > 1. {
                    for &sample in samples.iter() {
                        let level = sign * sample;
                        assert!(
                            (0.299..=0.501).contains(&level),
                            "slot {slot} at {now}: {level}"
                        );
                        if let Some(prev) = last[slot] {
                            assert!((prev - level).abs() < 0.004, "jump in slot {slot} at {now}");
                            cycles[slot] += usize::from(prev < 0.4 && level >= 0.4);
                        }
                        last[slot] = Some(level);
                        observed[slot] += 1;
                    }
                }
            }
        }
        let mut bus = [0.; BLOCK * 2];
        rack.receive(&mut bus, &mut []);
        for lane in bus.as_chunks_mut::<BLOCK>().0 {
            let mut raw = [0; BLOCK * 3];
            assert!(!pcm.encode_device(lane, &mut raw).unwrap());
            pcm.decode(&raw, lane, 256, false, None).unwrap();
        }
        rack.send(&bus, &[]);
    }
    // Lifetime counters also cover priming, before the waveform checks start.
    let status = devices.status();
    for slot in [0, 1] {
        assert_eq!(status.inputs[slot].drops, 0, "capture {slot}");
        assert_eq!(status.outputs[slot].drops, 0, "render {slot}");
        let hz = cycles[slot] as f64 * f64::from(HZ[slot]) / observed[slot] as f64;
        assert!((hz / TONE[slot] - 1.).abs() < 0.005, "slot {slot}: {hz} Hz");
    }
    assert!(status.inputs[0].latency_ms > initial.inputs[0].latency_ms);
    assert!(status.outputs[0].latency_ms > initial.outputs[0].latency_ms);
    assert_eq!(status.inputs[1].latency_ms, initial.inputs[1].latency_ms);
    assert_eq!(status.outputs[1].latency_ms, initial.outputs[1].latency_ms);
}
