use asio_link_core::matrix::{transfer, Matrix};

#[test]
fn unity_routes_copy_only_available_channels_and_clear_the_rest() {
    let samples = [-0.0, f64::from_bits(0x7ff8_0000_0000_0042), -1.5, 0.25, 0.0];
    let frames = samples.len();
    for n in [0, 1, 3, 64] {
        let matrix = Matrix::new((0..n).rev().map(|i| (i, i, 1.)).collect()).unwrap();
        assert!(matrix.is_identity(n));
        assert!(!matrix.is_identity(n + 1));
        for (inputs, outputs) in [(0, 4), (4, 0), (1, 3), (3, 1), (64, 64), (64, 65)] {
            let input = samples.repeat(inputs);
            let mut out = vec![1.; frames * outputs];
            matrix.render(frames, &input, &mut out).unwrap();
            let copied = n.min(inputs).min(outputs) * frames;
            for (i, sample) in out.iter().enumerate() {
                let expected = if i < copied { input[i] } else { 0. };
                assert_eq!(sample.to_bits(), expected.to_bits());
            }
        }
        assert!(matrix.render(0, &[], &mut []).is_err());
        assert!(matrix.render(frames, &[1.], &mut []).is_err());
        assert!(matrix.render(frames, &[], &mut [1.]).is_err());
    }
}

#[test]
fn unity_shortcut_excludes_gaps_duplicates_gain_and_metered_rendering() {
    for (routes, expected) in [
        (vec![(0, 0, 1.), (2, 2, 1.)], [1., 0., 3.]),
        (vec![(0, 0, 1.), (0, 0, 1.)], [2., 0., 0.]),
        (vec![(0, 0, 1.), (1, 1, 0.5)], [1., 1., 0.]),
        (vec![(0, 0, 1.), (2, 1, 1.)], [1., 3., 0.]),
    ] {
        let matrix = Matrix::new(routes).unwrap();
        assert!(!matrix.is_identity(2));
        let mut out = [9.; 3];
        matrix.render(1, &[1., 2., 3.], &mut out).unwrap();
        assert_eq!(out, expected);
    }
    let matrix = Matrix::new(vec![(0, 0, 1.)]).unwrap();
    let mut peaks = [0; 2];
    // Every output is routed 1:1, but both the routed and idle input need meters.
    let mut out = [9.; 1];
    matrix
        .render_metered(1, &[0.5, 0.25], &mut out, &mut peaks)
        .unwrap();
    assert_eq!(out, [0.5]);
    assert!(peaks[0] > peaks[1] && peaks[1] > 0);
}

#[test]
fn empty_matrix_clears_every_output_without_losing_idle_peaks() {
    let plan = Matrix::new(Vec::new()).unwrap();
    let input = [0., 0.25, 0., 0., 0., 0.5];
    let mut out = [f64::NAN; 3 * 32];
    plan.render(3, &input, &mut out).unwrap();
    assert!(out.iter().all(|x| x.to_bits() == 0));
    out.fill(1.);
    let mut peaks = [0; 2];
    plan.render_metered(3, &input, &mut out, &mut peaks)
        .unwrap();
    assert_eq!(out, [0.; 3 * 32]);
    assert!(peaks[1] > peaks[0] && peaks[0] > 0);
    assert!(plan.render(3, &input, &mut out[..8]).is_err());
}

// Independent destination-first traversal used before routes were sorted.
// Include silent cells, duplicates, missing destinations and custom widths.
#[test]
fn stable_sums_and_first_destination_peaks() {
    for (inputs, outputs, frames) in [(0, 3, 7), (8, 0, 2), (4, 6, 9), (64, 32, 64), (70, 67, 13)] {
        let mut routes = vec![
            (0, 1, 1.),
            (0, 0, 0.25),
            (0, 0, 0.5),
            (1, 0, 0.),
            (65, 2, 0.5),
            (65, 1, 0.25),
            (usize::MAX, 0, 1.),
        ];
        for i in 0..211 {
            routes.push((
                (i * 19 + 2) % (inputs + 2),
                (i * 37 + 1) % (outputs + 2),
                [0., -1., 0.1, 1., 2.][i % 5],
            ));
        }
        let matrix = Matrix::new(routes.clone()).unwrap();
        let data: Vec<_> = (0..inputs * frames)
            .map(|i| [1., -0., 0.1, -1.25, 0.75][i % 5])
            .collect();
        let mut reference = vec![0.; outputs * frames];
        let mut peak = vec![100; inputs];
        let mut first = vec![None; inputs];
        for (dst, out) in reference.chunks_exact_mut(frames).enumerate() {
            let mut add = false;
            for &(src, channel, gain) in &routes {
                if channel != dst || src >= inputs || gain == 0. {
                    continue;
                }
                let meter = (*first[src].get_or_insert(dst) == dst).then_some(&mut peak[src]);
                transfer(&data[src * frames..][..frames], out, gain, add, meter).unwrap();
                add = true;
            }
        }
        for (src, samples) in data.chunks_exact(frames).enumerate() {
            if first[src].is_none() {
                transfer(
                    samples,
                    &mut vec![0.; frames],
                    1.,
                    false,
                    Some(&mut peak[src]),
                )
                .unwrap();
            }
        }
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        let mut result = vec![f64::NAN; outputs * frames];
        let mut meters = vec![100; inputs];
        matrix
            .render_metered(frames, &data, &mut result, &mut meters)
            .unwrap();
        assert_eq!(meters, peak);
        assert_eq!(bits(&result), bits(&reference));
        result.fill(f64::NAN);
        matrix.render(frames, &data, &mut result).unwrap();
        assert_eq!(bits(&result), bits(&reference));
    }
}
