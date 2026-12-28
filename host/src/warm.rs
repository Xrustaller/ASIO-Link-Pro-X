//! Optional, user-selected ASIOVADPRO endpoint. No startup or registry hooks.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::sync_channel,
    Arc,
};
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::{HANDLE, PROPERTYKEY, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{StructuredStorage::*, *},
            Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject},
        },
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
};
#[derive(Clone)]
pub struct Endpoint {
    pub name: String,
    id: String,
    slot: Option<usize>,
}

impl Endpoint {
    // The label may change while the confirmation dialog is open. If a
    // wave slot was known at selection, require it again before activation.
    fn matches_output(&self, id: &str, adapter: &str, slot: Option<usize>) -> bool {
        self.id == id && is_vad_adapter(adapter) && self.slot.is_none_or(|n| slot == Some(n))
    }
}

const KS_PATH: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x233164c8_1b2c_4c7d_bc68_b671687a2567),
    pid: 1,
};
pub(crate) const ADAPTER: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc),
    pid: 6,
};
/// Zero-based ASIOVADPRO slot. Disabled endpoints leave holes in the numbering.
pub fn wave_index(path: &str) -> Option<usize> {
    let leaf = path.rsplit('\\').next()?.to_ascii_lowercase();
    let index = leaf.strip_prefix("wave")?.parse::<usize>().ok()?;
    (1..=16).contains(&index).then(|| index - 1)
}

pub(crate) unsafe fn property(
    store: &IPropertyStore,
    key: &PROPERTYKEY,
) -> windows::core::Result<String> {
    let mut value = store.GetValue(key)?;
    let text = PropVariantToStringAlloc(&value);
    let _ = PropVariantClear(&mut value);
    let text = text?;
    let name = text.to_string();
    CoTaskMemFree(Some(text.0.cast()));
    Ok(name?)
}

pub(crate) fn is_vad_adapter(name: &str) -> bool {
    name.eq_ignore_ascii_case("ASIOVADPRO Driver")
}

pub(crate) unsafe fn device_id(device: &IMMDevice) -> windows::core::Result<String> {
    let raw_id = device.GetId()?;
    let id = raw_id.to_string();
    CoTaskMemFree(Some(raw_id.0.cast()));
    Ok(id?)
}

unsafe fn device_slot(store: &IPropertyStore) -> Option<usize> {
    property(store, &KS_PATH)
        .ok()
        .and_then(|path| wave_index(&path))
}

/// # Safety
/// Caller has initialized COM on this thread.
pub unsafe fn list() -> windows::core::Result<Vec<Endpoint>> {
    enumerate(eRender)
}

unsafe fn enumerate(flow: EDataFlow) -> windows::core::Result<Vec<Endpoint>> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let devices = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let mut choices = Vec::new();
    for i in 0..devices.GetCount()? {
        let Ok(device) = devices.Item(i) else {
            continue;
        };
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            continue;
        };
        if !property(&store, &ADAPTER).is_ok_and(|s| is_vad_adapter(&s)) {
            continue;
        }
        let slot = device_slot(&store);
        let name =
            property(&store, &PKEY_Device_FriendlyName).unwrap_or_else(|_| "ASIOVADPRO".into());
        let Ok(id) = device_id(&device) else { continue };
        choices.push(Endpoint { name, id, slot });
    }
    Ok(choices)
}

struct State {
    stop: AtomicBool,
    started: AtomicBool,
    cancel: OwnedHandle,
    empty: AtomicU64,
}

pub(crate) fn event(manual: bool) -> windows::core::Result<OwnedHandle> {
    unsafe {
        Ok(OwnedHandle::from_raw_handle(
            CreateEventW(None, manual, false, PCWSTR::null())?.0,
        ))
    }
}

impl State {
    fn new() -> windows::core::Result<Self> {
        Ok(Self {
            stop: AtomicBool::new(false),
            started: AtomicBool::new(false),
            cancel: event(true)?,
            empty: AtomicU64::new(0),
        })
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(HANDLE(self.cancel.as_raw_handle()));
        }
    }
}

struct Wake<'a> {
    audio: Option<&'a OwnedHandle>,
    poll_ms: u32,
}

impl<'a> Wake<'a> {
    fn new(audio: Option<&'a OwnedHandle>) -> Self {
        Self { audio, poll_ms: 5 }
    }

    fn wait(&mut self, state: &State) -> windows::core::Result<bool> {
        if state.stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let cancel = HANDLE(state.cancel.as_raw_handle());
        let result = if let Some(audio) = self.audio {
            // A missing event must not starve the 100 ms silent buffer.
            unsafe { WaitForMultipleObjects(&[cancel, HANDLE(audio.as_raw_handle())], false, 40) }
        } else {
            unsafe { WaitForSingleObject(cancel, self.poll_ms) }
        };
        match result {
            WAIT_OBJECT_0 => Ok(false),
            WAIT_TIMEOUT => {
                self.audio = None;
                Ok(true)
            }
            other if other.0 == WAIT_OBJECT_0.0 + 1 => Ok(true),
            _ => Err(windows::core::Error::from_thread()),
        }
    }

    fn observe(&mut self, pending: u32, frames: u32, rate: u32) {
        // The timer fallback can back off only while at least half the full
        // 100 ms buffer is still queued. Return to 5 ms under pressure.
        self.poll_ms = if enough_frames(frames, rate) && pending >= frames.div_ceil(2) {
            10
        } else {
            5
        };
    }
}

fn enough_frames(frames: u32, rate: u32) -> bool {
    rate != 0 && frames >= rate.div_ceil(10)
}

pub struct KeepOpen {
    id: String,
    pub name: String,
    state: Arc<State>,
    worker: Option<std::thread::JoinHandle<Result<(), String>>>,
}

impl KeepOpen {
    /// Blocking compatibility entry point. Desktop uses start_async instead.
    pub fn start(endpoint: Endpoint) -> Result<Self, String> {
        Self::launch(endpoint, true)
    }

    /// Returns as soon as the worker exists. Inspect starting() and poll()
    /// on the control thread, including while a stop is pending.
    pub fn start_async(endpoint: Endpoint) -> Result<Self, String> {
        Self::launch(endpoint, false)
    }

    fn launch(endpoint: Endpoint, wait: bool) -> Result<Self, String> {
        Self::spawn(endpoint, wait, |endpoint, state, ready| unsafe {
            if state.stop.load(Ordering::Acquire) {
                return Ok(());
            }
            CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
            let result = pump(endpoint, state, ready);
            CoUninitialize();
            result.map_err(|e| e.to_string())
        })
    }

    fn spawn(
        endpoint: Endpoint,
        wait: bool,
        run: impl FnOnce(&Endpoint, &State, &dyn Fn()) -> Result<(), String> + Send + 'static,
    ) -> Result<Self, String> {
        let state = Arc::new(State::new().map_err(|e| e.to_string())?);
        let thread_state = state.clone();
        let name = endpoint.name.clone();
        let id = endpoint.id.clone();
        let (ready, rx) = sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("asio-wdm-silence".into())
            .spawn(move || {
                run(&endpoint, &thread_state, &|| {
                    thread_state.started.store(true, Ordering::Release);
                    let _ = ready.try_send(());
                })
            })
            .map_err(|e| e.to_string())?;
        let mut session = Self {
            name,
            id,
            state,
            worker: Some(worker),
        };
        if wait && rx.recv().is_err() {
            session.close()?;
            return Err(crate::tr!(WASAPI_STREAM_NOT_STARTED).into());
        }
        Ok(session)
    }

    pub fn matches(&self, endpoint: &Endpoint) -> bool {
        self.id == endpoint.id
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn starting(&self) -> bool {
        !self.state.started.load(Ordering::Acquire) && !self.stopping()
    }

    pub fn stopping(&self) -> bool {
        self.state.stop.load(Ordering::Acquire)
    }

    pub fn request_stop(&self) {
        self.state.request_stop();
    }

    pub fn empty(&self) -> u64 {
        self.state.empty.load(Ordering::Acquire)
    }

    pub fn failed(&self) -> bool {
        !self.stopping() && self.is_finished()
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(|w| w.is_finished())
    }

    /// Reap a completed worker once. Never wait for activation, Stop or COM release.
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        if !self.worker.as_ref()?.is_finished() {
            return None;
        }
        let cancelled = self.stopping();
        let result = self.close();
        Some(if result.is_ok() && !cancelled {
            Err(crate::tr!(WASAPI_STREAM_NOT_STARTED).into())
        } else {
            result
        })
    }

    pub fn close(&mut self) -> Result<(), String> {
        self.request_stop();
        if let Some(w) = self.worker.take() {
            w.join().map_err(|_| crate::tr!(WASAPI_FAILED))??
        }
        Ok(())
    }
}

impl Drop for KeepOpen {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

unsafe fn pump(endpoint: &Endpoint, state: &State, ready: &dyn Fn()) -> windows::core::Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDevice(&HSTRING::from(&endpoint.id))?;
    let store = device.OpenPropertyStore(STGM_READ)?;
    if !endpoint.matches_output(
        &device_id(&device)?,
        &property(&store, &ADAPTER)?,
        device_slot(&store),
    ) {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::E_INVALIDARG,
        ));
    }
    drop(store);
    // Keep the event alive until the sink and client have been released.
    let audio = event(false).ok();
    if state.stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let result = audio
        .as_ref()
        .and_then(|e| open(&device, Some(e), state).ok());
    let mut wake = Wake::new(if result.is_some() {
        audio.as_ref()
    } else {
        None
    });
    let (client, sink, frames, rate) = match result {
        Some(active) => active,
        None if state.stop.load(Ordering::Acquire) => return Ok(()),
        None => match open(&device, None, state) {
            Err(_) if state.stop.load(Ordering::Acquire) => return Ok(()),
            result => result?,
        },
    };
    ready();
    let result = (|| -> windows::core::Result<()> {
        while wake.wait(state)? {
            let pending = client.GetCurrentPadding()?;
            if pending == 0 {
                state.empty.fetch_add(1, Ordering::Relaxed);
            }
            fill(&sink, frames.saturating_sub(pending))?;
            wake.observe(pending, frames, rate);
        }
        Ok(())
    })();
    let stopped = client.Stop();
    result.and(stopped)
}

unsafe fn open(
    device: &IMMDevice,
    audio: Option<&OwnedHandle>,
    state: &State,
) -> windows::core::Result<(IAudioClient, IAudioRenderClient, u32, u32)> {
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    if state.stop.load(Ordering::Acquire) {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::E_ABORT,
        ));
    }
    let mix_format = client.GetMixFormat()?;
    let rate = (*mix_format).nSamplesPerSec;
    // Shared event mode requires a zero requested duration and period.
    let (flags, duration) = if audio.is_some() {
        (AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0)
    } else {
        (0, 1_000_000) // 100 ms in the 100 ns units used by IAudioClient
    };
    let init = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_NOPERSIST | flags,
        duration,
        0,
        mix_format,
        None,
    );
    CoTaskMemFree(Some(mix_format.cast()));
    init?;
    if let Some(e) = audio {
        client.SetEventHandle(HANDLE(e.as_raw_handle()))?;
    }
    let frames = client.GetBufferSize()?;
    if audio.is_some() && !enough_frames(frames, rate) {
        // Do not trade away the existing queue depth to reduce wakeups.
        return Err(windows::core::Error::from(AUDCLNT_E_BUFFER_SIZE_ERROR));
    }
    let sink: IAudioRenderClient = client.GetService()?;
    fill(&sink, frames)?;
    if state.stop.load(Ordering::Acquire) {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::E_ABORT,
        ));
    }
    client.Start()?;
    Ok((client, sink, frames, rate))
}

unsafe fn fill(sink: &IAudioRenderClient, frames: u32) -> windows::core::Result<()> {
    if frames > 0 {
        sink.GetBuffer(frames)?;
        sink.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    #[ignore = "one minute of simulated WDM audio; no WASAPI endpoints"]
    fn first_sample_after_idle() {
        use asio_link_core::oas::{Profile, Route};
        let mut profile = Profile::empty();
        profile
            .set(Route {
                group: 2,
                bank: 1,
                row: 0,
                column: 0,
                level: 256,
            })
            .unwrap();
        let mut probe = crate::probe::Probe::new(profile).unwrap();
        for _ in 0..(60 * 48000 / 256) {
            assert_eq!(probe.wdm_block(Some([0; 256])).unwrap()[32], 0.);
        }
        let mut impulse = [0; 256];
        impulse[0] = 32767;
        assert_eq!(probe.wdm_block(Some(impulse)).unwrap()[32], 1.);
    }

    #[test]
    fn keep_buffer_depth_and_recover_missing_events() {
        assert!(enough_frames(4410, 44100));
        assert!(!enough_frames(4799, 48000));
        let state = State::new().unwrap();
        let audio = event(false).unwrap();
        let mut wake = Wake::new(Some(&audio));
        unsafe {
            SetEvent(HANDLE(audio.as_raw_handle())).unwrap();
        }
        assert!(wake.wait(&state).unwrap());
        assert!(wake.audio.is_some());
        assert!(wake.wait(&state).unwrap());
        assert!(wake.audio.is_none());
        wake.observe(2400, 4800, 48000);
        assert_eq!(wake.poll_ms, 10);
        wake.observe(2399, 4800, 48000);
        assert_eq!(wake.poll_ms, 5);
        wake.observe(479, 480, 48000);
        assert_eq!(wake.poll_ms, 5);
        state.request_stop();
        assert!(!wake.wait(&state).unwrap());
        assert!(!Wake::new(Some(&audio)).wait(&state).unwrap());
    }

    #[test]
    #[ignore = "synthetic 10 ms render events; does not open audio hardware"]
    fn measure_wakes() {
        use std::{thread, time::Instant};
        // Count only worker-thread CPU cycles; the synthetic event source runs separately.
        fn cycles() -> u64 {
            #[link(name = "kernel32")]
            extern "system" {
                fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
            }
            let mut value = 0;
            unsafe {
                assert_ne!(
                    QueryThreadCycleTime(
                        windows::Win32::System::Threading::GetCurrentThread(),
                        &mut value
                    ),
                    0
                );
            }
            value
        }
        for count in [1, 4, 16] {
            for mode in ["5ms", "event", "adaptive"] {
                let mut sessions = vec![];
                for _ in 0..count {
                    let state = Arc::new(State::new().unwrap());
                    let cancel = Arc::clone(&state);
                    let event = Arc::new(event(false).unwrap());
                    let audio = Arc::clone(&event);
                    let worker = thread::spawn(move || {
                        let mut wake = Wake::new((mode == "event").then_some(&audio));
                        let start = cycles();
                        let mut previous = Instant::now();
                        let (mut calls, mut empty) = (0, 0);
                        loop {
                            if mode == "5ms" {
                                if cancel.stop.load(Ordering::Acquire) {
                                    break;
                                }
                                thread::sleep(Duration::from_millis(5));
                            } else if !wake.wait(&cancel).unwrap() {
                                break;
                            }
                            let now = Instant::now();
                            let elapsed = (now - previous).as_millis() as u32;
                            let pending = 4800u32.saturating_sub(elapsed * 48);
                            previous = now;
                            calls += 1;
                            empty += usize::from(pending == 0);
                            wake.observe(pending, 4800, 48000);
                        }
                        (calls, cycles() - start, empty)
                    });
                    sessions.push((state, event, worker));
                }
                let start = Instant::now();
                for _ in 0..200 {
                    thread::sleep(Duration::from_millis(10));
                    if mode == "event" {
                        for (_, audio_event, _) in &sessions {
                            unsafe {
                                SetEvent(HANDLE(audio_event.as_raw_handle())).unwrap();
                            }
                        }
                    }
                }
                let elapsed = start.elapsed().as_secs_f64();
                for (s, _, _) in &sessions {
                    s.request_stop();
                }
                let (mut calls, mut cpu, mut empty) = (0, 0, 0);
                for (_, _, worker) in sessions {
                    let (wakes, cycles, underruns) = worker.join().unwrap();
                    calls += wakes;
                    cpu += cycles;
                    empty += underruns;
                }
                println!("WARM {count} {mode} {:.1} wakes/s, {:.2} Mcycles/s, {empty} simulated underruns",calls as f64/elapsed, cpu as f64/elapsed/1e6);
            }
        }
    }

    fn endpoint(id: &str) -> Endpoint {
        Endpoint {
            name: "ASIOVADPRO".into(),
            id: id.into(),
            slot: None,
        }
    }

    #[test]
    fn renamed_output_keeps_its_identity_but_replacements_are_rejected() {
        let mut selected = endpoint("render-15");
        selected.slot = wave_index(r"root\Wave15");
        let mut renamed = selected.clone();
        renamed.name = "SOUND++ 15".into();
        let adapter = "asiovadpro driver";
        assert!(selected.matches_output(&renamed.id, adapter, renamed.slot));
        assert!(!selected.matches_output("other", adapter, renamed.slot));
        assert!(!selected.matches_output(&renamed.id, "Other Driver", renamed.slot));
        assert!(!selected.matches_output(&renamed.id, adapter, Some(0)));
        assert!(!selected.matches_output(&renamed.id, adapter, None));
    }

    #[test]
    fn missing_wave_path_still_requires_the_selected_id_and_adapter() {
        let selected = endpoint("render");
        assert!(selected.matches_output("render", "ASIOVADPRO Driver", None));
        assert!(!selected.matches_output("render", "", None));
        assert!(!selected.matches_output("other", "ASIOVADPRO Driver", None));
    }

    #[test]
    #[ignore = "read-only check of the local Windows endpoint properties"]
    fn inspect_active_slots() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            for flow in [eRender, eCapture] {
                let devices = enumerate(flow).unwrap();
                println!(
                    "flow {} active slots {:?}",
                    flow.0,
                    devices
                        .iter()
                        .map(|d| d.slot.map(|i| i + 1))
                        .collect::<Vec<_>>()
                );
            }
            CoUninitialize();
        }
    }

    #[test]
    fn slow_activation_and_stop_do_not_block_the_owner() {
        let timeout = Duration::from_secs(3);
        let (release, gate) = sync_channel(1);
        let (started, running) = sync_channel(1);
        let (stopped, cancelled) = sync_channel(2);
        let mut outputs = Vec::new();
        let mut releases = Vec::new();
        for id in ["one", "two"] {
            let (done, closing) = sync_channel(1);
            let stopped = stopped.clone();
            let mut worker = KeepOpen::spawn(endpoint(id), false, move |_, state, ready| {
                ready();
                while Wake::new(None).wait(state).unwrap() {}
                stopped.send(()).unwrap();
                closing.recv_timeout(timeout).unwrap();
                Ok(())
            })
            .unwrap();
            assert!(worker.poll().is_none());
            outputs.push(worker);
            releases.push(done);
        }
        let mut slow = KeepOpen::spawn(endpoint("slow"), false, move |_, state, ready| {
            started.send(()).unwrap();
            gate.recv_timeout(timeout).unwrap();
            if !state.stop.load(Ordering::Acquire) {
                ready();
                return Err("started after cancellation".into());
            }
            Ok(())
        })
        .unwrap();
        running.recv_timeout(timeout).unwrap();
        assert!(slow.starting() && slow.poll().is_none());
        slow.request_stop();
        assert!(slow.stopping() && !slow.starting() && slow.poll().is_none());
        for worker in &outputs {
            worker.request_stop();
        }
        // Both workers have reached their delayed Stop before either is joined.
        for _ in 0..2 {
            cancelled.recv_timeout(timeout).unwrap();
        }
        for worker in &mut outputs {
            assert!(worker.poll().is_none());
        }
        for finish in releases {
            finish.send(()).unwrap();
        }
        release.send(()).unwrap();
        outputs.push(slow);
        for worker in &mut outputs {
            assert_eq!(poll_finished(worker), Ok(()));
            assert!(worker.poll().is_none());
        }
    }

    fn poll_finished(worker: &mut KeepOpen) -> Result<(), String> {
        let start = std::time::Instant::now();
        loop {
            if let Some(result) = worker.poll() {
                return result;
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn activation_and_stop_errors_reach_the_owner_once() {
        let mut failed =
            KeepOpen::spawn(endpoint("bad"), false, |_, _, _| Err("activate".into())).unwrap();
        assert_eq!(poll_finished(&mut failed), Err("activate".into()));
        assert!(failed.poll().is_none());
        let (tx, rx) = sync_channel(1);
        let mut worker = KeepOpen::spawn(endpoint("stop"), false, move |_, state, ready| {
            ready();
            tx.send(()).unwrap();
            while Wake::new(None).wait(state).unwrap() {}
            Err("stop".into())
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!worker.starting() && !worker.stopping());
        worker.request_stop();
        assert_eq!(poll_finished(&mut worker), Err("stop".into()));
        assert!(worker.poll().is_none());
    }

    #[test]
    fn independent_outputs_and_failed_open() {
        let start = |id| {
            KeepOpen::spawn(endpoint(id), true, |_, s, ready| {
                ready();
                while !s.stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            })
            .unwrap()
        };
        let mut first = start("one");
        let second = start("two");
        assert!(first.matches(&endpoint("one")) && !first.matches(&endpoint("two")));
        assert!(
            KeepOpen::spawn(endpoint("bad"), true, |_, _, _| Err("unavailable".into())).is_err()
        );
        first.close().unwrap();
        first.close().unwrap();
        assert!(!second.failed() && !second.state.stop.load(Ordering::Acquire));
        let state = second.state.clone();
        drop(second);
        assert!(state.stop.load(Ordering::Acquire));
    }
}

mod installed;
pub use installed::verify_installed_layout;
mod policy;
pub use policy::{PolicySession, WaveTone};
