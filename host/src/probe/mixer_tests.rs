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
    let (table, device) = simulated_device(48000, F);
    let mut table = Box::new(*table);
    table[9] = stereo as Ptr;
    table[18] = kind::<KIND> as Ptr;
    let mut profile = routes(width);
    if wdm {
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
        let d = &mut *device.get();
        d.table = table.as_ptr();
        for channel in &mut d.samples {
            for samples in channel {
                samples.get_mut().resize(F * 2, 0.);
            }
        }
        let mut bridge = Bridge::new(device.get().cast(), profile, width).unwrap();
        if wdm {
            bridge.bind_link(
                LegacyDeviceLayout::SixteenStereo,
                vad::Link::attach(Box::new(MemoryPort(48000, F))).unwrap(),
            );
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
    with_stereo::<KIND, _>(width, usage, true, |stream, d| {
        let key = stream.add_daw(500).unwrap();
        let mut daw = multi::Remote::reserve(key, width, F, 48000., &routes(width)).unwrap();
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
                INPUT.set(Some([123; F]));
                CAPTURE.set(None);
                unsafe {
                    let format = Format::from_asio(KIND).unwrap();
                    let codec = Channel {
                        format,
                        stride: format.width(),
                    };
                    let input = &mut *d.samples[0][half].get();
                    let raw =
                        std::slice::from_raw_parts_mut(input.as_mut_ptr().cast(), F * codec.stride);
                    codec
                        .encode(&[if half == 0 { -0. } else { -0.25 }; F], raw, 256, None)
                        .unwrap();
                    ((*d.callback).switch)(half as i32, 1);
                    for channel in &d.samples[N..N + 2] {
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
        stream.update(profile).unwrap();
        let key = stream.add_daw(500).unwrap();
        let mut daw = multi::Remote::reserve(key, N, F, 48000., &routes(N)).unwrap();
        // OUT 09/10 are outside the two hardware outputs. Test silence,
        // a crossfeed, then partial cancellation on the original side.
        const BLOCKS: usize = 6;
        let render = |step: usize, input: &[f64], out: &mut [f64]| {
            let side = step % 2;
            let sample = input[(14 + side) * F];
            match step {
                2 | 3 => out[(9 - side) * F] = 0.25 * sample,
                4 | 5 => out[(8 + side) * F] = -0.25 * sample,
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
                SPEAKER.set(14 + side);
                CAPTURE.set(None);
                unsafe { ((*device.callback).switch)(side as i32, 1) };
                let pcm = CAPTURE.take().unwrap();
                let mut expected = [0.; N];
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
                for output in &device.samples[N..N + 2] {
                    assert!(unsafe { &*output[side].get() }.iter().all(|&x| x == 0.));
                }
            }
        });
        SPEAKER.set(N);
        assert_eq!(stream.poll().unwrap().timing.missed, 0);
    });
}

pub(super) fn compare_paths() {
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

#[test]
#[ignore = "isolated control versus mixer timing"]
fn measure_desktop_mixer() {
    for width in [2, 32, 64] {
        for usage in [BufferUse::Client, BufferUse::Mixer] {
            with_stereo::<18, _>(width, usage, false, |_, d| {
                let mut times = [0; 9];
                for time in &mut times {
                    let start = std::time::Instant::now();
                    for i in 0..256 {
                        unsafe { ((*d.callback).switch)(i % 2, 1) }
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
