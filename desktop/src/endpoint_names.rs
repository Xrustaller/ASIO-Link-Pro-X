//! Read Windows endpoint aliases without opening a stream. Render and capture
//! share Wave numbers, but Windows stores their user labels independently.
use super::*;
use std::thread::JoinHandle;
use windows::Win32::System::Registry::*;

pub const TIMER: usize = 76;
const DESCRIPTION: PCWSTR = w!("{a45c254e-df1c-4efd-8020-67d146a850e0},2");
const ADAPTER: PCWSTR = w!("{b3f8fa53-0004-438e-9003-51a46e139bfc},6");
const KS_PATH: PCWSTR = w!("{233164c8-1b2c-4c7d-bc68-b671687a2567},1");

use asio_link_host::warm::wave_index;

unsafe fn string(key: HKEY, path: &HSTRING, id: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    RegGetValueW(
        key,
        path,
        id,
        RRF_RT_REG_SZ,
        None,
        Some(buf.as_mut_ptr().cast()),
        Some(&mut size),
    )
    .ok()
    .ok()?;
    let value = String::from_utf16_lossy(&buf[..buf.iter().position(|&x| x == 0)?]);
    (!value.trim().is_empty()).then_some(value)
}

type Names = [Option<String>; 16];
fn scan(group: u32) -> Names {
    let mut names = Names::default();
    let direction = if group == 2 { "Render" } else { "Capture" };
    let path = HSTRING::from(format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\{direction}"
    ));
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &path, None, KEY_READ, &mut key).is_err() {
            return names;
        }
        let mut active = [false; 16];
        for i in 0.. {
            let mut id = [0u16; 256];
            let mut len = id.len() as u32;
            if RegEnumKeyExW(
                key,
                i,
                Some(PWSTR(id.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
            .is_err()
            {
                break;
            }
            let mut state = 0u32;
            let mut bytes = 4;
            if RegGetValueW(
                key,
                PCWSTR(id.as_ptr()),
                w!("DeviceState"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut state).cast()),
                Some(&mut bytes),
            )
            .is_err()
                || state & 3 == 0
            {
                continue;
            }
            let props = HSTRING::from(format!(
                r"{}\Properties",
                String::from_utf16_lossy(&id[..len as usize])
            ));
            if !string(key, &props, ADAPTER)
                .is_some_and(|s| s.eq_ignore_ascii_case("ASIOVADPRO Driver"))
            {
                continue;
            }
            let Some(slot) = string(key, &props, KS_PATH).and_then(|s| wave_index(&s)) else {
                continue;
            };
            if !active[slot] {
                if let Some(name) = string(key, &props, DESCRIPTION) {
                    names[slot] = Some(name);
                    active[slot] = state == 1;
                }
            }
        }
        let _ = RegCloseKey(key);
    }
    names
}

#[derive(Default)]
pub struct Hover {
    pub pin: Option<Pin>,
    names: [Names; 2],
    pending: Option<(u32, JoinHandle<Names>)>,
}
impl Hover {
    pub fn label(&self, width: u8) -> Option<String> {
        let Pin(g, i) = self.pin?;
        let first = i / width * width + 1;
        let name = self.names[(g - 2) as usize][(i / width) as usize].as_ref()?;
        Some(format!("{name}   ·   {first}–{}", first + width - 1))
    }
    pub unsafe fn select(&mut self, win: HWND, pin: Option<Pin>) {
        if self.pin == pin {
            return;
        }
        self.pin = pin;
        if pin.is_none() {
            self.pending = None;
            let _ = KillTimer(Some(win), TIMER);
        } else {
            let _ = SetTimer(Some(win), TIMER, 180, None);
        }
    }
    fn update_names(&mut self, group: u32, names: Names, width: u8) -> bool {
        let current = &mut self.names[(group - 2) as usize];
        let changed = self.pin.is_some_and(|Pin(g, i)| {
            let slot = usize::from(i / width);
            group == g && current[slot] != names[slot]
        });
        *current = names;
        changed
    }

    pub unsafe fn tick(&mut self, win: HWND, width: u8) -> bool {
        let Some(Pin(group, _)) = self.pin else {
            return false;
        };
        if let Some((g, job)) = self.pending.take() {
            if !job.is_finished() {
                self.pending = Some((g, job));
                let _ = SetTimer(Some(win), TIMER, 50, None);
                return false;
            }
            let changed = job
                .join()
                .is_ok_and(|names| self.update_names(g, names, width));
            if g == group {
                let _ = SetTimer(Some(win), TIMER, 1200, None);
                return changed;
            }
        }
        if let Ok(job) = std::thread::Builder::new()
            .name("WDM labels".into())
            .spawn(move || scan(group))
        {
            self.pending = Some((group, job));
            let _ = SetTimer(Some(win), TIMER, 50, None);
        }
        false
    }
}
#[test]
fn redraw_only_when_hovered_alias_changes() {
    let mut h = Hover::default();
    h.pin = Some(Pin(2, 29));
    for (width, slot) in [(2, 14), (8, 3)] {
        let mut names = Names::default();
        names[slot] = Some("First".into());
        assert!(h.update_names(2, names.clone(), width));
        assert!(!h.update_names(2, names.clone(), width));
        names[0] = Some("Other".into());
        assert!(!h.update_names(2, names.clone(), width));
        names[slot] = Some("Renamed".into());
        assert!(!h.update_names(3, names.clone(), width));
        assert!(h.update_names(2, names, width));
        assert!(h.label(width).unwrap().starts_with("Renamed"));
        assert!(h.update_names(2, Names::default(), width));
        assert!(h.label(width).is_none());
    }
}
#[test]
fn labels_by_interface_not_name() {
    assert_eq!(wave_index(r"root#media\Wave15"), Some(14));
    for path in ["wave0", "wave17", "SOUND++ 15", "wave1x"] {
        assert_eq!(wave_index(path), None);
    }
    let mut h = Hover::default();
    h.names[0][14] = Some("SOUND++".into());
    h.names[1][14] = Some("Микрофон".into());
    for i in [28, 29] {
        h.pin = Some(Pin(2, i));
        assert_eq!(h.label(2).unwrap(), "SOUND++   ·   29–30");
        h.pin = Some(Pin(3, i));
        assert_eq!(h.label(2).unwrap(), "Микрофон   ·   29–30");
    }
    h.names[0][3] = Some("USB".into());
    h.pin = Some(Pin(2, 31));
    assert_eq!(h.label(8).unwrap(), "USB   ·   25–32");
}
