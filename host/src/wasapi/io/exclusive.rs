//! Strict exclusive render. Never fall back to a shared session on any error.
use super::*;
use windows::{
    core::HRESULT,
    Win32::Foundation::{E_INVALIDARG, S_FALSE, S_OK},
};

const TICKS_PER_SECOND: i64 = 10_000_000;

pub(super) unsafe fn open(
    device: &IMMDevice,
    client: IAudioClient,
    hint: &WAVEFORMATEX,
    stop: &AtomicBool,
) -> WinResult<(IAudioClient, Layout)> {
    let wave = negotiate(hint, |fmt| {
        if stop.load(Ordering::Acquire) {
            return AUDCLNT_E_DEVICE_INVALIDATED;
        }
        client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, fmt, None)
    })?;
    let layout = Layout::parse(&wave.Format).ok_or(AUDCLNT_E_UNSUPPORTED_FORMAT)?;
    let (mut default, mut minimum) = (0, 0);
    client.GetDevicePeriod(Some(&mut default), Some(&mut minimum))?;
    // Request at least 10 ms and respect a longer hardware period.
    const MIN_PERIOD_TICKS: i64 = TICKS_PER_SECOND / 100;
    let period = default.max(minimum).max(MIN_PERIOD_TICKS);
    let client = initialize(
        client,
        period,
        layout.rate,
        |client, ticks| {
            if stop.load(Ordering::Acquire) {
                return Err(AUDCLNT_E_DEVICE_INVALIDATED.into());
            }
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                ticks,
                ticks,
                &wave.Format,
                None,
            )
        },
        |client| client.GetBufferSize(),
        || device.Activate(CLSCTX_ALL, None),
    )?;
    Ok((client, layout))
}

// Some drivers round to a packet boundary. Windows requires a new client
// after a failed Initialize. Retry only that specific error and only once.
fn initialize<C>(
    client: C,
    period: i64,
    rate: u32,
    mut start: impl FnMut(&C, i64) -> WinResult<()>,
    frames: impl FnOnce(&C) -> WinResult<u32>,
    activate: impl FnOnce() -> WinResult<C>,
) -> WinResult<C> {
    match start(&client, period) {
        Ok(()) => return Ok(client),
        Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {}
        Err(e) => return Err(e),
    }
    let aligned = frames(&client)?;
    if aligned == 0 {
        return Err(AUDCLNT_E_BUFFER_SIZE_ERROR.into());
    }
    let rate = i64::from(rate);
    let ticks = (i64::from(aligned) * TICKS_PER_SECOND + rate / 2) / rate;
    drop(client);
    let client = activate()?;
    start(&client, ticks)?;
    Ok(client)
}

// The shared mix is often float even when a device accepts only integer PCM.
// Keep the configured rate whenever possible. A stereo endpoint must never
// silently become mono, and no channels beyond the first pair are requested.
fn negotiate(
    hint: &WAVEFORMATEX,
    mut probe: impl FnMut(&WAVEFORMATEX) -> HRESULT,
) -> WinResult<WAVEFORMATEXTENSIBLE> {
    let channels = hint.nChannels.min(2);
    if channels == 0 {
        return Err(AUDCLNT_E_UNSUPPORTED_FORMAT.into());
    }
    let rates = [
        hint.nSamplesPerSec,
        48_000,
        44_100,
        96_000,
        88_200,
        192_000,
        32_000,
    ];
    for (i, &rate) in rates.iter().enumerate() {
        if !(8_000..=655_350).contains(&rate) || rates[..i].contains(&rate) {
            continue;
        }
        for (kind, bits, valid) in [
            (FLOAT, 32, 32),
            (PCM, 32, 32),
            (PCM, 32, 24),
            (PCM, 24, 24),
            (PCM, 16, 16),
        ] {
            let stride = channels * (bits / 8);
            let mut wave = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: EXTENSIBLE_TAG,
                    nChannels: channels,
                    nSamplesPerSec: rate,
                    nAvgBytesPerSec: rate * u32::from(stride),
                    nBlockAlign: stride,
                    wBitsPerSample: bits,
                    cbSize: EXTENSION_BYTES,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 {
                    wValidBitsPerSample: valid,
                },
                // Front left + right for stereo, front center for mono.
                dwChannelMask: if channels == 2 { 0b011 } else { 0b100 },
                SubFormat: kind,
            };
            // Some USB drivers only accept the legacy mono/stereo structure.
            for legacy in [false, true] {
                if legacy {
                    if bits != valid {
                        continue;
                    }
                    wave.Format.wFormatTag = if kind == PCM { 1 } else { 3 };
                    wave.Format.cbSize = 0;
                }
                match probe(&wave.Format) {
                    S_OK => return Ok(wave),
                    AUDCLNT_E_UNSUPPORTED_FORMAT | S_FALSE | E_INVALIDARG => {}
                    other => other.ok()?,
                }
            }
        }
    }
    Err(AUDCLNT_E_UNSUPPORTED_FORMAT.into())
}

#[cfg(test)]
mod tests;
