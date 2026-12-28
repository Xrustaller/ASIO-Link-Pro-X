//! One WASAPI client per worker. No device activation during discovery.
use super::Access;
use crate::warm;
mod exclusive;
use asio_link_core::pcm::Format;
use std::{
    os::windows::io::AsRawHandle,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows::{
    core::{Error, Interface, Result as WinResult, GUID, HSTRING},
    Win32::{
        Devices::FunctionDiscovery::{PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName},
        Foundation::{
            ERROR_TIMEOUT, E_FAIL, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Media::Audio::*,
        System::{
            Com::{StructuredStorage::PropVariantClear, *},
            Threading::WaitForSingleObject,
            Variant::VT_BLOB,
        },
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub channels: usize,
    pub rate: u32,
}

pub(super) trait Stream {
    fn opened(&mut self, rate: u32, channels: usize, latency_ms: u32) -> Result<(), String>;
    fn discontinuity(&mut self) -> Result<(), String>;
    fn capture(&mut self, data: &[f32]) -> Result<(), String>;
    /// On success every sample must be written, including silence on underrun.
    fn render(&mut self, data: &mut [f32]) -> Result<(), String>;
}

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn apartment() -> WinResult<Option<Apartment>> {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr == RPC_E_CHANGED_MODE {
        // The calling UI already owns a different apartment.
        return Ok(None);
    }
    hr.ok()?;
    Ok(Some(Apartment))
}

fn flow(input: bool) -> EDataFlow {
    if input {
        eCapture
    } else {
        eRender
    }
}

unsafe fn external_device(device: &IMMDevice) -> WinResult<IPropertyStore> {
    let store = device.OpenPropertyStore(STGM_READ)?;
    // The endpoint's user-editable name may no longer mention ASIOVADPRO.
    let adapter = warm::property(&store, &warm::ADAPTER).unwrap_or_default();
    if warm::is_vad_adapter(adapter.trim())
        || (adapter.is_empty()
            && warm::property(&store, &PKEY_Device_DeviceDesc)?
                .to_ascii_uppercase()
                .contains("ASIOVADPRO"))
    {
        return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
    }
    Ok(store)
}

// Use the read-only engine format hint even if microphone access is denied.
// The worker will always negotiate the actual mix format again.
unsafe fn hint(store: &IPropertyStore) -> Option<(usize, u32)> {
    let mut value = store.GetValue(&PKEY_AudioEngine_DeviceFormat).ok()?;
    let data = &value.Anonymous.Anonymous;
    let result = (data.vt == VT_BLOB)
        .then(|| data.Anonymous.blob)
        .and_then(|blob| {
            if blob.pBlobData.is_null() || (blob.cbSize as usize) < size_of::<WAVEFORMATEX>() {
                return None;
            }
            let format = blob.pBlobData.cast::<WAVEFORMATEX>().read_unaligned();
            (format.nChannels > 0 && format.nSamplesPerSec > 0)
                .then_some((usize::from(format.nChannels).min(2), format.nSamplesPerSec))
        });
    let _ = PropVariantClear(&mut value);
    result
}

pub fn list(input: bool) -> Result<Vec<Endpoint>, String> {
    unsafe { enumerate(input) }.map_err(|e| e.to_string())
}

unsafe fn enumerate(input: bool) -> WinResult<Vec<Endpoint>> {
    let _com = apartment()?;
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let devices = enumerator.EnumAudioEndpoints(flow(input), DEVICE_STATE_ACTIVE)?;
    let mut endpoints = Vec::new();
    for i in 0..devices.GetCount()? {
        let Ok(device) = devices.Item(i) else {
            continue;
        };
        let Ok(store) = external_device(&device) else {
            continue;
        };
        let Ok(id) = warm::device_id(&device) else {
            continue;
        };
        let name = warm::property(&store, &PKEY_Device_FriendlyName)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        let (channels, rate) = hint(&store).unwrap_or((2, 0));
        endpoints.push(Endpoint {
            id,
            name,
            channels,
            rate,
        });
    }
    Ok(endpoints)
}

struct Mix(*mut WAVEFORMATEX);

impl Drop for Mix {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}

#[derive(Clone, Copy)]
struct Layout {
    rate: u32,
    channels: usize,
    stride: usize,
    format: Format,
    valid: u16,
}

// Extensible PCM places valid bits at the high end of each word.
fn decode_pcm<const N: usize>(word: [u8; N]) -> f32 {
    let mut bytes = [0; 4];
    bytes[4 - N..].copy_from_slice(&word);
    // A left-aligned signed word always has the same full scale (2^31).
    const FULL_SCALE: f32 = 2_147_483_648.;
    i32::from_le_bytes(bytes) as f32 / FULL_SCALE
}

fn encode_pcm<const N: usize>(sample: f32, valid: u16) -> [u8; N] {
    let scale = 1i64 << (valid - 1);
    let value = (f64::from(sample) * scale as f64).round() as i64;
    let value = (value.clamp(-scale, scale - 1) as i32) << (32 - valid);
    let mut word = [0; N];
    word.copy_from_slice(&value.to_le_bytes()[4 - N..]);
    word
}

// The WAVEFORMATEXTENSIBLE tail is a WORD for valid bits, a DWORD
// for the channel mask and the 16-byte subformat GUID.
const EXTENSIBLE_TAG: u16 = 0xfffe;
const EXTENSION_BYTES: u16 = 22;
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

impl Layout {
    // The allocation returned by GetMixFormat includes cbSize extension bytes.
    unsafe fn parse(raw: *const WAVEFORMATEX) -> Option<Self> {
        let wave = *raw.as_ref()?;
        let bits = wave.wBitsPerSample;
        let (kind, valid) = match wave.wFormatTag {
            1 => (PCM, bits),
            3 => (FLOAT, bits),
            EXTENSIBLE_TAG if wave.cbSize >= EXTENSION_BYTES => {
                let extended = *raw.cast::<WAVEFORMATEXTENSIBLE>();
                (extended.SubFormat, extended.Samples.wValidBitsPerSample)
            }
            _ => return None,
        };
        let valid = if valid == 0 { bits } else { valid };
        let format = match bits {
            16 if kind == PCM => Format::I16,
            24 if kind == PCM => Format::I24,
            32 if kind == PCM => Format::I32,
            32 if kind == FLOAT && valid == bits => Format::F32,
            64 if kind == FLOAT && valid == bits => Format::F64,
            _ => return None,
        };
        let count = usize::from(wave.nChannels);
        let stride = usize::from(wave.nBlockAlign);
        if !(1..=64).contains(&count)
            || wave.nSamplesPerSec == 0
            || stride != count * format.width()
            || valid > bits
        {
            return None;
        }
        Some(Self {
            rate: wave.nSamplesPerSec,
            channels: count.min(2),
            stride,
            format,
            valid,
        })
    }

    fn decode(self, src: &[u8], dst: &mut [f32]) {
        match self.format {
            Format::F32 => self.decode_words(src, dst, f32::from_le_bytes),
            Format::F64 => self.decode_words(src, dst, |w| f64::from_le_bytes(w) as f32),
            Format::I16 => self.decode_words(src, dst, decode_pcm::<2>),
            Format::I24 => self.decode_words(src, dst, decode_pcm::<3>),
            Format::I32 => self.decode_words(src, dst, decode_pcm::<4>),
        }
    }

    // Choose the codec once per packet. Mono and stereo are contiguous,
    // so only wider endpoints need a separate step for each frame.
    fn decode_words<const N: usize>(
        self,
        src: &[u8],
        dst: &mut [f32],
        read: impl Fn([u8; N]) -> f32,
    ) {
        let decode = |bytes: &[u8], samples: &mut [f32]| {
            for (&word, sample) in bytes.as_chunks::<N>().0.iter().zip(samples) {
                let decoded = read(word);
                *sample = if decoded.is_finite() { decoded } else { 0. };
            }
        };
        if self.stride == self.channels * N {
            return decode(src, dst);
        }
        for (frame, samples) in src
            .chunks_exact(self.stride)
            .zip(dst.chunks_exact_mut(self.channels))
        {
            decode(frame, samples);
        }
    }

    fn encode(self, src: &[f32], dst: &mut [u8]) {
        match self.format {
            Format::F32 => self.encode_words(src, dst, f32::to_le_bytes),
            Format::F64 => self.encode_words(src, dst, |x| f64::from(x).to_le_bytes()),
            Format::I16 => self.encode_words(src, dst, |x| encode_pcm::<2>(x, self.valid)),
            Format::I24 => self.encode_words(src, dst, |x| encode_pcm::<3>(x, self.valid)),
            Format::I32 => self.encode_words(src, dst, |x| encode_pcm::<4>(x, self.valid)),
        }
    }

    fn encode_words<const N: usize>(
        self,
        src: &[f32],
        dst: &mut [u8],
        write: impl Fn(f32) -> [u8; N],
    ) {
        let encode = |samples: &[f32], bytes: &mut [u8]| {
            for (word, &sample) in bytes.as_chunks_mut::<N>().0.iter_mut().zip(samples) {
                let clamped = if sample.is_finite() {
                    sample.clamp(-1., 1.)
                } else {
                    0.
                };
                *word = write(clamped);
            }
        };
        if self.stride == self.channels * N {
            return encode(src, dst);
        }
        for (frame, samples) in dst
            .chunks_exact_mut(self.stride)
            .zip(src.chunks_exact(self.channels))
        {
            frame[N * self.channels..].fill(0);
            encode(samples, frame);
        }
    }
}

const SILENT: u32 = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;

enum Service {
    Capture(IAudioCaptureClient),
    Render(IAudioRenderClient),
}

struct Running<'a>(&'a IAudioClient);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}

struct Packets {
    layout: Layout,
    capacity: u32,
    samples: Vec<f32>,
    captured: bool,
}

fn stream_error(message: String) -> Error {
    Error::new(E_FAIL, message)
}

impl Packets {
    unsafe fn capture(
        &mut self,
        source: &IAudioCaptureClient,
        stream: &mut impl Stream,
        stop: &AtomicBool,
    ) -> WinResult<bool> {
        let mut progress = false;
        while !stop.load(Ordering::Acquire) && source.GetNextPacketSize()? > 0 {
            let mut raw = std::ptr::null_mut();
            let (mut packet_frames, mut flags) = (0, 0);
            source.GetBuffer(&mut raw, &mut packet_frames, &mut flags, None, None)?;
            if packet_frames == 0 {
                break; // AUDCLNT_S_BUFFER_EMPTY
            }
            if packet_frames > self.capacity || (raw.is_null() && flags & SILENT == 0) {
                let _ = source.ReleaseBuffer(packet_frames);
                return Err(AUDCLNT_E_BUFFER_ERROR.into());
            }
            let data = &mut self.samples[..packet_frames as usize * self.layout.channels];
            if flags & SILENT != 0 {
                data.fill(0.);
            } else {
                let bytes =
                    std::slice::from_raw_parts(raw, packet_frames as usize * self.layout.stride);
                self.layout.decode(bytes, data);
            }
            source.ReleaseBuffer(packet_frames)?;
            // Some drivers mark the very first packet as discontinuous.
            if self.captured && flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                stream.discontinuity().map_err(stream_error)?;
            }
            self.captured = true;
            stream.capture(data).map_err(stream_error)?;
            progress = true;
        }
        Ok(progress)
    }

    unsafe fn render(
        &mut self,
        sink: &IAudioRenderClient,
        padding: u32,
        stream: &mut impl Stream,
        stop: &AtomicBool,
    ) -> WinResult<bool> {
        let available_frames = self
            .capacity
            .checked_sub(padding)
            .ok_or(AUDCLNT_E_BUFFER_ERROR)?;
        if available_frames == 0 {
            return Ok(false);
        }
        let data = &mut self.samples[..available_frames as usize * self.layout.channels];
        stream.render(data).map_err(stream_error)?;
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let raw = sink.GetBuffer(available_frames)?;
        if raw.is_null() {
            let _ = sink.ReleaseBuffer(available_frames, SILENT);
            return Err(AUDCLNT_E_BUFFER_ERROR.into());
        }
        let bytes =
            std::slice::from_raw_parts_mut(raw, available_frames as usize * self.layout.stride);
        self.layout.encode(data, bytes);
        sink.ReleaseBuffer(available_frames, 0)?;
        Ok(true)
    }
}

pub(super) fn run(
    id: &str,
    access: Access,
    stop: &AtomicBool,
    stream: &mut impl Stream,
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    if id.is_empty() || id.contains('\0') {
        return Err(Error::from(AUDCLNT_E_DEVICE_INVALIDATED).to_string());
    }
    unsafe { session(id, access, stop, stream) }.map_err(|e| e.to_string())
}

unsafe fn session(
    id: &str,
    access: Access,
    stop: &AtomicBool,
    stream: &mut impl Stream,
) -> WinResult<()> {
    let input = access == Access::Capture;
    let _com = apartment()?;
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDevice(&HSTRING::from(id))?;
    if device.GetState()? != DEVICE_STATE_ACTIVE
        || device.cast::<IMMEndpoint>()?.GetDataFlow()? != flow(input)
        || warm::device_id(&device)? != id
    {
        return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
    }
    external_device(&device)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }

    // Keep the event alive until after all WASAPI interfaces are released.
    let event = warm::event(false)?;
    let handle = HANDLE(event.as_raw_handle());
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let mix = Mix(client.GetMixFormat()?);
    let (client, layout) = if access == Access::Exclusive {
        let hint = mix.0.as_ref().ok_or(AUDCLNT_E_UNSUPPORTED_FORMAT)?;
        exclusive::open(&device, client, hint, stop)?
    } else {
        let layout = Layout::parse(mix.0).ok_or(AUDCLNT_E_UNSUPPORTED_FORMAT)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
            0,
            0,
            mix.0,
            None,
        )?;
        (client, layout)
    };
    drop(mix);
    client.SetEventHandle(handle)?;
    let capacity = client.GetBufferSize()?;
    if capacity == 0 || capacity > 1_048_576 {
        return Err(AUDCLNT_E_BUFFER_SIZE_ERROR.into());
    }
    // REFERENCE_TIME counts 100 ns ticks. Round up to whole milliseconds.
    let latency_ms = match client.GetStreamLatency() {
        Ok(ticks) if ticks > 0 => (ticks as u64).div_ceil(10_000).min(u32::MAX as u64) as u32,
        _ => (capacity * 1000).div_ceil(layout.rate),
    };
    let mut packets = Packets {
        layout,
        capacity,
        samples: vec![0.; capacity as usize * layout.channels],
        captured: false,
    };
    let service = if input {
        Service::Capture(client.GetService()?)
    } else {
        let sink: IAudioRenderClient = client.GetService()?;
        sink.GetBuffer(capacity)?;
        sink.ReleaseBuffer(capacity, SILENT)?;
        Service::Render(sink)
    };
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    client.Start()?;
    let _running = Running(&client);
    stream
        .opened(layout.rate, layout.channels, latency_ms)
        .map_err(stream_error)?;

    // Format changes and device removal invalidate the WASAPI session. A
    // stalled device may just stop signalling, so also bound time without audio.
    let mut progress = Instant::now();
    while !stop.load(Ordering::Acquire) {
        // Recheck stop even when an unplugged endpoint stops signalling.
        const STOP_POLL_MS: u32 = 25;
        let result = WaitForSingleObject(handle, STOP_POLL_MS);
        if stop.load(Ordering::Acquire) {
            break;
        }
        let transferred = match result {
            WAIT_OBJECT_0 => match &service {
                Service::Capture(source) => packets.capture(source, stream, stop)?,
                Service::Render(sink) => {
                    // Exclusive event mode alternates two entire buffers.
                    let padding = render_padding(access, || client.GetCurrentPadding())?;
                    packets.render(sink, padding, stream, stop)?
                }
            },
            WAIT_TIMEOUT => false,
            _ => return Err(Error::from_thread()),
        };
        if transferred {
            progress = Instant::now();
        } else if progress.elapsed() >= Duration::from_secs(2) {
            return Err(ERROR_TIMEOUT.into());
        }
    }
    Ok(())
}

fn render_padding(access: Access, current: impl FnOnce() -> WinResult<u32>) -> WinResult<u32> {
    if access == Access::Exclusive {
        Ok(0)
    } else {
        current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(kind: u16, channels: u16, bits: u16) -> WAVEFORMATEX {
        let stride = channels * (bits / 8);
        WAVEFORMATEX {
            wFormatTag: kind,
            nChannels: channels,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: u32::from(stride) * 48_000,
            nBlockAlign: stride,
            wBitsPerSample: bits,
            cbSize: 0,
        }
    }

    #[test]
    fn packed_mono_and_stereo_match_strided_words_bit_for_bit() {
        let samples = [
            -1.5,
            1.5,
            -1.,
            1.,
            -0.,
            0.,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::from_bits(1),
            0.125,
            -0.75,
            0.5 / 32768.,
            -0.5 / 32768.,
            0.33,
            -0.22,
            0.1,
            -0.1,
        ];
        for (format, valid) in [
            (Format::F32, 32),
            (Format::F64, 64),
            (Format::I16, 16),
            (Format::I24, 20),
            (Format::I24, 24),
            (Format::I32, 24),
            (Format::I32, 32),
        ] {
            let width = format.width();
            let wide = Layout {
                format,
                valid,
                channels: 2,
                stride: 8 * width,
                rate: 48000,
            };
            let mut reference = vec![0xff; samples.len() / 2 * wide.stride];
            wide.encode(&samples, &mut reference);
            let mut expected = [0.; 18];
            wide.decode(&reference, &mut expected);

            for channels in [1, 2] {
                let packed = Layout {
                    channels,
                    stride: channels * width,
                    ..wide
                };
                // Offset the packet by one byte and leave a guard at both ends.
                let mut packet = vec![0xab; samples.len() * width + 2];
                let data = &mut packet[1..1 + samples.len() * width];
                packed.encode(&samples, data);
                for (pair, frame) in data
                    .chunks_exact(2 * width)
                    .zip(reference.chunks_exact(wide.stride))
                {
                    assert_eq!(pair, &frame[..2 * width]);
                    assert!(frame[2 * width..].iter().all(|&b| b == 0));
                }
                let mut decoded = [f32::NAN; 18];
                packed.decode(data, &mut decoded);
                assert_eq!(decoded.map(f32::to_bits), expected.map(f32::to_bits));
                assert_eq!(packet[0], 0xab);
                assert_eq!(packet.last(), Some(&0xab));
            }
        }
    }

    #[test]
    fn multichannel_only_bridges_the_first_pair_of_each_frame() {
        let layout = unsafe { Layout::parse(&wave(3, 8, 32)).unwrap() };
        assert_eq!(layout.channels, 2);
        let mut bytes = [0xff; 64];
        let samples = [0.25, 0.5, -0.75, -1.];
        layout.encode(&samples, &mut bytes);
        for frame in bytes.as_chunks_mut::<32>().0 {
            assert_eq!(frame[8..], [0; 24]);
            frame[8..12].copy_from_slice(&0.625_f32.to_le_bytes());
        }
        let mut decoded = [0.; 4];
        layout.decode(&bytes, &mut decoded);
        assert_eq!(decoded, samples);
    }

    #[test]
    fn nonfinite_capture_is_silent_and_render_limits_only_at_the_output() {
        let layout = unsafe { Layout::parse(&wave(3, 1, 32)).unwrap() };
        assert_eq!(layout.channels, 1);
        let mut bytes = [f32::NAN, f32::INFINITY, -1.5, 2.]
            .map(f32::to_le_bytes)
            .concat();
        let mut decoded = [0.; 4];
        layout.decode(&bytes, &mut decoded);
        assert_eq!(decoded, [0., 0., -1.5, 2.]);
        layout.encode(&[f32::NEG_INFINITY, f32::NAN, -1.5, 2.], &mut bytes);
        layout.decode(&bytes, &mut decoded);
        assert_eq!(decoded, [0., 0., -1., 1.]);
    }

    #[test]
    fn signed_pcm_saturates_without_wrapping_or_swapping_channels() {
        for bits in [16, 24, 32] {
            let layout = unsafe { Layout::parse(&wave(1, 2, bits)).unwrap() };
            let mut bytes = vec![0; layout.stride * 2];
            layout.encode(&[-2., 2., 0.375, -0.25], &mut bytes);
            let mut data = [0.; 4];
            layout.decode(&bytes, &mut data);
            assert_eq!(data[0], -1.);
            assert!(data[1] > 0.9999 && data[1] <= 1.);
            assert_eq!(data[2..], [0.375, -0.25]);
        }
    }

    #[test]
    fn extensible_pcm_is_left_aligned_and_invalid_layouts_are_rejected() {
        let mut extended = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                cbSize: 22,
                ..wave(0xfffe, 1, 32)
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 24,
            },
            dwChannelMask: 4,
            SubFormat: GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71),
        };
        let layout = unsafe { Layout::parse(&extended.Format).unwrap() };
        let mut bytes = [0; 4];
        layout.encode(&[1.], &mut bytes);
        assert_eq!(bytes, [0, 0xff, 0xff, 0x7f]);
        extended.Samples.wValidBitsPerSample = 33;
        assert!(unsafe { Layout::parse(&extended.Format) }.is_none());
        assert!(unsafe { Layout::parse(&wave(0xfffe, 1, 32)) }.is_none());
        assert!(unsafe { Layout::parse(&wave(3, 0, 32)) }.is_none());
        let mut invalid = wave(3, 2, 32);
        invalid.nBlockAlign = 4;
        assert!(unsafe { Layout::parse(&invalid) }.is_none());
    }

    #[test]
    fn cancellation_and_invalid_ids_do_not_enter_a_session() {
        struct NeverOpen;
        impl Stream for NeverOpen {
            fn discontinuity(&mut self) -> Result<(), String> {
                panic!()
            }

            fn opened(&mut self, _: u32, _: usize, _: u32) -> Result<(), String> {
                panic!()
            }

            fn render(&mut self, _: &mut [f32]) -> Result<(), String> {
                panic!()
            }

            fn capture(&mut self, _: &[f32]) -> Result<(), String> {
                panic!()
            }
        }
        let stop = AtomicBool::new(true);
        assert!(run("offline", Access::Capture, &stop, &mut NeverOpen).is_ok());
        assert!(run("offline", Access::Exclusive, &stop, &mut NeverOpen).is_ok());
        stop.store(false, Ordering::Release);
        assert!(run("broken\0id", Access::Shared, &stop, &mut NeverOpen).is_err());
        assert!(run("", Access::Capture, &stop, &mut NeverOpen).is_err());
    }
}
