//! OAS network racks. TCP framing recovered from
//! 180021a70, 180024e40, 180025480 and 1800255f0.
use super::*;
use std::io::{Read, Write};
use std::net::{SocketAddrV4, TcpListener, TcpStream};
use std::sync::Mutex;
const MAGIC: u32 = 0xcdef0abc;
pub(super) fn bad() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::tr!(INCOMPATIBLE_NETWORK_FORMAT),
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
        // The resampling filter can overshoot even for full-scale input.
        c.encode_device(lane, &mut b[start..]).map_err(|_| bad())?;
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
        let lane_bytes = f * c.stride;
        let payload = mask.count_ones() as usize * lane_bytes;
        if mask >> n != 0 || word(&h, 4) as usize != 4 + payload {
            return Err(bad());
        }
        // One bounded payload per packet. read_exact handles partial TCP reads.
        self.bytes.resize(payload, 0);
        s.read_exact(&mut self.bytes)?;
        let mut bytes = self.bytes.as_slice();
        self.samples.resize(16 * f, 0.);
        // Plane boundaries move with f. Overwrite every lane, including absent ones.
        for (i, lane) in self.samples.chunks_exact_mut(f).enumerate() {
            if mask & (1 << i) == 0 {
                lane.fill(0.);
            } else {
                let (data, rest) = bytes.split_at(lane_bytes);
                bytes = rest;
                c.decode(data, lane, 256, false, None).map_err(|_| bad())?;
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
struct InputFormat<'a> {
    rate: u32,
    frames: usize,
    clock: &'a AtomicU64,
    sync: bool,
}

// The TCP worker owns the slot. Until another packet arrives, only the newest
// reset matters, even when the listener is still waiting for its first client.
pub(super) struct Rebuffer {
    next: Mutex<Option<(Sender, usize)>>,
    lost: Arc<AtomicU64>,
}
impl Rebuffer {
    fn new(tx: &Sender) -> Arc<Self> {
        Arc::new(Self {
            next: Mutex::new(None),
            lost: tx.lost.clone(),
        })
    }
    fn replace(&self, mut tx: Sender, advance: usize) {
        tx.lost = self.lost.clone();
        let retired = self.next.lock().unwrap().replace((tx, advance));
        drop(retired);
    }
    fn take(&self) -> Option<(Sender, usize)> {
        self.next.lock().unwrap().take()
    }
}

fn accept(
    listener: TcpListener,
    mut tx: Sender,
    replacements: Arc<Rebuffer>,
    mut advance: usize,
    stop: &Stop,
    state: &AtomicU8,
    format: InputFormat<'_>,
) -> io::Result<()> {
    let InputFormat {
        rate,
        frames: f,
        clock,
        sync,
    } = format;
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
    let mut bank = resample::Bank::with_channels(
        wire,
        rate,
        (c.stride * 8) as u16,
        block + 10,
        true,
        sync,
        n,
    )?;
    let mut tracker = resample::SyncClock::new(rate);
    let mut data = Vec::new();
    state.store(1, Ordering::Release);
    let mut buf = vec![0.; f * 16];
    let mut reader = BlockReader::default();
    let mut cursor = 0;

    while !stop.requested() {
        let raw = reader.read(&mut stream, c, n)?;
        // Change queues at a packet boundary. Never reuse samples from a partial block.
        if let Some((next, skip)) = replacements.take() {
            advance = skip;
            tx = next;
            cursor = 0;
        }
        let block = if bank.bypass() {
            raw
        } else {
            let local = clock.load(Ordering::Relaxed);
            bank.process(raw, &mut data)?;
            if sync {
                bank.tune(tracker.observe(local, data.len() / 16))?;
            }
            &data
        };
        let frames = block.len() / 16;
        if cursor == 0 && advance == 0 && frames == f {
            tx.push(block);
            continue;
        }
        // Negative offsets advance the read cursor once, across packets if needed.
        let mut start = advance.min(frames);
        advance -= start;
        while start < frames {
            let len = (frames - start).min(f - cursor);
            for i in 0..16 {
                let p = i * f + cursor;
                let q = i * frames + start;
                buf[p..p + len].copy_from_slice(&block[q..q + len]);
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
impl Ports {
    fn network_mut(&mut self, second: bool) -> io::Result<&mut Self> {
        if second {
            self.secondary.as_deref_mut().ok_or_else(bad)
        } else {
            Ok(self)
        }
    }
}

impl Standalone {
    pub fn reset_network_input(&self, second: bool, ms: f64) -> io::Result<()> {
        let f = self.frames() as usize;
        let (delay, advance) = offset(self.rate(), f, ms)?;
        // Allocate on the control thread, before taking the graph lock.
        let (tx, rx) = pool(f * 16, 8 + delay);
        let mut input = Some(rx);
        let (change, first) = self.port(|p| {
            let p = p.network_mut(second)?;
            let change = p
                .rebuffer
                .as_ref()
                .ok_or_else(bad)?
                .upgrade()
                .ok_or_else(|| io::Error::other(crate::tr!(RECEIVER_BUSY)))?;
            p.delay = delay;
            p.wait = 0;
            std::mem::swap(&mut p.input, &mut input);
            Ok::<_, io::Error>((change, p.first.take()))
        })?;
        // The control thread serializes resets. Publish and retire queues
        // outside GRAPH so the audio callback never waits on the worker.
        change.replace(tx, advance);
        drop((input, first));
        Ok(())
    }

    pub fn listen(&self, second: bool, addr: SocketAddrV4, ms: f64, sync: bool) -> io::Result<Job> {
        if second && self.port(|p| p.secondary.is_none()) {
            return Err(bad());
        }
        let f = self.frames() as usize;
        let rate = self.rate() as u32;
        let (delay, advance) = offset(self.rate(), f, ms)?;
        let listener = TcpListener::bind(addr)?;
        let (tx, rx) = pool(f * 16, 8 + delay);
        let replacements = Rebuffer::new(&tx);
        let change = Arc::downgrade(&replacements);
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
                InputFormat {
                    rate,
                    frames: f,
                    clock: &ticks,
                    sync,
                },
            )
        })?;
        self.port(|p| {
            let p = p.network_mut(second)?;
            p.rebuffer = Some(change);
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
            let p = p.network_mut(second)?;
            p.output = Some(tx);
            Ok::<(), io::Error>(())
        })?;
        Ok(job)
    }
}
#[cfg(test)]
mod tests;
