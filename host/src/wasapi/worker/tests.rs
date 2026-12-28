//! Offline devices use the same queues and converters as the WASAPI workers.
//! No COM apartments, endpoints, threads or physical audio are involved.
use super::*;
use crate::wasapi::{io::Stream as _, Config, Devices, Rack, SLOTS, WINDOWS_IN, WINDOWS_OUT};
use asio_link_core::oas::Route;

mod stability;

const RATE: u32 = 48_000;
const FRAMES: usize = 480;

pub(crate) struct TestRack {
    source: Arc<Port>,
    sink: Arc<Port>,
    frames: usize,
}

impl TestRack {
    pub(crate) fn online(&self, online: bool) {
        for port in [&self.source, &self.sink] {
            port.shared.set_online(false);
            if online {
                port.shared.queue.reset();
                port.shared.set_online(true);
            }
        }
    }

    pub(crate) fn output(&self) -> Option<[f32; 2]> {
        let mut first = None;
        self.sink.shared.queue.pop(self.frames, |i, frame| {
            if i == 0 {
                first = Some(frame);
            }
        });
        first
    }
}

/// A single callback at a time, without endpoint startup latency.
pub(crate) fn install_test_rack(
    stream: &crate::Standalone,
    routes: Vec<Route>,
    frames: usize,
    input: [f32; 2],
) -> TestRack {
    let mut config = Config {
        routes,
        ..Config::default()
    };
    config.inputs[0] = Some(endpoint("source", 2));
    config.outputs[0] = Some(endpoint("sink", 2));
    let rack = Rack::prepare(&config, Devices::default(), frames, |e, access| {
        let mut port = Port::new(e, access, RATE, frames);
        let shared = Arc::get_mut(&mut port.shared).unwrap();
        shared.queue.base = frames;
        if access == Access::Capture {
            assert!(shared
                .queue
                .push(frames, |i| if i == 0 { input } else { [0.; 2] }));
        }
        shared.set_online(true);
        Ok(Arc::new(port))
    })
    .unwrap()
    .unwrap();
    let source = rack.devices.inputs[0].as_ref().unwrap().clone();
    let sink = rack.devices.outputs[0].as_ref().unwrap().clone();
    stream.windows_monitor.replace(rack.devices.clone());
    let old = crate::wasapi::with_client(|client| client.windows.replace(rack)).unwrap();
    drop(old);
    TestRack {
        source,
        sink,
        frames,
    }
}

fn endpoint(id: &str, channels: usize) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: id.into(),
        channels,
        rate: RATE,
    }
}

fn route(group: u32, bank: u8, row: u8, column: u8, level: i32) -> Route {
    Route {
        group,
        bank,
        row,
        column,
        level,
    }
}

fn rack(config: &Config) -> Box<Rack> {
    Rack::prepare(config, Devices::default(), FRAMES, |e, access| {
        Ok(Arc::new(Port::new(e, access, RATE, FRAMES)))
    })
    .unwrap()
    .unwrap()
}

#[test]
fn callback_peaks_match_pcm_across_mono_stereo_and_unaligned_blocks() {
    for channels in [1, 2] {
        for frames in [1, 7, 32, 63, 64, 257, 512] {
            let mut port = Port::new(&endpoint("monitor", channels), Access::Shared, RATE, frames);
            let shared = Arc::get_mut(&mut port.shared).unwrap();
            shared.queue.base = frames;
            shared.set_online(true);
            let mut held = [0.125, 0.25];
            let mut incoming = held;
            let mut outgoing = held;
            let mut samples = vec![0.; frames * 2];
            let mut actual = samples.clone();
            for block in 0..5 {
                for (i, x) in samples.iter_mut().enumerate() {
                    *x = match (block + i) % 29 {
                        0 => f64::NAN,
                        1 => f64::INFINITY,
                        2 => f64::MAX,
                        3 => -0.,
                        _ => ((block + i) as f64 * 0.29).sin() * 1.7,
                    };
                }
                port.send(&samples, &mut outgoing);
                port.receive(&mut actual, &mut incoming);
                for (i, (&x, &y)) in samples.iter().zip(&actual).enumerate() {
                    let channel = i / frames;
                    let expected = if channel < channels {
                        finite(x as f32)
                    } else {
                        0.
                    };
                    assert_eq!(y.to_bits(), f64::from(expected).to_bits());
                    held[channel] = f32::max(held[channel], expected.abs());
                }
                assert_eq!(incoming, held);
                assert_eq!(outgoing, held);
            }
        }
    }
}

#[test]
fn direct_monitor_and_daw_return_mix_across_different_device_rates() {
    let mut config = Config::default();
    config.inputs[2] = Some(endpoint("microphone", 2));
    config.outputs[3] = Some(endpoint("headphones", 2));
    config.routes = vec![
        route(WINDOWS_IN, 0, 4, 63, 128),
        route(WINDOWS_IN, 1, 5, 0, 256),
        route(WINDOWS_OUT, 0, 6, 63, 256),
        route(WINDOWS_OUT, 1, 6, 0, 256),
        route(WINDOWS_OUT, 1, 7, 0, 256),
    ];
    let mut rack = rack(&config);
    let devices = rack.devices.clone();
    let mut mic = Stream::new(&devices.inputs[2].as_ref().unwrap().shared, true);
    let mut sink = Stream::new(&devices.outputs[3].as_ref().unwrap().shared, false);
    mic.opened(44100, 2, 8).unwrap();
    sink.opened(48000, 2, 12).unwrap();
    let samples = [0.5, -0.25].repeat(441);
    let mut host = vec![0.; FRAMES * 64];
    let mut output = [0.; FRAMES];
    let mut rendered = [0.; FRAMES * 2];
    let mut silence = true;
    for block in 0..80 {
        mic.capture(&samples).unwrap();
        host.fill(0.);
        host[63 * FRAMES..].fill(0.0625);
        output.fill(0.);
        rack.receive(&mut host, &mut output);
        // Add a DAW return to the signal sent directly to HOST OUT.
        for value in &mut output {
            *value += 0.125;
        }
        rack.send(&host, &output);
        sink.render(&mut rendered).unwrap();
        if block == 0 {
            assert_eq!(rendered, [0.; FRAMES * 2]);
        }
        if block >= 40 {
            assert!(host[..63 * FRAMES].iter().all(|v| *v == 0.));
            for pair in rendered.as_chunks::<2>().0 {
                assert!((pair[0] - 0.1875).abs() < 0.001, "{pair:?}");
                assert!((pair[1] + 0.125).abs() < 0.001, "{pair:?}");
            }
            silence = false;
        }
    }
    assert!(!silence);
    let status = rack.devices.status();
    assert_eq!(status.inputs[2].rate, 44100);
    assert_eq!(status.inputs[2].channels, 2);
    assert!(status.inputs[2].peaks[0] >= 0.499);
    assert!(status.outputs[3].peaks[1] >= 0.124);
    assert!(status.outputs[3].latency_ms >= 12 + 30);
    assert_eq!(rack.devices.status().inputs[2].peaks, [0.; 2]);
    assert_eq!(rack.devices.status().outputs[3].peaks, [0.; 2]);
}

#[test]
fn delayed_stereo_impulses_cross_44100_and_48000_once_at_each_asio_block_size() {
    const PERIOD: usize = 441; // 10 ms at the two Windows endpoints.
    const FIRST: usize = 100 * PERIOD - 1;
    const GAP: usize = 43;
    let mut config = Config::default();
    config.inputs[0] = Some(endpoint("mic", 2));
    config.outputs[0] = Some(endpoint("headphones", 2));
    for channel in [0, 1] {
        config
            .routes
            .push(route(WINDOWS_IN, 0, channel, channel, 256));
        config
            .routes
            .push(route(WINDOWS_OUT, 0, channel, channel, 256));
    }

    for frames in [64, 128, 256, 512] {
        let mut rack = Rack::prepare(&config, Devices::default(), frames, |e, access| {
            Ok(Arc::new(Port::new(e, access, RATE, frames)))
        })
        .unwrap()
        .unwrap();
        let devices = rack.devices.clone();
        let mut mic = Stream::new(&devices.inputs[0].as_ref().unwrap().shared, true);
        let mut sink = Stream::new(&devices.outputs[0].as_ref().unwrap().shared, false);
        mic.opened(44100, 2, 10).unwrap();
        sink.opened(44100, 2, 10).unwrap();
        let mut host = vec![0.; frames * 2];
        let mut rendered = Vec::with_capacity(200 * PERIOD);
        let mut due = 0;
        for packet in 0..200 {
            // After a second of silence, straddle a packet boundary with two
            // distinguishable one-sample markers. Keep sending silence after.
            let mut data = [0.; PERIOD * 2];
            if packet == 99 {
                data[2 * (PERIOD - 1)] = 0.875;
            } else if packet == 100 {
                data[2 * (GAP - 1) + 1] = -0.5;
            }
            mic.capture(&data).unwrap();
            due += RATE as usize / 100;
            while due >= frames {
                host.fill(0.);
                rack.receive(&mut host, &mut []);
                rack.send(&host, &[]);
                due -= frames;
            }
            data.fill(0.);
            sink.render(&mut data).unwrap();
            rendered.extend_from_slice(data.as_chunks::<2>().0);
        }

        let status = rack.devices.status();
        assert_eq!(status.inputs[0].drops, 0, "capture, {frames}");
        assert_eq!(status.outputs[0].drops, 0, "render, {frames}");
        let mut positions = [0; 2];
        for (channel, level) in [0.875, -0.5].into_iter().enumerate() {
            let samples = rendered.iter().map(|pair| pair[channel] / level);
            let (at, peak) = samples
                .clone()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap();
            assert!(
                (FIRST + PERIOD..FIRST + 20 * PERIOD).contains(&at),
                "{frames}/{channel}: {at}"
            );
            assert!(peak > 0.35, "{frames}/{channel}: {peak}");
            // The converter spreads a marker across adjacent samples. Its
            // signed area stays close to one and no separate copy may appear.
            let area: f32 = samples.clone().sum();
            assert!((area - 1.).abs() < 0.08, "{frames}/{channel}: {area}");
            assert!(
                samples
                    .enumerate()
                    .all(|(i, v)| i.abs_diff(at) <= 12 || v.abs() < 0.1),
                "second impulse at {frames}/{channel}"
            );
            positions[channel] = at;
        }
        assert!(
            positions[1].abs_diff(positions[0] + GAP) <= 2,
            "{frames}: {positions:?}"
        );
    }
}

#[test]
fn sparse_ports_never_send_leftover_scratch_or_replay_a_missing_input() {
    for mask in 1..1 << SLOTS {
        let mut config = Config::default();
        for i in 0..SLOTS {
            if mask & (1 << i) == 0 {
                continue;
            }
            config.inputs[i] = Some(endpoint(&format!("in{i}"), 2));
            config.outputs[i] = Some(endpoint(&format!("out{i}"), 2));
            let left = (2 * i) as u8;
            config.routes.extend([
                route(WINDOWS_IN, 0, left, left, 256),
                route(WINDOWS_OUT, 0, left, left, 256),
                route(WINDOWS_OUT, 1, left, left, 128),
            ]);
        }
        let mut rack = rack(&config);
        let devices = rack.devices.clone();
        for p in devices.inputs.iter().flatten() {
            p.shared.set_online(true);
            assert!(p.shared.queue.push(p.shared.queue.base, |_| [0.25, 0.75]));
        }
        for p in devices.outputs.iter().flatten() {
            p.shared.set_online(true);
        }
        let mut host = vec![0.; 2 * SLOTS * FRAMES];
        let mut driver = vec![0.25; host.len()];
        // The last block underruns all inputs. Unrouted right lanes must
        // also stay silent even though the capture pass wrote to them.
        let blocks = devices
            .inputs
            .iter()
            .flatten()
            .next()
            .unwrap()
            .shared
            .queue
            .base
            / FRAMES;
        for block in 0..=blocks {
            host.fill(0.);
            rack.scratch.fill(-0.75);
            rack.receive(&mut host, &mut driver);
            rack.send(&host, &driver);
            for (i, pair) in host.as_chunks::<{ 2 * FRAMES }>().0.iter().enumerate() {
                let expected = if mask & (1 << i) != 0 && block < blocks {
                    0.25
                } else {
                    0.
                };
                assert!(pair[..FRAMES].iter().all(|&x| x == expected));
                assert!(pair[FRAMES..].iter().all(|&x| x == 0.));
            }
        }
        for p in devices.outputs.iter().flatten() {
            for block in 0..=blocks {
                let left = if block < blocks { 0.375 } else { 0.125 };
                assert!(p
                    .shared
                    .queue
                    .pop(FRAMES, |_, frame| assert_eq!(frame, [left, 0.])));
            }
        }
    }
}

#[test]
fn every_slot_is_independent_and_missing_banks_are_skipped() {
    let mut config = Config::default();
    for i in 0..SLOTS {
        config.inputs[i] = Some(endpoint(&format!("mic{i}"), 1));
        config.outputs[i] = Some(endpoint(&format!("sink{i}"), 1));
        for bank in [0, 1] {
            config
                .routes
                .push(route(WINDOWS_IN, bank, 2 * i as u8, 63 - i as u8, 256));
            config
                .routes
                .push(route(WINDOWS_OUT, bank, 2 * i as u8, 63 - i as u8, 256));
        }
    }
    let mut rack = rack(&config);
    for i in 0..SLOTS {
        let mic = &rack.devices.inputs[i].as_ref().unwrap().shared;
        mic.set_online(true);
        mic.queue
            .push(mic.queue.base, |_| [(i + 1) as f32 * 0.125, 0.]);
        let sink = &rack.devices.outputs[i].as_ref().unwrap().shared;
        sink.set_online(true);
    }
    let mut host = vec![0.; FRAMES * 64];
    for input in [true, false] {
        host.fill(0.);
        if input {
            rack.receive(&mut host, &mut []);
            rack.send(&host, &[]);
        } else {
            rack.receive(&mut [], &mut host);
            rack.send(&[], &host);
        }
        let status = rack.devices.status();
        for i in 0..SLOTS {
            let expected = (i + 1) as f32 * 0.125;
            assert_eq!(host[(63 - i) * FRAMES], f64::from(expected));
            assert_eq!(status.outputs[i].peaks, [expected, 0.]);
        }
        rack.devices.inputs[2]
            .as_ref()
            .unwrap()
            .shared
            .set_online(false);
        if input {
            let mut probe = vec![0.; FRAMES * 64];
            rack.receive(&mut probe, &mut []);
            assert_eq!(probe[61 * FRAMES], 0.);
            assert_eq!(probe[60 * FRAMES], 0.5);
            rack.devices.inputs[2]
                .as_ref()
                .unwrap()
                .shared
                .set_online(true);
        }
    }
}

#[test]
fn capture_gap_clears_queued_audio_and_converter_history_only_once() {
    let port = Port::new(&endpoint("usb", 1), Access::Capture, RATE, FRAMES);
    let mut stream = Stream::new(&port.shared, true);
    *port.shared.failure.lock().unwrap() = Some("unavailable".into());
    stream.opened(44100, 1, 10).unwrap();
    assert!(port.failure().is_none());
    let delay = port.take_status().latency_ms;
    for _ in 0..5 {
        stream.capture(&[0.75; 441]).unwrap();
    }
    assert!(port.shared.queue.fill() >= FRAMES);
    stream.discontinuity().unwrap();
    assert_eq!(port.shared.queue.fill(), 0);
    for _ in 0..5 {
        stream.capture(&[0.; 441]).unwrap();
    }
    assert!(port
        .shared
        .queue
        .pop(FRAMES, |_, frame| assert_eq!(frame, [0.; 2])));
    let status = port.take_status();
    assert_eq!(status.latency_ms, delay);
    assert_eq!(status.drops, 1);
    assert_eq!(status.events.discontinuities, 1);
    assert!(status.online);
}

#[test]
fn reopen_never_reports_an_unread_peak_from_the_previous_stream() {
    for (access, input) in [
        (Access::Capture, true),
        (Access::Shared, false),
        (Access::Exclusive, false),
    ] {
        let port = Port::new(&endpoint("device", 2), access, RATE, FRAMES);
        for (rate, channels) in [(RATE, 2), (44100, 1)] {
            let mut first = Stream::new(&port.shared, input);
            first.opened(RATE, 2, 10).unwrap();
            let old = port.session();
            port.publish(old, [1.25, 0.5]);
            drop(first);
            // The UI can be hidden for the entire reconnect.
            let mut next = Stream::new(&port.shared, input);
            next.opened(rate, channels, 10).unwrap();
            assert_eq!(port.take_status().peaks, [0.; 2]);
            assert_ne!(port.session(), old);
            // A callback started before the close may finish after the next open.
            port.publish(old, [1.25, 0.5]);
            port.publish(port.session(), [0.125, 0.]);
            assert_eq!(port.take_status().peaks, [0.125, 0.]);
        }
    }
}

#[test]
fn reopen_discards_queued_sound_and_filter_tail_before_a_mono_stream() {
    let port = Port::new(&endpoint("mic", 2), Access::Capture, RATE, FRAMES);
    let mut mic = Stream::new(&port.shared, true);
    mic.opened(RATE, 2, 10).unwrap();
    for _ in 0..5 {
        mic.capture(&[0.75; FRAMES * 2]).unwrap();
    }
    assert!(port.shared.queue.fill() >= FRAMES);
    drop(mic);
    let mut lane = [1.; FRAMES * 2];
    port.receive(&mut lane, &mut [0.; 2]);
    assert_eq!(lane, [0.; FRAMES * 2]);
    let mut mic = Stream::new(&port.shared, true);
    mic.opened(44100, 1, 10).unwrap();
    assert_eq!(port.shared.queue.fill(), 0);
    let mut peak = [0.; 2];
    for block in 0..50 {
        let mut data = [0.; 441];
        if block == 30 {
            data[0] = 0.875;
        }
        mic.capture(&data).unwrap();
        port.receive(&mut lane, &mut peak);
        if block < 30 {
            assert_eq!(lane, [0.; FRAMES * 2]);
        }
        assert_eq!(&lane[FRAMES..], &[0.; FRAMES]);
    }
    assert!(peak[0] > 0.25);
    assert_eq!(peak[1], 0.);
    assert_eq!(port.take_status().channels, 1);
}

#[test]
fn route_edits_and_renames_keep_workers_and_queued_frames() {
    let mut config = Config::default();
    config.inputs[0] = Some(endpoint("A", 2));
    let mut first = rack(&config);
    let device = first.devices.inputs[0].as_ref().unwrap().clone();
    device.shared.set_online(true);
    let queue = &device.shared.queue;
    queue.push(queue.base, |_| [0.25, 0.5]);
    let mut host = [0.; FRAMES];
    first.receive(&mut host, &mut []);
    assert_eq!(host, [0.; FRAMES]); // No automatic routes.
    let sessions = first.devices.sessions();
    assert_ne!(sessions[0][0], 0);
    config.inputs[0].as_mut().unwrap().name = "renamed".into();
    config.routes.push(route(WINDOWS_IN, 0, 1, 0, 256));
    let mut second = Rack::prepare(&config, first.devices.clone(), FRAMES, |_, _| panic!())
        .unwrap()
        .unwrap();
    assert_eq!(second.devices.sessions(), sessions);
    let (observed, status) = second.devices.readings();
    assert_eq!(observed, sessions);
    assert_eq!(status.inputs[0].peaks, [0.25, 0.5]);
    assert_eq!(second.devices.status().inputs[0].peaks, [0.; 2]);
    second.receive(&mut host, &mut []);
    assert_eq!(host, [0.5; FRAMES]);
    assert!(Rack::prepare(
        &Config::default(),
        second.devices.clone(),
        FRAMES,
        |_, _| panic!()
    )
    .unwrap()
    .is_none());
}

#[test]
fn change_access_only_reopens_the_selected_output_and_never_reuses_its_queue() {
    let mut config = Config::default();
    config.inputs[0] = Some(endpoint("mic", 1));
    config.outputs[0] = Some(endpoint("headphones", 2));
    config.outputs[1] = Some(endpoint("vr", 2));
    config.routes.push(route(WINDOWS_OUT, 1, 2, 30, 256));
    config.routes.push(route(WINDOWS_OUT, 1, 3, 31, 256));
    let mut before = rack(&config);
    for mode in [Access::Exclusive, Access::Shared] {
        let vr = before.devices.outputs[1].as_ref().unwrap();
        let queue = &vr.shared.queue;
        assert!(queue.push(queue.base, |_| [0.75; 2]));
        config.exclusive_outputs[1] = mode == Access::Exclusive;
        let mut after = Rack::prepare(&config, before.devices.clone(), FRAMES, |e, access| {
            assert_eq!(e.id, "vr");
            assert_eq!(access, mode);
            Ok(Arc::new(Port::new(e, access, RATE, FRAMES)))
        })
        .unwrap()
        .unwrap();
        let ports = &after.devices;
        let reopened = ports.outputs[1].as_ref().unwrap();
        assert_ne!(vr.access, reopened.access);
        assert_eq!(reopened.shared.queue.fill(), 0);
        assert!(!reopened.take_status().online);
        assert!(Arc::ptr_eq(
            ports.inputs[0].as_ref().unwrap(),
            before.devices.inputs[0].as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(
            ports.outputs[0].as_ref().unwrap(),
            before.devices.outputs[0].as_ref().unwrap()
        ));
        let mut audio = vec![0.; 32 * FRAMES];
        audio[30 * FRAMES] = 0.125;
        audio[31 * FRAMES] = -0.5;
        reopened.shared.set_online(true);
        let next = reopened.clone();
        // Fill the normal startup reserve before asking for the first packet.
        for _ in 0..next.shared.queue.target().div_ceil(FRAMES) {
            after.send(&[], &audio);
        }
        assert!(next.shared.queue.pop(FRAMES, |i, frame| {
            if i == 0 {
                assert_eq!(frame, [0.125, -0.5]);
            }
        }));
        before = Rack::prepare(&config, after.devices.clone(), FRAMES, |_, _| panic!())
            .unwrap()
            .unwrap();
    }
}

#[test]
fn rejected_graph_releases_pending_worker_without_opening_a_device() {
    let mut pending = Port::connect(&endpoint("", 2), Access::Exclusive, RATE, FRAMES).unwrap();
    let worker = Arc::get_mut(&mut pending).unwrap().worker.take().unwrap();
    let state = pending.shared.clone();
    assert!(state.ready.get().is_none());
    drop(pending);
    worker.join().unwrap();
    assert!(state.stop.load(Acquire));
    assert!(state.failure.lock().unwrap().is_none());
}

#[test]
fn exclusive_mode_requires_an_output_before_any_worker_is_created() {
    let mut config = Config::default();
    config.inputs[2] = Some(endpoint("mic", 2));
    config.exclusive_outputs[2] = true;
    assert!(Rack::prepare(&config, Devices::default(), FRAMES, |_, _| panic!()).is_err());
}

#[test]
fn invalid_device_or_route_is_rejected_before_starting_any_worker() {
    let mut config = Config::default();
    config.inputs[0] = Some(endpoint("mono", 1));
    for r in [
        route(WINDOWS_IN, 0, 1, 0, 256),
        route(WINDOWS_IN, 0, 8, 0, 256),
        route(WINDOWS_IN, 0, 0, 64, 256),
        route(WINDOWS_IN, 2, 0, 0, 256),
        route(WINDOWS_IN, 0, 0, 0, -1),
        route(WINDOWS_IN, 0, 0, 0, 257),
        route(WINDOWS_OUT, 0, 0, 0, 256),
        route(10, 0, 0, 0, 256),
    ] {
        config.routes = vec![r];
        assert!(Rack::prepare(&config, Devices::default(), FRAMES, |_, _| panic!()).is_err());
    }
    config.routes.clear();
    for e in [
        endpoint("mono", 1),
        endpoint("A", 0),
        endpoint("A", 3),
        endpoint("", 1),
    ] {
        config.inputs[1] = Some(e);
        assert!(config.validate().is_err());
    }
}

#[test]
fn capture_trim_counts_once_and_port_history_survives_reopen() {
    let port = Port::new(&endpoint("mic", 1), Access::Capture, RATE, FRAMES);
    let mut stream = Stream::new(&port.shared, true);
    stream.opened(RATE, 1, 10).unwrap();
    let queue = &port.shared.queue;
    for _ in 0..4 {
        assert!(queue.push(queue.target(), |_| [0.; 2]));
    }
    assert!(queue.pop(FRAMES, |_, _| {}));
    let status = port.take_status();
    assert_eq!(status.events.trims, 1);
    assert_eq!(status.drops, 1);
    stream.opened(44100, 1, 10).unwrap();
    assert_eq!(port.take_status().events, status.events);
}

#[test]
fn queue_overflow_and_starvation_reprime_without_corrupting_stereo() {
    let queue = Queue::new(48000, FRAMES);
    assert!(!queue.push(usize::MAX, |_| panic!()));
    assert!(queue.push(queue.base, |i| [i as f32, -(i as f32)]));
    assert!(queue.pop(queue.base, |i, p| assert_eq!(p, [i as f32, -(i as f32)])));
    assert!(!queue.pop(FRAMES, |_, _| panic!()));
    assert!(!queue.primed());
    let events = queue.events();
    assert_eq!(events.overflows, 1);
    assert_eq!(events.underruns, 1);
    assert_eq!(events.total(), 2);
    assert!(queue.push(FRAMES, |_| [1., 1.]));
    assert!(!queue.pop(FRAMES, |_, _| panic!()));
    queue.reset();
    assert_eq!(queue.fill(), 0);
    assert_eq!(queue.events(), events);
}

#[test]
fn overflow_replaces_stale_audio_and_invalidates_an_inflight_read() {
    let queue = Queue::new(RATE, 64);
    assert!(queue.push(queue.base, |_| [0.; 2]));
    assert!(queue.pop(queue.base, |_, _| {}));
    assert!(queue.primed());
    assert!(queue.push(queue.capacity(), |_| [-1., -1.]));
    // Interleave a producer overflow exactly between the first sample
    // read and the consumer trying to publish its old cursor.
    assert!(!queue.pop(64, |i, _| {
        if i == 0 {
            assert!(queue.push(64, |_| [0.25, 0.5]));
        }
    }));
    assert_eq!(queue.fill(), 64);
    assert!(!queue.primed());
    assert!(!queue.pop(64, |_, _| panic!()));
    assert!(queue.push(queue.base - 64, |_| [0.75, 1.]));
    assert!(queue.pop(queue.base, |i, pair| {
        assert_eq!(pair, if i < 64 { [0.25, 0.5] } else { [0.75, 1.] });
    }));
    assert_eq!(queue.events().overflows, 1);
    assert_eq!(queue.events().total(), 1);
}

#[test]
fn reconnect_during_overflow_cannot_publish_the_old_packet() {
    let queue = Queue::new(RATE, 64);
    assert!(queue.push(queue.capacity(), |_| [-1.; 2]));
    assert!(!queue.push(queue.base, |i| {
        if i == 0 {
            queue.reset();
        }
        [0.875; 2]
    }));
    assert_eq!(queue.fill(), 0);
    assert!(!queue.primed());
    assert!(queue.push(queue.base, |_| [0.125; 2]));
    assert!(queue.pop(queue.base, |_, pair| assert_eq!(pair, [0.125; 2])));
}

#[test]
fn long_device_period_and_small_asio_blocks_work_in_both_directions() {
    let capture = Queue::new(RATE, 64);
    let render = Queue::new(RATE, 64);
    assert!(capture.capacity() >= 7200);
    assert_eq!(capture.base, 1024);
    // A paused consumer must receive the most recent 100 ms packet.
    for i in 0..10 {
        assert!(capture.push(4800, |_| [i as f32, -(i as f32)]));
    }
    for _ in 0..75 {
        assert!(capture.pop(64, |_, frame| assert_eq!(frame, [9., -9.])));
        assert!(render.push(64, |_| [0.25, -0.5]));
    }
    assert_eq!(capture.fill(), 0);
    assert_eq!(capture.events().total(), 9);
    assert!(render.pop(4800, |_, frame| assert_eq!(frame, [0.25, -0.5])));
    assert_eq!(render.events().total(), 0);
}

#[test]
#[ignore = "one hour of offline audio, eight independent WASAPI clocks"]
fn hour_with_four_capture_and_four_playback_devices() {
    // Simulate 10 ms transfers with independent rate errors. The eight
    // channels carry different signed DC levels so a swap or a dropout
    // anywhere in the middle of a packet is observable.
    let rates = [44100, 48000, 32000, 48000];
    let mut config = Config::default();
    for i in 0..SLOTS {
        config.inputs[i] = Some(endpoint(&format!("in{i}"), 2));
        config.outputs[i] = Some(endpoint(&format!("out{i}"), 2));
        for ch in [2 * i as u8, 2 * i as u8 + 1] {
            config.routes.push(route(WINDOWS_IN, 0, ch, ch, 256));
            config.routes.push(route(WINDOWS_OUT, 0, ch, ch, 256));
        }
    }
    let mut rack = rack(&config);
    let devices = rack.devices.clone();
    let mut sources = devices
        .inputs
        .each_ref()
        .map(|p| Stream::new(&p.as_ref().unwrap().shared, true));
    let mut sinks = devices
        .outputs
        .each_ref()
        .map(|p| Stream::new(&p.as_ref().unwrap().shared, false));
    let input = std::array::from_fn::<_, SLOTS, _>(|i| {
        let level = (i + 1) as f32 * 0.125;
        [level, -level].repeat(FRAMES + 1)
    });
    for i in 0..SLOTS {
        sources[i].opened(rates[i], 2, 10).unwrap();
        sinks[i].opened(rates[SLOTS - 1 - i], 2, 10).unwrap();
    }
    let period = |rate: u32, packet: usize, clock: usize| {
        let delta = if packet.is_multiple_of(3 + clock / 2) {
            1
        } else {
            0
        };
        let nominal = rate as usize / 100;
        2 * if clock.is_multiple_of(2) {
            nominal + delta
        } else {
            nominal - delta
        }
    };
    let mut host = [0.; FRAMES * 2 * SLOTS];
    let mut output = [0.; 2 * (FRAMES + 1)];
    let mut max_fill = [0; 2 * SLOTS];
    let mut callback = Duration::ZERO;
    for packet in 0..360_000 {
        for i in 0..SLOTS {
            let packet_samples = period(sources[i].rate, packet, i);
            sources[i].capture(&input[i][..packet_samples]).unwrap();
        }
        host.fill(0.);
        let start = std::time::Instant::now();
        rack.receive(&mut host, &mut []);
        rack.send(&host, &[]);
        callback += start.elapsed();
        for i in 0..SLOTS {
            let packet_samples = period(sinks[i].rate, packet, i + SLOTS);
            sinks[i].render(&mut output[..packet_samples]).unwrap();
            if packet > 50 {
                assert!(
                    output[..packet_samples]
                        .iter()
                        .zip(&input[i])
                        .all(|(a, b)| (a - b).abs() < 0.001),
                    "packet {packet}, slot {i}"
                );
            }
        }
        for (high, stream) in max_fill.iter_mut().zip(sources.iter().chain(&sinks)) {
            *high = (*high).max(stream.shared.queue.fill());
        }
    }
    let status = devices.status();
    for port in status.inputs.iter().chain(&status.outputs) {
        assert_eq!(port.drops, 0);
    }
    assert!(max_fill.iter().all(|&fill| fill < 4 * FRAMES));
    println!(
        "360000 blocks, max queued frames {max_fill:?}, mix {:.2} us/block",
        callback.as_secs_f64() * 1e6 / 360000.
    );
}

#[test]
fn independent_device_clocks_stabilize_capture_and_render_queues() {
    let source = Port::new(&endpoint("source", 1), Access::Capture, RATE, FRAMES);
    let sink = Port::new(&endpoint("sink", 1), Access::Shared, RATE, FRAMES);
    let mut capture = Stream::new(&source.shared, true);
    let mut render = Stream::new(&sink.shared, false);
    capture.opened(RATE, 1, 10).unwrap();
    render.opened(RATE, 1, 10).unwrap();
    let mut lane = [0.; FRAMES * 2];
    let mut samples = [0.; FRAMES + 1];
    let input = [0.125; FRAMES + 1];
    // Both endpoints run about 1042 ppm faster than ASIO for 25 seconds.
    // Without correction the sink runs dry and capture gains 1250 frames.
    for i in 0..2500 {
        let packet_frames = FRAMES + i % 2;
        capture.capture(&input[..packet_frames]).unwrap();
        source.receive(&mut lane, &mut [0.; 2]);
        sink.send(&lane, &mut [0.; 2]);
        render.render(&mut samples[..packet_frames]).unwrap();
        if i >= 2000 {
            assert!(samples[..packet_frames]
                .iter()
                .all(|v| (v - 0.125).abs() < 0.001));
        }
    }
    assert!(
        capture.smoothed_skew_secs > 0.0005,
        "{}",
        capture.smoothed_skew_secs
    );
    assert!(
        render.smoothed_skew_secs < -0.0005,
        "{}",
        render.smoothed_skew_secs
    );
    for queue in [&source.shared.queue, &sink.shared.queue] {
        assert_eq!(queue.events().total(), 0);
        assert!(
            queue.fill().abs_diff(queue.base - FRAMES) < FRAMES,
            "{}",
            queue.fill()
        );
    }
}
