use super::*;
#[test]
fn reuse_buffers_across_resampled_packet_sizes() {
    let mut encoded = Vec::new();
    let mut reader = BlockReader::default();
    let mut data = Vec::new();
    let mut sizes = std::collections::BTreeSet::new();
    for (rate, bits) in [(44100, 16), (96000, 32), (48000, 24)] {
        let c = codec(bits).unwrap();
        let mut bank = resample::Bank::new(48000, rate, bits, 256, false, false).unwrap();
        let mut capacity = None;
        let mut received = 0;
        for seq in 0..64 {
            let mut src = vec![0.; 16 * 256];
            src[..256].fill(0.25);
            bank.process(&src, &mut data).unwrap();
            if data.is_empty() {
                continue;
            }
            let f = data.len() / 16;
            sizes.insert(f);
            packet(&mut encoded, &data, c, f, 0, seq).unwrap();
            let mut wire = &encoded[..];
            let samples = reader.read(&mut wire, c, 16).unwrap();
            assert!(wire.is_empty());
            assert_eq!(samples.len(), data.len());
            assert!(samples
                .iter()
                .zip(&data)
                .all(|(a, b)| (a - b).abs() < 0.00004));
            received += 1;
            if seq >= 32 {
                let current = (
                    encoded.capacity(),
                    reader.bytes.capacity(),
                    reader.samples.capacity(),
                );
                assert_eq!(*capacity.get_or_insert(current), current);
            }
        }
        assert!(received > 32);
    }
    assert!(sizes.len() >= 3);
}

#[test]
fn variable_packets_over_tcp() {
    for (rate, bits) in [(44100, 16), (48000, 24), (96000, 32)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = pool(16 * 64, 8);
        let lost = tx.lost.clone();
        let (_change, replacements) = sync_channel(1);
        let worker = thread::spawn(move || {
            accept(
                listener,
                tx,
                replacements,
                0,
                &Stop::default(),
                &AtomicU8::new(0),
                InputFormat {
                    rate,
                    frames: 64,
                    clock: &AtomicU64::default(),
                    sync: false,
                },
            )
        });
        let mut socket = TcpStream::connect(addr).unwrap();
        socket.set_nodelay(true).unwrap();
        socket.write_all(&format(rate, 128, bits, 0, 0)).unwrap();
        let c = codec(bits).unwrap();
        let mut p = Vec::new();
        let mut seq = 1;
        for _ in 0..64 {
            // Three packets span four output blocks. Quiet channels follow loud ones.
            for (frames, active) in [(128, 16), (32, 0), (96, 1)] {
                let mut src = vec![0.; 16 * frames];
                src[..active * frames].fill(0.5);
                packet(&mut p, &src, c, frames, 0, seq).unwrap();
                socket.write_all(&p).unwrap();
                seq += 1;
            }
            for block in 0..4 {
                let data = rx.ready.recv_timeout(Duration::from_secs(2)).unwrap();
                for (i, &sample) in data.iter().enumerate() {
                    let signal = block < 2 || (i < 64 && (block == 3 || i >= 32));
                    if signal {
                        assert!((sample - 0.5).abs() < 0.00004);
                    } else {
                        assert_eq!(sample, 0.);
                    }
                }
                rx.free.send(data).unwrap();
            }
        }
        drop(socket);
        assert_eq!(
            worker.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(lost.load(Ordering::Relaxed), 0);
    }
}
#[test]
fn sparse() {
    for bits in [16, 24, 32] {
        let fmt = format(48000, 64, bits, 1000, 3);
        assert_eq!(fmt.len(), 60);
        let (c, n, rate, frames) = read_format(&mut &fmt[..]).unwrap();
        assert_eq!((rate, frames, word(&fmt, 56)), (48000, 64, 3));
        let mut b = [0.; 1024];
        b[0] = 0.5;
        b[1023] = -0.5;
        let mut p = Vec::new();
        let mut reader = BlockReader::default();
        packet(&mut p, &b, c, 64, 1000, 1).unwrap();
        assert_eq!(word(&p, 32), 0x8001);
        let d = reader.read(&mut &p[..], c, n).unwrap();
        assert!(b.iter().zip(d).all(|(a, b)| (a - b).abs() < 0.00004));
        p[4..8].fill(255);
        assert!(reader.read(&mut &p[..], c, n).is_err());
        assert!(reader.read(&mut &p[..20], c, n).is_err());
    }
}
#[test]
fn stop_before_registration_and_during_silent_read() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let cancelled = Stop::default();
    cancelled.request();
    let client = TcpStream::connect(addr).unwrap();
    assert!(cancelled.register(listener.accept().unwrap().0).is_none());
    drop(client);

    let _silent = TcpStream::connect(addr).unwrap();
    let (reader, _) = listener.accept().unwrap();
    reader
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (ready, wait) = sync_channel(1);
    let mut job = tcp_job(Arc::default(), move |stop, state| {
        let socket = stop.register(reader).unwrap();
        state.store(1, Ordering::Release);
        ready.send(()).unwrap();
        read_format(&mut socket.as_ref()).map(|_| ())
    })
    .unwrap();
    wait.recv_timeout(Duration::from_secs(2)).unwrap();
    thread::sleep(Duration::from_millis(40));
    let before = Instant::now();
    job.finish().unwrap();
    assert!(before.elapsed() < Duration::from_millis(250));
    assert!(!job.disconnected_since(before));
}
#[test]
fn local_tcp() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = pool(16 * 64, 8);
    let (change, replacements) = sync_channel(1);
    let w = thread::spawn(move || {
        accept(
            l,
            tx,
            replacements,
            0,
            &Stop::default(),
            &AtomicU8::new(0),
            InputFormat {
                rate: 48000,
                frames: 64,
                clock: &AtomicU64::default(),
                sync: false,
            },
        )
    });
    let mut socket = TcpStream::connect(addr).unwrap();
    socket.write_all(&format(48000, 128, 24, 0, 0)).unwrap();
    let mut b = vec![0.; 128 * 16];
    b[127] = 1.;
    let mut p = Vec::new();
    packet(&mut p, &b, codec(24).unwrap(), 128, 0, 1).unwrap();
    socket.write_all(&p).unwrap();

    assert!(rx
        .ready
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .iter()
        .all(|v| *v == 0.));
    assert!(rx.ready.recv_timeout(Duration::from_secs(2)).unwrap()[63] > 0.99);
    let (tx2, rx2) = pool(16 * 64, 8);
    change.send((tx2, 64)).unwrap();
    packet(&mut p, &b, codec(24).unwrap(), 128, 0, 2).unwrap();
    socket.write_all(&p).unwrap();
    drop(socket);
    // Advancing by 64 samples moves the impulse into the first block.
    assert!(rx2.ready.recv_timeout(Duration::from_secs(2)).unwrap()[63] > 0.99);
    assert!(rx.ready.try_recv().is_err());
    assert_eq!(offset(48000., 240, 25.).unwrap(), (5, 0));
    assert_eq!(offset(48000., 240, -25.).unwrap(), (0, 1200));
    assert!(offset(48000., 240, -251.).is_err());
    assert!(offset(48000., 240, f64::NAN).is_err());
    assert!(w.join().unwrap().is_err());
}
