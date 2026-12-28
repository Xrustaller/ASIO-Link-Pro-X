//! Windows policy calls from the x64 VadConfig implementation, 180059670..180059bd0.
//! Created only on explicit WDM start, outside callbacks.
use super::*;
use crate::Ptr;
use std::ptr::null_mut;
use windows::core::{IUnknown, Interface, GUID, PSTR};

#[link(name = "ole32")]
extern "system" {
    #[link_name = "CoCreateInstance"]
    fn create_policy(
        class: *const GUID,
        outer: Ptr,
        ctx: u32,
        iid: *const GUID,
        out: *mut Ptr,
    ) -> i32;
}

fn check(hr: i32) -> Result<(), String> {
    if hr < 0 {
        let error = windows::core::Error::from_hresult(windows::core::HRESULT(hr));
        Err(format!("0x{hr:08X} · {}", error.message()))
    } else {
        Ok(())
    }
}

// WinMM returns the same UTF-16 endpoint ID as IMMDevice::GetId.
// A renamed or truncated friendly name is not an endpoint identifier.
unsafe fn wave_id(index: u32) -> Option<String> {
    const INSTANCE: u32 = 2065;
    const SIZE: u32 = 2066;
    let device = Some(HWAVEOUT(index as usize as _));
    let mut bytes = 0u32;
    if waveOutMessage(device, SIZE, (&mut bytes as *mut u32) as usize, 0) != 0
        || !(2..=65536).contains(&bytes)
        || !bytes.is_multiple_of(2)
    {
        return None;
    }
    let mut id = vec![0u16; bytes as usize / 2];
    if waveOutMessage(device, INSTANCE, id.as_mut_ptr() as usize, bytes as usize) != 0 {
        return None;
    }
    String::from_utf16(&id[..id.iter().position(|v| *v == 0)?]).ok()
}

fn unique_first(devices: &[Endpoint]) -> Option<&str> {
    let mut matches = devices.iter().filter(|d| d.slot == Some(0));
    let id = matches.next()?.id.as_str();
    matches.next().is_none().then_some(id)
}

// Never guess a default from a user-editable label or change just one side.
fn default_pair<'a>(render: &'a [Endpoint], capture: &'a [Endpoint]) -> Option<[&'a str; 2]> {
    Some([unique_first(render)?, unique_first(capture)?])
}

// WAVEFORMATEX and WAVEFORMATEXTENSIBLE share the first 18 bytes.
// Change only the rate and sample width. Keep the existing channel mask
// and subformat, which Windows uses to identify the endpoint layout.
fn update(format: &mut [u8], rate: u32, bits: u16) -> Result<(), String> {
    let channels = u16::from_le_bytes([format[2], format[3]]);
    let tag = u16::from_le_bytes([format[0], format[1]]);
    if !(1..=32).contains(&channels)
        || !matches!(bits, 16 | 24 | 32)
        || !(1..=655350).contains(&rate)
        || !(tag == 1
            || (tag == 0xfffe && format.len() == 40 && format[24..28] == 1u32.to_le_bytes()))
    {
        return Err(crate::tr!(ASIOVADPRO_PCM_EXPECTED).into());
    }
    let stride = channels * (bits / 8);
    format[4..8].copy_from_slice(&rate.to_le_bytes());
    format[8..12].copy_from_slice(&(rate * stride as u32).to_le_bytes());
    format[12..14].copy_from_slice(&stride.to_le_bytes());
    format[14..16].copy_from_slice(&bits.to_le_bytes());
    if format.len() == 40 {
        format[18..20].copy_from_slice(&bits.to_le_bytes())
    }
    Ok(())
}

fn apply_formats<'a>(
    devices: impl Iterator<Item = &'a Endpoint>,
    warnings: &mut Vec<String>,
    mut apply: impl FnMut(&Endpoint) -> Result<(), String>,
) {
    for device in devices {
        if let Err(e) = apply(device) {
            let name = &device.name;
            warnings.push(local_format!(FMT_WDM_FORMAT, name = name, e = e));
        }
    }
}

// IPolicyConfig vtable slots for the interface requested in open().
const GET_DEVICE_FORMAT: usize = 4;
const SET_DEVICE_FORMAT: usize = 5;
const SET_DEFAULT_ENDPOINT: usize = 12;

pub struct PolicySession {
    policy: IUnknown,
    previous: Vec<(EDataFlow, HSTRING, HSTRING)>,
    changed: Vec<(HSTRING, Vec<u8>)>,
}

unsafe fn default_id(flow: EDataFlow) -> Result<HSTRING, String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
    let id = enumerator
        .GetDefaultAudioEndpoint(flow, eConsole)
        .and_then(|d| d.GetId())
        .map_err(|e| e.to_string())?;
    let text = id.to_string();
    CoTaskMemFree(Some(id.0.cast()));
    text.map(HSTRING::from).map_err(|e| e.to_string())
}

impl PolicySession {
    pub(super) unsafe fn open() -> Result<Self, String> {
        let mut raw = null_mut();
        check(create_policy(
            &GUID::from_u128(0x294935ce_f637_4e7c_a41b_ab255460b862),
            null_mut(),
            CLSCTX_ALL.0,
            &GUID::from_u128(0x568b9108_44bf_40b4_9006_86afe5b5a620),
            &mut raw,
        ))?;
        if raw.is_null() {
            return Err(crate::tr!(IPOLICYCONFIG_UNAVAILABLE).into());
        }
        Ok(Self {
            policy: IUnknown::from_raw(raw),
            previous: vec![],
            changed: vec![],
        })
    }

    unsafe fn set_default(&self, id: &HSTRING) -> Result<(), String> {
        check(
            call!(self.policy.as_raw(), SET_DEFAULT_ENDPOINT, i32, *const u16 => id.as_ptr(), i32 => eConsole.0),
        )
    }

    pub(super) unsafe fn format(&self, id: &HSTRING, format: &[u8]) -> Result<(), String> {
        check(call!(self.policy.as_raw(), SET_DEVICE_FORMAT, i32,
                *const u16 => id.as_ptr(), *const u8 => format.as_ptr(),
                *const u8 => format.as_ptr()))
    }

    /// # Safety
    /// Call on the COM UI thread, after the user opts into system changes.
    pub unsafe fn apply(
        rate: u32,
        bits: u16,
        format: bool,
        default: bool,
        warnings: &mut Vec<String>,
    ) -> Result<Option<Self>, String> {
        if !format && !default {
            return Ok(None);
        }
        let mut endpoints = |flow, label: &str| {
            enumerate(flow).unwrap_or_else(|e| {
                warnings.push(format!("ASIOVADPRO {label} · {e}"));
                Vec::new()
            })
        };
        let render = endpoints(eRender, "Speakers");
        let capture = endpoints(eCapture, "Mix");
        let defaults = default_pair(&render, &capture).filter(|_| default);
        if defaults.is_none() && (!format || (render.is_empty() && capture.is_empty())) {
            return Ok(None);
        }
        let mut session = Self::open()?;
        if format {
            apply_formats(render.iter().chain(&capture), warnings, |device| {
                let id = HSTRING::from(&device.id);
                let mut raw_format: *mut u8 = null_mut();
                check(call!(session.policy.as_raw(), GET_DEVICE_FORMAT, i32,
                        *const u16 => id.as_ptr(), i32 => 0, *mut *mut u8 => &mut raw_format))?;
                if raw_format.is_null() {
                    return Err(crate::tr!(WDM_FORMAT_UNAVAILABLE).into());
                }
                // cbSize is the size of the extension, excluding WAVEFORMATEX.
                let extra_bytes = raw_format.cast::<WAVEFORMATEX>().read_unaligned().cbSize;
                let format_bytes = size_of::<WAVEFORMATEX>() + usize::from(extra_bytes);
                let original = std::slice::from_raw_parts(raw_format, format_bytes).to_vec();
                CoTaskMemFree(Some(raw_format.cast()));
                let mut next = original.clone();
                update(&mut next, rate, bits)?;
                if next != original {
                    session.format(&id, &next)?;
                    session.changed.push((id, original))
                }
                Ok(())
            });
        }
        if let Some(ids) = defaults {
            let mut target = "ASIOVADPRO";
            let mut apply_pair = || -> Result<(), String> {
                let previous = [default_id(eRender)?, default_id(eCapture)?];
                for ((flow, id), old) in [eRender, eCapture].into_iter().zip(ids).zip(previous) {
                    target = if flow == eRender {
                        "Speakers 01"
                    } else {
                        "Mix 01"
                    };
                    let id = HSTRING::from(id);

                    if old != id {
                        session.set_default(&id)?;
                        session.previous.push((flow, id, old))
                    }
                }
                Ok(())
            };
            if let Err(e) = apply_pair() {
                warnings.push(local_format!(FMT_DEFAULT_DEVICE, target = target, e = e));
                session.restore_defaults();
            }
        }
        Ok(Some(session))
    }

    pub fn commit(&mut self) {
        self.changed.clear()
    }
}

impl PolicySession {
    unsafe fn restore_defaults(&mut self) {
        self.previous
            .retain(|(flow, id, old)| match default_id(*flow) {
                Ok(v) if v == *id => {
                    check(call!(self.policy.as_raw(), SET_DEFAULT_ENDPOINT, i32, *const u16 => old.as_ptr(), i32 => eConsole.0))
                        .is_err()
                }
                Ok(_) => false,
                Err(_) => true,
            });
    }
}

impl Drop for PolicySession {
    fn drop(&mut self) {
        unsafe {
            self.restore_defaults();
            for (id, original) in self.changed.iter().rev() {
                let _ = self.format(id, original);
            }
        }
    }
}

pub struct WaveTone {
    handle: HWAVEOUT,
    header: Box<WAVEHDR>,
    _pcm: Vec<i16>,
    prepared: bool,
}

fn samples(rate: u32) -> Vec<i16> {
    // One second of stereo PCM loops at a zero crossing. Keep the
    // original test level (about -12 dBFS) independent of the sample rate.
    const PEAK: f64 = 8369.;
    const TONE_HZ: f64 = 880.;
    (0..rate)
        .flat_map(|i| {
            let phase = std::f64::consts::TAU * TONE_HZ * i as f64 / rate as f64;
            [(PEAK * phase.sin()) as i16; 2]
        })
        .collect()
}

impl WaveTone {
    pub fn play(rate: u32) -> Result<Self, String> {
        if !(8000..=384000).contains(&rate) {
            return Err(crate::tr!(WDM_RATE_OUT_OF_RANGE).into());
        }
        unsafe {
            let endpoints = list().map_err(|e| e.to_string())?;
            let first = unique_first(&endpoints);
            let id = (0..waveOutGetNumDevs())
                .find(|&i| {
                    first.is_some_and(|target| {
                        wave_id(i).is_some_and(|v| v.eq_ignore_ascii_case(target))
                    })
                })
                .ok_or(crate::tr!(ASIOVADPRO_SPEAKERS_01_OUTPUT_NOT_FOUND))?;
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 2,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut pcm = samples(rate);
            let header = Box::new(WAVEHDR {
                lpData: PSTR(pcm.as_mut_ptr().cast()),
                dwBufferLength: rate * 4,
                dwFlags: 12, // WHDR_BEGINLOOP | WHDR_ENDLOOP on a single buffer
                dwLoops: 1_000_000_000,
                ..Default::default()
            });
            let mut handle = HWAVEOUT::default();
            let result = waveOutOpen(
                Some(&mut handle),
                id,
                &format,
                None,
                None,
                MIDI_WAVE_OPEN_TYPE(0),
            );
            if result != 0 {
                return Err(format!("waveOutOpen · {result}"));
            }
            let mut tone = Self {
                handle,
                header,
                _pcm: pcm,
                prepared: false,
            };
            let header_bytes = size_of::<WAVEHDR>() as u32;
            if waveOutPrepareHeader(handle, &mut *tone.header, header_bytes) != 0 {
                return Err("waveOutPrepareHeader".into());
            }
            tone.prepared = true;
            if waveOutWrite(handle, &mut *tone.header, header_bytes) != 0 {
                return Err("waveOutWrite".into());
            }
            Ok(tone)
        }
    }
}

impl Drop for WaveTone {
    fn drop(&mut self) {
        unsafe {
            let _ = waveOutReset(self.handle);
            if self.prepared {
                let _ = waveOutUnprepareHeader(
                    self.handle,
                    &mut *self.header,
                    size_of::<WAVEHDR>() as u32,
                );
            }
            let _ = waveOutClose(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_requires_both_unique_wave1_endpoints() {
        let endpoint = |path: &str, id: &str, name: &str| Endpoint {
            slot: wave_index(path),
            id: id.into(),
            name: name.into(),
        };
        let render = [
            endpoint(r"root\wave2", "r2", "Speakers 01"),
            endpoint(r"root\WAVE1", "r1", "SOUND++"),
        ];
        let capture = [
            endpoint(r"root\wave2", "c2", "ONLY_MIC 02"),
            endpoint(r"root\wave1", "c1", "MIC"),
        ];
        assert_eq!(default_pair(&render, &capture), Some(["r1", "c1"]));
        assert_eq!(default_pair(&render[..1], &capture[..1]), None);
        assert_eq!(default_pair(&render, &capture[..1]), None);
        assert_eq!(default_pair(&[], &capture), None);
        assert_eq!(
            default_pair(&[render[1].clone(), render[1].clone()], &capture),
            None
        );
        assert_eq!(
            default_pair(&render, &[endpoint("", "unknown", "Mix 01")]),
            None
        );
    }

    #[test]
    fn partial_format_failure_keeps_other_endpoints() {
        let devices = ["Speakers 01", "SOUND++ 15", "Mix 02"].map(|name| Endpoint {
            id: name.into(),
            name: name.into(),
            slot: None,
        });
        let mut warnings = Vec::new();
        let mut changed = Vec::new();
        apply_formats(devices.iter(), &mut warnings, |d| {
            if d.id == "SOUND++ 15" {
                return check(0x80070005u32 as i32);
            }
            changed.push(d.id.clone());
            Ok(())
        });
        assert_eq!(changed, ["Speakers 01", "Mix 02"]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("SOUND++ 15"));
        assert!(warnings[0].contains("0x80070005"));
        assert!(warnings[0].contains("WDM"));
    }

    #[test]
    fn format_and_wave() {
        let mut format = [0u8; 40];
        format[0..4].copy_from_slice(&[254, 255, 2, 0]);
        format[24] = 1;
        update(&mut format, 48000, 24).unwrap();
        assert_eq!(&format[12..16], &[6, 0, 24, 0]);
        assert_eq!(format[18], 24);

        let pcm = samples(48000);
        assert_eq!(pcm.len(), 96000);
        assert_eq!(
            pcm.as_chunks::<2>()
                .0
                .iter()
                .filter(|p| p[0] != p[1])
                .count(),
            0
        );
        assert_eq!(
            pcm.windows(2).filter(|v| v[0] <= 0 && v[1] > 0).count(),
            880
        );
    }
}
