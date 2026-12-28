use super::*;
use crate::bridge::BufferUse;
use asio_link_core::oas::Route;

unsafe extern "system" fn stereo(_: Ptr, inputs: *mut i32, outputs: *mut i32) -> i32 {
    *inputs = 2;
    *outputs = 2;
    0
}

unsafe extern "system" fn kind<const KIND: i32>(_: Ptr, info: *mut Info) -> i32 {
    (*info).kind = KIND;
    0
}

fn routes(width: usize) -> Profile {
    let mut profile = Profile::empty();
    for i in 0..width as u8 {
        profile
            .set(Route {
                group: 1,
                bank: 0,
                row: i,
                column: i,
                level: 256,
            })
            .unwrap();
    }
    profile
}

fn with_stereo<const KIND: i32, R>(
    width: usize,
    usage: BufferUse,
    wdm: bool,
    run: impl FnOnce(&Standalone, &Device) -> R,
) -> R {
    with_stereo_frames::<KIND, _>(width, usage, wdm, BLOCK_FRAMES, run)
}

fn with_stereo_frames<const KIND: i32, R>(
    width: usize,
    usage: BufferUse,
    wdm: bool,
    frames: usize,
    run: impl FnOnce(&Standalone, &Device) -> R,
) -> R {
    let link = wdm.then(|| MemoryPort::link(48000, frames).unwrap());
    with_stereo_link::<KIND, _>(width, usage, link, frames, run)
}

fn with_stereo_link<const KIND: i32, R>(
    width: usize,
    usage: BufferUse,
    link: Option<vad::Link>,
    frames: usize,
    run: impl FnOnce(&Standalone, &Device) -> R,
) -> R {
    let (table, device) = simulated_device(48000, frames);
    let mut table = Box::new(*table);
    table[asio_slot::GET_CHANNELS] = stereo as Ptr;
    table[asio_slot::GET_CHANNEL_INFO] = kind::<KIND> as Ptr;
    let mut profile = routes(width);
    if link.is_some() {
        for (group, bank) in [(1, 1), (2, 0), (3, 1)] {
            profile
                .set(Route {
                    group,
                    bank,
                    row: 0,
                    column: 0,
                    level: 128,
                })
                .unwrap();
        }
    }
    // The device, its table and both physical buffer halves outlive the stream.
    unsafe {
        let driver = &mut *device.get();
        driver.table = table.as_ptr();
        for channel in &mut driver.samples {
            for samples in channel {
                samples.get_mut().resize(frames * 2, 0.);
            }
        }
        let mut bridge = Bridge::new(device.get().cast(), profile, width).unwrap();
        if let Some(link) = link {
            bridge.bind_link(LegacyDeviceLayout::SixteenStereo, link);
        }
        let stream = Standalone::open_with(bridge, null_mut(), usage).unwrap();
        assert_eq!(
            stream.buffers.iter().all(|b| b.halves[0].is_null()),
            usage == BufferUse::Mixer
        );
        run(&stream, &*device.get())
    }
}

fn snapshot<const KIND: i32>(width: usize, usage: BufferUse, embedded: bool) -> Vec<u32> {
    with_stereo::<KIND, _>(width, usage, true, |stream, device| {
        let key = stream.add_daw(500).unwrap();
        let mut daw =
            multi::Remote::reserve(key, width, BLOCK_FRAMES, 48000., &routes(width)).unwrap();
        let render = |_: multi::Block, input: &[f64], out: &mut [f64]| {
            for (dst, src) in out.iter_mut().zip(input) {
                *dst += *src * 0.25;
            }
        };
        if embedded {
            assert!(daw.bind_embedded(move |b, input, out| {
                render(b, input, out);
                true
            }));
        }
        daw.enable().unwrap();
        let mut result = Vec::new();
        let mut looper = Profile::empty();
        for group in [4, 5] {
            looper
                .set(Route {
                    group,
                    bank: 0,
                    row: 0,
                    column: 0,
                    level: 128,
                })
                .unwrap();
        }
        stream.looper(Some(&looper)).unwrap();
        let modes = [(false, false), (true, false), (false, true), (true, true)];
        std::thread::scope(|scope| {
            if !embedded {
                scope.spawn(move || {
                    for _ in modes {
                        assert!(daw.process(render).unwrap());
                    }
                });
            }
            for (i, (tone, pass)) in modes.into_iter().enumerate() {
                let half = i % 2;
                stream.test_signal(tone, pass).unwrap();
                INPUT.set(Some([123; BLOCK_FRAMES]));
                CAPTURE.set(None);
                unsafe {
                    let format = Format::from_asio(KIND).unwrap();
                    let codec = Channel {
                        format,
                        stride: format.width(),
                    };
                    let input = &mut *device.samples[0][half].get();
                    let raw = std::slice::from_raw_parts_mut(
                        input.as_mut_ptr().cast(),
                        BLOCK_FRAMES * codec.stride,
                    );
                    codec
                        .encode(
                            &[if half == 0 { -0. } else { -0.25 }; BLOCK_FRAMES],
                            raw,
                            256,
                            None,
                        )
                        .unwrap();
                    ((*device.callback).switch)(half as i32, 1);
                    for channel in &device.samples[BUS_WIDTH..BUS_WIDTH + 2] {
                        result.extend((&*channel[half].get()).iter().map(|x| x.to_bits()));
                    }
                }
                let report = stream.poll().unwrap();
                assert_eq!(report.timing.missed, 0);
                assert_eq!(report.rows[1], half as u64);
                assert_eq!(report.peaks[1].0[2..], [0.; 62]);
                assert!(report.peaks[7].0[0] > 0.);
                result.extend(CAPTURE.take().unwrap().map(f32::to_bits));
                for row in report.peaks.iter().chain(&report.aux_peaks) {
                    result.extend(row.0.map(f32::to_bits));
                }
            }
        });
        result
    })
}

// Speakers 08 -> HOST IN 15/16 -> MIX 03, with or without a DAW return.
// Inspect the PCM sent to the driver, independent of the UI meters.
fn host_to_mix(embedded: bool) {
    with_stereo::<19, _>(32, BufferUse::Mixer, true, |stream, device| {
        let mut profile = Profile::empty();
        for side in 0..2 {
            for (group, bank, row, column) in [
                (2, 0, 14 + side, 14 + side),
                (3, 0, 4 + side, 14 + side),
                (3, 1, 4 + side, 8 + side),
            ] {
                profile
                    .set(Route {
                        group,
                        bank,
                        row,
                        column,
                        level: 256,
                    })
                    .unwrap();
            }
        }
        stream.update(profile.clone()).unwrap();
        // The hardware patch must leave the MIX taps untouched. Swap
        // OUT 09/10 onto physical 02/01 and add direct monitoring at -6 dB.
        for side in 0..2 {
            for (bank, column, level) in [(0, 14 + side, 128), (1, 9 - side, 256)] {
                profile
                    .set(Route {
                        group: asio_link_core::oas::DRIVER_OUT,
                        bank,
                        column,
                        row: side,
                        level,
                    })
                    .unwrap();
            }
        }
        let key = stream.add_daw(500).unwrap();
        let mut daw =
            multi::Remote::reserve(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &routes(BUS_WIDTH))
                .unwrap();
        // OUT 09/10 are outside the two hardware outputs. Test silence,
        // a crossfeed, then partial cancellation on the original side.
        const BLOCKS: usize = 6;
        let render = |step: usize, input: &[f64], out: &mut [f64]| {
            let side = step % 2;
            let sample = input[(14 + side) * BLOCK_FRAMES];
            match step {
                2 | 3 => out[(9 - side) * BLOCK_FRAMES] = 0.25 * sample,
                4 | 5 => out[(8 + side) * BLOCK_FRAMES] = -0.25 * sample,
                _ => {}
            }
        };
        if embedded {
            let mut step = 0;
            assert!(daw.bind_embedded(move |_, input, out| {
                render(step, input, out);
                step += 1;
                true
            }));
        }
        daw.enable().unwrap();
        std::thread::scope(|scope| {
            if !embedded {
                scope.spawn(move || {
                    for step in 0..BLOCKS {
                        assert!(daw
                            .process(|_, input, out| render(step, input, out))
                            .unwrap());
                    }
                });
            }
            for step in 0..BLOCKS {
                let side = step % 2;
                if step == 2 {
                    stream.update(profile.clone()).unwrap();
                }
                SPEAKER.set(14 + side);
                CAPTURE.set(None);
                unsafe { ((*device.callback).switch)(side as i32, 1) };
                let pcm = CAPTURE.take().unwrap();
                let mut expected = [0.; BUS_WIDTH];
                expected[4 + side] = if step >= 4 { 0.75 } else { 1. };
                if matches!(step, 2 | 3) {
                    expected[5 - side] = 0.25;
                }
                for (i, sample) in pcm.into_iter().enumerate() {
                    assert!(
                        (sample - expected[i]).abs() < 0.0001,
                        "MIX {} step {step}: {sample} vs {}",
                        i + 1,
                        expected[i]
                    );
                }
                let mut speakers = [0.; 2];
                if step >= 2 {
                    speakers[side] = if step < 4 { 0.75 } else { 0.5 };
                    if step >= 4 {
                        speakers[1 - side] = -0.25;
                    }
                }
                let activity = stream.poll().unwrap();
                for (i, output) in device.samples[BUS_WIDTH..BUS_WIDTH + 2].iter().enumerate() {
                    let samples = unsafe { &*output[side].get() };
                    assert!((samples[0] - speakers[i]).abs() < 0.0001);
                    assert!(samples[1..].iter().all(|&x| x == 0.));
                    assert_eq!(activity.peaks[0].0[i], samples[0].abs());
                }
                assert_eq!(activity.peaks[7].0[..2], [0., 0.]);
                assert_eq!(
                    activity.rows[7],
                    match step {
                        2 | 5 => 1 << 9,
                        3 | 4 => 1 << 8,
                        _ => 0,
                    }
                );
            }
        });
        SPEAKER.set(BUS_WIDTH);
        assert_eq!(stream.poll().unwrap().timing.missed, 0);
    });
}

// The physical driver can have more outputs than the virtual mix.
fn mono_to_stereo_device() {
    with_stereo::<19, _>(1, BufferUse::Mixer, false, |stream, device| {
        let legacy = routes(1);
        let mut right = legacy.clone();
        let route = Route {
            group: asio_link_core::oas::DRIVER_OUT,
            bank: 1,
            row: 0,
            column: 0,
            level: -1,
        };
        right.set(route).unwrap();
        right
            .set(Route {
                row: 1,
                level: 128,
                ..route
            })
            .unwrap();
        let mut muted = right.clone();
        muted.set(Route { row: 1, ..route }).unwrap();
        stream.test_signal(false, true).unwrap();
        for (profile, expected) in [
            (&legacy, [0.5, 0.]),
            (&right, [0., 0.25]),
            (&muted, [0., 0.]),
            (&legacy, [0.5, 0.]),
        ] {
            stream.update_from(profile).unwrap();
            unsafe {
                (&mut *device.samples[0][0].get())[0] = 0.5;
                ((*device.callback).switch)(0, 1);
                for (i, sample) in expected.iter().enumerate() {
                    assert_eq!((&*device.samples[BUS_WIDTH + i][0].get())[0], *sample);
                }
            }
            let report = stream.poll().unwrap();
            assert_eq!(report.peaks[0].0[..2], expected);
            assert_eq!(report.peaks[7].0[0], 0.5);
        }
    });
}

fn switch_output_routes() {
    with_stereo::<19, _>(2, BufferUse::Mixer, false, |stream, device| {
        let legacy = routes(2);
        let mut prefix = legacy.clone();
        for i in 1..64 {
            prefix.set(output_route(1, i, i, -1)).unwrap();
        }
        let mut right = prefix.clone();
        right.set(output_route(1, 0, 0, -1)).unwrap();
        right.set(output_route(1, 1, 1, 256)).unwrap();
        let mut mixed = prefix.clone();
        mixed.set(output_route(0, 0, 1, 128)).unwrap();
        stream.test_signal(false, true).unwrap();
        let mut overloads = 0;
        for (profile, before_clip) in [
            (&legacy, [0.25_f32, -1.5]),
            (&prefix, [0.25, 0.]),
            (&right, [0., -1.5]),
            (&mixed, [-0.5, 0.]),
            (&legacy, [0.25, -1.5]),
        ] {
            stream.update_from(profile).unwrap();
            for half in 0..2 {
                unsafe {
                    (&mut *device.samples[0][half].get()).fill(0.25);
                    (&mut *device.samples[1][half].get()).fill(-1.5);
                    ((*device.callback).switch)(half as i32, 1);
                    for (i, sample) in before_clip.into_iter().enumerate() {
                        assert!(
                            (&*device.samples[BUS_WIDTH + i][half].get())[..BLOCK_FRAMES]
                                .iter()
                                .all(|v| v.to_bits() == sample.clamp(-1., 1.).to_bits())
                        );
                    }
                }
                let report = stream.poll().unwrap();
                overloads += u64::from(before_clip.iter().any(|v| v.abs() > 1.));
                assert_eq!(report.timing.overloads, overloads);
                assert_eq!(report.peaks[0].0[..2], before_clip.map(f32::abs));
                assert_eq!(report.peaks[7].0[..2], [0.25, 1.5]);
            }
        }
    });
}

fn summed_device_peaks() {
    with_stereo::<19, _>(2, BufferUse::Mixer, false, |stream, device| {
        // Sum the direct input with the same signal returned by the host.
        let mut profile = routes(2);
        for i in 0..2 {
            profile.set(output_route(0, i, i, 256)).unwrap();
        }
        stream.update_from(&profile).unwrap();
        stream.test_signal(false, true).unwrap();
        for (block, (input, overloads)) in [(0.5_f32, 0), (0.75, 1), (0., 1), (0.25, 1)]
            .into_iter()
            .enumerate()
        {
            let half = block % 2;
            unsafe {
                for (i, sample) in [input, -input].into_iter().enumerate() {
                    let lane = &mut *device.samples[i][half].get();
                    lane.fill(0.);
                    lane[BLOCK_FRAMES / 2] = sample;
                }
                ((*device.callback).switch)(half as i32, 1);
                for (i, sample) in [input, -input].into_iter().enumerate() {
                    let mut expected = [0.; BLOCK_FRAMES];
                    expected[BLOCK_FRAMES / 2] = (2. * sample).clamp(-1., 1.);
                    assert_eq!(
                        (&*device.samples[BUS_WIDTH + i][half].get())[..BLOCK_FRAMES],
                        expected
                    );
                }
            }
            let report = stream.poll().unwrap();
            assert_eq!(report.timing.overloads, overloads);
            assert_eq!(report.peaks[0].0[..2], [2. * input; 2]);
            assert_eq!(report.peaks[7].0[..2], [input; 2]);
        }
    });
}

// Inject a stereo impulse at the queue boundary, run the real ASIO callback
// and inspect the first output sample. Only the device side is simulated.
fn windows_roundtrip(embedded: bool, wdm: bool) {
    use crate::wasapi::{install_test_rack, WINDOWS_IN, WINDOWS_OUT};
    with_stereo::<19, _>(32, BufferUse::Mixer, wdm, |stream, device| {
        let route = |group, bank, row, column| Route {
            group,
            bank,
            row,
            column,
            level: 256,
        };
        let rack = install_test_rack(
            stream,
            vec![
                route(WINDOWS_IN, 0, 0, 14),
                route(WINDOWS_IN, 0, 1, 15),
                route(WINDOWS_OUT, 0, 0, 14),
                route(WINDOWS_OUT, 1, 1, 30),
            ],
            BLOCK_FRAMES,
            [0.25, -0.5],
        );
        let key = stream.add_daw(500).unwrap();
        let mut daw =
            multi::Remote::reserve(key, BUS_WIDTH, BLOCK_FRAMES, 48000., &routes(BUS_WIDTH))
                .unwrap();
        let render = |_: multi::Block, input: &[f64], out: &mut [f64]| {
            out[30 * BLOCK_FRAMES] = input[15 * BLOCK_FRAMES] * 0.5;
        };
        if embedded {
            assert!(daw.bind_embedded(move |b, input, out| {
                render(b, input, out);
                true
            }));
        }
        daw.enable().unwrap();
        std::thread::scope(|scope| {
            if !embedded {
                scope.spawn(move || assert!(daw.process(render).unwrap()));
            }
            unsafe { ((*device.callback).switch)(0, 1) };
        });
        assert_eq!(
            rack.output(),
            Some([0.25, -0.25]),
            "embedded={embedded}, wdm={wdm}"
        );
        let peaks = {
            let _guard = crate::GRAPH.lock().unwrap();
            stream.windows_status()
        };
        assert_eq!(peaks.inputs[0].peaks, [0.25, 0.5]);
        assert_eq!(peaks.outputs[0].peaks, [0.25, 0.25]);
        let mut rejected = routes(BUS_WIDTH);
        rejected.set_wdm_delay(2, 0, f64::NAN).unwrap();
        if wdm {
            assert!(stream.set_mix(&rejected, &Default::default()).is_err());
            assert!(stream.windows_status().inputs[0].online);
        }
        stream
            .set_mix(&routes(BUS_WIDTH), &Default::default())
            .unwrap();
        assert_eq!(stream.windows_status(), Default::default());
    });
}

fn stereo_with_wdm() -> Profile {
    let mut profile = routes(2);
    // Add SPEAKERS 01 to the left input and tap HOST OUT into MIX 01.
    for (group, bank) in [(2, 0), (3, 1)] {
        profile
            .set(Route {
                group,
                bank,
                row: 0,
                column: 0,
                level: 256,
            })
            .unwrap();
    }
    profile
}

fn with_passthrough_daw(
    stream: &Standalone,
    embedded: bool,
    blocks: usize,
    run: impl FnOnce(multi::Key),
) {
    let key = stream.add_daw(500).unwrap();
    let frames = stream.frames() as usize;
    let mut daw = multi::Remote::reserve(key, 2, frames, stream.rate(), &routes(2)).unwrap();
    let render = |_: multi::Block, input: &[f64], out: &mut [f64]| out.copy_from_slice(input);
    if embedded {
        assert!(daw.bind_embedded(move |block, input, out| {
            render(block, input, out);
            true
        }));
    }
    daw.enable().unwrap();
    std::thread::scope(|scope| {
        if !embedded {
            scope.spawn(|| {
                for _ in 0..blocks {
                    assert!(daw.process(render).unwrap());
                }
            });
        }
        run(key);
    });
    assert_eq!(daw.take_notices(), 0);
    assert!(!daw.is_closed());
}

#[test]
#[ignore = "owns the process-wide simulated ASIO callback"]
fn wdm_reconnect_keeps_the_same_daw_and_first_sample() {
    const FRAMES: usize = 64;
    const FIRST_FAILURE: usize = 4;
    // The control thread polls just beyond the two-second failure threshold.
    const RESUME: usize = FIRST_FAILURE + 2 * 48_000 / FRAMES + 16;
    const BLOCKS: usize = RESUME + 512;
    const PULSE: i16 = 8192;
    for embedded in [false, true] {
        with_stereo_frames::<19, _>(2, BufferUse::Mixer, true, FRAMES, |stream, device| {
            stream.update(stereo_with_wdm()).unwrap();
            with_passthrough_daw(stream, embedded, BLOCKS, |key| {
                let mut attached = true;
                let mut resumed = false;
                for block in 0..BLOCKS {
                    let half = block % 2;
                    let stalled = (FIRST_FAILURE..RESUME).contains(&block);
                    TRANSFER_PENDING.set(stalled);
                    CAPTURE.set(None);
                    // Send the impulse exactly once, in the first block after
                    // publication. A silent first transfer must not get a retry.
                    let first = block >= RESUME && attached && !resumed;
                    let mut signal = [0; BLOCK_FRAMES];
                    if first {
                        signal[0] = PULSE;
                    }
                    INPUT.set(Some(signal));
                    // Unique binary fractions below 0.5 leave room for the WDM pulse.
                    let mut expected: [[f32; FRAMES]; 2] = std::array::from_fn(|lane| {
                        std::array::from_fn(|n| {
                            let sample = (block * FRAMES + n + 1) as f32 / 262_144.;
                            if lane == 0 {
                                sample
                            } else {
                                -sample
                            }
                        })
                    });
                    // The simulated device owns two f32 buffer halves per lane.
                    unsafe {
                        for (lane, samples) in expected.iter().enumerate() {
                            (&mut *device.samples[lane][half].get())[..FRAMES]
                                .copy_from_slice(samples);
                        }
                        ((*device.callback).switch)(half as i32, 1);
                    }
                    let read = INPUT.take().is_none();
                    let mix = CAPTURE.take();
                    assert_eq!(read, attached && !stalled, "SPEAKERS at block {block}");
                    assert_eq!(mix.is_some(), read, "MIX at block {block}");
                    if first {
                        resumed = true;
                        expected[0][0] += f32::from(PULSE) / f32::from(i16::MAX);
                    }
                    if let Some(samples) = mix {
                        let error = (samples[0] - expected[0][0]).abs();
                        assert!(error <= 1. / f32::from(i16::MAX), "MIX at block {block}");
                    }
                    for (lane, samples) in expected.iter().enumerate() {
                        let output = unsafe { &*device.samples[BUS_WIDTH + lane][half].get() };
                        assert_eq!(
                            &output[..FRAMES],
                            samples,
                            "embedded={embedded}, block {block}, lane {lane}"
                        );
                    }
                    if block + 1 < RESUME {
                        continue;
                    }
                    let (report, deferred) = stream.poll_for_restart(None).unwrap();
                    assert!(!report.reset && report.reset_reason.is_none() && deferred.is_none());
                    assert_eq!(stream.peer_status(key), Some(multi::CLAIM_ACTIVE));
                    assert_eq!(
                        report.daw_progress,
                        Some((multi::CLAIM_ACTIVE, (block + 1) as u64))
                    );
                    assert_eq!(report.timing.missed, 0);
                    let status = report.wdm_recovery.unwrap();
                    if block + 1 == RESUME {
                        assert!(status.offline);
                    }
                    attached = !status.offline;
                    assert_eq!(status.attempts, 1);
                    assert_eq!(status.reconnecting, !resumed);
                    assert_eq!(status.recovered, u64::from(resumed));
                    assert_eq!(status.last_error, None);
                    if !attached {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
                assert!(resumed, "WDM port did not reopen");
            });
        });
    }
}

#[test]
#[ignore = "owns the process-wide simulated ASIO callback"]
fn guarded_wdm_stall_keeps_the_same_daw() {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    const FRAMES: usize = 64;
    const BLOCKS: usize = 64;
    struct SlowSpeakers {
        reads: usize,
        entered: mpsc::Sender<thread::ThreadId>,
        release: mpsc::Receiver<()>,
    }

    impl vad::Port for SlowSpeakers {
        fn invoke(
            &mut self,
            code: u32,
            packet: &mut [u8],
            block: Option<Instant>,
        ) -> std::result::Result<usize, vad::Fault> {
            if code == vad::TRANSFER && packet[16] == 0 {
                self.reads += 1;
                match self.reads {
                    // The initial direct call triggers automatic isolation.
                    1 => thread::sleep(Duration::from_millis(8)),
                    2 => {
                        self.entered.send(thread::current().id()).unwrap();
                        // Only the test can release this call. The timeout
                        // prevents a broken guard from hanging the suite.
                        self.release.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                    _ => {}
                }
            }
            vad::Port::invoke(&mut MemoryPort(48000, FRAMES), code, packet, block)
        }
    }

    for embedded in [false, true] {
        let (entered, worker) = mpsc::channel();
        let (unblock, release) = mpsc::channel();
        let link = vad::Link::adaptive_probe(Box::new(SlowSpeakers {
            reads: 0,
            entered,
            release,
        }))
        .unwrap();
        with_stereo_link::<19, _>(2, BufferUse::Mixer, Some(link), FRAMES, |stream, device| {
            stream.update(stereo_with_wdm()).unwrap();
            let switch = |half| unsafe { ((*device.callback).switch)(half, 1) };
            switch(0);
            let waits = stream.poll().unwrap().wdm_waits.unwrap();
            assert!(waits.guarded && waits.slow_transfers > 0);
            // A preempted worker may skip a stale request. Wait for an
            // explicit acknowledgement before attaching the DAW.
            let mut half = 1;
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                switch(half as i32);
                half ^= 1;
                if let Ok(id) = worker.recv_timeout(Duration::from_millis(2)) {
                    assert_ne!(id, thread::current().id());
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "WDM worker never entered the port"
                );
            }
            let before = stream.poll().unwrap().wdm.unwrap().failed_reads;
            with_passthrough_daw(stream, embedded, BLOCKS, |key| {
                for block in 0..BLOCKS {
                    // Feed the simulated ASIO buffers directly. The WDM mock
                    // runs on another thread with independent test signals.
                    let samples: [f32; FRAMES] =
                        std::array::from_fn(|i| (block * FRAMES + i + 1) as f32 / 8192.);
                    let expected = [samples, samples.map(|x| -x)];
                    for (lane, input) in expected.iter().enumerate() {
                        let buffer = unsafe { &mut *device.samples[lane][half].get() };
                        buffer[..FRAMES].copy_from_slice(input);
                    }
                    switch(half as i32);
                    for (lane, input) in expected.iter().enumerate() {
                        let output = unsafe { &*device.samples[BUS_WIDTH + lane][half].get() };
                        assert_eq!(
                            &output[..FRAMES],
                            input,
                            "embedded={embedded}, block {block}, lane {lane}"
                        );
                    }
                    half ^= 1;
                }
                let (report, deferred) = stream.poll_for_restart(None).unwrap();
                assert!(!report.reset && deferred.is_none());
                assert_eq!(stream.peer_status(key), Some(multi::CLAIM_ACTIVE));
                assert_eq!(
                    report.daw_progress,
                    Some((multi::CLAIM_ACTIVE, BLOCKS as u64))
                );
                assert_eq!(report.timing.missed, 0);
                assert_eq!(report.wdm.unwrap().failed_reads, before + BLOCKS as u64);
                unblock.send(()).expect("blocked transfer timed out");
            });
        });
    }
}

// No WASAPI events arrive while ASIO and the DAW continue to exchange
// changing PCM. Force both starvation and overflow, unplug, then reconnect.
#[test]
#[ignore = "owns the process-wide simulated ASIO callback"]
fn windows_stall_cannot_interrupt_the_daw() {
    use crate::wasapi::{install_test_rack, WINDOWS_IN, WINDOWS_OUT};
    const FRAMES: usize = 64;
    const BLOCKS: usize = 512;
    let codec = Channel {
        format: Format::I24,
        stride: 3,
    };
    for (embedded, wdm) in [(false, false), (true, false), (false, true), (true, true)] {
        with_stereo_frames::<17, _>(2, BufferUse::Mixer, wdm, FRAMES, |stream, device| {
            if wdm {
                stream.update(stereo_with_wdm()).unwrap();
            }
            let routes_to_windows = [WINDOWS_IN, WINDOWS_OUT].map(|group| Route {
                group,
                bank: 0,
                row: 0,
                column: 0,
                level: 256,
            });
            let rack = install_test_rack(stream, routes_to_windows.into(), FRAMES, [0.; 2]);
            with_passthrough_daw(stream, embedded, BLOCKS, |_| {
                for block in 0..BLOCKS {
                    if block == 192 {
                        let status = stream.windows_status();
                        assert!(status.inputs[0].drops > 0 && status.outputs[0].drops > 0);
                        rack.online(false);
                    } else if block == 384 {
                        assert!(!stream.windows_status().inputs[0].online);
                        rack.online(true);
                    }
                    let half = block % 2;
                    // Both WDM directions share the same outstanding request.
                    // Resume with an impulse in the very first frame.
                    let pending = wdm && (64..384).contains(&block);
                    TRANSFER_PENDING.set(pending);
                    CAPTURE.set(None);
                    if wdm {
                        let mut signal = [0; BLOCK_FRAMES];
                        if block == 384 {
                            signal[0] = 8192;
                        }
                        INPUT.set(Some(signal));
                    }
                    let mut expected: [[f64; FRAMES]; 2] = std::array::from_fn(|lane| {
                        std::array::from_fn(|n| {
                            let code = (1 + block * FRAMES + n) as f64 / 65536.;
                            if lane == 0 {
                                code
                            } else {
                                -code
                            }
                        })
                    });
                    // Simulated device owns two buffer halves, each allocated
                    // for at least FRAMES f32 samples. I24 uses three bytes.
                    unsafe {
                        for (i, samples) in expected.iter().enumerate() {
                            let ptr = (*device.samples[i][half].get()).as_mut_ptr();
                            let bytes = std::slice::from_raw_parts_mut(ptr.cast(), FRAMES * 3);
                            codec.encode_device(samples, bytes).unwrap();
                        }
                        ((*device.callback).switch)(half as i32, 1);
                        if wdm && block == 384 {
                            // The legacy WDM codec maps positive PCM16 full scale to 1.
                            expected[0][0] += 8192. / f64::from(i16::MAX);
                        }
                        if wdm {
                            let mix = CAPTURE.take();
                            assert_eq!(mix.is_none(), pending, "block {block}");
                            if let Some(samples) = mix {
                                assert!((samples[0] as f64 - expected[0][0]).abs() < 0.0001);
                            }
                        }
                        for (i, samples) in expected.iter().enumerate() {
                            let ptr = (*device.samples[BUS_WIDTH + i][half].get()).as_ptr();
                            let bytes = std::slice::from_raw_parts(ptr.cast(), FRAMES * 3);
                            let mut actual = [0.; FRAMES];
                            codec.decode(bytes, &mut actual, 256, false, None).unwrap();
                            assert!(
                                actual
                                    .iter()
                                    .zip(samples)
                                    .all(|(a, b)| (a - b).abs() < 3. / 8388608.),
                                "embedded={embedded}, wdm={wdm}, block {block}, lane {i}: {} vs {}",
                                actual[0],
                                samples[0]
                            );
                        }
                    }
                    if block >= 384 {
                        let output = rack.output().unwrap();
                        assert!((output[0] as f64 - expected[0][0]).abs() < 3. / 8388608.);
                    }
                }
            });
            assert_eq!(stream.rate(), 48000.);
            assert_eq!(stream.frames() as usize, FRAMES);
            let final_report = stream.poll().unwrap();
            assert_eq!(final_report.blocks, BLOCKS as u64);
            assert_eq!(final_report.timing.missed, 0);
            assert!(!final_report.reset);
        });
    }
}

pub(super) fn compare_paths() {
    for embedded in [false, true] {
        for wdm in [false, true] {
            windows_roundtrip(embedded, wdm);
        }
    }
    switch_output_routes();
    summed_device_peaks();
    mono_to_stereo_device();
    host_to_mix(false);
    host_to_mix(true);
    fn compare<const KIND: i32>(width: usize) {
        for embedded in [false, true] {
            let buffered = snapshot::<KIND>(width, BufferUse::Client, embedded);
            let mixer = snapshot::<KIND>(width, BufferUse::Mixer, embedded);
            assert!(
                buffered == mixer,
                "format {KIND}, width {width}, embedded {embedded}"
            );
        }
    }
    compare::<16>(2);
    compare::<17>(32);
    compare::<18>(64);
    compare::<19>(32);
    compare::<20>(2);
}

fn output_route(bank: u8, row: u8, column: u8, level: i32) -> Route {
    Route {
        group: asio_link_core::oas::DRIVER_OUT,
        bank,
        row,
        column,
        level,
    }
}

#[test]
#[ignore = "isolated physical output callback timing"]
fn measure_output_routes() {
    fn measure(stream: &Standalone, device: &Device, physical: usize) {
        let legacy = routes(BUS_WIDTH);
        let mut direct = legacy.clone();
        direct.set(output_route(1, 0, 0, 256)).unwrap();
        let mut mixed = direct.clone();
        mixed.set(output_route(0, 1, 0, 128)).unwrap();
        let mut muted = legacy.clone();
        for i in 0..64 {
            muted.set(output_route(1, i, i, -1)).unwrap();
        }
        stream.test_signal(false, true).unwrap();
        for samples in &device.samples[..physical] {
            for half in samples {
                // This thread drives both buffer halves synchronously.
                unsafe { (&mut *half.get()).fill(0.25) };
            }
        }
        for (name, profile, expected) in [
            ("legacy", legacy, 0.25),
            ("direct", direct, 0.25),
            ("mixed", mixed, 0.375),
            ("muted", muted, 0.),
        ] {
            stream.update_from(&profile).unwrap();
            let block = |half| unsafe { ((*device.callback).switch)(half, 1) };
            block(0);
            assert_eq!(
                unsafe { (&*device.samples[BUS_WIDTH + 1][0].get())[0] },
                expected
            );
            let mut times = [0; 9];
            for time in &mut times {
                let start = std::time::Instant::now();
                for i in 0..128 {
                    block(i % 2);
                }
                *time = start.elapsed().as_nanos() / 128;
            }
            times.sort_unstable();
            println!("outputs-{physical}-{name} {} ns/block", times[4]);
        }
    }
    with_stereo::<19, _>(BUS_WIDTH, BufferUse::Mixer, false, |stream, device| {
        measure(stream, device, 2)
    });
    let (_table, device) = simulated_device(48000, BLOCK_FRAMES);
    unsafe {
        let bridge = Bridge::new(device.get().cast(), routes(BUS_WIDTH), BUS_WIDTH).unwrap();
        let stream = Standalone::open(bridge, null_mut()).unwrap();
        measure(&stream, &*device.get(), BUS_WIDTH);
    }
}

#[test]
#[ignore = "isolated control versus mixer timing"]
fn measure_desktop_mixer() {
    for width in [2, 32, 64] {
        for usage in [BufferUse::Client, BufferUse::Mixer] {
            with_stereo::<18, _>(width, usage, false, |_, device| {
                let mut times = [0; 9];
                for time in &mut times {
                    let start = std::time::Instant::now();
                    for i in 0..256 {
                        unsafe { ((*device.callback).switch)(i % 2, 1) }
                    }
                    *time = start.elapsed().as_nanos() / 256;
                }
                times.sort_unstable();
                println!(
                    "width {width}, buffered {}: {} ns/block",
                    usage == BufferUse::Client,
                    times[4]
                );
            });
        }
    }
}
