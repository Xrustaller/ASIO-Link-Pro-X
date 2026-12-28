//! x64 SetupAPI helper. Runs only from an explicit driver install.
use windows::{
    core::{w, BOOL, GUID, HSTRING, PCWSTR},
    Win32::{Devices::DeviceAndDriverInstallation::*, Foundation::ERROR_NO_MORE_ITEMS},
};
const MEDIA_CLASS: GUID = GUID::from_u128(0x4d36e96c_e325_11ce_bfc1_08002be10318);
const HARDWARE_ID: PCWSTR = w!("*ASIOVADPRO");
// Exit codes are consumed by InstallVad in AsioLinkRust.iss. A pending
// removal still needs another install, while a pending start does not.
mod exit_code {
    pub const PATH_NOT_FOUND: i32 = 3;
    pub const INVALID_DATA: i32 = 13;
    pub const LAYOUT_NOT_READY: i32 = 21;
    pub const WRITE_FAULT: i32 = 29;
    pub const UNSIGNED_DRIVER: i32 = 52;
    pub const INVALID_PARAMETER: i32 = 87;
    pub const DRIVER_NOT_STARTED: i32 = 1062;
    pub const INSTANCE_NOT_FOUND: i32 = 1168;
    pub const REBOOT_REQUIRED: i32 = 3010;
    pub const REMOVAL_PENDING: i32 = 3011;
}

struct DeviceInfoSet(HDEVINFO);
impl Drop for DeviceInfoSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn device_info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}

fn matches_id(ids: &[u16]) -> bool {
    ids.split(|c| *c == 0)
        .any(|s| String::from_utf16_lossy(s).eq_ignore_ascii_case("*ASIOVADPRO"))
}

unsafe fn find_device() -> windows::core::Result<Option<(DeviceInfoSet, SP_DEVINFO_DATA)>> {
    let devices = DeviceInfoSet(SetupDiGetClassDevsW(
        Some(&MEDIA_CLASS),
        PCWSTR::null(),
        None,
        DIGCF_PRESENT,
    )?);
    let mut found = None;
    for index in 0.. {
        let mut device = device_info();
        if let Err(e) = SetupDiEnumDeviceInfo(devices.0, index, &mut device) {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            return Err(e);
        }
        let mut ids = [0u16; 4096];
        let bytes = std::slice::from_raw_parts_mut(ids.as_mut_ptr().cast(), size_of_val(&ids));
        if SetupDiGetDeviceRegistryPropertyW(
            devices.0,
            &device,
            SPDRP_HARDWAREID,
            None,
            Some(bytes),
            None,
        )
        .is_ok()
            && matches_id(&ids)
        {
            if found.is_some() {
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::ERROR_DUP_NAME,
                ));
            }
            found = Some(device);
        }
    }
    Ok(found.map(|device| (devices, device)))
}

fn is_root_instance(id: &str) -> bool {
    let mut parts = id.split('\\');
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-&*".contains(&c))
    };
    parts.next().is_some_and(|s| s.eq_ignore_ascii_case("ROOT"))
        && parts.next().is_some_and(valid)
        && parts.next().is_some_and(valid)
        && parts.next().is_none()
}

unsafe fn register_device(
    previous: Option<&str>,
) -> windows::core::Result<(DeviceInfoSet, SP_DEVINFO_DATA)> {
    let (name, flags) = match previous {
        Some(id) if is_root_instance(id) => (HSTRING::from(id), SETUP_DI_DEVICE_CREATION_FLAGS(0)),
        Some(_) => return Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into()),
        None => (HSTRING::from("MEDIA"), DICD_GENERATE_ID),
    };
    let devices = DeviceInfoSet(SetupDiCreateDeviceInfoList(Some(&MEDIA_CLASS), None)?);
    let mut device = device_info();
    SetupDiCreateDeviceInfoW(
        devices.0,
        &name,
        &MEDIA_CLASS,
        PCWSTR::null(),
        None,
        flags,
        Some(&mut device),
    )?;
    // SPDRP_HARDWAREID is a MULTI_SZ. A second NUL ends the list.
    let ids: Vec<u8> = "*ASIOVADPRO\0\0"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    SetupDiSetDeviceRegistryPropertyW(devices.0, &mut device, SPDRP_HARDWAREID, Some(&ids))?;
    SetupDiCallClassInstaller(DIF_REGISTERDEVICE, devices.0, Some(&device))?;
    Ok((devices, device))
}

fn is_published_inf_name(name: &str) -> bool {
    name.to_ascii_lowercase()
        .strip_prefix("oem")
        .and_then(|n| n.strip_suffix(".inf"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

unsafe fn published_inf_name(
    devices: &DeviceInfoSet,
    device: &SP_DEVINFO_DATA,
) -> windows::core::Result<String> {
    use windows::Win32::Devices::Properties::{DEVPKEY_Device_DriverInfPath, DEVPROP_TYPE_STRING};
    let mut kind = Default::default();
    let mut name = [0u16; 260];
    let bytes = std::slice::from_raw_parts_mut(name.as_mut_ptr().cast(), size_of_val(&name));
    SetupDiGetDevicePropertyW(
        devices.0,
        device,
        &DEVPKEY_Device_DriverInfPath,
        &mut kind,
        Some(bytes),
        None,
        0,
    )?;
    let name = String::from_utf16_lossy(name.split(|x| *x == 0).next().unwrap_or_default());
    if kind != DEVPROP_TYPE_STRING || !is_published_inf_name(&name) {
        return Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into());
    }
    Ok(name)
}

unsafe fn instance_id(
    devices: &DeviceInfoSet,
    device: &SP_DEVINFO_DATA,
) -> windows::core::Result<String> {
    let mut id = [0u16; 256];
    SetupDiGetDeviceInstanceIdW(devices.0, device, Some(&mut id), None)?;
    Ok(String::from_utf16_lossy(
        id.split(|x| *x == 0).next().unwrap_or_default(),
    ))
}

unsafe fn driver_store_path(name: &str) -> windows::core::Result<HSTRING> {
    if !is_published_inf_name(name) {
        return Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into());
    }
    let mut path = [0u16; 1024];
    SetupGetInfDriverStoreLocationW(&HSTRING::from(name), None, PCWSTR::null(), &mut path, None)?;
    Ok(HSTRING::from_wide(
        path.split(|x| *x == 0).next().unwrap_or_default(),
    ))
}

// A forced INF update alone can leave the old per-endpoint channel formats
// in MMDevice. Remove the device tree, but retain its package for rollback.
unsafe fn remove_tree(
    devices: DeviceInfoSet,
    device: SP_DEVINFO_DATA,
) -> windows::core::Result<()> {
    let mut reboot = BOOL(0);
    DiUninstallDevice(Default::default(), devices.0, &device, 0, Some(&mut reboot))?;
    drop(devices);
    if reboot.as_bool() {
        // Removal is pending, so the new driver has NOT been installed.
        return Err(windows::Win32::Foundation::ERROR_SUCCESS_RESTART_REQUIRED.into());
    }
    Ok(())
}

unsafe fn bind_driver(
    inf: &HSTRING,
    id: &str,
    verify_endpoints: bool,
) -> windows::core::Result<i32> {
    let mut reboot = BOOL(0);
    UpdateDriverForPlugAndPlayDevicesW(
        None,
        HARDWARE_ID,
        inf,
        INSTALLFLAG_FORCE | INSTALLFLAG_NONINTERACTIVE,
        Some(&mut reboot),
    )?;
    if reboot.as_bool() {
        return Ok(exit_code::REBOOT_REQUIRED);
    }
    // PnP binds asynchronously. Check immediately, then wait 100 ms
    // between attempts while the device is starting.
    for _ in 0..30 {
        if let Some((devices, device)) = find_device()? {
            if instance_id(&devices, &device)? != id {
                return Ok(exit_code::INSTANCE_NOT_FOUND);
            }
            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            if CM_Get_DevNode_Status(&mut status, &mut problem, device.DevInst, 0) == CR_SUCCESS {
                if problem == CM_PROB_UNSIGNED_DRIVER {
                    return Ok(exit_code::UNSIGNED_DRIVER);
                }
                if problem == CM_PROB_NEED_RESTART {
                    return Ok(exit_code::REBOOT_REQUIRED);
                }
                if status.0 & (DN_STARTED.0 | DN_HAS_PROBLEM.0) == DN_STARTED.0 {
                    let active = driver_store_path(&published_inf_name(&devices, &device)?)?;
                    let read = |path: &HSTRING| std::fs::read(path.to_os_string());
                    if !matches!((read(inf), read(&active)), (Ok(expected), Ok(bound)) if expected == bound)
                    {
                        return Ok(exit_code::INVALID_DATA);
                    }
                    if verify_endpoints
                        && !asio_link_host::vad::configured_layout().is_ok_and(|layout| {
                            asio_link_host::warm::verify_installed_layout(id, layout)
                        })
                    {
                        return Ok(exit_code::LAYOUT_NOT_READY);
                    }
                    return Ok(0);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(exit_code::DRIVER_NOT_STARTED)
}

// Roll back only the exact ASIOVADPRO instance recorded in Inno's private
// extraction directory. Never use a caller-supplied path as a driver source.
unsafe fn rollback(state: &std::path::Path) -> windows::core::Result<i32> {
    let Ok(data) = std::fs::read_to_string(state) else {
        return Ok(exit_code::INVALID_DATA);
    };
    let Some((id, previous_name)) = data.split_once('\n') else {
        return Ok(exit_code::INVALID_DATA);
    };
    let previous = if previous_name == "new" {
        None
    } else {
        Some(driver_store_path(previous_name)?)
    };
    if let Some((devices, device)) = find_device()? {
        if instance_id(&devices, &device)? != id {
            return Ok(exit_code::INSTANCE_NOT_FOUND);
        }
        if published_inf_name(&devices, &device)
            .is_ok_and(|name| name.eq_ignore_ascii_case(previous_name))
        {
            return Ok(0);
        }
        remove_tree(devices, device)?;
    }
    let Some(inf) = previous else {
        return Ok(0);
    };
    register_device(Some(id))?;
    let code = bind_driver(&inf, id, true)?;
    if code == 0 {
        let Some((devices, device)) = find_device()? else {
            return Ok(exit_code::INSTANCE_NOT_FOUND);
        };
        if !published_inf_name(&devices, &device)?.eq_ignore_ascii_case(previous_name) {
            return Ok(exit_code::INVALID_DATA);
        }
    }
    Ok(code)
}

unsafe fn install(inf: &HSTRING, state: Option<&std::path::Path>) -> windows::core::Result<i32> {
    if let Some((devices, device)) = find_device()? {
        let id = instance_id(&devices, &device)?;
        if let Some(path) = state {
            if !is_root_instance(&id) {
                return Ok(exit_code::INVALID_DATA);
            }
            let previous_name = published_inf_name(&devices, &device)?;
            driver_store_path(&previous_name)?;
            if std::fs::write(path, format!("{id}\n{previous_name}")).is_err() {
                return Ok(exit_code::WRITE_FAULT);
            }
            remove_tree(devices, device)?;
            register_device(Some(&id))?;
        }
        return bind_driver(inf, &id, state.is_some());
    }
    let (devices, mut device) = register_device(None)?;
    let mut recorded = false;
    let result = (|| {
        let id = instance_id(&devices, &device)?;
        if let Some(path) = state {
            std::fs::write(path, format!("{id}\nnew")).map_err(|_| {
                windows::core::Error::from(windows::Win32::Foundation::ERROR_WRITE_FAULT)
            })?;
            recorded = true;
        }
        bind_driver(inf, &id, state.is_some())
    })();
    // Once the journal exists, Inno owns rollback and package cleanup.
    if !recorded && !matches!(result, Ok(0 | exit_code::REBOOT_REQUIRED)) {
        SetupDiRemoveDevice(devices.0, &mut device).ok()?;
    }
    result
}

unsafe fn discard_package(package_dir: &std::path::Path, name: &str) -> windows::core::Result<i32> {
    let path = driver_store_path(name)?;
    let stored = std::path::PathBuf::from(path.to_os_string());
    for (stored_file, packaged_file) in [
        (stored.clone(), package_dir.join("asiovadpro.inf")),
        (
            stored.with_file_name("asiovadpro.sys"),
            package_dir.join("asiovadpro.sys"),
        ),
    ] {
        let (Ok(stored_bytes), Ok(packaged_bytes)) =
            (std::fs::read(stored_file), std::fs::read(packaged_file))
        else {
            return Ok(exit_code::INVALID_DATA);
        };
        if stored_bytes != packaged_bytes {
            return Ok(exit_code::INVALID_DATA);
        }
    }
    // Never force removal of a package another device has started using.
    SetupUninstallOEMInfW(&HSTRING::from(name), 0, None).ok()?;
    Ok(0)
}

unsafe fn prepare_package(
    package_dir: &std::path::Path,
    inf: &HSTRING,
) -> windows::core::Result<i32> {
    let mut published_path = [0u16; 1024];
    if let Err(e) = SetupCopyOEMInfW(
        inf,
        PCWSTR::null(),
        SPOST_PATH,
        SP_COPY_NOOVERWRITE,
        Some(&mut published_path),
        None,
        None,
    ) {
        // A package already in the store belongs to the previous installation.
        if e.code() == windows::Win32::Foundation::ERROR_FILE_EXISTS.to_hresult() {
            return Ok(0);
        }
        return Err(e);
    }
    let published_path =
        String::from_utf16_lossy(published_path.split(|x| *x == 0).next().unwrap_or_default());
    let name = published_path.rsplit('\\').next().unwrap_or_default();
    if !is_published_inf_name(name) {
        return Ok(exit_code::INVALID_DATA);
    }
    if std::fs::write(package_dir.join("vad-package.txt"), name).is_err() {
        discard_package(package_dir, name)?;
        return Ok(exit_code::WRITE_FAULT);
    }
    Ok(0)
}

unsafe fn run() -> windows::core::Result<i32> {
    let Some(helper_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_owned()))
    else {
        return Ok(exit_code::PATH_NOT_FOUND);
    };
    let inf = HSTRING::from(helper_dir.join("asiovadpro.inf").as_os_str());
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
        Some("--install") => install(&inf, None),
        Some("--prepare-package") => prepare_package(&helper_dir, &inf),
        Some("--discard-package") => {
            match std::fs::read_to_string(helper_dir.join("vad-package.txt")) {
                Ok(name) => discard_package(&helper_dir, &name),
                Err(_) => Ok(exit_code::INVALID_DATA),
            }
        }
        Some("--prepare-install") => install(&inf, Some(&helper_dir.join("vad-state.txt"))),
        Some("--rollback") => rollback(&helper_dir.join("vad-state.txt")),
        _ => Ok(exit_code::INVALID_PARAMETER),
    }
}

fn main() {
    let code = unsafe { run() }.unwrap_or_else(|e| {
        if e.code() == windows::Win32::Foundation::ERROR_SUCCESS_RESTART_REQUIRED.to_hresult() {
            exit_code::REMOVAL_PENDING
        } else {
            e.code().0
        }
    });
    std::process::exit(code)
}

#[test]
fn only_restore_root_instances() {
    assert!(is_root_instance(r"ROOT\MEDIA\0000"));
    assert!(is_root_instance(r"root\*ASIOVADPRO\0001"));
    for bad in [
        "",
        r"PCI\MEDIA\0000",
        r"ROOT\\0001",
        r"ROOT\MEDIA\..\0",
        "ROOT\\MEDIA\\0000\n",
    ] {
        assert!(!is_root_instance(bad));
    }
}

#[test]
fn exact_hardware_id() {
    let test = |s: &str| matches_id(&s.encode_utf16().collect::<Vec<_>>());
    assert!(test("other\0*asiovadpro\0\0"));
    assert!(!test("*ASIOVADPRO2\0\0"));
    assert!(!test("ASIOVADPRO\0\0"));
}

#[test]
fn restrict_rollback_to_published_inf_names() {
    for name in ["oem0.inf", "OEM113.INF"] {
        assert!(is_published_inf_name(name));
    }
    for name in [
        "oem.inf",
        "other.inf",
        "../oem3.inf",
        "oem1.inf.bak",
        r"C:\oem2.inf",
    ] {
        assert!(!is_published_inf_name(name));
    }
}
