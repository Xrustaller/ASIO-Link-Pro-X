use super::*;
pub(super) unsafe fn exercise_session(window: HWND) {
    let temp_path =
        std::env::temp_dir().join(format!("{:?}.flac", windows::core::GUID::new().unwrap()));
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.jobs[crate::live::RECORDING_JOB] = Some(live.stream().record(&temp_path).unwrap());
        assert_eq!(recording(mixer), Recording::Active);
    });
    if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
        preview(window, PathBuf::from(path).with_file_name("recording.bmp"));
    }
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        live.recover = true;
        assert!(!live.can_recover());
        live.recover = false;
        live.pulse(32);
        live.pulse(33);
    });
    action(window, Action::Record);
    wait_flac(window);
    app(|mixer| {
        assert_eq!(recording(mixer), Recording::Idle);
        let live = mixer.live.as_mut().unwrap();
        let bytes = std::fs::read(&temp_path).unwrap();
        assert_eq!(
            u64::from_be_bytes(bytes[18..26].try_into().unwrap()) & 0xfffffffff,
            512
        );
        std::fs::remove_file(temp_path).unwrap();
        if let Some(exe) = std::env::var_os("ASIO_TEST_CLIENT_EXE") {
            use asio_link_host::invite::Invite;
            let key = live.stream().add_peer(5).unwrap();
            let invite = Invite {
                key,
                rate: 48000.,
                frames: 256,
                channels: 32,
                profile: asio_link_core::oas::Document::parse(mixer.profile.bytes().to_vec())
                    .unwrap(),
            };
            let ticket = invite.publish(std::path::Path::new(&exe)).unwrap();
            assert!(invite.publish(std::path::Path::new(&exe)).is_err());
            let run = |mode: &str| {
                let result = std::process::Command::new(&exe)
                    .args(["-B", "tests/client_com.py", mode])
                    .current_dir(
                        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                            .parent()
                            .unwrap(),
                    )
                    .output()
                    .unwrap();
                assert!(
                    result.status.success(),
                    "client_com.py {mode}: {} {} {}",
                    result.status,
                    String::from_utf8_lossy(&result.stdout),
                    String::from_utf8_lossy(&result.stderr)
                );
            };
            run("yes");
            assert_eq!(live.stream().peer_status(key), Some(2));
            run("yes");
            drop(ticket);
            run("no");
            live.stream().remove_peer(key).unwrap();
            let marker = std::env::temp_dir()
                .join(format!("{:?}.ready", windows::core::GUID::new().unwrap()));
            let mut child = std::process::Command::new(&exe)
                .args(["-B", "tests/client_com.py", "daw"])
                .arg(&marker)
                .current_dir(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .parent()
                        .unwrap(),
                )
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !marker.exists() && std::time::Instant::now() < deadline {
                assert!(child.try_wait().unwrap().is_none());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let key = live.stream().add_daw(500).unwrap();
            assert!(live.stream().add_daw(500).is_err());
            let ticket = Invite {
                key,
                rate: 48000.,
                frames: 256,
                channels: 32,
                profile: daw::direct(32),
            }
            .publish_daw(std::path::Path::new(&exe), child.id())
            .unwrap();
            std::fs::remove_file(&marker).unwrap();
            while live.stream().peer_status(key) != Some(1) && std::time::Instant::now() < deadline
            {
                assert!(child.try_wait().unwrap().is_none());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(live.stream().peer_status(key), Some(1));
            assert_eq!(live.mock().change_latency([23, 41]), 1);
            assert!(!live.stream().poll().unwrap().reset);
            assert_eq!(live.stream().latency(), Some([23, 41]));
            assert_eq!(live.mock().notify(5), 1);
            assert!(!live.stream().poll().unwrap().reset);
            live.stream().request_daw_reset(key).unwrap();
            let signal = live.pulse(34);
            assert_eq!((signal[2], signal[39]), (1., 0.5));
            assert_eq!(live.mock().silence().unwrap()[39], 0.);
            // Hold the final callback across a reset and the old pipe's closure.
            // The late output must stay silent, but the DAW must receive the reset.
            assert_eq!(live.pulse(34)[39], 0.);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !marker.exists() {
                assert!(
                    child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            live.stream().request_daw_reset(key).unwrap();
            live.stream().remove_peer(key).unwrap();
            std::fs::remove_file(marker).unwrap();
            assert!(child.wait().unwrap().success());
            drop(ticket);
            eprintln!("Primary DAW COM callback and HOST IN passed");
            // Separate COM process sends on LOOPER 64. The server contributes
            // 0.5 and the client 0.25, then both see exactly one block of 0.75.
            use asio_link_core::oas::{Document, Route};
            let key = live.stream().add_peer(500).unwrap();
            let mut host = mixer.profile.clone();
            let mut peer = mixer.profile.clone();
            for (profile, send, receive, level) in [(&mut host, 0, 9, 128), (&mut peer, 1, 10, 256)]
            {
                profile
                    .set(Route {
                        group: AUX_OUT,
                        bank: 1,
                        row: 63,
                        column: send,
                        level,
                    })
                    .unwrap();
                profile
                    .set(Route {
                        group: AUX_IN,
                        bank: 0,
                        row: 63,
                        column: receive,
                        level: 256,
                    })
                    .unwrap();
            }
            let mut bytes = mixer.profile.bytes().to_vec();
            for block in bytes.as_chunks_mut::<{ SIZE }>().0.iter_mut() {
                // Fill both banks with disconnected (-1) cells and retain the metadata.
                block[16..asio_link_core::oas::METADATA].fill(0xff);
            }
            for group in [AUX_IN, AUX_OUT] {
                let start = peer
                    .bytes()
                    .as_chunks::<{ SIZE }>()
                    .0
                    .iter()
                    .position(|record| record[8] == group as u8)
                    .unwrap()
                    * SIZE;
                let mut block = peer.bytes()[start..start + SIZE].to_vec();
                // The LOOPER pair follows the NETWORK pair in the OAS ID space.
                block[8..12].copy_from_slice(&(group + 2).to_le_bytes());
                bytes.extend(block);
            }
            let ticket = Invite {
                key,
                rate: 48000.,
                frames: 256,
                channels: 32,
                profile: Document::parse(bytes).unwrap(),
            }
            .publish(std::path::Path::new(&exe))
            .unwrap();
            live.stream().looper(Some(&host)).unwrap();
            let mut child = std::process::Command::new(&exe)
                .args(["-B", "tests/client_com.py", "looper"])
                .current_dir(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .parent()
                        .unwrap(),
                )
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while live.stream().peer_status(key) != Some(1) && std::time::Instant::now() < deadline
            {
                assert!(child.try_wait().unwrap().is_none());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(live.stream().peer_status(key), Some(1));
            let first = live.pulse(32);
            assert_eq!((first[9], first[33]), (0., 0.25));
            let next = live.mock().silence().unwrap();
            assert_eq!((next[9], next[39]), (0.75, 0.75));
            let last = live.mock().silence().unwrap();
            assert_eq!((last[9], last[39]), (0., 0.));
            assert!(child.wait().unwrap().success());
            drop(ticket);
            live.stream().remove_peer(key).unwrap();
            live.stream().looper(None).unwrap();
        }
        let mut auxiliary_profile = mixer.profile.clone();
        for (group, bank, column) in [(5, 1, 0), (4, 0, 9)] {
            auxiliary_profile
                .set(asio_link_core::oas::Route {
                    group,
                    bank,
                    row: 0,
                    column,
                    level: 256,
                })
                .unwrap()
        }
        live.stream().looper(Some(&auxiliary_profile)).unwrap();
        assert_eq!(live.pulse(32)[9], 0.);
        assert_eq!(live.mock().silence().unwrap()[9], 1.);
        assert_eq!(live.mock().silence().unwrap()[9], 0.);
        let activity = live.stream().poll().unwrap();
        assert_eq!(activity.aux_peaks[0].0[0], 1.);
        assert_eq!(activity.aux_peaks[1].0[0], 1.);
        live.stream().looper(None).unwrap();
        for (rate, sync, threshold) in [(48000, false, 0.999), (44100, true, 0.5)] {
            live.stream().secondary(Some(&auxiliary_profile)).unwrap();
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
                unreachable!()
            };
            drop(listener);
            live.jobs[crate::live::NETWORK2_IN_JOB] =
                Some(live.stream().listen(true, addr, 0., sync).unwrap());
            live.jobs[crate::live::NETWORK2_OUT_JOB] =
                Some(live.stream().transmit(true, addr, rate, 24).unwrap());
            live.pulse(32);
            let mut received = false;
            for _ in 0..100 {
                std::thread::sleep(std::time::Duration::from_millis(5));
                if live.mock().silence().unwrap()[9] > threshold {
                    received = true;
                    break;
                }
            }
            assert!(received);
            let activity = live.stream().poll().unwrap();
            assert!(activity.aux_peaks[2].0[0] > threshold);
            assert!(activity.aux_peaks[3].0[0] > 0.);
            if rate == 48000 {
                assert!(live.stream().reset_network_input(true, -251.).is_err());
                live.stream().reset_network_input(true, 10.).unwrap();
                live.pulse(32);
                let mut after = None;
                for poll_index in 0..100 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    if live.mock().silence().unwrap()[9] > threshold {
                        after = Some(poll_index);
                        break;
                    }
                }
                assert!(after.is_some_and(|poll_index| poll_index >= 2));
            }
            devices::finish(live, 3).unwrap();
            devices::finish(live, 4).unwrap();
        }
        let probe = mixer.live.as_mut().unwrap().mock();
        // 938 x 256 frames at 48 kHz, then a single impulse at frame 0.
        for _ in 0..938 {
            assert_eq!(probe.silence().unwrap(), [0.; 96]);
        }
        let levels = probe.measure(32).unwrap();
        assert_eq!(levels[32], 1.);
        assert_eq!(levels[64], 1.);
        probe.wdm_block(None).unwrap();
        let mut first = [0i16; 256];
        first[0] = 32767;
        assert_eq!(probe.wdm_block(Some(first)).unwrap()[32], 1.);
        assert_eq!(
            probe.stream().poll().unwrap().wdm.unwrap().runs[0].first,
            Some(0)
        );
        if let Some(fixture_dir) = std::env::var_os("ASIO_ONSET_DIR") {
            let fixture_dir = PathBuf::from(fixture_dir);
            let bytes = std::fs::read(fixture_dir.join("input.pcm")).unwrap();
            for muted in [0, 24] {
                let mut job = probe
                    .stream()
                    .record(&fixture_dir.join(format!("capture-{muted}.flac")))
                    .unwrap();
                for _ in 0..10 {
                    probe.wdm_block(None).unwrap();
                }
                for (block_index, buffer) in bytes.chunks(256 * size_of::<i16>()).enumerate() {
                    let mut raw = [0i16; 256];
                    if block_index >= muted {
                        for (sample, sample_bytes) in raw.iter_mut().zip(buffer.as_chunks::<2>().0)
                        {
                            *sample = i16::from_le_bytes([sample_bytes[0], sample_bytes[1]])
                        }
                    }
                    probe.wdm_block(Some(raw)).unwrap();
                }
                probe.stream().stop_record();
                job.finish().unwrap();
                assert_eq!(job.lost(), 0);
                let stats = probe.stream().poll().unwrap().wdm.unwrap();
                assert!((muted * 256..muted * 256 + 16)
                    .contains(&(stats.runs[0].first.unwrap() as usize)));
            }
        }
        probe.request_rate(44100);
        let live = mixer.live.as_mut().unwrap();

        live.recover = true;
        assert!(live.can_recover());
    });
    live::tick(window, 71);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert_eq!(live.stream().rate(), 44100.);
        assert!(live.recover);
        assert!(live.wdm);
        let mut first = [0i16; 256];
        first[0] = 32767;
        assert_eq!(live.mock().wdm_block(Some(first)).unwrap()[32], 1.);
        assert!(live.mock().request_buffer_change());
        live.recover = true;
    });
    live::tick(window, 71);
    app(|mixer| {
        let live = mixer.live.as_mut().unwrap();
        assert!(live.recover);
        assert_eq!(live.stream().frames(), 512);
        assert_eq!(live.stream().rate(), 44100.);
        assert_eq!(live.pulse(32)[32], 1.);
        live.recover = false;
        assert!(live.mock().request_reset());
    });
    live::tick(window, 71);
    app(|mixer| {
        assert!(mixer.live.is_none() && mixer.levels.is_some());
        assert!(mixer.note.contains("сброс"));
        mixer.probe = None;
        let mut live = live::Live::simulated(mixer.profile.clone());
        live.recover = true;
        live.mock().request_rate(0);
        mixer.live = Some(live);
    });
    live::tick(window, 71);
    app(|mixer| {
        assert!(mixer.live.is_none() && !mixer.switching && mixer.levels.is_some());
        assert!(mixer.note.contains("частота"));
    });
}
