//! OAS network racks. TCP framing recovered from
//! 180021a70, 180024e40, 180025480 and 1800255f0.
use super::*;
use std::io::{Read, Write};
use std::net::{SocketAddrV4, TcpListener, TcpStream};
use std::sync::Mutex;

const MAGIC: u32 = 0xcdef0abc;
const DEFAULT_PORT: u16 = 5050;
const SOCKET_TIMEOUT: Duration = Duration::from_millis(500);
const QUEUE_BLOCKS: usize = 8;
const MAX_OFFSET_FRAMES: usize = 524_288;

// Little-endian header: magic, payload size, decoded size and type (u32),
// followed by a timestamp in nanoseconds and packet sequence (u64).
const HEADER_BYTES: usize = 32;
const PAYLOAD_SIZE_OFFSET: usize = 4;
const DECODED_SIZE_OFFSET: usize = 8;
const PACKET_TYPE_OFFSET: usize = 12;
const FORMAT_BYTES: usize = 28;
const FORMAT_PACKET: u32 = 1;
const AUDIO_PACKET: u32 = 0;
const MASK_BYTES: usize = size_of::<u32>();
const WAVE_FORMAT_PCM: u16 = 1;

pub(super) fn invalid_format() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        crate::tr!(INCOMPATIBLE_NETWORK_FORMAT),
    )
}

pub fn address(address: &str) -> io::Result<SocketAddrV4> {
    address
        .parse()
        .or_else(|_| {
            address
                .parse()
                .map(|ip| SocketAddrV4::new(ip, DEFAULT_PORT))
        })
        .map_err(|_| invalid_format())
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn pcm_codec(bits: u16) -> io::Result<Channel> {
    let format = match bits {
        16 => Format::I16,
        24 => Format::I24,
        32 => Format::I32,
        _ => return Err(invalid_format()),
    };
    Ok(Channel {
        format,
        stride: format.width(),
    })
}

fn write_header(
    buffer: &mut Vec<u8>,
    payload_bytes: u32,
    decoded_bytes: u32,
    kind: u32,
    timestamp_ns: u64,
    sequence: u64,
) {
    buffer.clear();
    buffer.reserve(HEADER_BYTES + payload_bytes as usize);
    for value in [MAGIC, payload_bytes, decoded_bytes, kind] {
        buffer.extend(value.to_le_bytes())
    }
    buffer.extend(timestamp_ns.to_le_bytes());
    buffer.extend(sequence.to_le_bytes());
}

fn format_packet(rate: u32, frames: usize, bits: u16, timestamp_ns: u64, delay_ms: u32) -> Vec<u8> {
    let mut buffer = Vec::new();
    write_header(
        &mut buffer,
        FORMAT_BYTES as u32,
        0,
        FORMAT_PACKET,
        timestamp_ns,
        0,
    );
    // The first 16 bytes are WAVEFORMAT PCM. Four reserved bytes precede
    // the nominal packet length in frames and the filter delay in ms.
    let block_align = bits * (NETWORK_CHANNELS as u16 / 8);
    buffer.extend(WAVE_FORMAT_PCM.to_le_bytes());
    buffer.extend((NETWORK_CHANNELS as u16).to_le_bytes());
    buffer.extend(rate.to_le_bytes());
    buffer.extend((rate * block_align as u32).to_le_bytes());
    buffer.extend(block_align.to_le_bytes());
    buffer.extend(bits.to_le_bytes());
    buffer.extend([0; 4]);
    buffer.extend((frames as u32).to_le_bytes());
    buffer.extend(delay_ms.to_le_bytes());
    buffer
}

fn encode_audio_packet(
    buffer: &mut Vec<u8>,
    samples: &[f64],
    codec: Channel,
    frames: usize,
    timestamp_ns: u64,
    sequence: u64,
) -> io::Result<()> {
    let mut mask = bridge::active(samples, frames) as u32;
    if mask == 0 {
        // Silence still carries the final zero-filled plane on the wire.
        mask = 1 << (NETWORK_CHANNELS - 1)
    }
    let lane_bytes = frames * codec.stride;
    write_header(
        buffer,
        MASK_BYTES as u32 + mask.count_ones() * lane_bytes as u32,
        (lane_bytes * NETWORK_CHANNELS) as u32,
        AUDIO_PACKET,
        timestamp_ns,
        sequence,
    );
    buffer.extend(mask.to_le_bytes());
    for (channel, lane) in samples.chunks_exact(frames).enumerate() {
        if mask & (1 << channel) == 0 {
            continue;
        }
        let start = buffer.len();
        buffer.resize(start + lane_bytes, 0);
        // The resampling filter can overshoot even for full-scale input.
        codec
            .encode_device(lane, &mut buffer[start..])
            .map_err(|_| invalid_format())?;
    }
    Ok(())
}

fn read_header(reader: &mut impl Read, kind: u32) -> io::Result<[u8; HEADER_BYTES]> {
    let mut header = [0; HEADER_BYTES];
    reader.read_exact(&mut header)?;
    if read_u32_le(&header, 0) != MAGIC || read_u32_le(&header, PACKET_TYPE_OFFSET) != kind {
        return Err(invalid_format());
    }
    Ok(header)
}

fn read_format(reader: &mut impl Read) -> io::Result<(Channel, usize, u32, usize)> {
    let header = read_header(reader, FORMAT_PACKET)?;
    if read_u32_le(&header, PAYLOAD_SIZE_OFFSET) != FORMAT_BYTES as u32 {
        return Err(invalid_format());
    }
    let mut format = [0; FORMAT_BYTES];
    reader.read_exact(&mut format)?;
    // The first 16 bytes use the standard PCM format layout (offsets in bytes).
    let format_tag = read_u16_le(&format, 0);
    let channels = read_u16_le(&format, 2) as usize;
    let rate = read_u32_le(&format, 4);
    let bytes_per_second = read_u32_le(&format, 8);
    let block_align = read_u16_le(&format, 12) as usize;
    let codec = pcm_codec(read_u16_le(&format, 14))?;
    // Skip four reserved bytes before the NETWORK block length.
    let frames = read_u32_le(&format, 20) as usize;
    if !(1..=NETWORK_CHANNELS).contains(&channels)
        || format_tag != WAVE_FORMAT_PCM
        || !(1..=MAX_RATE_HZ).contains(&rate)
        || !(1..=MAX_BLOCK_FRAMES).contains(&frames)
        || block_align != channels * codec.stride
        || bytes_per_second as u64 != rate as u64 * (channels * codec.stride) as u64
    {
        return Err(invalid_format());
    }
    Ok((codec, channels, rate, frames))
}

#[derive(Default)]
struct BlockReader {
    samples: Vec<f64>,
    bytes: Vec<u8>,
}

impl BlockReader {
    fn read(
        &mut self,
        reader: &mut impl Read,
        codec: Channel,
        channels: usize,
    ) -> io::Result<&[f64]> {
        let header = read_header(reader, AUDIO_PACKET)?;
        let decoded_bytes = read_u32_le(&header, DECODED_SIZE_OFFSET) as usize;
        let frames = decoded_bytes / (channels * codec.stride);
        if !(1..=MAX_BLOCK_FRAMES).contains(&frames)
            || frames * channels * codec.stride != decoded_bytes
        {
            return Err(invalid_format());
        }
        let mut mask_bytes = [0; MASK_BYTES];
        reader.read_exact(&mut mask_bytes)?;
        let mask = u32::from_le_bytes(mask_bytes);
        let lane_bytes = frames * codec.stride;
        let payload = mask.count_ones() as usize * lane_bytes;
        if mask >> channels != 0
            || read_u32_le(&header, PAYLOAD_SIZE_OFFSET) as usize != MASK_BYTES + payload
        {
            return Err(invalid_format());
        }
        // One bounded payload per packet. read_exact handles partial TCP reads.
        self.bytes.resize(payload, 0);
        reader.read_exact(&mut self.bytes)?;
        let mut bytes = self.bytes.as_slice();
        self.samples.resize(NETWORK_CHANNELS * frames, 0.);
        // Plane boundaries move with the packet length. Overwrite every lane, including absent ones.
        for (channel, lane) in self.samples.chunks_exact_mut(frames).enumerate() {
            if mask & (1 << channel) == 0 {
                lane.fill(0.);
            } else {
                let (data, rest) = bytes.split_at(lane_bytes);
                bytes = rest;
                codec
                    .decode(data, lane, UNITY_GAIN, false, None)
                    .map_err(|_| invalid_format())?;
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
    mut skip_frames: usize,
    stop: &Stop,
    state: &AtomicU8,
    format: InputFormat<'_>,
) -> io::Result<()> {
    let InputFormat {
        rate,
        frames: asio_frames,
        clock,
        sync,
    } = format;
    listener.set_nonblocking(true)?;
    let stream = loop {
        if stop.requested() {
            return Ok(());
        }
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(error) => return Err(error),
        }
    };
    let Some(socket) = stop.register(stream) else {
        return Ok(());
    };
    let mut stream = socket.as_ref();
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    let (codec, channels, wire_rate, nominal_frames) = read_format(&mut stream)?;
    let mut bank = resample::Bank::with_channels(
        wire_rate,
        rate,
        (codec.stride * 8) as u16,
        nominal_frames + 10, // Leave room for variable packet lengths after rate conversion.
        true,
        sync,
        channels,
    )?;
    let mut tracker = resample::SyncClock::new(rate);
    let mut resampled = Vec::new();
    state.store(JOB_ACTIVE, Ordering::Release);
    let mut pending_block = vec![0.; asio_frames * NETWORK_CHANNELS];
    let mut reader = BlockReader::default();
    let mut cursor = 0;

    while !stop.requested() {
        let raw = reader.read(&mut stream, codec, channels)?;
        // Change queues at a packet boundary. Never reuse samples from a partial block.
        if let Some((next, skip)) = replacements.take() {
            skip_frames = skip;
            tx = next;
            cursor = 0;
        }
        let packet = if bank.bypass() {
            raw
        } else {
            let local = clock.load(Ordering::Relaxed);
            bank.process(raw, &mut resampled)?;
            if sync {
                bank.tune(tracker.observe(local, resampled.len() / NETWORK_CHANNELS))?;
            }
            &resampled
        };
        let frames = packet.len() / NETWORK_CHANNELS;
        if cursor == 0 && skip_frames == 0 && frames == asio_frames {
            tx.push(packet);
            continue;
        }
        // Negative offsets advance the read cursor once, across packets if needed.
        let mut start = skip_frames.min(frames);
        skip_frames -= start;
        while start < frames {
            let copy_frames = (frames - start).min(asio_frames - cursor);
            for channel in 0..NETWORK_CHANNELS {
                let destination = channel * asio_frames + cursor;
                let source = channel * frames + start;
                pending_block[destination..destination + copy_frames]
                    .copy_from_slice(&packet[source..source + copy_frames]);
            }
            cursor += copy_frames;
            start += copy_frames;
            if cursor == asio_frames {
                tx.push(&pending_block);
                cursor = 0;
            }
        }
    }
    Ok(())
}

// Positive offsets buffer whole blocks. Negative offsets discard individual frames once.
fn queue_offset(rate: f64, block_frames: usize, offset_ms: f64) -> io::Result<(usize, usize)> {
    if !(-250. ..=250.).contains(&offset_ms) || block_frames == 0 {
        return Err(invalid_format());
    }
    let frames = rate * offset_ms / 1000.;
    let delay = (frames.max(0.) / block_frames as f64).round() as usize;
    if delay.saturating_mul(block_frames) > MAX_OFFSET_FRAMES
        || frames.abs() > MAX_OFFSET_FRAMES as f64
    {
        return Err(invalid_format());
    }
    Ok((delay, (-frames).max(0.) as usize))
}

impl Ports {
    fn network_mut(&mut self, second: bool) -> io::Result<&mut Self> {
        if second {
            self.secondary.as_deref_mut().ok_or_else(invalid_format)
        } else {
            Ok(self)
        }
    }
}

impl Standalone {
    pub fn reset_network_input(&self, second: bool, offset_ms: f64) -> io::Result<()> {
        let frames = self.frames() as usize;
        let (delay_blocks, skip_frames) = queue_offset(self.rate(), frames, offset_ms)?;
        // Allocate on the control thread, before taking the graph lock.
        let (tx, rx) = pool(frames * NETWORK_CHANNELS, QUEUE_BLOCKS + delay_blocks);
        let mut input = Some(rx);
        let (change, old_block) = self.port(|ports| {
            let ports = ports.network_mut(second)?;
            let change = ports
                .rebuffer
                .as_ref()
                .ok_or_else(invalid_format)?
                .upgrade()
                .ok_or_else(|| io::Error::other(crate::tr!(RECEIVER_BUSY)))?;
            ports.delay_blocks = delay_blocks;
            ports.remaining_delay = 0;
            std::mem::swap(&mut ports.input, &mut input);
            Ok::<_, io::Error>((change, ports.pending_input.take()))
        })?;
        // The control thread serializes resets. Publish and retire queues
        // outside GRAPH so the audio callback never waits on the worker.
        change.replace(tx, skip_frames);
        drop((input, old_block));
        Ok(())
    }

    pub fn listen(
        &self,
        second: bool,
        addr: SocketAddrV4,
        offset_ms: f64,
        sync: bool,
    ) -> io::Result<Job> {
        if second && self.port(|ports| ports.secondary.is_none()) {
            return Err(invalid_format());
        }
        let frames = self.frames() as usize;
        let rate = self.rate() as u32;
        let (delay_blocks, skip_frames) = queue_offset(self.rate(), frames, offset_ms)?;
        let listener = TcpListener::bind(addr)?;
        let (tx, rx) = pool(frames * NETWORK_CHANNELS, QUEUE_BLOCKS + delay_blocks);
        let replacements = Rebuffer::new(&tx);
        let change = Arc::downgrade(&replacements);
        let clock = Arc::<AtomicU64>::default();
        let ticks = clock.clone();
        let job = tcp_job(tx.lost.clone(), move |stop, state| {
            accept(
                listener,
                tx,
                replacements,
                skip_frames,
                stop,
                state,
                InputFormat {
                    rate,
                    frames,
                    clock: &ticks,
                    sync,
                },
            )
        })?;
        self.port(|ports| {
            let ports = ports.network_mut(second)?;
            ports.rebuffer = Some(change);
            ports.clock = clock;
            ports.delay_blocks = delay_blocks;
            ports.pending_input = None;
            ports.input = Some(rx);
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
        if second && self.port(|ports| ports.secondary.is_none()) {
            return Err(invalid_format());
        }
        let asio_rate = self.rate() as u32;
        let wire_frames = (self.frames() as f64 * rate as f64 / self.rate()).round() as usize;
        if !(1..=MAX_BLOCK_FRAMES).contains(&wire_frames) || !(1..=MAX_RATE_HZ).contains(&rate) {
            return Err(invalid_format());
        }
        let codec = pcm_codec(bits)?;
        let frames = self.frames() as usize;
        let (tx, rx) = pool(frames * NETWORK_CHANNELS, QUEUE_BLOCKS);
        let job = tcp_job(tx.lost.clone(), move |stop, state| {
            let mut bank = resample::Bank::new(asio_rate, rate, bits, frames, false, false)?;
            let mut resampled = Vec::new();
            let mut elapsed_frames = 0u128;
            if stop.requested() {
                return Ok(());
            }
            let stream = TcpStream::connect_timeout(&addr.into(), Duration::from_millis(800))?;
            let Some(socket) = stop.register(stream) else {
                return Ok(());
            };
            let mut stream = socket.as_ref();
            stream.set_nodelay(true)?;
            stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
            // Use the millisecond clock only for the origin. Count samples thereafter.
            let start_ns = unsafe { bridge::timeGetTime() } as u64 * 1_000_000;
            stream.write_all(&format_packet(
                rate,
                wire_frames,
                bits,
                start_ns,
                bank.delay_ms,
            ))?;
            state.store(JOB_ACTIVE, Ordering::Release);
            let mut encoded = Vec::new();
            let mut sequence = 1u64;
            while !stop.requested() {
                match rx.ready.recv_timeout(Duration::from_millis(25)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(_) => continue,
                    Ok(block) => {
                        if stop.requested() {
                            break;
                        }
                        let timestamp_ns =
                            start_ns + (elapsed_frames * 1_000_000_000 / asio_rate as u128) as u64;
                        elapsed_frames += frames as u128;
                        bank.process(&block, &mut resampled)?;
                        let _ = rx.free.try_send(block);
                        if !resampled.is_empty() {
                            encode_audio_packet(
                                &mut encoded,
                                &resampled,
                                codec,
                                resampled.len() / NETWORK_CHANNELS,
                                timestamp_ns,
                                sequence,
                            )?;
                            stream.write_all(&encoded)?;
                            sequence += 1;
                        }
                    }
                }
            }
            Ok(())
        })?;
        self.port(|ports| {
            let ports = ports.network_mut(second)?;
            ports.output = Some(tx);
            Ok::<(), io::Error>(())
        })?;
        Ok(job)
    }
}

#[cfg(test)]
mod tests;
