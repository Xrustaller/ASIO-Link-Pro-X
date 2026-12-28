use super::*;
#[inline(never)]
pub(super) unsafe fn network_stall(window: HWND) {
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
        let SocketAddr::V4(socket_address) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        socket_address
    }
    fn profile(source: u8, destination: u8) -> asio_link_core::oas::Profile {
        let mut profile = empty_profile();
        for (group, bank, column) in [(AUX_OUT, 1, source), (AUX_IN, 0, destination)] {
            profile
                .set(asio_link_core::oas::Route {
                    group,
                    bank,
                    row: 0,
                    column,
                    level: 256,
                })
                .unwrap();
        }
        profile
    }
    fn verify_route(live: &mut Live, source: usize, destination: usize) {
        live.pulse(source);
        assert!(
            (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(5));
                let levels = live.mock().silence().unwrap();
                assert_eq!(levels[(8 + 9) - destination], 0.);
                levels[destination] > 0.99
            }),
            "no TCP return on channel {destination}"
        );
    }
    fn verify(live: &mut Live, cross: bool) {
        for (source, destination) in if cross {
            vec![(64, 9)]
        } else {
            vec![(64, 8), (65, 9)]
        } {
            verify_route(live, source, destination);
        }
    }
    fn wait_status(live: &Live, slot: usize, expected: u8) {
        let job = live.jobs[slot].as_ref().unwrap();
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
        let mut live = Live::simulated(profile(0, 8));
        let capture = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(dest) = capture.local_addr().unwrap() else {
            unreachable!()
        };
        live.start_network(false, Output(dest, 48000, 16)).unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        while live.jobs[crate::live::NETWORK_OUT_JOB]
            .as_ref()
            .unwrap()
            .status()
            != 1
        {
            assert!(Instant::now() < until, "TCP test sender did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (mut socket, _) = capture.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut prefix = [0; 100];
        socket.read_exact(&mut prefix[..60]).unwrap();
        live.pulse(64);
        socket.read_exact(&mut prefix[60..]).unwrap();
        devices::finish(&mut live, 2).unwrap();
        app(|mixer| mixer.live = Some(live));
        for (second, bytes) in [(false, 4), (true, 100)] {
            let socket_address = address();
            app(|mixer| {
                let live = mixer.live.as_mut().unwrap();
                if second {
                    live.stream().secondary(Some(&profile(1, 9))).unwrap();
                }
                live.start_network(second, Input(socket_address, 0., false))
                    .unwrap();
            });
            let mut socket = TcpStream::connect(socket_address).unwrap();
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
            let slot = if second {
                live::NETWORK2_IN_JOB
            } else {
                live::NETWORK_IN_JOB
            };
            assert_eq!(
                app(|mixer| mixer.live.as_ref().unwrap().jobs[slot]
                    .as_ref()
                    .unwrap()
                    .status()),
                u8::from(second)
            );
            let started = Instant::now();
            PostMessageW(Some(window), WM_APP + 2, WPARAM(0), LPARAM(0)).unwrap();
            if second {
                devices::control(|live| devices::finish(live, slot)).unwrap();
            } else {
                action(window, Action::Net(4));
            }
            let mut message = MSG::default();
            assert!(PeekMessageW(
                &mut message,
                Some(window),
                WM_APP + 2,
                WM_APP + 2,
                PM_REMOVE
            )
            .as_bool());
            DispatchMessageW(&message);
            let elapsed = started.elapsed();
            eprintln!("Partial TCP packet, slot {slot}: {elapsed:?}");
            slow.join().unwrap();
            assert!(elapsed < Duration::from_millis(250));
            assert!(app(
                |mixer| !mixer.switching && mixer.live.as_ref().unwrap().jobs[slot].is_none()
            ));
        }
        app(|mixer| mixer.live = None);
    }
    // A driver format change can arrive after TCP has timed out, either
    // before the ASIO watchdog fires or together with the stall report.
    for (second, prior_loss) in [(false, true), (false, false), (true, false)] {
        let socket_address = address();
        let slot = if second {
            live::NETWORK2_IN_JOB
        } else {
            live::NETWORK_IN_JOB
        };
        let (hz, frames) = if second { (44100, 256) } else { (48000, 128) };
        let (original, settings) = app(|mixer| {
            let previous_profile = std::mem::replace(&mut mixer.profile, profile(0, 8));
            let mut live = Live::simulated(mixer.profile.clone());
            if second {
                let network_profile = profile(1, 9);
                live.stream().secondary(Some(&network_profile)).unwrap();
                live.secondary_profile = Some(network_profile);
            }
            live.start_network(second, Input(socket_address, 12.5, false))
                .unwrap();
            live.start_network(false, Output(socket_address, hz, 24))
                .unwrap();
            wait_status(&live, slot, 1);
            live.mock().silence().unwrap();
            let settings = live.network_settings();
            mixer.live = Some(live);
            mixer.note.clear();
            (previous_profile, settings)
        });
        live::tick(window, 71);
        app(|mixer| {
            let live = mixer.live.as_mut().unwrap();
            if prior_loss {
                devices::finish(live, 2).unwrap();
            }
            wait_status(live, slot, 3);
            if prior_loss {
                // ASIO progressed after the peer closed. Do not reconnect it.
                live.mock().silence().unwrap();
            }
        });
        if prior_loss {
            live::tick(window, 71);
        }
        app(|mixer| {
            let live = mixer.live.as_mut().unwrap();
            if second {
                live.simulate_missing_blocks();
                live.mock().request_rate(hz);
            } else {
                assert!(live.mock().request_buffer_size(frames));
            }
        });
        live::tick(window, 71);
        app(|mixer| {
            let live = mixer.live.as_mut().unwrap();
            assert_eq!(live.stream().rate() as u32, hz);
            assert_eq!(live.stream().frames() as usize, frames);
            if prior_loss {
                assert_eq!(live.network_settings(), [None; 4]);
                assert!(live.jobs[crate::live::NETWORK_IN_JOB..]
                    .iter()
                    .all(Option::is_none));
            } else {
                assert_eq!(live.network_settings(), settings, "{}", mixer.note);
                verify_route(live, 64, if second { 9 } else { 8 });
                assert!(mixer.note.is_empty(), "{}", mixer.note);
            }
            mixer.live = None;
            mixer.profile = original;
        });
    }
    for cross in [false, true] {
        let (original, settings) = app(|mixer| {
            let previous_profile = std::mem::replace(&mut mixer.profile, profile(0, 8));
            let mut live = Live::simulated(profile(0, 8));
            let network_profile = profile(1, 9);
            live.stream().secondary(Some(&network_profile)).unwrap();
            live.secondary_profile = Some(network_profile);
            let first = address();
            live.start_network(false, Input(first, 10., false)).unwrap();
            let second = address();
            live.start_network(true, Input(second, 0., false)).unwrap();
            if cross {
                devices::finish(&mut live, 1).unwrap();
                live.start_network(false, Output(second, 48000, 24))
                    .unwrap();
            } else {
                live.start_network(false, Output(first, 48000, 16)).unwrap();
                live.start_network(true, Output(second, 48000, 24)).unwrap();
            }
            verify(&mut live, cross);
            let mut expected = live.network_settings();
            if cross {
                expected[0] = None;
            } else {
                expected[0] = Some(Input(first, 0., false));
            }
            mixer.live = Some(live);
            mixer.note.clear();
            (previous_profile, expected)
        });
        click_reset(window, Action::ResetNetwork, !cross);
        if !cross {
            assert_eq!(
                app(|mixer| mixer.live.as_ref().unwrap().network_settings()),
                settings
            );
        }
        live::tick(window, 71);
        std::thread::sleep(Duration::from_secs(3));
        live::tick(window, 71);
        app(|mixer| {
            let live = mixer.live.as_mut().unwrap();
            assert_eq!(live.activity.blocks, 0, "stream not restarted");
            assert_eq!(live.network_settings(), settings, "{}", mixer.note);
            for (job, configuration) in live.jobs[crate::live::NETWORK_IN_JOB..]
                .iter()
                .zip(settings)
            {
                assert_eq!(job.is_some(), configuration.is_some());
            }
            verify(live, cross);
            assert!(mixer.note.is_empty(), "{}", mixer.note);
            mixer.live = None;
            mixer.profile = original;
        });
    }
}
