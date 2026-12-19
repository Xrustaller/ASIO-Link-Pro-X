use asio_link_core::matrix::{transfer, Matrix};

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
