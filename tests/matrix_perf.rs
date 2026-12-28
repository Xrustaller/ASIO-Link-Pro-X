//! Offline benchmark. Run with cargo test --release --test matrix_perf -- --ignored --nocapture
use asio_link_core::{matrix::Matrix, oas::Profile};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

fn median_ns(mut run_block: impl FnMut()) -> u128 {
    let mut samples = [0; 9];
    for ns in &mut samples {
        let start = Instant::now();
        let mut count = 0;
        while start.elapsed() < Duration::from_millis(32) {
            for _ in 0..16 {
                run_block();
            }
            count += 16;
        }
        *ns = start.elapsed().as_nanos() / count;
    }
    samples.sort_unstable();
    samples[4]
}

#[test]
#[ignore = "local timing, no audio devices"]
fn routing() {
    for (channels, frames, fan_out) in [
        (32, 64, 1),
        (32, 256, 1),
        (32, 1024, 1),
        (64, 64, 1),
        (64, 256, 4),
        (64, 64, 16),
    ] {
        let routes = (0..channels)
            .flat_map(|i| (0..fan_out).map(move |j| (i, (i + j) % channels, 1. / fan_out as f64)))
            .collect();
        let mix = Matrix::new(routes).unwrap();
        let input: Vec<_> = (0..channels * frames)
            .map(|i| (i % 31) as f64 / 31. - 0.5)
            .collect();
        let mut out = vec![0.; channels * frames];
        let mut meters = vec![0; channels];
        for metered in [false, true] {
            let time = median_ns(|| {
                if metered {
                    mix.render_metered(frames, black_box(&input), &mut out, &mut meters)
                        .unwrap();
                    black_box(&meters);
                } else {
                    mix.render(frames, black_box(&input), &mut out).unwrap();
                }
                black_box(&out);
            });
            println!(
                "{channels} ch, {frames} frames, {} routes, meters {metered}: {time} ns/block",
                channels * fan_out
            );
        }
    }
    if let Some(paths) = std::env::var_os("ASIO_TEST_PROFILES") {
        for path in std::env::split_paths(&paths) {
            let profile = Profile::parse(std::fs::read(&path).unwrap()).unwrap();
            let time = median_ns(|| {
                for group in 1..=5 {
                    for bank in 0..=1 {
                        black_box(
                            Matrix::from_profile(black_box(&profile), group, bank, false).unwrap(),
                        );
                    }
                }
            });
            println!("{:?}: {time} ns/10 banks", path.file_name().unwrap());
        }
    }
}
