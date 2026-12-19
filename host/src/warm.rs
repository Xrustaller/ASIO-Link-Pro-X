//! Optional, user-selected ASIOVADPRO endpoint. No startup or registry hooks.
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::sync_channel,
    Arc,
};
use std::time::Duration;
use windows::{
    core::HSTRING,
    Win32::{
        Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
        Foundation::PROPERTYKEY,
        Media::Audio::*,
        System::Com::{StructuredStorage::*, *},
    },
};
#[derive(Clone)]
pub struct Endpoint {
    pub name: String,
    id: String,
    slot: Option<usize>,
}
const KS_PATH: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x233164c8_1b2c_4c7d_bc68_b671687a2567),
    pid: 1,
};
const ADAPTER: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc),
    pid: 6,
};
/// Zero-based ASIOVADPRO slot. Disabled endpoints leave holes in the numbering.
pub fn wave_index(path: &str) -> Option<usize> {
    let leaf = path.rsplit('\\').next()?.to_ascii_lowercase();
    let n = leaf.strip_prefix("wave")?.parse::<usize>().ok()?;
    (1..=16).contains(&n).then(|| n - 1)
}
unsafe fn property(
    store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore,
    key: &PROPERTYKEY,
) -> windows::core::Result<String> {
    let mut v = store.GetValue(key)?;
    let p = PropVariantToStringAlloc(&v);
    let _ = PropVariantClear(&mut v);
    let p = p?;
    let name = p.to_string();
    CoTaskMemFree(Some(p.0.cast()));
    Ok(name?)
}
/// # Safety
/// Caller has initialized COM on this thread.
pub unsafe fn list() -> windows::core::Result<Vec<Endpoint>> {
    enumerate(eRender)
}
unsafe fn enumerate(flow: EDataFlow) -> windows::core::Result<Vec<Endpoint>> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let devices = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let mut choices = Vec::new();
    for i in 0..devices.GetCount()? {
        let Ok(d) = devices.Item(i) else { continue };
        let Ok(store) = d.OpenPropertyStore(STGM_READ) else {
            continue;
        };
        if !property(&store, &ADAPTER).is_ok_and(|s| s.eq_ignore_ascii_case("ASIOVADPRO Driver")) {
            continue;
        }
        let slot = property(&store, &KS_PATH)
            .ok()
            .and_then(|path| wave_index(&path));
        let name =
            property(&store, &PKEY_Device_FriendlyName).unwrap_or_else(|_| "ASIOVADPRO".into());
        let Ok(p) = d.GetId() else { continue };
        let id = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        let Ok(id) = id else { continue };
        choices.push(Endpoint { name, id, slot });
    }
    Ok(choices)
}
struct State {
    stop: AtomicBool,
    empty: AtomicU64,
}
pub struct KeepOpen {
    id: String,
    pub name: String,
    state: Arc<State>,
    worker: Option<std::thread::JoinHandle<Result<(), String>>>,
}
impl KeepOpen {
    pub fn start(endpoint: Endpoint) -> Result<Self, String> {
        Self::spawn(endpoint, |endpoint, state, ready| unsafe {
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
        run: impl FnOnce(&Endpoint, &State, std::sync::mpsc::SyncSender<()>) -> Result<(), String>
            + Send
            + 'static,
    ) -> Result<Self, String> {
        let state = Arc::new(State {
            stop: AtomicBool::new(false),
            empty: AtomicU64::new(0),
        });
        let thread_state = state.clone();
        let name = endpoint.name.clone();
        let id = endpoint.id.clone();
        let (ready, rx) = sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("asio-wdm-silence".into())
            .spawn(move || run(&endpoint, &thread_state, ready))
            .map_err(|e| e.to_string())?;
        let mut session = Self {
            name,
            id,
            state,
            worker: Some(worker),
        };
        if rx.recv().is_err() {
            session.close()?;
            return Err(crate::tr!("Поток WASAPI не запущен", "WASAPI stream not started").into());
        }
        Ok(session)
    }
    pub fn matches(&self, d: &Endpoint) -> bool {
        self.id == d.id
    }
    pub fn empty(&self) -> u64 {
        self.state.empty.load(Ordering::Acquire)
    }
    pub fn failed(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.is_finished())
    }
    pub fn close(&mut self) -> Result<(), String> {
        self.state.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            w.join()
                .map_err(|_| crate::tr!("Сбой WASAPI", "WASAPI failed"))??
        }
        Ok(())
    }
}
impl Drop for KeepOpen {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
unsafe fn pump(
    endpoint: &Endpoint,
    state: &State,
    ready: std::sync::mpsc::SyncSender<()>,
) -> windows::core::Result<()> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let d = en.GetDevice(&HSTRING::from(&endpoint.id))?;
    if property(&d.OpenPropertyStore(STGM_READ)?, &PKEY_Device_FriendlyName)? != endpoint.name {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::E_INVALIDARG,
        ));
    }
    let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
    let fmt = client.GetMixFormat()?;
    let init = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_NOPERSIST,
        1_000_000,
        0,
        fmt,
        None,
    );
    CoTaskMemFree(Some(fmt.cast()));
    init?;
    let sink: IAudioRenderClient = client.GetService()?;
    let frames = client.GetBufferSize()?;
    let fill = |n: u32| -> windows::core::Result<()> {
        if n > 0 {
            sink.GetBuffer(n)?;
            sink.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        }
        Ok(())
    };
    fill(frames)?;
    client.Start()?;
    let _ = ready.send(());
    let result = (|| -> windows::core::Result<()> {
        while !state.stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(5));
            let pending = client.GetCurrentPadding()?;
            if pending == 0 {
                state.empty.fetch_add(1, Ordering::Relaxed);
            }
            fill(frames.saturating_sub(pending))?;
        }
        Ok(())
    })();
    let stopped = client.Stop();
    result.and(stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn endpoint(id: &str) -> Endpoint {
        Endpoint {
            name: "ASIOVADPRO".into(),
            id: id.into(),
            slot: None,
        }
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
    fn independent_outputs_and_failed_open() {
        let start = |id| {
            KeepOpen::spawn(endpoint(id), |_, s, ready| {
                ready.send(()).unwrap();
                while !s.stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            })
            .unwrap()
        };
        let mut a = start("one");
        let b = start("two");
        assert!(a.matches(&endpoint("one")) && !a.matches(&endpoint("two")));
        assert!(KeepOpen::spawn(endpoint("bad"), |_, _, _| Err("unavailable".into())).is_err());
        a.close().unwrap();
        a.close().unwrap();
        assert!(!b.failed() && !b.state.stop.load(Ordering::Acquire));
        let state = b.state.clone();
        drop(b);
        assert!(state.stop.load(Ordering::Acquire));
    }
}

mod policy;
pub use policy::{PolicySession, WaveTone};
