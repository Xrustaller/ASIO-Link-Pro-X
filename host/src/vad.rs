//! ASIOVADPRO x64, DLL 1800286f0..180029190 and SYS 140001008.
//! Discovery reads SetupAPI and the service layout. Opening is always explicit.
mod guard;
mod pending;
mod recovery;
pub(crate) use recovery::Recovery;

use asio_link_core::{
    wdm::{HEADER, RESPONSE, TRANSFER_FRAME_BYTES},
    LegacyDeviceLayout,
};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use windows::{
    core::{w, GUID, PCWSTR},
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::{
            FreeLibrary, ERROR_IO_PENDING, ERROR_TIMEOUT, HANDLE, HMODULE, WAIT_OBJECT_0,
        },
        System::{
            LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS},
            Registry::*,
            Threading::{
                CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait,
                FreeLibraryWhenCallbackReturns, ResetEvent, SetThreadpoolWait, WaitForSingleObject,
                PTP_CALLBACK_INSTANCE, PTP_WAIT,
            },
            IO::*,
        },
    },
};

const CLASS: GUID = GUID::from_u128(0x5b722bf8_f0ab_47ee_b9c8_8d61d31375a2);
// Control IOCTLs exchange three DWORDs: protocol version, process ID and
// the driver's ownership result. The version is independent of our release.
const VERSION: u32 = 0x131ca6d;
const COMMAND_BYTES: usize = 3 * size_of::<u32>();
const CANCEL_GRACE_MS: u32 = 2;
const CONTROL_TIMEOUT_MS: u32 = 250;
pub(crate) const ATTACH: u32 = 0x9c402410;
pub(crate) const DETACH: u32 = 0x9c402414;
pub(crate) const START: u32 = 0x9c402420;
pub(crate) const STOP: u32 = 0x9c402424;
pub(crate) const TRANSFER: u32 = 0x9c402428;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    System(i32),
    Layout,
    Version,
    Busy,
    Packet,
}

impl From<windows::core::Error> for Fault {
    fn from(e: windows::core::Error) -> Self {
        Self::System(e.code().0)
    }
}

impl From<std::io::Error> for Fault {
    fn from(error: std::io::Error) -> Self {
        let code = windows::core::WIN32_ERROR(error.raw_os_error().unwrap_or(1) as u32);
        Self::System(code.to_hresult().0)
    }
}

type Result<T> = std::result::Result<T, Fault>;
struct DeviceInfoSet(HDEVINFO);
impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

pub struct Discovery {
    path: OsString,
    pub layout: LegacyDeviceLayout,
}

fn setting(name: PCWSTR) -> Result<u32> {
    let mut value = 0u32;
    let mut len = 4;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\CurrentControlSet\\Services\\asiovadpro"),
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut len),
        )
        .ok()?;
    }
    Ok(value)
}

pub fn configured_layout() -> Result<LegacyDeviceLayout> {
    LegacyDeviceLayout::from_settings(setting(w!("NumDevices"))?, setting(w!("NumChannels"))?)
        .ok_or(Fault::Layout)
}

pub fn discover() -> Result<Discovery> {
    let layout = configured_layout()?;
    unsafe {
        let set = DeviceInfoSet(SetupDiGetClassDevsW(
            Some(&CLASS),
            PCWSTR::null(),
            None,
            DIGCF_DEVICEINTERFACE | DIGCF_PRESENT,
        )?);
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        SetupDiEnumDeviceInterfaces(set.0, None, &CLASS, 0, &mut interface)?;
        let mut detail = [0u32; 520];
        detail[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        SetupDiGetDeviceInterfaceDetailW(
            set.0,
            &interface,
            Some(detail.as_mut_ptr().cast()),
            size_of_val(&detail) as u32,
            None,
            None,
        )?;
        // DevicePath follows the DWORD cbSize. The x64 struct size also
        // includes the first UTF-16 character and trailing padding.
        let chars = std::slice::from_raw_parts(
            detail.as_ptr().add(1).cast::<u16>(),
            (detail.len() - 1) * 2,
        );
        let path_len = chars
            .iter()
            .position(|&x| x == 0)
            .filter(|path_len| *path_len > 0)
            .ok_or(Fault::Layout)?;
        Ok(Discovery {
            path: OsString::from_wide(&chars[..path_len]),
            layout,
        })
    }
}

/// Cumulative native audio requests for this port. START, STOP and other
/// control calls are excluded. Cancellation may race successful completion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransferWaits {
    pub pending: u64,
    pub timeouts: u64,
    pub cancel_requests: u64,
    pub retired: u64,
    /// Time inside DeviceIoControl before success, failure or ERROR_IO_PENDING.
    pub max_submit_us: u64,
    pub slow_transfers: u64,
    pub guarded: bool,
}

/// Per ASIO session. A pending attempt does not suspend ASIO or its clients.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecoveryStatus {
    pub reconnecting: bool,
    /// False once the port is attached, even while the first block is being checked.
    pub offline: bool,
    pub attempts: u64,
    pub recovered: u64,
    pub last_error: Option<Fault>,
}

pub(crate) trait Port: Send {
    fn waits(&self) -> TransferWaits {
        TransferWaits::default()
    }

    fn prepare(&mut self, _bytes: usize, _period: Duration) -> Result<()> {
        Ok(())
    }

    /// Only TRANSFER belongs to an ASIO block. Control commands run outside it.
    fn invoke(&mut self, code: u32, data: &mut [u8], block_start: Option<Instant>)
        -> Result<usize>;

    fn guarded_transfer(
        &mut self,
        data: &mut [u8],
        block: Instant,
        deadline: Instant,
    ) -> Result<usize> {
        if Instant::now() >= deadline {
            return Err(Fault::Busy);
        }
        self.invoke(TRANSFER, data, Some(block))
    }
}

// Only one request per port. Keep both kernel-visible addresses stable even
// when cancellation outlives the session that submitted the packet.
struct Request {
    file: File,
    event: OwnedHandle,
    op: Box<std::cell::UnsafeCell<OVERLAPPED>>,
    packet: Vec<u8>,
}

// SAFETY: the Link mutex serializes access. The only other owner is the
// completion callback, which takes exclusive ownership of a late transfer.
unsafe impl Send for Request {}

struct WindowsPort {
    request: Option<Request>,
    pending: pending::Transfer,
    waits: TransferWaits,
    period: Duration,
}

// Allow quick asynchronous completions in the current block. Two transfers
// can consume at most a quarter of the period together. Leave the last eighth
// for output conversion and never spin for a full millisecond on large buffers.
fn probe_budget(period: Duration, elapsed: Duration) -> Duration {
    let slice = period / 8;
    (period - slice)
        .saturating_sub(elapsed)
        .min(slice)
        .min(Duration::from_micros(200))
}

impl Request {
    fn new(file: File) -> Result<Self> {
        let event = unsafe {
            OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null())?.0)
        };
        let op = OVERLAPPED {
            hEvent: HANDLE(event.as_raw_handle()),
            ..Default::default()
        };
        Ok(Self {
            file,
            event,
            op: Box::new(std::cell::UnsafeCell::new(op)),
            packet: vec![0; COMMAND_BYTES],
        })
    }

    fn cancel(&self) {
        unsafe {
            let _ = CancelIoEx(self.handle(), Some(self.op.get()));
        }
    }

    fn signalled(&self, timeout_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.event(), timeout_ms) == WAIT_OBJECT_0 }
    }

    fn completed_in_block(
        &self,
        block_start: Instant,
        period: Duration,
        limit: Option<Instant>,
    ) -> bool {
        if self.signalled(0) {
            return true;
        }
        let now = Instant::now();
        // A guarded request shares one deadline with the worker wake-up.
        let deadline = limit.unwrap_or_else(|| {
            now + probe_budget(period, now.saturating_duration_since(block_start))
        });
        while Instant::now() < deadline {
            std::hint::spin_loop();
            if self.signalled(0) {
                return true;
            }
        }
        false
    }

    // CancelIoEx can race a successful completion. Only a signalled event
    // permits reuse of the packet, even when cancellation itself succeeded.
    fn cancel_or_retire(self, cancel: fn(&Self)) -> Option<Self> {
        cancel(&self);
        if self.signalled(CANCEL_GRACE_MS) {
            Some(self)
        } else {
            self.retire();
            None
        }
    }

    fn event(&self) -> HANDLE {
        HANDLE(self.event.as_raw_handle())
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.file.as_raw_handle())
    }

    // A cancelled IRP can still be writing to the packet. Release it only
    // after Windows signals completion, without blocking a thread or DAW unload.
    fn retire(self) {
        type Pending = (Request, HMODULE);
        unsafe extern "system" fn complete(
            instance: PTP_CALLBACK_INSTANCE,
            ctx: *mut std::ffi::c_void,
            wait: PTP_WAIT,
            _: u32,
        ) {
            let pending = Box::from_raw(ctx.cast::<Pending>());
            FreeLibraryWhenCallbackReturns(instance, pending.1);
            CloseThreadpoolWait(wait);
            drop(pending);
        }
        unsafe {
            let event = self.event();
            let mut module = HMODULE::default();
            // The host can be linked into a dynamically unloaded ASIO DLL.
            // If cleanup cannot be scheduled, retaining the request is safer
            // than freeing memory still owned by the kernel.
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                PCWSTR(complete as *const () as *const u16),
                &mut module,
            )
            .is_err()
            {
                std::mem::forget(self);
                return;
            }
            let ctx = Box::into_raw(Box::new((self, module))).cast();
            match CreateThreadpoolWait(Some(complete), Some(ctx), None) {
                Ok(wait) => SetThreadpoolWait(wait, Some(event), None),
                Err(_) => {
                    let _ = FreeLibrary(module);
                }
            }
        }
    }
}

impl WindowsPort {
    fn new(request: Request) -> Result<Self> {
        Ok(Self {
            request: Some(request),
            pending: pending::Transfer::new()?,
            waits: TransferWaits::default(),
            period: Duration::ZERO,
        })
    }

    #[cfg(test)]
    fn wait_pending(&mut self, block: Option<Instant>, cancel: fn(&Request)) -> Result<()> {
        self.wait_pending_until(block, cancel, None)
    }

    fn wait_pending_until(
        &mut self,
        block: Option<Instant>,
        cancel: fn(&Request),
        limit: Option<Instant>,
    ) -> Result<()> {
        let request = self.request.as_ref().ok_or(Fault::Busy)?;
        if let Some(started) = block {
            self.waits.pending = self.waits.pending.saturating_add(1);
            if request.completed_in_block(started, self.period, limit) {
                return Ok(());
            }
            // The caller's block ends here. Only our private packet remains
            // with Windows, never the ASIO buffers or the graph lock.
            self.pending.submit(self.request.take().unwrap(), cancel);
            return Err(Fault::Busy);
        }
        if request.signalled(CONTROL_TIMEOUT_MS) {
            return Ok(());
        }
        self.request = self.request.take().unwrap().cancel_or_retire(cancel);
        Err(Fault::System(ERROR_TIMEOUT.to_hresult().0))
    }

    fn ready_request(&mut self, control: bool) -> Result<&mut Request> {
        if self.request.is_none() {
            self.request = self.pending.reclaim(control, &mut self.waits);
        }
        self.request.as_mut().ok_or(Fault::Busy)
    }
}

impl Port for WindowsPort {
    fn waits(&self) -> TransferWaits {
        self.waits
    }

    fn prepare(&mut self, bytes: usize, period: Duration) -> Result<()> {
        let request = self.ready_request(true)?;
        request.packet.resize(bytes.max(COMMAND_BYTES), 0);
        self.period = period;
        Ok(())
    }

    fn invoke(&mut self, code: u32, data: &mut [u8], block: Option<Instant>) -> Result<usize> {
        self.submit(code, data, block, None)
    }

    fn guarded_transfer(
        &mut self,
        data: &mut [u8],
        block: Instant,
        deadline: Instant,
    ) -> Result<usize> {
        self.submit(TRANSFER, data, Some(block), Some(deadline))
    }
}

impl WindowsPort {
    fn submit(
        &mut self,
        code: u32,
        data: &mut [u8],
        block: Option<Instant>,
        deadline: Option<Instant>,
    ) -> Result<usize> {
        debug_assert_eq!(code == TRANSFER, block.is_some());
        let output = matches!(code, ATTACH | TRANSFER);
        let size = u32::try_from(data.len()).map_err(|_| Fault::Packet)?;
        let request = self.ready_request(code != TRANSFER)?;
        request
            .packet
            .get_mut(..data.len())
            .ok_or(Fault::Packet)?
            .copy_from_slice(data);
        let packet_ptr = request.packet.as_mut_ptr().cast();
        let handle = request.handle();
        let overlapped = request.op.get();
        let mut done = 0;
        unsafe {
            ResetEvent(request.event())?;
            *overlapped = OVERLAPPED {
                hEvent: request.event(),
                ..Default::default()
            };
            let submitted = block.map(|_| Instant::now());
            // Preparing a large MIX packet can outlive its block. Check again
            // here, immediately before the operation becomes visible to SYS.
            if matches!((submitted, deadline), (Some(now), Some(end)) if now >= end) {
                return Err(Fault::Busy);
            }
            let result = DeviceIoControl(
                handle,
                code,
                Some(packet_ptr),
                size,
                output.then_some(packet_ptr),
                if output { size } else { 0 },
                Some(&mut done),
                Some(overlapped),
            );
            if let Some(submitted) = submitted {
                self.waits.max_submit_us = self
                    .waits
                    .max_submit_us
                    .max(submitted.elapsed().as_micros() as u64);
            }
            if let Err(e) = result {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(e.into());
                }
                self.wait_pending_until(block, Request::cancel, deadline)?;
            }
            GetOverlappedResult(handle, overlapped, &mut done, false)?;
        }
        let returned_bytes = done as usize;
        if output && returned_bytes <= data.len() {
            data[..returned_bytes]
                .copy_from_slice(&self.request.as_ref().unwrap().packet[..returned_bytes]);
        }
        Ok(returned_bytes)
    }
}

fn command(port: &mut dyn Port, code: u32) -> Result<()> {
    let mut packet = [0u8; COMMAND_BYTES];
    packet[..4].copy_from_slice(&VERSION.to_le_bytes());
    packet[4..8].copy_from_slice(&std::process::id().to_le_bytes());
    let returned_bytes = port.invoke(code, &mut packet, None)?;
    if code == ATTACH {
        if returned_bytes != COMMAND_BYTES || packet[..4] != VERSION.to_le_bytes() {
            return Err(Fault::Version);
        }
        if packet[8..] != [0; 4] {
            return Err(Fault::Busy);
        }
    }
    Ok(())
}

struct Connection {
    port: Box<dyn Port>,
    state: StreamState,
}

#[derive(PartialEq, Eq)]
enum StreamState {
    Stopped,
    Running,
    // The driver may still own the previous stream. Retry STOP or reopen
    // the port before another START, never report this session as running.
    StopFailed,
}

// Only explicitly reopenable ports participate in automatic recovery. In
// particular, an injected transport must never fall back to physical hardware.
type OpenedPort = (LegacyDeviceLayout, Box<dyn Port>);
type Opener = Arc<dyn Fn(u32, usize) -> Result<OpenedPort> + Send + Sync>;

/// Carries only the expected WDM layout and how to rediscover the device.
/// A new ASIO format must not inherit a worker, handle or pending packet.
#[derive(Clone)]
pub struct WdmRestart {
    pub(crate) layout: LegacyDeviceLayout,
    pub(crate) was_online: bool,
    open: Opener,
}

impl WdmRestart {
    pub(crate) fn into_link(self) -> Link {
        Link {
            connection: Mutex::new(None),
            opener: Some(self.open),
        }
    }
}

pub(crate) struct Link {
    connection: Mutex<Option<Connection>>,
    opener: Option<Opener>,
}

impl Link {
    #[cfg(test)]
    pub(crate) fn adaptive_probe(port: Box<dyn Port>) -> Result<Self> {
        Self::attach(Box::new(guard::Guard::adaptive_probe(port)?))
    }

    pub(crate) fn open() -> Result<(LegacyDeviceLayout, Self)> {
        let (layout, port) = Self::open_port()?;
        Ok((
            layout,
            Self::attach(port)?.with_opener(|_, _| Self::open_port()),
        ))
    }

    fn open_port() -> Result<OpenedPort> {
        let interface = discover()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .custom_flags(0x40000080) // FILE_FLAG_OVERLAPPED | FILE_ATTRIBUTE_NORMAL
            .open(interface.path)?;
        let port = WindowsPort::new(Request::new(file)?)?;
        let guarded = guard::Guard::native(Box::new(port))?;
        Ok((interface.layout, Box::new(guarded)))
    }

    pub(crate) fn with_opener(
        mut self,
        open: impl Fn(u32, usize) -> Result<OpenedPort> + Send + Sync + 'static,
    ) -> Self {
        self.opener = Some(Arc::new(open));
        self
    }

    pub(crate) fn waits(&self) -> Option<TransferWaits> {
        Some(self.connection.try_lock().ok()?.as_ref()?.port.waits())
    }

    pub(crate) fn prepare(&self, frames: usize, rate: f64) -> Result<()> {
        // A WDM outage can outlive a real ASIO buffer or rate change. The
        // recovery worker will prepare the missing port at the new format.
        if let Some(connection) = self.connection.lock().map_err(|_| Fault::Busy)?.as_mut() {
            connection.prepare(frames, rate)?;
        }
        Ok(())
    }

    pub(crate) fn attach(port: Box<dyn Port>) -> Result<Self> {
        Ok(Self {
            connection: Mutex::new(Some(Connection::attach(port)?)),
            opener: None,
        })
    }

    pub(crate) fn start(&self) -> Result<()> {
        if let Some(connection) = self.connection.lock().map_err(|_| Fault::Busy)?.as_mut() {
            connection.start()?;
        }
        Ok(())
    }

    pub(crate) fn stop(&self) -> Result<()> {
        // A recovery worker owns and closes the old connection while offline.
        if let Some(connection) = self.connection.lock().map_err(|_| Fault::Busy)?.as_mut() {
            connection.stop()?;
        }
        Ok(())
    }

    pub(crate) fn exchange(&self, packet: &mut [u8], block_start: Instant) -> Option<usize> {
        if packet.len() < HEADER {
            return None;
        }
        let field =
            |pos: usize| u32::from_le_bytes(packet[pos..pos + 4].try_into().unwrap()) as usize;
        let frames = field(0);
        let payload_bytes = field(4);
        if payload_bytes != packet.len() - HEADER
            || frames.checked_mul(TRANSFER_FRAME_BYTES) != Some(payload_bytes)
        {
            return None;
        }
        // Only a normal read returns the PCM payload as well as the header.
        let expected = match field(16) {
            0 => packet.len(),
            1 | 2 => HEADER,
            _ => return None,
        };
        let mut guard = self.connection.try_lock().ok()?;
        let connection = guard.as_mut()?;
        if connection.state != StreamState::Running {
            return None;
        }
        let returned_bytes = connection
            .port
            .invoke(TRANSFER, packet, Some(block_start))
            .ok()?;
        // SYS reports the entire copied prefix. Injected transports use
        // RESPONSE for the 0x3c4 status area only. Never accept partial PCM.
        if returned_bytes != expected {
            return None;
        }
        Some(RESPONSE)
    }
}

impl Connection {
    fn attach(mut port: Box<dyn Port>) -> Result<Self> {
        command(&mut *port, ATTACH)?;
        Ok(Self {
            port,
            state: StreamState::Stopped,
        })
    }

    fn prepare(&mut self, frames: usize, rate: f64) -> Result<()> {
        let bytes = frames
            .checked_mul(TRANSFER_FRAME_BYTES)
            .and_then(|n| n.checked_add(HEADER))
            .ok_or(Fault::Packet)?;
        let period =
            Duration::try_from_secs_f64(frames as f64 / rate).map_err(|_| Fault::Packet)?;
        self.port.prepare(bytes, period)
    }

    fn start(&mut self) -> Result<()> {
        match self.state {
            StreamState::Running => return Ok(()),
            StreamState::StopFailed => return Err(Fault::Busy),
            StreamState::Stopped => {}
        }
        command(&mut *self.port, START)?;
        self.state = StreamState::Running;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        if self.state != StreamState::Stopped {
            self.state = StreamState::StopFailed;
            command(&mut *self.port, STOP)?;
            self.state = StreamState::Stopped;
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.stop();
        let _ = command(&mut *self.port, DETACH);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        sync::Arc,
        time::{Duration, Instant},
    };

    fn begin_read(port: &mut WindowsPort) {
        use windows::Win32::Storage::FileSystem::ReadFile;
        let request = port.ready_request(false).unwrap();
        unsafe {
            ResetEvent(request.event()).unwrap();
            *request.op.get() = OVERLAPPED {
                hEvent: request.event(),
                ..Default::default()
            };
            let result = ReadFile(
                request.handle(),
                Some(&mut request.packet),
                None,
                Some(request.op.get()),
            );
            assert_eq!(result.unwrap_err().code(), ERROR_IO_PENDING.to_hresult());
        }
    }

    // A real overlapped pipe read exercises the same Windows completion and
    // cancellation machinery without touching the installed audio driver.
    pub(super) fn pending_read() -> (WindowsPort, File) {
        use windows::Win32::{Storage::FileSystem::*, System::Pipes::*};
        let name = format!(r"\\.\pipe\asio-test-{:?}", GUID::new().unwrap());
        unsafe {
            let server = CreateNamedPipeW(
                &windows::core::HSTRING::from(&name),
                PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            );
            assert!(!server.is_invalid());
            let file = File::from_raw_handle(server.0);
            let writer = OpenOptions::new().write(true).open(name).unwrap();
            let mut port = WindowsPort::new(Request::new(file).unwrap()).unwrap();
            begin_read(&mut port);
            (port, writer)
        }
    }

    fn await_completion(port: &mut WindowsPort) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while port.ready_request(false).is_err() && port.waits().retired == 0 {
            assert!(Instant::now() < deadline, "pending request not reclaimed");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn pending_budget_respects_rate_buffer_and_time_already_spent() {
        for rate in [44_100, 48_000, 96_000, 192_000] {
            for frames in [32, 64, 256, 512, 2048] {
                let period = Duration::from_secs_f64(frames as f64 / rate as f64);
                let budget = probe_budget(period, Duration::ZERO);
                assert!(budget > Duration::ZERO && budget <= period / 8);
                assert!(budget <= Duration::from_micros(200));
                let before_output = period - period / 8;
                assert_eq!(probe_budget(period, before_output), Duration::ZERO);
                assert_eq!(probe_budget(period, period), Duration::ZERO);
                let left = Duration::from_micros(5);
                assert_eq!(probe_budget(period, before_output - left), left);
            }
        }
    }

    #[test]
    fn completed_io_counts_only_pending_audio_requests() {
        for code in [STOP, TRANSFER] {
            let (mut port, mut writer) = pending_read();
            writer.write_all(&[1; COMMAND_BYTES]).unwrap();
            assert!(port.request.as_ref().unwrap().signalled(1000));
            port.wait_pending((code == TRANSFER).then(Instant::now), Request::cancel)
                .unwrap();
            assert_eq!(
                port.waits(),
                TransferWaits {
                    pending: u64::from(code == TRANSFER),
                    ..Default::default()
                }
            );
        }
    }

    #[test]
    fn late_reply_is_discarded_before_next_block() {
        let (mut port, mut writer) = pending_read();
        for n in 1..=8 {
            if n > 1 {
                begin_read(&mut port);
            }
            assert_eq!(
                port.wait_pending(Some(Instant::now()), Request::cancel),
                Err(Fault::Busy)
            );
            let mut audio = [0x33; COMMAND_BYTES];
            assert_eq!(
                port.invoke(TRANSFER, &mut audio, Some(Instant::now())),
                Err(Fault::Busy)
            );
            assert_eq!(audio, [0x33; COMMAND_BYTES]);
            writer.write_all(&[0x11; COMMAND_BYTES]).unwrap();
            await_completion(&mut port);

            // A new block must have its own completion and payload.
            begin_read(&mut port);
            assert!(!port.request.as_ref().unwrap().signalled(0));
            writer.write_all(&[n; COMMAND_BYTES]).unwrap();
            assert!(port.request.as_ref().unwrap().signalled(1000));
            port.wait_pending(Some(Instant::now()), Request::cancel)
                .unwrap();
            assert_eq!(port.request.as_ref().unwrap().packet, [n; COMMAND_BYTES]);
        }
        assert_eq!(
            port.waits(),
            TransferWaits {
                pending: 16,
                ..Default::default()
            }
        );
    }

    #[test]
    fn control_can_reclaim_a_transfer_before_resizing() {
        let (mut port, _writer) = pending_read();
        assert_eq!(
            port.wait_pending(Some(Instant::now()), Request::cancel),
            Err(Fault::Busy)
        );
        port.prepare(
            HEADER + 64 * TRANSFER_FRAME_BYTES,
            Duration::from_secs_f64(64. / 48000.),
        )
        .unwrap();
        assert_eq!(port.waits().cancel_requests, 1);
        assert_eq!(
            port.request.as_ref().unwrap().packet.len(),
            HEADER + 64 * TRANSFER_FRAME_BYTES
        );
        assert!(port.request.as_ref().unwrap().signalled(0));
    }

    #[test]
    fn stalled_read_is_cancelled() {
        use windows::Win32::Foundation::ERROR_OPERATION_ABORTED;
        let (mut port, _writer) = pending_read();
        assert_eq!(
            port.wait_pending(Some(Instant::now()), Request::cancel),
            Err(Fault::Busy)
        );
        await_completion(&mut port);
        assert_eq!(port.waits().pending, 1);
        assert_eq!(port.waits().timeouts, 1);
        assert_eq!(port.waits().cancel_requests, 1);
        assert_eq!(port.waits().retired, u64::from(port.request.is_none()));
        if let Some(req) = port.request {
            let mut done = 0;
            let err = unsafe { GetOverlappedResult(req.handle(), req.op.get(), &mut done, false) }
                .unwrap_err();
            assert_eq!(err.code(), ERROR_OPERATION_ABORTED.to_hresult());
        }
    }

    #[test]
    fn blocked_cancellation_does_not_hold_the_audio_thread() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static ENTERED: AtomicBool = AtomicBool::new(false);
        static RELEASE: AtomicBool = AtomicBool::new(false);

        fn slow_cancel(request: &Request) {
            ENTERED.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(3);
            while !RELEASE.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            request.cancel();
            ENTERED.store(false, Ordering::Release);
        }

        let (mut port, _writer) = pending_read();
        assert_eq!(
            port.wait_pending(Some(Instant::now()), slow_cancel),
            Err(Fault::Busy)
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ENTERED.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..1024 {
            assert!(matches!(port.ready_request(false), Err(Fault::Busy)));
        }
        assert!(ENTERED.load(Ordering::Acquire));
        RELEASE.store(true, Ordering::Release);
        await_completion(&mut port);
        assert_eq!(port.waits().timeouts, 1);
        assert_eq!(port.waits().cancel_requests, 1);
    }

    #[test]
    fn late_audio_completion_cannot_reuse_the_replacement_port() {
        let (mut stalled, mut old_writer) = pending_read();
        // Model a driver that ignores cancellation past the audio timeout.
        // Keep the original request outstanding while opening its replacement.
        assert_eq!(
            stalled.wait_pending(Some(Instant::now()), |_| {}),
            Err(Fault::Busy)
        );
        await_completion(&mut stalled);
        assert_eq!(
            stalled.waits(),
            TransferWaits {
                pending: 1,
                timeouts: 1,
                cancel_requests: 1,
                retired: 1,
                ..Default::default()
            }
        );
        assert_eq!(stalled.prepare(12, Duration::ZERO), Err(Fault::Busy));
        drop(stalled);

        let (mut current, mut writer) = pending_read();
        old_writer.write_all(&[0x11; 12]).unwrap();
        assert!(!current.request.as_ref().unwrap().signalled(0));
        writer.write_all(&[0x22; 12]).unwrap();
        assert!(current.request.as_ref().unwrap().signalled(1000));
        current
            .wait_pending(Some(Instant::now()), Request::cancel)
            .unwrap();
        assert_eq!(current.request.as_ref().unwrap().packet, [0x22; 12]);
        assert_eq!(
            current.waits(),
            TransferWaits {
                pending: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    fn delayed_completion_survives_port_shutdown() {
        let (port, mut writer) = pending_read();
        use windows::Win32::UI::WindowsAndMessaging::*;
        // Simulate a STOP that ignores cancellation and completes only after
        // the control window has resumed processing messages.
        struct Stalled(WindowsPort);
        impl Port for Stalled {
            fn invoke(
                &mut self,
                code: u32,
                data: &mut [u8],
                block: Option<Instant>,
            ) -> Result<usize> {
                if self.0.request.is_some() {
                    assert_eq!(code, STOP);
                    let result = self.0.wait_pending(block, |_| {});
                    assert_eq!(self.0.waits(), TransferWaits::default());
                    result?;
                    unreachable!();
                }
                self.0.invoke(code, data, block)
            }
        }
        let link = Link {
            connection: Mutex::new(Some(Connection {
                port: Box::new(Stalled(port)),
                state: StreamState::Running,
            })),
            opener: None,
        };
        unsafe {
            let win = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .unwrap();
            let start = Instant::now();
            PostMessageW(Some(win), WM_APP, Default::default(), Default::default()).unwrap();
            assert_eq!(
                link.stop(),
                Err(Fault::System(ERROR_TIMEOUT.to_hresult().0))
            );
            assert_eq!(link.stop(), Err(Fault::Busy));
            assert_eq!(link.start(), Err(Fault::Busy));
            drop(link);
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, Some(win), WM_APP, WM_APP, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
            DestroyWindow(win).unwrap();
            assert!(start.elapsed() < Duration::from_secs(1));
        }
        std::thread::sleep(Duration::from_millis(40));
        writer.write_all(&[1; 12]).unwrap();
        // Completion must eventually close the server handle.
        let until = Instant::now() + Duration::from_secs(3);
        while writer.write_all(&[2]).is_ok() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    struct Fake {
        log: Arc<Mutex<Vec<u32>>>,
        fault: u32,
    }

    impl Port for Fake {
        fn invoke(
            &mut self,
            code: u32,
            packet: &mut [u8],
            block: Option<Instant>,
        ) -> Result<usize> {
            self.log.lock().unwrap().push(code);
            assert_eq!(block.is_some(), code == TRANSFER);
            if code == TRANSFER {
                let returned_bytes = if packet[16] == 0 {
                    packet.len()
                } else {
                    HEADER
                };
                return Ok(if self.fault == TRANSFER {
                    returned_bytes - 1
                } else {
                    returned_bytes
                });
            }
            assert_eq!(packet.len(), 12);
            assert_eq!(&packet[..4], &VERSION.to_le_bytes());
            assert_eq!(&packet[4..8], &std::process::id().to_le_bytes());
            assert_eq!(&packet[8..], &[0; 4]);
            if self.fault == code {
                return Err(Fault::System(-1));
            }
            if code == ATTACH {
                match self.fault {
                    1 => packet[8] = 1,
                    2 => packet[0] = 0,
                    3 => return Ok(8),
                    _ => (),
                }
                return Ok(12);
            }
            Ok(0)
        }
    }

    fn fake(fault: u32) -> (Result<Link>, Arc<Mutex<Vec<u32>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        (
            Link::attach(Box::new(Fake {
                log: log.clone(),
                fault,
            })),
            log,
        )
    }

    #[test]
    fn foreign_owner_and_wrong_version_are_never_detached() {
        for (f, error) in [
            (1, Fault::Busy),
            (2, Fault::Version),
            (3, Fault::Version),
            (ATTACH, Fault::System(-1)),
        ] {
            let (result, log) = fake(f);
            assert_eq!(result.err(), Some(error));
            assert_eq!(*log.lock().unwrap(), [ATTACH]);
        }
    }

    #[test]
    fn start_error_and_cleanup() {
        let (link, log) = fake(START);
        let link = link.unwrap();
        assert_eq!(link.start(), Err(Fault::System(-1)));
        drop(link);
        assert_eq!(*log.lock().unwrap(), [ATTACH, START, DETACH]);
    }

    #[test]
    fn packet_length_lifecycle_and_retry() {
        for fail in [0, TRANSFER] {
            let (link, log) = fake(fail);
            let link = link.unwrap();
            let mut packet = vec![0; HEADER + 128 * 256];
            packet[..4].copy_from_slice(&256u32.to_le_bytes());
            packet[4..8].copy_from_slice(&32768u32.to_le_bytes());
            assert_eq!(link.exchange(&mut packet, Instant::now()), None);
            link.start().unwrap();
            link.start().unwrap();
            for dir in [0, 1, 2] {
                packet[16] = dir;
                assert_eq!(
                    link.exchange(&mut packet, Instant::now()),
                    (fail == 0).then_some(RESPONSE)
                );
            }
            packet[16] = 3;
            assert_eq!(link.exchange(&mut packet, Instant::now()), None);
            link.stop().unwrap();
            link.stop().unwrap();
            link.start().unwrap();
            drop(link);
            assert_eq!(
                *log.lock().unwrap(),
                [ATTACH, START, TRANSFER, TRANSFER, TRANSFER, STOP, START, STOP, DETACH]
            );
        }
    }
}
