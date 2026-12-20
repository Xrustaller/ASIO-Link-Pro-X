//! x64 SetupAPI helper. Runs only from an explicit driver install.
use windows::{
    core::{w, BOOL, GUID, HSTRING, PCWSTR},
    Win32::{Devices::DeviceAndDriverInstallation::*, Foundation::ERROR_NO_MORE_ITEMS},
};
const MEDIA: GUID = GUID::from_u128(0x4d36e96c_e325_11ce_bfc1_08002be10318);
const HW: PCWSTR = w!("*ASIOVADPRO");
struct Set(HDEVINFO);
impl Drop for Set {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}
fn info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}
fn matches_id(ids: &[u16]) -> bool {
    ids.split(|c| *c == 0)
        .any(|s| String::from_utf16_lossy(s).eq_ignore_ascii_case("*ASIOVADPRO"))
}
unsafe fn existing() -> windows::core::Result<Option<SP_DEVINFO_DATA>> {
    let set = Set(SetupDiGetClassDevsW(
        Some(&MEDIA),
        PCWSTR::null(),
        None,
        DIGCF_PRESENT,
    )?);
    let mut found = None;
    for index in 0.. {
        let mut dev = info();
        if let Err(e) = SetupDiEnumDeviceInfo(set.0, index, &mut dev) {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            return Err(e);
        }
        let mut ids = [0u16; 4096];
        let bytes = std::slice::from_raw_parts_mut(ids.as_mut_ptr().cast(), size_of_val(&ids));
        if SetupDiGetDeviceRegistryPropertyW(set.0, &dev, SPDRP_HARDWAREID, None, Some(bytes), None)
            .is_ok()
            && matches_id(&ids)
        {
            if found.is_some() {
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::ERROR_DUP_NAME,
                ));
            }
            found = Some(dev);
        }
    }
    Ok(found)
}
unsafe fn register() -> windows::core::Result<(Set, SP_DEVINFO_DATA)> {
    let set = Set(SetupDiCreateDeviceInfoList(Some(&MEDIA), None)?);
    let mut dev = info();
    SetupDiCreateDeviceInfoW(
        set.0,
        w!("MEDIA"),
        &MEDIA,
        PCWSTR::null(),
        None,
        DICD_GENERATE_ID,
        Some(&mut dev),
    )?;
    let ids: Vec<u8> = "*ASIOVADPRO\0\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    SetupDiSetDeviceRegistryPropertyW(set.0, &mut dev, SPDRP_HARDWAREID, Some(&ids))?;
    SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set.0, Some(&dev))?;
    Ok((set, dev))
}
unsafe fn run() -> windows::core::Result<i32> {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_owned()))
    else {
        return Ok(3);
    };
    let inf = HSTRING::from(dir.join("asiovadpro.inf").as_os_str());
    match std::env::args().nth(1).as_deref() {
        Some("--stage") => {
            SetupCopyOEMInfW(
                &inf,
                PCWSTR::null(),
                SPOST_PATH,
                SP_COPY_STYLE(0),
                None,
                None,
                None,
            )?;
            Ok(0)
        }
        Some("--install") => {
            let mut created = if existing()?.is_none() {
                Some(register()?)
            } else {
                None
            };
            let mut reboot = BOOL(0);
            let result = UpdateDriverForPlugAndPlayDevicesW(
                None,
                HW,
                &inf,
                INSTALLFLAG_FORCE | INSTALLFLAG_NONINTERACTIVE,
                Some(&mut reboot),
            );
            if let Err(e) = result {
                if let Some((set, dev)) = &mut created {
                    let _ = SetupDiRemoveDevice(set.0, dev);
                }
                return Err(e);
            }
            if reboot.as_bool() {
                return Ok(3010);
            }
            let mut failure = 1062;
            for _ in 0..30 {
                if let Some(dev) = existing()? {
                    let mut status = CM_DEVNODE_STATUS_FLAGS(0);
                    let mut problem = CM_PROB(0);
                    if CM_Get_DevNode_Status(&mut status, &mut problem, dev.DevInst, 0)
                        == CR_SUCCESS
                    {
                        if problem == CM_PROB_UNSIGNED_DRIVER {
                            failure = 52;
                            break;
                        }
                        if problem == CM_PROB_NEED_RESTART {
                            return Ok(3010);
                        }
                        if status.0 & (DN_STARTED.0 | DN_HAS_PROBLEM.0) == DN_STARTED.0 {
                            return Ok(0);
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if let Some((set, dev)) = &mut created {
                let _ = SetupDiRemoveDevice(set.0, dev);
            }
            Ok(failure)
        }
        _ => Ok(87),
    }
}
fn main() {
    let code = unsafe { run() }.unwrap_or_else(|e| e.code().0);
    std::process::exit(code)
}
#[test]
fn exact_hardware_id() {
    let test = |s: &str| matches_id(&s.encode_utf16().collect::<Vec<_>>());
    assert!(test("other\0*asiovadpro\0\0"));
    assert!(!test("*ASIOVADPRO2\0\0"));
    assert!(!test("ASIOVADPRO\0\0"));
}
