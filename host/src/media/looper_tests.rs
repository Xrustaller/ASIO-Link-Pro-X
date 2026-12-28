use super::*;
use asio_link_core::oas::Route;

fn profile(routes: usize) -> Profile {
    let mut profile = Profile::empty();
    for channel in 0..routes as u8 {
        for (group, bank) in [(4, 0), (5, 1)] {
            profile
                .set(Route {
                    group,
                    bank,
                    row: channel,
                    column: channel,
                    level: 256,
                })
                .unwrap();
        }
    }
    profile
}

#[test]
fn sparse_and_mixed_routes_match_full_matrices() {
    let mut routing = profile(2);
    for (group, bank, row, column) in [(4, 1, 1, 43), (5, 0, 45, 2), (5, 1, 45, 10), (5, 1, 0, 6)] {
        routing
            .set(Route {
                group,
                bank,
                row,
                column,
                level: 128,
            })
            .unwrap();
    }
    let mut looper = Loop::new(&routing, 17).unwrap();
    let mut host = vec![-0.; 17 * 64];
    let mut driver = vec![0.5; 17 * 64];
    looper.last.fill(0.75);
    let mut rendered = vec![0.; looper.last.len()];
    let mut reference = [host.clone(), driver.clone()];
    for (matrix, dst) in looper.plan.inputs.iter().zip(&mut reference) {
        matrix.render(17, &looper.last, &mut rendered).unwrap();
        for (x, y) in dst.iter_mut().zip(&rendered) {
            *x += *y;
        }
    }
    looper.mix(17, &mut host, &mut driver);
    for (actual, expected) in host.iter().chain(&driver).zip(reference.iter().flatten()) {
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
    let mut expected = vec![0.; looper.last.len()];
    looper
        .plan
        .from_host_in
        .render(17, &host, &mut expected)
        .unwrap();
    looper
        .plan
        .from_host_out
        .render(17, &driver, &mut rendered)
        .unwrap();
    looper.render(17, &host, &driver);
    for (actual, (a, b)) in looper.last.iter().zip(expected.into_iter().zip(rendered)) {
        assert_eq!(actual.to_bits(), (a + b).to_bits());
    }
}

#[test]
fn delayed_return_and_remote_contribution_survive_empty_banks() {
    let empty = profile(0);
    let mut ports = Ports::new(Plan::new(&empty).unwrap(), 4, 64).unwrap();
    ports.looping = Some(Loop::new(&profile(2), 4).unwrap());
    let mut host = [-0.; 256];
    let mut driver = [-0.; 256];
    ports.receive(&mut host, &mut driver, None);
    assert!(host.iter().chain(&driver).all(|x| x.to_bits() == 0));
    driver[7] = 0.25;
    let peer = ports.loop_samples().unwrap();
    peer.fill(-0.);
    peer[7] = 0.5;
    peer[255] = -1.;
    ports.send(&host, &driver, None);
    assert_eq!(ports.aux_peaks[1].0[1], 0.75);
    assert_eq!(ports.aux_peaks[1].0[63], 1.);
    assert_eq!(host[7], 0.);
    ports.receive(&mut host, &mut driver, None);
    assert_eq!(ports.aux_peaks[0].0[63], 1.);
    assert_eq!(host[7], 0.75);
    assert_eq!(host[255].to_bits(), 0);

    // A replacement plan must not return samples from the previous routes.
    let mut no_routes = Loop::new(&empty, 4).unwrap();
    no_routes.last.fill(1.);
    no_routes.render(4, &host, &driver);
    assert!(no_routes.last.iter().all(|x| x.to_bits() == 0));
    ports.looping = Some(no_routes);
    ports.loop_samples().unwrap()[255] = 0.5;
    ports.send(&host, &driver, None);
    let last = ports.loop_samples().unwrap();
    assert_eq!(last[255], 0.5);
    assert!(last[..255].iter().all(|x| x.to_bits() == 0));
}

#[test]
#[ignore = "offline timing of local looper processing"]
fn measure_looper() {
    use std::hint::black_box;
    for routes in [0, 2, 64] {
        let routing = profile(routes);
        let mut ports = Ports::new(Plan::new(&routing).unwrap(), 256, 64).unwrap();
        ports.looping = Some(Loop::new(&routing, 256).unwrap());
        let mut host = vec![0.25; 256 * 64];
        let mut driver = vec![0.125; host.len()];
        let mut ns = [0; 9];
        for t in &mut ns {
            let start = Instant::now();
            for _ in 0..256 {
                ports.receive(black_box(&mut host), &mut driver, None);
                ports.loop_samples().unwrap().fill(0.);
                ports.send(&host, &driver, None);
                black_box(&ports);
            }
            *t = start.elapsed().as_nanos() / 256;
        }
        ns.sort_unstable();
        println!("LOOPER 64x256 {routes} routes {} ns", ns[4]);
    }
}
