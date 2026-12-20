//! OAS network racks. TCP framing recovered from
//! 180021a70, 180024e40, 180025480 and 1800255f0.
use super::*;
use std::io::{Read, Write};
use std::net::{SocketAddrV4, TcpListener, TcpStream};
const MAGIC: u32 = 0xcdef0abc;
pub(super) fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::tr!("Несовместимый формат сети", "Incompatible network format"),
    )
}
pub fn address(s: &str) -> io::Result<SocketAddrV4> {
    s.parse()
        .or_else(|_| s.parse().map(|ip| SocketAddrV4::new(ip, 5050)))
        .map_err(|_| bad())
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn short(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(b[i..i + 2].try_into().unwrap())
}
fn codec(bits: u16) -> io::Result<Channel> {
    let format = match bits {
        16 => Format::I16,
        24 => Format::I24,
        32 => Format::I32,
        _ => return Err(bad()),
    };
    Ok(Channel {
        format,
        stride: format.width(),
    })
}
fn header(b: &mut Vec<u8>, size: u32, raw: u32, kind: u32, stamp: u64, seq: u64) {
    b.clear();
    b.reserve(32 + size as usize);
    for v in [MAGIC, size, raw, kind] {
        b.extend(v.to_le_bytes())
    }
    b.extend(stamp.to_le_bytes());
    b.extend(seq.to_le_bytes());
}
fn format(rate: u32, f: usize, bits: u16, stamp: u64, delay_ms: u32) -> Vec<u8> {
    let mut b = Vec::new();
    header(&mut b, 28, 0, 1, stamp, 0);
    let align = bits * 2;
    b.extend(1u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(rate.to_le_bytes());
    b.extend((rate * align as u32).to_le_bytes());
    b.extend(align.to_le_bytes());
    b.extend(bits.to_le_bytes());
    b.extend([0; 4]);
    b.extend((f as u32).to_le_bytes());
    b.extend(delay_ms.to_le_bytes());
    b
}
fn packet(
    b: &mut Vec<u8>,
    samples: &[f64],
    c: Channel,
    f: usize,
    stamp: u64,
    seq: u64,
) -> io::Result<()> {
    let mut mask = bridge::active(samples, f) as u32;
    if mask == 0 {
        mask = 0x8000
    }
    let bytes = f * c.stride;
    header(
        b,
        4 + mask.count_ones() * bytes as u32,
        (bytes * 16) as u32,
        0,
        stamp,
        seq,
    );
    b.extend(mask.to_le_bytes());
    for (i, lane) in samples.chunks_exact(f).enumerate() {
        if mask & (1 << i) == 0 {
            continue;
        }
        let start = b.len();
        b.resize(start + bytes, 0);
        c.encode(lane, &mut b[start..], 256, None)
            .map_err(|_| bad())?
    }
    Ok(())
}
fn read_header(s: &mut impl Read, kind: u32) -> io::Result<[u8; 32]> {
    let mut h = [0; 32];
    s.read_exact(&mut h)?;
    if word(&h, 0) != MAGIC || word(&h, 12) != kind {
        return Err(bad());
    }
    Ok(h)
}
fn read_format(s: &mut impl Read) -> io::Result<(Channel, usize, u32, usize)> {
    let h = read_header(s, 1)?;
    if word(&h, 4) != 28 {
        return Err(bad());
    }
    let mut b = [0; 28];
    s.read_exact(&mut b)?;
    let c = codec(short(&b, 14))?;
    let n = short(&b, 2) as usize;
    let rate = word(&b, 4);
    let frames = word(&b, 20) as usize;
    if !(1..=16).contains(&n)
        || short(&b, 0) != 1
        || !(1..=655350).contains(&rate)
        || !(1..=65535).contains(&frames)
        || short(&b, 12) as usize != n * c.stride
        || word(&b, 8) as u64 != rate as u64 * (n * c.stride) as u64
    {
        return Err(bad());
    }
    Ok((c, n, rate, frames))
}
#[derive(Default)]
struct BlockReader {
    samples: Vec<f64>,
    bytes: Vec<u8>,
}
impl BlockReader {
    fn read(&mut self, s: &mut impl Read, c: Channel, n: usize) -> io::Result<&[f64]> {
        let h = read_header(s, 0)?;
        let raw = word(&h, 8) as usize;
        let f = raw / (n * c.stride);
        if !(1..=65535).contains(&f) || f * n * c.stride != raw {
            return Err(bad());
        }
        let mut m = [0; 4];
        s.read_exact(&mut m)?;
        let mask = u32::from_le_bytes(m);
        if mask >> n != 0 || word(&h, 4) as usize != 4 + mask.count_ones() as usize * f * c.stride {
            return Err(bad());
        }
        self.samples.resize(16 * f, 0.);
        self.bytes.resize(f * c.stride, 0);
        // Plane boundaries move with f. Overwrite every lane, including absent ones.
        for (i, lane) in self.samples.chunks_exact_mut(f).enumerate() {
            if mask & (1 << i) == 0 {
                lane.fill(0.);
            } else {
                s.read_exact(&mut self.bytes)?;
                c.decode(&self.bytes, lane, 256, false, None)
                    .map_err(|_| bad())?;
            }
        }
        Ok(&self.samples)
    }
}
// Local shutdown interrupts socket I/O. Report a disconnect only if the
// worker failed independently of the user's stop request.
fn tcp_job(
    lost: Arc<AtomicU64>,
    work: impl FnOnce(&Stop, &AtomicU8) -> io::Result<()> + Send + 'static,
) -> io::Result<Job> {
    Job::spawn(lost, move |stop, state| {
        let result = work(stop, state);
        if stop.requested() {
            Ok(())
        } else {
            result
        }
    })
}
fn accept(
    listener: TcpListener,
    mut tx: Sender,
    replacements: Receiver<(Sender, usize)>,
    mut advance: usize,
    stop: &Stop,
    state: &AtomicU8,
    rate: u32,
    f: usize,
    clock: &AtomicU64,
    sync: bool,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let stream = loop {
        if stop.requested() {
            return Ok(());
        }
        match listener.accept() {
            Ok((s, _)) => break s,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(e) => return Err(e),
        }
    };
    let Some(socket) = stop.register(stream) else {
        return Ok(());
    };
    let mut stream = socket.as_ref();
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    let (c, n, wire, block) = read_format(&mut stream)?;
    let mut bank = resample::Bank::new(wire, rate, (c.stride * 8) as u16, block + 10, true, sync)?;
    let mut tracker = resample::SyncClock::new(rate);
    let mut data = Vec::new();
    state.store(1, Ordering::Release);
    let mut buf = vec![0.; f * 16];
    let mut reader = BlockReader::default();
    let mut cursor = 0;

    while !stop.requested() {
        let raw = reader.read(&mut stream, c, n)?;
        // Change queues at a packet boundary. Never reuse samples from a partial block.
        if let Ok((next, skip)) = replacements.try_recv() {
            advance = skip;
            tx = next;
            cursor = 0;
        }
        let local = clock.load(Ordering::Relaxed);
        bank.process(raw, &mut data)?;
        if sync {
            bank.tune(tracker.observe(local, data.len() / 16))?;
        }
        let frames = data.len() / 16;
        // Negative offsets advance the read cursor once, across packets if needed.
        let mut start = advance.min(frames);
        advance -= start;
        while start < frames {
            let len = (frames - start).min(f - cursor);
            for i in 0..16 {
                let p = i * f + cursor;
                let q = i * frames + start;
                buf[p..p + len].copy_from_slice(&data[q..q + len]);
            }
            cursor += len;
            start += len;
            if cursor == f {
                tx.push(&buf);
                cursor = 0;
            }
        }
    }
    Ok(())
}
fn offset(rate: f64, f: usize, ms: f64) -> io::Result<(usize, usize)> {
    if !(-250. ..=250.).contains(&ms) || f == 0 {
        return Err(bad());
    }
    let frames = rate * ms / 1000.;
    let delay = (frames.max(0.) / f as f64).round() as usize;
    if delay.saturating_mul(f) > 524288 || frames.abs() > 524288. {
        return Err(bad());
    }
    Ok((delay, (-frames).max(0.) as usize))
}
impl Standalone {
    pub fn reset_network_input(&self, second: bool, ms: f64) -> io::Result<()> {
        let f = self.frames() as usize;
        let (delay, advance) = offset(self.rate(), f, ms)?;
        // Allocate on the control thread, before taking the graph lock.
        let (mut tx, rx) = pool(f * 16, 8 + delay);
        let old = self.port(|p| {
            let p = if second {
                p.secondary.as_deref_mut().ok_or_else(bad)?
            } else {
                p
            };
            let (change, lost) = p.rebuffer.as_ref().ok_or_else(bad)?;
            tx.lost = lost.clone();
            change
                .try_send((tx, advance))
                .map_err(|_| io::Error::other(crate::tr!("Приёмник занят", "Receiver busy")))?;
            p.delay = delay;
            p.wait = 0;
            Ok::<_, io::Error>((p.input.replace(rx), p.first.take()))
        })?;
        drop(old);
        Ok(())
    }

    pub fn listen(&self, second: bool, addr: SocketAddrV4, ms: f64, sync: bool) -> io::Result<Job> {
        if second && self.port(|p| p.secondary.is_none()) {
            return Err(bad());
        }
        let f = self.frames() as usize;
        let rate = self.rate() as u32;
        let (delay, advance) = offset(self.rate(), f, ms)?;
        let (change, replacements) = sync_channel(1);
        let listener = TcpListener::bind(addr)?;
        let (tx, rx) = pool(f * 16, 8 + delay);
        let clock = Arc::<AtomicU64>::default();
        let ticks = clock.clone();
        let job = tcp_job(tx.lost.clone(), move |stop, state| {
            accept(
                listener,
                tx,
                replacements,
                advance,
                stop,
                state,
                rate,
                f,
                &ticks,
                sync,
            )
        })?;
        self.port(|p| {
            let p = if second {
                p.secondary.as_deref_mut().ok_or_else(bad)?
            } else {
                p
            };
            p.rebuffer = Some((change, job.lost.clone()));
            p.clock = clock;
            p.delay = delay;
            p.first = None;
            p.input = Some(rx);
            Ok::<(), io::Error>(())
        })?;
        Ok(job)
    }
    pub fn transmit(
        &self,
        second: bool,
        addr: SocketAddrV4,
        rate: u32,
        bits: u16,
    ) -> io::Result<Job> {
        if second && self.port(|p| p.secondary.is_none()) {
            return Err(bad());
        }
        let local = self.rate() as u32;
        let scaled = (self.frames() as f64 * rate as f64 / self.rate()).round() as usize;
        if !(1..=65535).contains(&scaled) || !(1..=655350).contains(&rate) {
            return Err(bad());
        }
        let c = codec(bits)?;
        let f = self.frames() as usize;
        let (tx, rx) = pool(f * 16, 8);
        let job = tcp_job(tx.lost.clone(), move |stop, state| {
            let mut bank = resample::Bank::new(local, rate, bits, f, false, false)?;
            let mut data = Vec::new();
            let mut elapsed = 0u128;
            if stop.requested() {
                return Ok(());
            }
            let s = TcpStream::connect_timeout(&addr.into(), Duration::from_millis(800))?;
            let Some(socket) = stop.register(s) else {
                return Ok(());
            };
            let mut s = socket.as_ref();
            s.set_nodelay(true)?;
            s.set_write_timeout(Some(Duration::from_millis(500)))?;
            let start = unsafe { bridge::timeGetTime() } as u64 * 1_000_000;
            s.write_all(&format(rate, scaled, bits, start, bank.delay_ms))?;
            state.store(1, Ordering::Release);
            let mut encoded = Vec::new();
            let mut seq = 1u64;
            while !stop.requested() {
                match rx.ready.recv_timeout(Duration::from_millis(25)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(_) => continue,
                    Ok(b) => {
                        if stop.requested() {
                            break;
                        }
                        let stamp = start + (elapsed * 1_000_000_000 / local as u128) as u64;
                        elapsed += f as u128;
                        bank.process(&b, &mut data)?;
                        let _ = rx.free.try_send(b);
                        if !data.is_empty() {
                            packet(&mut encoded, &data, c, data.len() / 16, stamp, seq)?;
                            s.write_all(&encoded)?;
                            seq += 1;
                        }
                    }
                }
            }
            Ok(())
        })?;
        self.port(|p| {
            let p = if second {
                p.secondary.as_deref_mut().ok_or_else(bad)?
            } else {
                p
            };
            p.output = Some(tx);
            Ok::<(), io::Error>(())
        })?;
        Ok(job)
    }
}
#[cfg(test)]
mod tests {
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
                    rate,
                    64,
                    &AtomicU64::default(),
                    false,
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
                48000,
                64,
                &AtomicU64::default(),
                false,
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
}
