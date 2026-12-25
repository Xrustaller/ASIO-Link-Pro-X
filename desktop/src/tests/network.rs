use super::*;
#[inline(never)]
pub(super) unsafe fn network_stall(win: HWND) {
    use live::{
        Live,
        Network::{Input, Output},
    };
    use std::{
        net::{SocketAddr, TcpListener},
        time::{Duration, Instant},
    };
    fn address() -> std::net::SocketAddrV4 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        addr
    }
    fn profile(source: u8, destination: u8) -> asio_link_core::oas::Profile {
        let mut p = empty_profile();
        for (group, bank, column) in [(5, 1, source), (4, 0, destination)] {
            p.set(asio_link_core::oas::Route {
                group,
                bank,
                row: 0,
                column,
                level: 256,
            })
            .unwrap();
        }
        p
    }
    fn verify_route(l: &mut Live, source: usize, destination: usize) {
        l.pulse(source);
        assert!(
            (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(5));
                let data = l.mock().silence().unwrap();
                assert_eq!(data[17 - destination], 0.);
                data[destination] > 0.99
            }),
            "no TCP return on channel {destination}"
        );
    }
    fn verify(l: &mut Live, cross: bool) {
        for (source, destination) in if cross {
            vec![(64, 9)]
        } else {
            vec![(64, 8), (65, 9)]
        } {
            verify_route(l, source, destination);
        }
    }
    fn wait_status(l: &Live, slot: usize, expected: u8) {
        let job = l.jobs[slot].as_ref().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while job.status() != expected {
            assert!(
                Instant::now() < deadline,
                "TCP slot {slot}: {}",
                job.status()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    // Feed the real receiver part of a handshake or a PCM packet. A peer
    // sending one byte every 40 ms defeats a per-read 500 ms timeout.
    {
        use std::{
            io::{Read, Write},
            net::TcpStream,
        };
        let mut l = Live::simulated(profile(0, 8));
        let capture = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(dest) = capture.local_addr().unwrap() else {
            unreachable!()
        };
        l.start_network(false, Output(dest, 48000, 16)).unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        while l.jobs[2].as_ref().unwrap().status() != 1 {
            assert!(Instant::now() < until, "TCP test sender did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (mut socket, _) = capture.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut prefix = [0; 100];
        socket.read_exact(&mut prefix[..60]).unwrap();
        l.pulse(64);
        socket.read_exact(&mut prefix[60..]).unwrap();
        devices::finish(&mut l, 2).unwrap();
        app(|a| a.live = Some(l));
        for (second, bytes) in [(false, 4), (true, 100)] {
            let addr = address();
            app(|a| {
                let l = a.live.as_mut().unwrap();
                if second {
                    l.stream().secondary(Some(&profile(1, 9))).unwrap();
                }
                l.start_network(second, Input(addr, 0., false)).unwrap();
            });
            let mut socket = TcpStream::connect(addr).unwrap();
            socket.set_nodelay(true).unwrap();
            socket.write_all(&prefix[..bytes]).unwrap();
            let slow = std::thread::spawn(move || {
                for _ in 0..24 {
                    std::thread::sleep(Duration::from_millis(40));
                    if socket.write_all(&[0]).is_err() {
                        break;
                    }
                }
            });
            std::thread::sleep(Duration::from_millis(120));
            let slot = if second { 3 } else { 1 };
            assert_eq!(
                app(|a| a.live.as_ref().unwrap().jobs[slot]
                    .as_ref()
                    .unwrap()
                    .status()),
                u8::from(second)
            );
            let started = Instant::now();
            PostMessageW(Some(win), WM_APP + 2, WPARAM(0), LPARAM(0)).unwrap();
            if second {
                devices::control(|l| devices::finish(l, slot)).unwrap();
            } else {
                action(win, Action::Net(4));
            }
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, Some(win), WM_APP + 2, WM_APP + 2, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
            let elapsed = started.elapsed();
            eprintln!("Partial TCP packet, slot {slot}: {elapsed:?}");
            slow.join().unwrap();
            assert!(elapsed < Duration::from_millis(250));
            assert!(app(
                |a| !a.switching && a.live.as_ref().unwrap().jobs[slot].is_none()
            ));
        }
        app(|a| a.live = None);
    }
    // A driver format change can arrive after TCP has timed out, either
    // before the ASIO watchdog fires or together with the stall report.
    for (second, prior_loss) in [(false, true), (false, false), (true, false)] {
        let addr = address();
        let slot = if second { 3 } else { 1 };
        let (hz, frames) = if second { (44100, 256) } else { (48000, 128) };
        let (original, settings) = app(|a| {
            let old = std::mem::replace(&mut a.profile, profile(0, 8));
            let mut l = Live::simulated(a.profile.clone());
            if second {
                let aux = profile(1, 9);
                l.stream().secondary(Some(&aux)).unwrap();
                l.secondary_profile = Some(aux);
            }
            l.start_network(second, Input(addr, 12.5, false)).unwrap();
            l.start_network(false, Output(addr, hz, 24)).unwrap();
            wait_status(&l, slot, 1);
            l.mock().silence().unwrap();
            let settings = l.network_settings();
            a.live = Some(l);
            a.note.clear();
            (old, settings)
        });
        live::tick(win, 71);
        app(|a| {
            let l = a.live.as_mut().unwrap();
            if prior_loss {
                devices::finish(l, 2).unwrap();
            }
            wait_status(l, slot, 3);
            if prior_loss {
                // ASIO progressed after the peer closed. Do not reconnect it.
                l.mock().silence().unwrap();
            }
        });
        if prior_loss {
            live::tick(win, 71);
        }
        app(|a| {
            let l = a.live.as_mut().unwrap();
            if second {
                l.simulate_missing_blocks();
                l.mock().request_rate(hz);
            } else {
                assert!(l.mock().request_buffer_size(frames));
            }
        });
        live::tick(win, 71);
        app(|a| {
            let l = a.live.as_mut().unwrap();
            assert_eq!(l.stream().rate() as u32, hz);
            assert_eq!(l.stream().frames() as usize, frames);
            if prior_loss {
                assert_eq!(l.network_settings(), [None; 4]);
                assert!(l.jobs[1..].iter().all(Option::is_none));
            } else {
                assert_eq!(l.network_settings(), settings, "{}", a.note);
                verify_route(l, 64, if second { 9 } else { 8 });
                assert!(a.note.is_empty(), "{}", a.note);
            }
            a.live = None;
            a.profile = original;
        });
    }
    for cross in [false, true] {
        let (original, settings) = app(|a| {
            let old = std::mem::replace(&mut a.profile, profile(0, 8));
            let mut l = Live::simulated(profile(0, 8));
            let aux = profile(1, 9);
            l.stream().secondary(Some(&aux)).unwrap();
            l.secondary_profile = Some(aux);
            let first = address();
            l.start_network(false, Input(first, 10., false)).unwrap();
            let second = address();
            l.start_network(true, Input(second, 0., false)).unwrap();
            if cross {
                devices::finish(&mut l, 1).unwrap();
                l.start_network(false, Output(second, 48000, 24)).unwrap();
            } else {
                l.start_network(false, Output(first, 48000, 16)).unwrap();
                l.start_network(true, Output(second, 48000, 24)).unwrap();
            }
            verify(&mut l, cross);
            let mut expected = l.network_settings();
            if cross {
                expected[0] = None;
            } else {
                expected[0] = Some(Input(first, 0., false));
            }
            a.live = Some(l);
            a.note.clear();
            (old, expected)
        });
        click_reset(win, Action::ResetNetwork, !cross);
        if !cross {
            assert_eq!(
                app(|a| a.live.as_ref().unwrap().network_settings()),
                settings
            );
        }
        live::tick(win, 71);
        std::thread::sleep(Duration::from_secs(3));
        live::tick(win, 71);
        app(|a| {
            let l = a.live.as_mut().unwrap();
            assert_eq!(l.activity.blocks, 0, "stream not restarted");
            assert_eq!(l.network_settings(), settings, "{}", a.note);
            for (job, spec) in l.jobs[1..].iter().zip(settings) {
                assert_eq!(job.is_some(), spec.is_some());
            }
            verify(l, cross);
            assert!(a.note.is_empty(), "{}", a.note);
            a.live = None;
            a.profile = original;
        });
    }
}
