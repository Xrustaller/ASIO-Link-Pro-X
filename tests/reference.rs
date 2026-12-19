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
        let v: Vec<u64> = parts.map(|s| s.parse().unwrap()).collect();
        if kind == "rate" {
            match sizes(v[0] as f64) {
                Ok(s) => {
                    assert_eq!(v[1], 0);
                    assert_eq!(s.map(|i| i as u64), v[2..])
                }
                Err(e) => assert_eq!(e as i32 as u32 as u64, v[1]),
            }
        } else {
            let mut dst = [0.25, -0.0, 0.9, -0.5, 1.0, -0.75, 0.5];
            let n = v[0] as usize;
            let mut peak = 12345678;
            transfer(
                &src[..n],
                &mut dst[..n],
                v[2] as f64 / 256.,
                v[1] != 0,
                (v[3] != 0).then_some(&mut peak),
            )
            .unwrap();
            assert_eq!(peak as u64, v[4], "{row}");
            assert_eq!(dst.map(f64::to_bits)[..n], v[5..], "{row}");
        }
    }
}
#[test]
fn first_route_meter_and_unconnected_input() {
    let m = Matrix::new(vec![(0, 1, 1.), (0, 0, 0.5), (1, 0, 1.), (2, 0, 0.)]).unwrap();
    let mut out = [99.; 4];
    let mut meters = [0; 3];
    m.render_metered(2, &[-1., 0.5, -1., 0.25, -1., 0.75], &mut out, &mut meters)
        .unwrap();
    assert_eq!(out, [-1.5, 0.5, -1., 0.5]);
    assert_eq!(meters, [536870911, 536870911, 1610612735]);
}
#[test]
fn null_clock() {
    let mut n = NullAsio::default();
    assert_eq!(n.start(0), Err(Error::InvalidMode));
    assert_eq!(n.take_error(), "No buffers created");
    assert_eq!(n.take_error(), "");
    n.init();
    n.set_rate(48000.).unwrap();
    n.create(480).unwrap();
    assert_eq!(n.create(480), Err(Error::InvalidMode));
    n.start(50).unwrap();
    n.start(54).unwrap();
    assert_eq!(n.poll(59), None);
    assert_eq!(n.poll(60), Some(0));
    assert_eq!(n.position(), (0, 60000000));
    n.complete();
    assert_eq!(n.poll(85), Some(1));
    n.complete();
    assert_eq!(n.position().0, 960);
    assert_eq!(n.poll(86), Some(0));
    n.complete();
    assert_eq!(n.poll(87), None);
    n.dispose().unwrap();
    assert_eq!(n.poll(100), None);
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
        let v: Vec<_> = row.split_whitespace().collect();
        let f = Format::from_asio(v[1].parse().unwrap()).unwrap();
        let level = v[2].parse().unwrap();
        let mut peak = 12345678;
        let m = (v[4] == "1").then_some(&mut peak);
        let actual = if v[0] == "d" {
            let mut dst = [0.25, -0.0, 0.9, -0.5, 1.0, -0.75, 0.5];
            Channel {
                format: f,
                stride: f.width(),
            }
            .decode(&hex(v[6]), &mut dst, level, v[3] == "1", m)
            .unwrap();
            dst.into_iter()
                .flat_map(f64::to_le_bytes)
                .collect::<Vec<_>>()
        } else {
            let mut dst = vec![0xa5; 14 * f.width()];
            Channel {
                format: f,
                stride: 2 * f.width(),
            }
            .encode(
                &[-1.0, -0.0, 0.1, 0.75, -1.25, 1.125, 0.25],
                &mut dst,
                level,
                m,
            )
            .unwrap();
            dst
        };
        assert_eq!(actual, hex(v[7]), "{row}");
        assert_eq!(peak, v[5].parse::<i64>().unwrap(), "{row}");
    }
}
