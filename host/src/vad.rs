//! ASIOVADPRO x64, DLL 1800286f0..180029190 and SYS 140001008.
//! Discovery reads SetupAPI and the service layout. Opening is always explicit.
use asio_link_core::{
    wdm::{HEADER, RESPONSE},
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
    sync::Mutex,
};
use windows::{
    core::{w, GUID, PCWSTR},
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::{ERROR_IO_PENDING, HANDLE},
        System::{
            Registry::*,
            Threading::{CreateEventW, ResetEvent},
            IO::*,
        },
    },
};

const CLASS: GUID = GUID::from_u128(0x5b722bf8_f0ab_47ee_b9c8_8d61d31375a2);
const VERSION: u32 = 0x131ca6d;
pub(crate) const ATTACH: u32 = 0x9c402410;
pub(crate) const DETACH: u32 = 0x9c402414;
pub(crate) const START: u32 = 0x9c402420;
pub(crate) const STOP: u32 = 0x9c402424;
pub(crate) const TRANSFER: u32 = 0x9c402428;
#[derive(Debug, PartialEq, Eq)]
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
type Result<T> = std::result::Result<T, Fault>;
struct Set(HDEVINFO);
impl Drop for Set {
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
        let set = Set(SetupDiGetClassDevsW(
            Some(&CLASS),
            PCWSTR::null(),
            None,
            DIGCF_DEVICEINTERFACE,
        )?);
        let mut dev = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        SetupDiEnumDeviceInfo(set.0, 0, &mut dev)?;
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        SetupDiEnumDeviceInterfaces(set.0, Some(&dev), &CLASS, 0, &mut iface)?;
        let mut detail = [0u32; 520];
        detail[0] = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        SetupDiGetDeviceInterfaceDetailW(
            set.0,
            &iface,
            Some(detail.as_mut_ptr().cast()),
            size_of_val(&detail) as u32,
            None,
            None,
        )?;
        let chars = std::slice::from_raw_parts(
            detail.as_ptr().add(1).cast::<u16>(),
            (detail.len() - 1) * 2,
        );
        let n = chars
            .iter()
            .position(|&x| x == 0)
            .filter(|n| *n > 0)
            .ok_or(Fault::Layout)?;
        Ok(Discovery {
            path: OsString::from_wide(&chars[..n]),
            layout,
        })
    }
}
pub(crate) trait Port: Send {
    fn invoke(&mut self, code: u32, data: &mut [u8], output: bool) -> Result<usize>;
}
struct WindowsPort {
    file: File,
    event: OwnedHandle,
}
impl Port for WindowsPort {
    fn invoke(&mut self, code: u32, data: &mut [u8], output: bool) -> Result<usize> {
        let size = u32::try_from(data.len()).map_err(|_| Fault::Packet)?;
        let ptr = data.as_mut_ptr().cast();
        let handle = HANDLE(self.file.as_raw_handle());
        let mut op = OVERLAPPED {
            hEvent: HANDLE(self.event.as_raw_handle()),
            ..Default::default()
        };
        let mut done = 0;
        unsafe {
            ResetEvent(op.hEvent)?;
            // Keep the packet and OVERLAPPED alive until completion even if
            // the request did not complete inline on this Windows version.
            if let Err(e) = DeviceIoControl(
                handle,
                code,
                Some(ptr),
                size,
                output.then_some(ptr),
                if output { size } else { 0 },
                Some(&mut done),
                Some(&mut op),
            ) {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    return Err(e.into());
                }
            }
            GetOverlappedResult(handle, &op, &mut done, true)?;
        }
        Ok(done as usize)
    }
}
fn command(port: &mut dyn Port, code: u32) -> Result<()> {
    let mut b = [0u8; 12];
    b[..4].copy_from_slice(&VERSION.to_le_bytes());
    b[4..8].copy_from_slice(&std::process::id().to_le_bytes());
    let len = port.invoke(code, &mut b, code == ATTACH)?;
    if code == ATTACH {
        if len != 12 || b[..4] != VERSION.to_le_bytes() {
            return Err(Fault::Version);
        }
        if b[8..] != [0; 4] {
            return Err(Fault::Busy);
        }
    }
    Ok(())
}
struct Connection {
    port: Box<dyn Port>,
    running: bool,
}
pub(crate) struct Link(Mutex<Connection>);
impl Link {
    pub(crate) fn open() -> Result<(LegacyDeviceLayout, Self)> {
        let d = discover()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(3)
            .custom_flags(0x40000080)
            .open(d.path)
            .map_err(|e| {
                Fault::System(
                    windows::core::HRESULT::from(windows::core::WIN32_ERROR(
                        e.raw_os_error().unwrap_or(1) as u32,
                    ))
                    .0,
                )
            })?;
        let event = unsafe {
            OwnedHandle::from_raw_handle(CreateEventW(None, true, false, PCWSTR::null())?.0)
        };
        Ok((
            d.layout,
            Self::attach(Box::new(WindowsPort { file, event }))?,
        ))
    }
    pub(crate) fn attach(mut port: Box<dyn Port>) -> Result<Self> {
        command(&mut *port, ATTACH)?;
        Ok(Self(Mutex::new(Connection {
            port,
            running: false,
        })))
    }
    pub(crate) fn start(&self) -> Result<()> {
        let mut c = self.0.lock().map_err(|_| Fault::Busy)?;
        if !c.running {
            command(&mut *c.port, START)?;
            c.running = true
        }
        Ok(())
    }
    pub(crate) fn stop(&self) -> Result<()> {
        let mut c = self.0.lock().map_err(|_| Fault::Busy)?;
        if c.running {
            command(&mut *c.port, STOP)?;
            c.running = false
        }
        Ok(())
    }
    pub(crate) fn exchange(&self, b: &mut [u8]) -> Option<usize> {
        if b.len() < HEADER {
            return None;
        }
        let field = |pos: usize| u32::from_le_bytes(b[pos..pos + 4].try_into().unwrap()) as usize;
        if field(4) != b.len() - HEADER || field(0).checked_mul(128) != Some(field(4)) {
            return None;
        }
        let expected = match field(16) {
            0 => b.len(),
            1 | 2 => HEADER,
            _ => return None,
        };
        let mut c = self.0.try_lock().ok()?;
        if !c.running {
            return None;
        }
        let n = c.port.invoke(TRANSFER, b, true).ok()?;
        // SYS reports the entire copied prefix. Injected transports use
        // RESPONSE for the 0x3c4 status area only. Never accept partial PCM.
        if n != expected {
            return None;
        }
        Some(RESPONSE)
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        let c = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
        if c.running {
            let _ = command(&mut *c.port, STOP);
        }
        let _ = command(&mut *c.port, DETACH);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    struct Fake {
        log: Arc<Mutex<Vec<u32>>>,
        fault: u32,
    }
    impl Port for Fake {
        fn invoke(&mut self, code: u32, b: &mut [u8], output: bool) -> Result<usize> {
            self.log.lock().unwrap().push(code);
            assert_eq!(output, matches!(code, ATTACH | TRANSFER));
            if code == TRANSFER {
                let n = if b[16] == 0 { b.len() } else { HEADER };
                return Ok(if self.fault == TRANSFER { n - 1 } else { n });
            }
            assert_eq!(b.len(), 12);
            assert_eq!(&b[..4], &VERSION.to_le_bytes());
            assert_eq!(&b[4..8], &std::process::id().to_le_bytes());
            assert_eq!(&b[8..], &[0; 4]);
            if self.fault == code {
                return Err(Fault::System(-1));
            }
            if code == ATTACH {
                match self.fault {
                    1 => b[8] = 1,
                    2 => b[0] = 0,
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
            let mut b = vec![0; HEADER + 128 * 256];
            b[..4].copy_from_slice(&256u32.to_le_bytes());
            b[4..8].copy_from_slice(&32768u32.to_le_bytes());
            assert_eq!(link.exchange(&mut b), None);
            link.start().unwrap();
            link.start().unwrap();
            for dir in [0, 1, 2] {
                b[16] = dir;
                assert_eq!(link.exchange(&mut b), (fail == 0).then_some(RESPONSE));
            }
            b[16] = 3;
            assert_eq!(link.exchange(&mut b), None);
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
