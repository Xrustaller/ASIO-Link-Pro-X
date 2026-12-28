use asio_link_core::{
    matrix::{transfer, Matrix},
    null_asio::{sizes, Error, NullAsio},
};

#[test]
fn dll_vectors() {
    let src = [-1.0, -0.0, 0.1, 0.75, -1.25, 1.125, 0.25];
    for row in include_str!("x64.txt").lines() {
        let mut parts = row.split_whitespace();
        let kind = parts.next().unwrap();
        let fields: Vec<u64> = parts.map(|s| s.parse().unwrap()).collect();
        if kind == "rate" {
            match sizes(fields[0] as f64) {
                Ok(s) => {
                    assert_eq!(fields[1], 0);
                    assert_eq!(s.map(|i| i as u64), fields[2..])
                }
                Err(e) => assert_eq!(e as i32 as u32 as u64, fields[1]),
            }
        } else {
            let mut dst = [0.25, -0.0, 0.9, -0.5, 1.0, -0.75, 0.5];
            let n = fields[0] as usize;
            let mut peak = 12345678;
            transfer(
                &src[..n],
                &mut dst[..n],
                fields[2] as f64 / 256.,
                fields[1] != 0,
                (fields[3] != 0).then_some(&mut peak),
            )
            .unwrap();
            assert_eq!(peak as u64, fields[4], "{row}");
            assert_eq!(dst.map(f64::to_bits)[..n], fields[5..], "{row}");
        }
    }
}

#[test]
fn first_route_meter_and_unconnected_input() {
    let matrix = Matrix::new(vec![(0, 1, 1.), (0, 0, 0.5), (1, 0, 1.), (2, 0, 0.)]).unwrap();
    let mut out = [99.; 4];
    let mut meters = [0; 3];
    matrix
        .render_metered(2, &[-1., 0.5, -1., 0.25, -1., 0.75], &mut out, &mut meters)
        .unwrap();
    assert_eq!(out, [-1.5, 0.5, -1., 0.5]);
    assert_eq!(meters, [536870911, 536870911, 1610612735]);
}

#[test]
fn null_clock() {
    let mut clock = NullAsio::default();
    assert_eq!(clock.start(0), Err(Error::InvalidMode));
    assert_eq!(clock.take_error(), "No buffers created");
    assert_eq!(clock.take_error(), "");
    clock.init();
    clock.set_rate(48000.).unwrap();
    clock.create(480).unwrap();
    assert_eq!(clock.create(480), Err(Error::InvalidMode));
    clock.start(50).unwrap();
    clock.start(54).unwrap();
    assert_eq!(clock.poll(59), None);
    assert_eq!(clock.poll(60), Some(0));
    assert_eq!(clock.position(), (0, 60000000));
    clock.complete();
    assert_eq!(clock.poll(85), Some(1));
    clock.complete();
    assert_eq!(clock.position().0, 960);
    assert_eq!(clock.poll(86), Some(0));
    clock.complete();
    assert_eq!(clock.poll(87), None);
    clock.dispose().unwrap();
    assert_eq!(clock.poll(100), None);
}

#[test]
fn pcm_dll_vectors() {
    use asio_link_core::pcm::{Channel, Format};
    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
    for row in include_str!("pcm.txt").lines() {
        let fields: Vec<_> = row.split_whitespace().collect();
        let format = Format::from_asio(fields[1].parse().unwrap()).unwrap();
        let level = fields[2].parse().unwrap();
        let mut peak = 12345678;
        let meter = (fields[4] == "1").then_some(&mut peak);
        let actual = if fields[0] == "d" {
            let mut dst = [0.25, -0.0, 0.9, -0.5, 1.0, -0.75, 0.5];
            Channel {
                format,
                stride: format.width(),
            }
            .decode(&hex(fields[6]), &mut dst, level, fields[3] == "1", meter)
            .unwrap();
            dst.into_iter()
                .flat_map(f64::to_le_bytes)
                .collect::<Vec<_>>()
        } else {
            let mut dst = vec![0xa5; 14 * format.width()];
            Channel {
                format,
                stride: 2 * format.width(),
            }
            .encode(
                &[-1.0, -0.0, 0.1, 0.75, -1.25, 1.125, 0.25],
                &mut dst,
                level,
                meter,
            )
            .unwrap();
            dst
        };
        assert_eq!(actual, hex(fields[7]), "{row}");
        assert_eq!(peak, fields[5].parse::<i64>().unwrap(), "{row}");
    }
}
