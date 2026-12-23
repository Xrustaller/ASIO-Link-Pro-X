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
unsafe fn existing() -> windows::core::Result<Option<(Set, SP_DEVINFO_DATA)>> {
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
    Ok(found.map(|dev| (set, dev)))
}
fn root_instance(id: &str) -> bool {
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

unsafe fn register(previous: Option<&str>) -> windows::core::Result<(Set, SP_DEVINFO_DATA)> {
    let (name, flags) = match previous {
        Some(id) if root_instance(id) => (HSTRING::from(id), SETUP_DI_DEVICE_CREATION_FLAGS(0)),
        Some(_) => return Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into()),
        None => (HSTRING::from("MEDIA"), DICD_GENERATE_ID),
    };
    let set = Set(SetupDiCreateDeviceInfoList(Some(&MEDIA), None)?);
    let mut dev = info();
    SetupDiCreateDeviceInfoW(
        set.0,
        &name,
        &MEDIA,
        PCWSTR::null(),
        None,
        flags,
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
fn valid_inf(name: &str) -> bool {
    name.to_ascii_lowercase()
        .strip_prefix("oem")
        .and_then(|n| n.strip_suffix(".inf"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

unsafe fn driver_inf(set: &Set, dev: &SP_DEVINFO_DATA) -> windows::core::Result<String> {
    use windows::Win32::Devices::Properties::{DEVPKEY_Device_DriverInfPath, DEVPROP_TYPE_STRING};
    let mut kind = Default::default();
    let mut name = [0u16; 260];
    let bytes = std::slice::from_raw_parts_mut(name.as_mut_ptr().cast(), size_of_val(&name));
    SetupDiGetDevicePropertyW(
        set.0,
        dev,
        &DEVPKEY_Device_DriverInfPath,
        &mut kind,
        Some(bytes),
        None,
        0,
    )?;
    let name = String::from_utf16_lossy(name.split(|x| *x == 0).next().unwrap_or_default());
    if kind != DEVPROP_TYPE_STRING || !valid_inf(&name) {
        return Err(windows::Win32::Foundation::ERROR_INVALID_DATA.into());
    }
    Ok(name)
}

unsafe fn instance(set: &Set, dev: &SP_DEVINFO_DATA) -> windows::core::Result<String> {
    let mut id = [0u16; 256];
    SetupDiGetDeviceInstanceIdW(set.0, dev, Some(&mut id), None)?;
    Ok(String::from_utf16_lossy(
        id.split(|x| *x == 0).next().unwrap_or_default(),
    ))
}

unsafe fn store_inf(name: &str) -> windows::core::Result<HSTRING> {
    if !valid_inf(name) {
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
unsafe fn remove_tree(set: Set, dev: SP_DEVINFO_DATA) -> windows::core::Result<()> {
    let mut reboot = BOOL(0);
    DiUninstallDevice(Default::default(), set.0, &dev, 0, Some(&mut reboot))?;
    drop(set);
    if reboot.as_bool() {
        // Removal is pending, so the new driver has NOT been installed.
        return Err(windows::Win32::Foundation::ERROR_SUCCESS_RESTART_REQUIRED.into());
    }
    Ok(())
}

unsafe fn update(inf: &HSTRING, id: &str, verify_endpoints: bool) -> windows::core::Result<i32> {
    let mut reboot = BOOL(0);
    UpdateDriverForPlugAndPlayDevicesW(
        None,
        HW,
        inf,
        INSTALLFLAG_FORCE | INSTALLFLAG_NONINTERACTIVE,
        Some(&mut reboot),
    )?;
    if reboot.as_bool() {
        return Ok(3010);
    }
    for _ in 0..30 {
        if let Some((set, dev)) = existing()? {
            if instance(&set, &dev)? != id {
                return Ok(1168);
            }
            let mut status = CM_DEVNODE_STATUS_FLAGS(0);
            let mut problem = CM_PROB(0);
            if CM_Get_DevNode_Status(&mut status, &mut problem, dev.DevInst, 0) == CR_SUCCESS {
                if problem == CM_PROB_UNSIGNED_DRIVER {
                    return Ok(52);
                }
                if problem == CM_PROB_NEED_RESTART {
                    return Ok(3010);
                }
                if status.0 & (DN_STARTED.0 | DN_HAS_PROBLEM.0) == DN_STARTED.0 {
                    let active = store_inf(&driver_inf(&set, &dev)?)?;
                    let read = |path: &HSTRING| std::fs::read(path.to_os_string());
                    if !matches!((read(inf), read(&active)), (Ok(expected), Ok(bound)) if expected == bound)
                    {
                        return Ok(13);
                    }
                    if verify_endpoints
                        && !asio_link_host::vad::configured_layout().is_ok_and(|layout| {
                            asio_link_host::warm::verify_installed_layout(id, layout)
                        })
                    {
                        return Ok(21);
                    }
                    return Ok(0);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(1062)
}

// Roll back only the exact ASIOVADPRO instance recorded in Inno's private
// extraction directory. Never use a caller-supplied path as a driver source.
unsafe fn rollback(state: &std::path::Path) -> windows::core::Result<i32> {
    let Ok(data) = std::fs::read_to_string(state) else {
        return Ok(13);
    };
    let Some((id, old)) = data.split_once('\n') else {
        return Ok(13);
    };
    let previous = if old == "new" {
        None
    } else {
        Some(store_inf(old)?)
    };
    if let Some((set, dev)) = existing()? {
        if instance(&set, &dev)? != id {
            return Ok(1168);
        }
        if driver_inf(&set, &dev).is_ok_and(|name| name.eq_ignore_ascii_case(old)) {
            return Ok(0);
        }
        remove_tree(set, dev)?;
    }
    let Some(inf) = previous else {
        return Ok(0);
    };
    register(Some(id))?;
    let code = update(&inf, id, true)?;
    if code == 0 {
        let Some((set, dev)) = existing()? else {
            return Ok(1168);
        };
        if !driver_inf(&set, &dev)?.eq_ignore_ascii_case(old) {
            return Ok(13);
        }
    }
    Ok(code)
}

unsafe fn install(inf: &HSTRING, state: Option<&std::path::Path>) -> windows::core::Result<i32> {
    if let Some((set, dev)) = existing()? {
        let id = instance(&set, &dev)?;
        if let Some(path) = state {
            if !root_instance(&id) {
                return Ok(13);
            }
            let old = driver_inf(&set, &dev)?;
            store_inf(&old)?;
            if std::fs::write(path, format!("{id}\n{old}")).is_err() {
                return Ok(29);
            }
            remove_tree(set, dev)?;
            register(Some(&id))?;
        }
        return update(inf, &id, state.is_some());
    }
    let (set, mut dev) = register(None)?;
    let mut recorded = false;
    let result = (|| {
        let id = instance(&set, &dev)?;
        if let Some(path) = state {
            std::fs::write(path, format!("{id}\nnew")).map_err(|_| {
                windows::core::Error::from(windows::Win32::Foundation::ERROR_WRITE_FAULT)
            })?;
            recorded = true;
        }
        update(inf, &id, state.is_some())
    })();
    if !recorded && !matches!(result, Ok(0 | 3010)) {
        SetupDiRemoveDevice(set.0, &mut dev).ok()?;
    }
    result
}

unsafe fn discard(dir: &std::path::Path, name: &str) -> windows::core::Result<i32> {
    let path = store_inf(name)?;
    let stored = std::path::PathBuf::from(path.to_os_string());
    for (from, to) in [
        (stored.clone(), dir.join("asiovadpro.inf")),
        (
            stored.with_file_name("asiovadpro.sys"),
            dir.join("asiovadpro.sys"),
        ),
    ] {
        let (Ok(a), Ok(b)) = (std::fs::read(from), std::fs::read(to)) else {
            return Ok(13);
        };
        if a != b {
            return Ok(13);
        }
    }
    // Never force removal of a package another device has started using.
    SetupUninstallOEMInfW(&HSTRING::from(name), 0, None).ok()?;
    Ok(0)
}

unsafe fn prepare_package(dir: &std::path::Path, inf: &HSTRING) -> windows::core::Result<i32> {
    let mut dest = [0u16; 1024];
    if let Err(e) = SetupCopyOEMInfW(
        inf,
        PCWSTR::null(),
        SPOST_PATH,
        SP_COPY_NOOVERWRITE,
        Some(&mut dest),
        None,
        None,
    ) {
        // A package already in the store belongs to the previous installation.
        if e.code() == windows::Win32::Foundation::ERROR_FILE_EXISTS.to_hresult() {
            return Ok(0);
        }
        return Err(e);
    }
    let dest = String::from_utf16_lossy(dest.split(|x| *x == 0).next().unwrap_or_default());
    let name = dest.rsplit('\\').next().unwrap_or_default();
    if !valid_inf(name) {
        return Ok(13);
    }
    if std::fs::write(dir.join("vad-package.txt"), name).is_err() {
        discard(dir, name)?;
        return Ok(29);
    }
    Ok(0)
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
        Some("--install") => install(&inf, None),
        Some("--prepare-package") => prepare_package(&dir, &inf),
        Some("--discard-package") => match std::fs::read_to_string(dir.join("vad-package.txt")) {
            Ok(name) => discard(&dir, &name),
            Err(_) => Ok(13),
        },
        Some("--prepare-install") => install(&inf, Some(&dir.join("vad-state.txt"))),
        Some("--rollback") => rollback(&dir.join("vad-state.txt")),
        _ => Ok(87),
    }
}
fn main() {
    let code = unsafe { run() }.unwrap_or_else(|e| {
        if e.code() == windows::Win32::Foundation::ERROR_SUCCESS_RESTART_REQUIRED.to_hresult() {
            3011
        } else {
            e.code().0
        }
    });
    std::process::exit(code)
}
#[test]
fn only_restore_root_instances() {
    assert!(root_instance(r"ROOT\MEDIA\0000"));
    assert!(root_instance(r"root\*ASIOVADPRO\0001"));
    for bad in [
        "",
        r"PCI\MEDIA\0000",
        r"ROOT\\0001",
        r"ROOT\MEDIA\..\0",
        "ROOT\\MEDIA\\0000\n",
    ] {
        assert!(!root_instance(bad));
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
        assert!(valid_inf(name));
    }
    for name in [
        "oem.inf",
        "other.inf",
        "../oem3.inf",
        "oem1.inf.bak",
        r"C:\oem2.inf",
    ] {
        assert!(!valid_inf(name));
    }
}
