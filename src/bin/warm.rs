use std::time::{Duration, Instant};
use windows::Win32::{
    Devices::FunctionDiscovery::PKEY_Device_FriendlyName,
    Media::Audio::*,
    System::Com::{StructuredStorage::*, *},
};

unsafe fn name(device: &IMMDevice) -> windows::core::Result<String> {
    let store = device.OpenPropertyStore(STGM_READ)?;
    let mut v = store.GetValue(&PKEY_Device_FriendlyName)?;
    let p = PropVariantToStringAlloc(&v);
    let _ = PropVariantClear(&mut v);
    let p = p?;
    let s = p.to_string();
    CoTaskMemFree(Some(p.0.cast()));
    Ok(s?)
}
unsafe fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
    let mut found = Vec::new();
    for i in 0..devices.GetCount()? {
        let device = devices.Item(i)?;
        let label = name(&device)?;
        if !label.to_ascii_lowercase().contains("asiovadpro") {
            continue;
        }
        println!("{label}");
        if args
            .first()
            .is_some_and(|s| label.to_lowercase().contains(&s.to_lowercase()))
        {
            found.push(device);
        }
    }
    if args.is_empty() {
        return Ok(());
    }
    if args[0].is_empty() || found.len() != 1 || args.len() > 2 {
        return Err(
            "Specify one unique ASIOVADPRO device name and optional duration in seconds".into(),
        );
    }
    let seconds = args
        .get(1)
        .map(|s| s.parse::<u64>())
        .transpose()?
        .unwrap_or(60);
    if seconds == 0 {
        return Err("Duration must be positive".into());
    }
    let client: IAudioClient = found[0].Activate(CLSCTX_ALL, None)?;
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
    let start = Instant::now();
    println!(
        "Silent shared stream: {}, {frames} frames, {seconds}s",
        name(&found[0])?
    );
    let mut empty = 0;
    while start.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(5));
        let pending = client.GetCurrentPadding()?;
        if pending == 0 {
            empty += 1;
        }
        fill(
            frames
                .checked_sub(pending)
                .ok_or("Invalid buffer padding")?,
        )?;
    }
    client.Stop()?;
    println!("Empty buffer observations: {empty}");
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = run();
        CoUninitialize();
        result
    }
}
