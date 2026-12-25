use super::*;

#[test]
fn rate_conversion_cannot_reverse_a_full_scale_transition() {
    let mut block = [0.; 16 * 256];
    block[..128].fill(1.);
    block[128..256].fill(-1.);
    let mut filtered = vec![];
    let mut data = vec![];
    let mut reader = BlockReader::default();
    for bits in [24, 16, 32] {
        let c = codec(bits).unwrap();
        let mut bank = resample::Bank::new(48000, 44100, bits, 256, false, false).unwrap();
        let mut frames = 0;
        for seq in 0..16 {
            bank.process(&block, &mut filtered).unwrap();
            let f = filtered.len() / 16;
            if f == 0 {
                continue;
            }
            packet(&mut data, &filtered, c, f, 0, seq).unwrap();
            let audio = reader.read(&mut &data[..], c, 16).unwrap();
            for (&raw, &decoded) in filtered[..f].iter().zip(audio) {
                assert!(
                    (raw.clamp(-1., 1.) - decoded).abs() < 0.00004,
                    "PCM{bits} {raw} encoded as {decoded}"
                );
            }
            frames += f;
        }
        assert!(frames > 256);
    }
}

#[test]
fn resampled_peaks_keep_their_polarity_on_the_wire() {
    let mut samples = [0.; 16 * 5];
    samples[..5].copy_from_slice(&[1.125, -1.125, 0.25, f64::NAN, -0.5]);
    let mut packet_bytes = vec![];
    let mut reader = BlockReader::default();
    for bits in [16, 24, 32] {
        let c = codec(bits).unwrap();
        packet(&mut packet_bytes, &samples, c, 5, 0, 0).unwrap();
        let decoded = reader.read(&mut &packet_bytes[..], c, 16).unwrap();
        for (&actual, expected) in decoded.iter().zip([1., -1., 0.25, 0., -0.5]) {
            assert!(
                (actual - expected).abs() < 0.00004,
                "PCM{bits} {actual} vs {expected}"
            );
        }
        assert!(decoded[5..].iter().all(|&x| x == 0.));
    }
}

struct Fragmented<'a> {
    wire: &'a [u8],
    max: usize,
    reads: usize,
}

impl Read for Fragmented<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        let n = buf.len().min(self.max);
        self.wire.read(&mut buf[..n])
    }
}

#[test]
fn payload_reads_validate_and_reassemble_without_crossing_packets() {
    let c = codec(24).unwrap();
    let mut b = Vec::new();
    let mut reader = BlockReader::default();
    for channels in [2, 16] {
        let mut data = [0.; 16 * 17];
        data[..channels * 17].fill(-0.25);
        packet(&mut b, &data, c, 17, 0, 1).unwrap();
        b[8..12].copy_from_slice(&((channels * 17 * c.stride) as u32).to_le_bytes());
        let packets = [b.as_slice(), b.as_slice()].concat();
        for max in [usize::MAX, 1, 7] {
            let mut input = Fragmented {
                wire: &packets,
                max,
                reads: 0,
            };
            let samples = reader.read(&mut input, c, channels).unwrap();
            assert!(samples
                .iter()
                .zip(data)
                .all(|(&x, y)| (x - y).abs() < 0.00001));
            assert_eq!(input.wire, b.as_slice());
            if max == usize::MAX {
                assert_eq!(input.reads, 3);
            }
        }
        assert_eq!(
            reader
                .read(&mut &b[..b.len() - 1], c, channels)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        b[4..8].fill(0xff);
        let mut input = &b[..];
        assert!(reader.read(&mut input, c, channels).is_err());
        assert_eq!(input.len(), b.len() - 36);
    }
}

#[test]
fn both_racks_cancel_during_partial_payload() {
    let mut jobs = vec![];
    let mut clients = vec![];
    for _ in 0..2 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (reader, _) = listener.accept().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (ready, wait) = sync_channel(1);
        jobs.push(
            tcp_job(Arc::default(), move |stop, state| {
                let socket = stop.register(reader).unwrap();
                state.store(1, Ordering::Release);
                ready.send(()).unwrap();
                BlockReader::default()
                    .read(&mut socket.as_ref(), codec(24)?, 16)
                    .map(|_| ())
            })
            .unwrap(),
        );
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut data = vec![];
        packet(&mut data, &[0.5; 1024], codec(24).unwrap(), 64, 0, 0).unwrap();
        client.write_all(&data[..data.len() - 1]).unwrap();
        clients.push(client);
    }
    thread::sleep(Duration::from_millis(40));
    let start = Instant::now();
    for job in &mut jobs {
        job.finish().unwrap();
        assert!(!job.disconnected_since(start));
    }
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[test]
#[ignore = "offline NETWORK timing and read call count"]
fn measure_receive() {
    for channels in [2, 16] {
        let mut b = Vec::new();
        let c = codec(24).unwrap();
        let frames = 256;
        let mut samples = vec![0.; frames * 16];
        samples[..frames * channels].fill(0.125);
        packet(&mut b, &samples, c, frames, 0, 0).unwrap();
        b[8..12].copy_from_slice(&((channels * frames * c.stride) as u32).to_le_bytes());
        let mut reader = BlockReader::default();
        let mut wire = Fragmented {
            wire: &b,
            max: usize::MAX,
            reads: 0,
        };
        reader.read(&mut wire, c, channels).unwrap();
        for from in [48000, 44100] {
            let mut bank =
                resample::Bank::with_channels(from, 48000, 24, frames + 10, true, true, channels)
                    .unwrap();
            let mut out = vec![];
            let mut ns = [0; 9];
            for value in &mut ns {
                let before = Instant::now();
                for _ in 0..128 {
                    bank.process(std::hint::black_box(&samples), &mut out)
                        .unwrap();
                    std::hint::black_box(&out);
                }
                *value = before.elapsed().as_nanos() / 128;
            }
            ns.sort_unstable();
            println!(
                "NETWORK {channels}ch {from}->48000 sync {} ns, {} reads",
                ns[4], wire.reads
            );
        }
    }
}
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
        let replacements = Rebuffer::new(&tx);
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
fn latest_reset_before_first_packet() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, _initial) = pool(16 * 64, 8);
    let replacements = Rebuffer::new(&tx);
    let change = Arc::downgrade(&replacements);
    let mut job = tcp_job(tx.lost.clone(), move |stop, state| {
        accept(
            listener,
            tx,
            replacements,
            0,
            stop,
            state,
            InputFormat {
                rate: 48000,
                frames: 64,
                clock: &AtomicU64::default(),
                sync: false,
            },
        )
    })
    .unwrap();
    // Two resets and a delay change while the sender is still offline.
    for _ in 0..2 {
        let (next, _rx) = pool(16 * 64, 8);
        change.upgrade().unwrap().replace(next, 0);
    }
    let (next, rx) = pool(16 * 64, 8);
    change.upgrade().unwrap().replace(next, 64);

    let mut client = TcpStream::connect(addr).unwrap();
    client.write_all(&format(48000, 128, 24, 0, 0)).unwrap();
    let mut data = vec![0.; 16 * 128];
    data[127] = 0.5;
    let mut p = Vec::new();
    packet(&mut p, &data, codec(24).unwrap(), 128, 0, 1).unwrap();
    client.write_all(&p).unwrap();
    let first = rx.ready.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!((first[63] - 0.5).abs() < 0.00004);
    job.finish().unwrap();
    assert!(change.upgrade().is_none());
}

#[test]
fn local_tcp() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = pool(16 * 64, 8);
    let replacements = Rebuffer::new(&tx);
    let change = Arc::downgrade(&replacements);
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
    change.upgrade().unwrap().replace(tx2, 64);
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
