//! Read Windows endpoint aliases without opening a stream. Render and capture
//! share Wave numbers, but Windows stores their user labels independently.
use super::*;
use asio_link_host::wasapi::{Config, Endpoint};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::mpsc::{channel, Receiver, TryRecvError},
    thread::{Builder, JoinHandle},
};
use windows::Win32::System::{
    Registry::*,
    Threading::{CreateEventW, WaitForSingleObject},
};

pub const TIMER: usize = 76;
pub const WINDOWS_TIMER: usize = 80;
const DESCRIPTION: PCWSTR = w!("{a45c254e-df1c-4efd-8020-67d146a850e0},2");
const ADAPTER: PCWSTR = w!("{b3f8fa53-0004-438e-9003-51a46e139bfc},6");
const KS_PATH: PCWSTR = w!("{233164c8-1b2c-4c7d-bc68-b671687a2567},1");

use asio_link_host::warm::wave_index;

unsafe fn registry_string(key: HKEY, path: &HSTRING, id: PCWSTR) -> Option<String> {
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

#[derive(Clone, PartialEq, Eq)]
struct Alias {
    name: String,
    disabled: bool,
}

impl Alias {
    fn new(name: String, state: u32) -> Self {
        // MMDevices also stores a user-disabled endpoint as 0x10000001,
        // retaining the active bit of the underlying device.
        const DISABLED: u32 = 0x1000_0000 | 2;
        Self {
            name,
            disabled: state & DISABLED != 0,
        }
    }
}

type Names = [Option<Alias>; 16];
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
type WindowsScan = (Vec<Endpoint>, Option<Watch>);
// Poll a running worker promptly, then check registry watches less often while idle.
const WDM_POLL_MS: u32 = 50;
const WDM_IDLE_MS: u32 = 1_200;
const WINDOWS_POLL_MS: u32 = 50;
const WINDOWS_IDLE_MS: u32 = 1_500;
const WINDOWS_INITIAL_SCAN_MS: u32 = 150;

// Keep names transient. A rename or temporarily unavailable endpoint must
// neither mark the profile dirty nor change a slot's routing identity.
#[derive(Default)]
pub(crate) struct WindowsNames {
    active: bool,
    watch: Option<Watch>,
    ports: Vec<Endpoint>,
    worker: Option<JoinHandle<()>>,
    pending: Option<Receiver<WindowsScan>>,
}

impl WindowsNames {
    pub fn lookup<'a>(&'a self, saved: &'a Endpoint) -> &'a Endpoint {
        self.ports
            .iter()
            .find(|endpoint| endpoint.id == saved.id)
            .unwrap_or(saved)
    }

    pub fn invalidate(&mut self) {
        // Closing the receiver also discards a reply already in flight.
        // Retain the thread handle so rapid edits cannot stack MMDevice calls.
        self.pending = None;
        self.watch = None;
        self.ports.clear();
    }

    unsafe fn subscribe() -> Option<Watch> {
        let mut key = HKEY::default();
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio"),
            None,
            KEY_NOTIFY,
            &mut key,
        )
        .ok()
        .ok()?;
        let owner = Key(key);
        Some(Watch {
            event: Watch::subscribe(key)?,
            _key: owner,
        })
    }

    fn scan(directions: [bool; 2]) -> Option<WindowsScan> {
        // Arm before enumerating. A notification during either direction
        // invalidates the entire snapshot, even after the worker has exited.
        let watch = unsafe { Self::subscribe() };
        let mut list = Vec::new();
        for (enabled, input) in directions.into_iter().zip([true, false]) {
            if enabled {
                list.extend(asio_link_host::wasapi::list(input).ok()?);
            }
        }
        Some((list, watch))
    }

    fn tick(
        &mut self,
        cfg: &Config,
        scan: impl FnOnce([bool; 2]) -> Option<WindowsScan> + Send + 'static,
    ) -> (bool, u32) {
        if self.worker.as_ref().is_some_and(|job| !job.is_finished()) {
            return (false, WINDOWS_POLL_MS);
        }
        self.worker = None;
        if let Some(rx) = self.pending.take() {
            let Ok((list, watch)) = rx.try_recv() else {
                // Failed enumeration: retain the previous names and retry.
                return (false, WINDOWS_IDLE_MS);
            };
            if watch.as_ref().is_none_or(Watch::unchanged) {
                let mut ports = Vec::new();
                for saved in cfg.inputs.iter().chain(&cfg.outputs).flatten() {
                    if let Some(current) = list.iter().find(|endpoint| endpoint.id == saved.id) {
                        let mut port = current.clone();
                        port.channels = saved.channels;
                        ports.push(port);
                    }
                }
                self.watch = watch;
                let changed = self.ports != ports;
                self.ports = ports;
                return (changed, WINDOWS_IDLE_MS);
            }
        }
        if self.watch.as_ref().is_some_and(Watch::unchanged) {
            return (false, WINDOWS_IDLE_MS);
        }
        self.watch = None;
        let directions = [&cfg.inputs, &cfg.outputs].map(|slots| slots.iter().any(Option::is_some));
        if !directions.contains(&true) {
            return (false, WINDOWS_IDLE_MS);
        }
        let (tx, rx) = channel();
        let job = Builder::new().name("WASAPI labels".into()).spawn(move || {
            if let Some(result) = scan(directions) {
                let _ = tx.send(result);
            }
        });
        if let Ok(job) = job {
            self.worker = Some(job);
            self.pending = Some(rx);
            (false, WINDOWS_POLL_MS)
        } else {
            (false, WINDOWS_IDLE_MS)
        }
    }
}

pub(crate) unsafe fn sync_windows_timer(win: HWND) {
    app(|model| {
        let enabled = model.has_windows();
        let names = &mut model.windows_names;
        if enabled != names.active {
            if enabled {
                names.active =
                    SetTimer(Some(win), WINDOWS_TIMER, WINDOWS_INITIAL_SCAN_MS, None) != 0;
            } else {
                let _ = KillTimer(Some(win), WINDOWS_TIMER);
                names.active = false;
                names.invalidate();
            }
        }
    })
}

pub(crate) unsafe fn refresh_windows(win: HWND) -> bool {
    let visible = IsWindowVisible(win).as_bool() && !IsIconic(win).as_bool();
    app(|model| {
        let names = &mut model.windows_names;
        if !names.active {
            return false;
        }
        let (changed, delay) = if visible {
            names.tick(&model.windows, WindowsNames::scan)
        } else {
            (false, WINDOWS_IDLE_MS)
        };
        let _ = SetTimer(Some(win), WINDOWS_TIMER, delay, None);
        changed
    })
}

#[test]
fn windows_aliases_reset_on_offline_alp_switch_and_document_clear() {
    let port = |id: &str| Endpoint {
        id: id.into(),
        name: id.into(),
        rate: 48000,
        channels: 2,
    };
    let cache = |names: &mut WindowsNames, endpoint| {
        names.ports.push(endpoint);
        let (tx, rx) = channel();
        names.pending = Some(rx);
        tx
    };
    let id = windows::core::GUID::new().unwrap();
    let path = std::env::temp_dir().join(format!("{id:?}.alp"));
    let mut saved = App::new();
    saved.driver = Some(id);
    saved.windows.outputs[3] = Some(port("speakers"));
    saved.save_copy(&path).unwrap();

    // Both documents have a WASAPI tab, so the timer can stay armed
    // without an intervening paint or an MMDevice registry change.
    let mut model = App::new();
    model.windows.inputs[0] = Some(port("mic"));
    let old = cache(&mut model.windows_names, port("mic"));
    let result = model.load(&path);
    crate::windows_store::save(&path, &[], &Config::default()).unwrap();
    std::fs::remove_file(path).unwrap();
    result.unwrap();
    assert_eq!(model.windows, saved.windows);
    assert!(model.windows_names.ports.is_empty());
    assert!(old.send((vec![port("mic")], None)).is_err());

    let previous = cache(&mut model.windows_names, port("speakers"));
    model.clear_document();
    assert!(model.windows_names.ports.is_empty());
    assert!(previous.send((vec![port("speakers")], None)).is_err());
}

#[test]
fn windows_alias_scan_is_bounded_and_discards_invalidated_results() {
    use std::time::{Duration, Instant};

    fn wait(names: &WindowsNames) {
        let start = Instant::now();
        while !names.worker.as_ref().unwrap().is_finished() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    let endpoint = |name: &str| Endpoint {
        id: "mic".into(),
        name: name.into(),
        rate: 48000,
        channels: 2,
    };
    let mut cfg = Config::default();
    cfg.inputs[2] = Some(Endpoint {
        channels: 1,
        ..endpoint("Saved")
    });
    let saved = cfg.inputs[2].as_ref().unwrap();
    let mut names = WindowsNames::default();
    let (started, ready) = channel();
    let (resume, gate) = channel();
    let stale = endpoint("Stale");
    let first = names.tick(&cfg, move |directions| {
        started.send(directions).unwrap();
        gate.recv_timeout(Duration::from_secs(5)).unwrap();
        Some((vec![stale], None))
    });
    assert_eq!(first, (false, WINDOWS_POLL_MS));
    assert_eq!(
        ready.recv_timeout(Duration::from_secs(5)).unwrap(),
        [true, false]
    );
    let job = names.worker.as_ref().unwrap().thread().id();
    assert_ne!(job, std::thread::current().id());
    names.invalidate();
    for _ in 0..3 {
        assert_eq!(names.tick(&cfg, |_| None), (false, WINDOWS_POLL_MS));
        assert_eq!(names.worker.as_ref().unwrap().thread().id(), job);
    }
    resume.send(()).unwrap();
    wait(&names);
    let fresh = endpoint("Renamed");
    let next = names.tick(&cfg, move |_| Some((vec![fresh], None)));
    assert_eq!(next, (false, WINDOWS_POLL_MS));
    assert_eq!(names.lookup(saved), saved);
    wait(&names);
    assert_eq!(names.tick(&cfg, |_| None), (true, WINDOWS_IDLE_MS));
    assert_eq!(names.lookup(saved).name, "Renamed");
    assert_eq!(names.lookup(saved).channels, 1);
    // Missing watch: poll again. A failed scan must not erase a good name.
    assert_eq!(names.tick(&cfg, |_| None), (false, WINDOWS_POLL_MS));
    wait(&names);
    assert_eq!(names.tick(&cfg, |_| None), (false, WINDOWS_IDLE_MS));
    assert_eq!(names.lookup(saved).name, "Renamed");
}

fn scan(group: u32) -> Scan {
    let mut names = Names::default();
    let direction = if group == SPEAKERS_IN {
        "Render"
    } else {
        "Capture"
    };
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
            let mut bytes = size_of_val(&state) as u32;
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
                // Only active and disabled devices can provide a useful alias.
                || state & (1 | 2) == 0
            {
                continue;
            }
            let properties = HSTRING::from(format!(
                r"{}\Properties",
                String::from_utf16_lossy(&id[..len as usize])
            ));
            if !registry_string(key, &properties, ADAPTER)
                .is_some_and(|value| value.eq_ignore_ascii_case("ASIOVADPRO Driver"))
            {
                continue;
            }
            let Some(slot) =
                registry_string(key, &properties, KS_PATH).and_then(|value| wave_index(&value))
            else {
                continue;
            };
            if names[slot].as_ref().is_none_or(|alias| alias.disabled) {
                if let Some(name) = registry_string(key, &properties, DESCRIPTION) {
                    names[slot] = Some(Alias::new(name, state));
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
        let Pin(group, i) = self.pin?;
        let channel = WdmChannel::new(i, width);
        let alias =
            self.names[(group - SPEAKERS_IN) as usize][usize::from(channel.slot)].as_ref()?;
        let (separator, status) = if alias.disabled {
            ("   ·   ", asio_link_host::tr!(WDM_DISABLED))
        } else {
            ("", "")
        };
        Some(format!(
            "{}{separator}{status}   ·   {}   ({:02})",
            alias.name,
            channel.label(),
            i + 1
        ))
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
        let current = &mut self.names[(group - SPEAKERS_IN) as usize];
        let changed = self.pin.is_some_and(|Pin(hovered_group, i)| {
            let slot = usize::from(WdmChannel::new(i, width).slot);
            group == hovered_group && current[slot] != names[slot]
        });
        *current = names;
        changed
    }

    pub unsafe fn tick(&mut self, win: HWND, width: u8) -> bool {
        let Some(Pin(group, _)) = self.pin else {
            return false;
        };
        if let Some((scanned_group, rx)) = self.pending.take() {
            let changed = match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.pending = Some((scanned_group, rx));
                    let _ = SetTimer(Some(win), TIMER, WDM_POLL_MS, None);
                    return false;
                }
                Err(TryRecvError::Disconnected) => false,
                Ok((names, watch)) => {
                    self.watches[(scanned_group - SPEAKERS_IN) as usize] = watch;
                    self.update_names(scanned_group, names, width)
                }
            };
            if scanned_group == group {
                let _ = SetTimer(Some(win), TIMER, WDM_IDLE_MS, None);
                return changed;
            }
        }
        let watch = &mut self.watches[(group - SPEAKERS_IN) as usize];
        if watch.as_ref().is_some_and(Watch::unchanged) {
            let _ = SetTimer(Some(win), TIMER, WDM_IDLE_MS, None);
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
            let _ = SetTimer(Some(win), TIMER, WDM_POLL_MS, None);
        } else {
            let _ = SetTimer(Some(win), TIMER, WDM_IDLE_MS, None);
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

    unsafe fn wait_for_scan(hover: &mut Hover, win: HWND) {
        assert!(hover.pending.is_some());
        let start = Instant::now();
        while hover.pending.is_some() {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(5));
            hover.tick(win, 2);
        }
    }

    // Both keys are opened for reading only. Count kernel handles before any
    // worker starts to avoid counting its transient thread resources.
    for group in [SPEAKERS_IN, MIX_OUT] {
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
        let mut hover = Hover::default();
        hover.select(win, Some(Pin(SPEAKERS_IN, 0)));
        hover.tick(win, 2);
        wait_for_scan(&mut hover, win);
        std::thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        for _ in 0..20 {
            assert!(!hover.tick(win, 2));
            assert!(hover.pending.is_none());
        }
        eprintln!(
            "20 alias scans {scans:?}, cached ticks {:?}, handles {before}",
            start.elapsed()
        );
        // Simulate Windows signalling the subscription without writing any keys.
        SetEvent(HANDLE(
            hover.watches[0].as_ref().unwrap().event.as_raw_handle(),
        ))
        .unwrap();
        hover.tick(win, 2);
        wait_for_scan(&mut hover, win);
        assert!(hover.watches[0].as_ref().unwrap().unchanged());

        // A missing subscription causes a fresh scan on the next timer.
        hover.watches[0] = None;
        hover.tick(win, 2);
        wait_for_scan(&mut hover, win);
        hover.select(win, Some(Pin(MIX_OUT, 0)));
        hover.tick(win, 2);
        wait_for_scan(&mut hover, win);
        assert!(hover.watches.iter().all(Option::is_some));
        hover.select(win, None);
        drop(hover);
        DestroyWindow(win).unwrap();
        drop(STATE.with(|s| s.borrow_mut().take()));
    }
}

#[test]
fn redraw_only_when_hovered_alias_changes() {
    let mut hover = Hover {
        pin: Some(Pin(SPEAKERS_IN, 29)),
        ..Default::default()
    };
    for (width, slot) in [(2, 14), (8, 3)] {
        let mut names = Names::default();
        names[slot] = Some(Alias::new("First".into(), 1));
        assert!(hover.update_names(2, names.clone(), width));
        assert!(!hover.update_names(2, names.clone(), width));
        names[0] = Some(Alias::new("Other".into(), 1));
        assert!(!hover.update_names(2, names.clone(), width));
        names[slot] = Some(Alias::new("Renamed".into(), 1));
        assert!(!hover.update_names(3, names.clone(), width));
        assert!(hover.update_names(2, names, width));
        assert!(hover.label(width).unwrap().starts_with("Renamed"));
        assert!(hover.update_names(2, Names::default(), width));
        assert!(hover.label(width).is_none());
    }
}

#[test]
fn disabled_state_changes_only_invalidate_the_hovered_endpoint() {
    for group in [SPEAKERS_IN, MIX_OUT] {
        for width in [2, 8] {
            let mut hover = Hover {
                pin: Some(Pin(group, 29)),
                ..Default::default()
            };
            let slot = 29 / usize::from(width);
            let mut names = Names::default();
            for (state, disabled, redraw) in [
                (1, false, true),
                (0x1000_0001, true, true),
                (2, true, false),
                (1, false, true),
            ] {
                let alias = Alias::new("USB".into(), state);
                names[0] = Some(alias.clone());
                assert!(!hover.update_names(group, names.clone(), width));
                names[slot] = Some(alias);
                assert!(!hover.update_names(SPEAKERS_IN + MIX_OUT - group, names.clone(), width));
                assert_eq!(hover.update_names(group, names.clone(), width), redraw);
                let label = hover.label(width).unwrap();
                assert!(label.starts_with("USB") && label.ends_with("(30)"));
                assert_eq!(label.contains(asio_link_host::tr!(WDM_DISABLED)), disabled);
            }
        }
    }
}

#[test]
fn labels_by_interface_not_name() {
    assert_eq!(wave_index(r"root#media\Wave15"), Some(14));
    for path in ["wave0", "wave17", "SOUND++ 15", "wave1x"] {
        assert_eq!(wave_index(path), None);
    }
    let mut hover = Hover::default();
    hover.names[0][14] = Some(Alias::new("SOUND++".into(), 1));
    hover.names[1][14] = Some(Alias::new("Микрофон".into(), 1));
    for i in [28, 29] {
        hover.pin = Some(Pin(SPEAKERS_IN, i));
        let suffix = format!(
            "15 · {} {}   ({})",
            asio_link_host::tr!(WDM_CHANNEL),
            i - 27,
            i + 1
        );
        assert_eq!(hover.label(2).unwrap(), format!("SOUND++   ·   {suffix}"));
        hover.pin = Some(Pin(MIX_OUT, i));
        assert_eq!(hover.label(2).unwrap(), format!("Микрофон   ·   {suffix}"));
    }
    hover.names[0][3] = Some(Alias::new("USB".into(), 1));
    hover.pin = Some(Pin(SPEAKERS_IN, 31));
    assert_eq!(
        hover.label(8).unwrap(),
        format!(
            "USB   ·   04 · {} 8   (32)",
            asio_link_host::tr!(WDM_CHANNEL)
        )
    );
}
