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
        Media::Audio::*,
        System::Com::{StructuredStorage::*, *},
    },
};
#[derive(Clone)]
pub struct Endpoint {
    pub name: String,
    id: String,
}
unsafe fn device_name(device: &IMMDevice) -> windows::core::Result<String> {
    let store = device.OpenPropertyStore(STGM_READ)?;
    let mut v = store.GetValue(&PKEY_Device_FriendlyName)?;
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
        let d = devices.Item(i)?;
        let Ok(name) = device_name(&d) else { continue };
        if !name.to_ascii_lowercase().contains("asiovadpro") {
            continue;
        }
        let p = d.GetId()?;
        let id = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        choices.push(Endpoint { name, id: id? });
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
    if device_name(&d)? != endpoint.name {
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
