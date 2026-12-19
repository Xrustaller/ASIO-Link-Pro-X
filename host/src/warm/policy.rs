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
        Err(crate::local_format!(
            "Политика звука Windows · 0x{hr:08X}",
            "Windows audio policy · 0x{hr:08X}"
        ))
    } else {
        Ok(())
    }
}
fn first(name: &str) -> bool {
    let s = name.to_ascii_lowercase();
    s.contains("asiovadpro")
        && (s.split(|c: char| !c.is_ascii_digit()).any(|n| n == "01")
            || s.split(|c: char| !c.is_ascii_alphanumeric())
                .any(|n| n == "wave1" || n == "mix1"))
}
// Never guess a default from a user-editable label or change just one side.
fn default_pair<'a>(render: &'a [Endpoint], capture: &'a [Endpoint]) -> Option<[&'a str; 2]> {
    fn unique(devices: &[Endpoint]) -> Option<&str> {
        let mut matches = devices.iter().filter(|d| d.slot == Some(0));
        let id = matches.next()?.id.as_str();
        matches.next().is_none().then_some(id)
    }
    Some([unique(render)?, unique(capture)?])
}
fn update(b: &mut [u8], rate: u32, bits: u16) -> Result<(), String> {
    let channels = u16::from_le_bytes([b[2], b[3]]);
    let tag = u16::from_le_bytes([b[0], b[1]]);
    if !(1..=32).contains(&channels)
        || !matches!(bits, 16 | 24 | 32)
        || !(1..=655350).contains(&rate)
        || !(tag == 1 || (tag == 0xfffe && b.len() == 40 && b[24..28] == 1u32.to_le_bytes()))
    {
        return Err(crate::tr!(
            "ASIOVADPRO · ожидался формат PCM",
            "ASIOVADPRO · PCM expected"
        )
        .into());
    }
    let stride = channels * (bits / 8);
    b[4..8].copy_from_slice(&rate.to_le_bytes());
    b[8..12].copy_from_slice(&(rate * stride as u32).to_le_bytes());
    b[12..14].copy_from_slice(&stride.to_le_bytes());
    b[14..16].copy_from_slice(&bits.to_le_bytes());
    if b.len() == 40 {
        b[18..20].copy_from_slice(&bits.to_le_bytes())
    }
    Ok(())
}
pub struct PolicySession {
    policy: IUnknown,
    previous: Vec<(EDataFlow, HSTRING, HSTRING)>,
    changed: Vec<(HSTRING, Vec<u8>)>,
}
unsafe fn default_id(flow: EDataFlow) -> Result<HSTRING, String> {
    let en: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
    let id = en
        .GetDefaultAudioEndpoint(flow, eConsole)
        .and_then(|d| d.GetId())
        .map_err(|e| e.to_string())?;
    let s = id.to_string();
    CoTaskMemFree(Some(id.0.cast()));
    s.map(HSTRING::from).map_err(|e| e.to_string())
}
impl PolicySession {
    unsafe fn set_default(&self, id: &HSTRING) -> Result<(), String> {
        check(call!(self.policy.as_raw(),12,i32,*const u16=>id.as_ptr(),i32=>0))
    }
    unsafe fn format(&self, id: &HSTRING, b: &[u8]) -> Result<(), String> {
        check(
            call!(self.policy.as_raw(),5,i32,*const u16=>id.as_ptr(),*const u8=>b.as_ptr(),*const u8=>b.as_ptr()),
        )
    }
    /// # Safety
    /// Call on the COM UI thread, after the user opts into system changes.
    pub unsafe fn apply(
        rate: u32,
        bits: u16,
        format: bool,
        default: bool,
    ) -> Result<Option<Self>, String> {
        if !format && !default {
            return Ok(None);
        }
        let render = enumerate(eRender).map_err(|e| e.to_string())?;
        let capture = enumerate(eCapture).map_err(|e| e.to_string())?;
        let defaults = default_pair(&render, &capture).filter(|_| default);
        if defaults.is_none() && (!format || (render.is_empty() && capture.is_empty())) {
            return Ok(None);
        }
        let mut raw = null_mut();
        check(create_policy(
            &GUID::from_u128(0x294935ce_f637_4e7c_a41b_ab255460b862),
            null_mut(),
            23,
            &GUID::from_u128(0x568b9108_44bf_40b4_9006_86afe5b5a620),
            &mut raw,
        ))?;
        if raw.is_null() {
            return Err(crate::tr!("Нет IPolicyConfig", "IPolicyConfig unavailable").into());
        }
        let mut s = Self {
            policy: IUnknown::from_raw(raw),
            previous: vec![],
            changed: vec![],
        };
        if format {
            for device in render.iter().chain(&capture) {
                let id = HSTRING::from(&device.id);
                let mut ptr: *mut u8 = null_mut();
                check(
                    call!(s.policy.as_raw(),4,i32,*const u16=>id.as_ptr(),i32=>0,*mut *mut u8=>&mut ptr),
                )?;
                if ptr.is_null() {
                    return Err(crate::tr!("Нет формата WDM", "WDM format unavailable").into());
                }
                let n = 18 + ptr.add(16).cast::<u16>().read_unaligned() as usize;
                let original = std::slice::from_raw_parts(ptr, n).to_vec();
                CoTaskMemFree(Some(ptr.cast()));
                let mut next = original.clone();
                update(&mut next, rate, bits)?;
                if next != original {
                    s.format(&id, &next)?;
                    s.changed.push((id, original))
                }
            }
        }
        if let Some(ids) = defaults {
            for (flow, id) in [eRender, eCapture].into_iter().zip(ids) {
                let id = HSTRING::from(id);
                let old = default_id(flow)?;
                if old != id {
                    s.set_default(&id)?;
                    s.previous.push((flow, id, old))
                }
            }
        }
        Ok(Some(s))
    }
    pub fn commit(&mut self) {
        self.changed.clear()
    }
}
impl Drop for PolicySession {
    fn drop(&mut self) {
        unsafe {
            for (flow, id, old) in &self.previous {
                if default_id(*flow).is_ok_and(|v| v == *id) {
                    let _ = self.set_default(old);
                }
            }
            for (id, b) in self.changed.iter().rev() {
                let _ = self.format(id, b);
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
    (0..rate)
        .flat_map(|i| {
            [(8369. * (std::f64::consts::TAU * 880. * i as f64 / rate as f64).sin()) as i16; 2]
        })
        .collect()
}
impl WaveTone {
    pub fn play(rate: u32) -> Result<Self, String> {
        if !(8000..=384000).contains(&rate) {
            return Err(crate::tr!("Частота WDM вне диапазона", "WDM rate out of range").into());
        }
        unsafe {
            let mut caps = WAVEOUTCAPSW::default();
            let id = (0..waveOutGetNumDevs())
                .find(|&i| {
                    if waveOutGetDevCapsW(i as usize, &mut caps, size_of::<WAVEOUTCAPSW>() as u32)
                        != 0
                    {
                        return false;
                    }
                    let name = caps.szPname;
                    first(&String::from_utf16_lossy(&name))
                })
                .ok_or(crate::tr!(
                    "Не найден выход ASIOVADPRO Speakers 01",
                    "ASIOVADPRO Speakers 01 output not found"
                ))?;
            let fmt = WAVEFORMATEX {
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
                dwFlags: 12,
                dwLoops: 1_000_000_000,
                ..Default::default()
            });
            let mut handle = HWAVEOUT::default();
            let rc = waveOutOpen(
                Some(&mut handle),
                id,
                &fmt,
                None,
                None,
                MIDI_WAVE_OPEN_TYPE(0),
            );
            if rc != 0 {
                return Err(format!("waveOutOpen · {rc}"));
            }
            let mut s = Self {
                handle,
                header,
                _pcm: pcm,
                prepared: false,
            };
            let len = size_of::<WAVEHDR>() as u32;
            if waveOutPrepareHeader(handle, &mut *s.header, len) != 0 {
                return Err("waveOutPrepareHeader".into());
            }
            s.prepared = true;
            if waveOutWrite(handle, &mut *s.header, len) != 0 {
                return Err("waveOutWrite".into());
            }
            Ok(s)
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
    fn format_and_wave() {
        let mut b = [0u8; 40];
        b[0..4].copy_from_slice(&[254, 255, 2, 0]);
        b[24] = 1;
        update(&mut b, 48000, 24).unwrap();
        assert_eq!(&b[12..16], &[6, 0, 24, 0]);
        assert_eq!(b[18], 24);
        assert!(first("ASIOVADPRO Speakers 01"));
        assert!(!first("ASIOVADPRO Speakers 10"));
        let d = samples(48000);
        assert_eq!(d.len(), 96000);
        assert_eq!(d.chunks_exact(2).filter(|p| p[0] != p[1]).count(), 0);
        assert_eq!(d.windows(2).filter(|v| v[0] <= 0 && v[1] > 0).count(), 880);
    }
}
