//! Read Windows endpoint aliases without opening a stream. Render and capture
//! share Wave numbers, but Windows stores their user labels independently.
use super::*;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::mpsc::{channel, Receiver, TryRecvError},
};
use windows::Win32::System::{
    Registry::*,
    Threading::{CreateEventW, WaitForSingleObject},
};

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
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

struct Watch {
    // Drop the key to cancel the notification before the event is closed.
    _key: Key,
    event: OwnedHandle,
}

// SAFETY: RegOpenKeyExW gives us a process handle, not a thread-local key.
// The worker transfers sole ownership after registering a thread-agnostic watch.
unsafe impl Send for Watch {}

impl Watch {
    unsafe fn subscribe(key: HKEY) -> Option<OwnedHandle> {
        let event =
            OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null()).ok()?.0);
        RegNotifyChangeKeyValue(
            key,
            true,
            REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_THREAD_AGNOSTIC,
            Some(HANDLE(event.as_raw_handle())),
            true,
        )
        .ok()
        .ok()?;
        Some(event)
    }
    fn unchanged(&self) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.event.as_raw_handle()), 0) == WAIT_TIMEOUT }
    }
}

type Scan = (Names, Option<Watch>);
fn scan(group: u32) -> Scan {
    let mut names = Names::default();
    let direction = if group == 2 { "Render" } else { "Capture" };
    let path = HSTRING::from(format!(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\{direction}"
    ));
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &path, None, KEY_READ, &mut key).is_err() {
            return (names, None);
        }
        // Arm before reading so a change during enumeration remains signalled.
        let owner = Key(key);
        let event = Watch::subscribe(key);
        let mut active = [false; 16];
        for i in 0.. {
            let mut id = [0u16; 256];
            let mut len = id.len() as u32;
            let result = RegEnumKeyExW(
                key,
                i,
                Some(PWSTR(id.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if result.is_err() {
                if result != ERROR_NO_MORE_ITEMS {
                    // A partial scan must never be treated as a permanent cache.
                    return (names, None);
                }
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
        (names, event.map(|event| Watch { _key: owner, event }))
    }
}

#[derive(Default)]
pub struct Hover {
    pub pin: Option<Pin>,
    names: [Names; 2],
    watches: [Option<Watch>; 2],
    pending: Option<(u32, Receiver<Scan>)>,
}
impl Hover {
    pub fn label(&self, width: u8) -> Option<String> {
        let Pin(g, i) = self.pin?;
        let channel = WdmChannel::new(i, width);
        let name = self.names[(g - 2) as usize][usize::from(channel.slot)].as_ref()?;
        Some(format!("{name}   ·   {}   ({:02})", channel.label(), i + 1))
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
            let slot = usize::from(WdmChannel::new(i, width).slot);
            group == g && current[slot] != names[slot]
        });
        *current = names;
        changed
    }

    pub unsafe fn tick(&mut self, win: HWND, width: u8) -> bool {
        let Some(Pin(group, _)) = self.pin else {
            return false;
        };
        if let Some((g, rx)) = self.pending.take() {
            let changed = match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.pending = Some((g, rx));
                    let _ = SetTimer(Some(win), TIMER, 50, None);
                    return false;
                }
                Err(TryRecvError::Disconnected) => false,
                Ok((names, watch)) => {
                    self.watches[(g - 2) as usize] = watch;
                    self.update_names(g, names, width)
                }
            };
            if g == group {
                let _ = SetTimer(Some(win), TIMER, 1200, None);
                return changed;
            }
        }
        let watch = &mut self.watches[(group - 2) as usize];
        if watch.as_ref().is_some_and(Watch::unchanged) {
            let _ = SetTimer(Some(win), TIMER, 1200, None);
            return false;
        }
        *watch = None;
        let (tx, rx) = channel();
        if std::thread::Builder::new()
            .name("WDM labels".into())
            .spawn(move || {
                let _ = tx.send(scan(group));
            })
            .is_ok()
        {
            self.pending = Some((group, rx));
            let _ = SetTimer(Some(win), TIMER, 50, None);
        } else {
            let _ = SetTimer(Some(win), TIMER, 1200, None);
        }
        false
    }
}
#[test]
#[ignore = "Run alone on Windows with a stable MMDevices registry (read-only)"]
fn windows_alias_watch() {
    use std::time::{Duration, Instant};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount, SetEvent};

    fn handles() -> u32 {
        let mut count = 0;
        unsafe {
            GetProcessHandleCount(GetCurrentProcess(), &mut count).unwrap();
        }
        count
    }

    unsafe fn wait_for_scan(h: &mut Hover, win: HWND) {
        assert!(h.pending.is_some());
        let start = Instant::now();
        while h.pending.is_some() {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(5));
            h.tick(win, 2);
        }
    }

    // Both keys are opened for reading only. Count kernel handles before any
    // worker starts to avoid counting its transient thread resources.
    for group in [2, 3] {
        assert!(scan(group).1.is_some());
    }
    let before = handles();
    let start = Instant::now();
    for _ in 0..20 {
        drop(scan(2));
    }
    let scans = start.elapsed();
    assert_eq!(before, handles());
    unsafe {
        STATE.with(|s| *s.borrow_mut() = Some(App::new()));
        let win = create_window().unwrap();
        assert!(!IsWindowVisible(win).as_bool());
        let mut h = Hover::default();
        h.select(win, Some(Pin(2, 0)));
        h.tick(win, 2);
        wait_for_scan(&mut h, win);
        std::thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        for _ in 0..20 {
            assert!(!h.tick(win, 2));
            assert!(h.pending.is_none());
        }
        eprintln!(
            "20 alias scans {scans:?}, cached ticks {:?}, handles {before}",
            start.elapsed()
        );
        // Simulate Windows signalling the subscription without writing any keys.
        SetEvent(HANDLE(h.watches[0].as_ref().unwrap().event.as_raw_handle())).unwrap();
        h.tick(win, 2);
        wait_for_scan(&mut h, win);
        assert!(h.watches[0].as_ref().unwrap().unchanged());

        // A missing subscription causes a fresh scan on the next timer.
        h.watches[0] = None;
        h.tick(win, 2);
        wait_for_scan(&mut h, win);
        h.select(win, Some(Pin(3, 0)));
        h.tick(win, 2);
        wait_for_scan(&mut h, win);
        assert!(h.watches.iter().all(Option::is_some));
        h.select(win, None);
        drop(h);
        DestroyWindow(win).unwrap();
        drop(STATE.with(|s| s.borrow_mut().take()));
    }
}

#[test]
fn redraw_only_when_hovered_alias_changes() {
    let mut h = Hover {
        pin: Some(Pin(2, 29)),
        ..Default::default()
    };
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
        let suffix = format!(
            "15 · {} {}   ({})",
            asio_link_host::tr!(WDM_CHANNEL),
            i - 27,
            i + 1
        );
        assert_eq!(h.label(2).unwrap(), format!("SOUND++   ·   {suffix}"));
        h.pin = Some(Pin(3, i));
        assert_eq!(h.label(2).unwrap(), format!("Микрофон   ·   {suffix}"));
    }
    h.names[0][3] = Some("USB".into());
    h.pin = Some(Pin(2, 31));
    assert_eq!(
        h.label(8).unwrap(),
        format!(
            "USB   ·   04 · {} 8   (32)",
            asio_link_host::tr!(WDM_CHANNEL)
        )
    );
}
