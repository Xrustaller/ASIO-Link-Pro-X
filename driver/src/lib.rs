//! Unregistered x64 COM server for NullAsio and explicitly supplied IASIO backends.
//! The caller owns its COM reference and serializes control operations.
//! Only position queries are required during a time callback.
#![cfg(all(windows, target_arch = "x86_64"))]
use asio_link_core::null_asio::{self as backend, Error, NullAsio};
use asio_link_host::{Bridge, Error as HostError};
use std::{
    ffi::c_void,
    ptr::{self, null_mut},
    sync::{
        atomic::{AtomicU32, Ordering::SeqCst},
        Mutex, MutexGuard,
    },
};
type Ptr = *mut c_void;
type Guid = [u8; 16];
// Separate development CLSID {67472D87-A356-4A76-9F4F-2397B0659D52}.
const CLASS: Guid = [
    0x87, 0x2d, 0x47, 0x67, 0x56, 0xa3, 0x76, 0x4a, 0x9f, 0x4f, 0x23, 0x97, 0xb0, 0x65, 0x9d, 0x52,
];
// {7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC} is the desktop client only.
const DESKTOP: Guid = [
    0xf6, 0x54, 0x8e, 0x7a, 0x54, 0xfd, 0x64, 0x44, 0x91, 0xe0, 0xe8, 0x4b, 0x6b, 0x5f, 0xb0, 0xac,
];
const UNKNOWN: Guid = [0, 0, 0, 0, 0, 0, 0, 0, 192, 0, 0, 0, 0, 0, 0, 70];
const FACTORY: Guid = [1, 0, 0, 0, 0, 0, 0, 0, 192, 0, 0, 0, 0, 0, 0, 70];
const POINTER: i32 = 0x80004003u32 as i32;
const INTERFACE: i32 = 0x80004002u32 as i32;
const INVALID: i32 = Error::InvalidParameter as i32;
static LIVE: AtomicU32 = AtomicU32::new(0);
static LOCKS: AtomicU32 = AtomicU32::new(0);
#[link(name = "winmm")]
extern "system" {
    fn timeGetTime() -> u32;
    fn timeSetEvent(
        delay: u32,
        res: u32,
        callback: unsafe extern "system" fn(u32, u32, usize, usize, usize),
        user: usize,
        flags: u32,
    ) -> u32;
    fn timeKillEvent(id: u32) -> u32;
}
type Switch = unsafe extern "system" fn(Ptr, i32, i32) -> Ptr;
#[repr(C)]
struct Callbacks {
    buffer: Ptr,
    rate: Ptr,
    message: Ptr,
    time: Option<Switch>,
}
#[repr(C)]
struct Clock {
    index: i32,
    channel: i32,
    group: i32,
    current: i32,
    name: [u8; 32],
}
struct State {
    driver: NullAsio,
    callback: Option<Switch>,
    timer: u32,
}
#[repr(C)]
struct Object {
    table: *const Ptr,
    refs: AtomicU32,
    is_factory: bool,
    desktop: bool,
    primary: bool,
    setup_needed: bool,
    hosted: Option<Bridge>,
    peer: Option<peer_asio::Device>,
    state: Mutex<State>,
}
type This = *mut Object;
impl Object {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}
fn status(r: backend::Result<()>) -> i32 {
    r.err().map_or(0, |e| e as i32)
}
unsafe fn make(factory: bool, iid: *const Guid, out: *mut Ptr) -> i32 {
    if out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    if iid.is_null() {
        return POINTER;
    }
    if *iid != UNKNOWN && *iid != if factory { FACTORY } else { CLASS } {
        return INTERFACE;
    }
    let table = if factory {
        FACTORY_TABLE.0.as_ptr()
    } else {
        DRIVER_TABLE.0.as_ptr()
    };
    let obj = Box::new(Object {
        table,
        refs: AtomicU32::new(1),
        is_factory: factory,
        desktop: false,
        primary: false,
        setup_needed: false,
        hosted: None,
        peer: None,
        state: Mutex::new(State {
            driver: NullAsio::default(),
            callback: None,
            timer: 0,
        }),
    });
    LIVE.fetch_add(1, SeqCst);
    *out = Box::into_raw(obj).cast();
    0
}

fn mapped(result: Result<(), HostError>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(HostError::Driver(_, code)) => code,
        Err(HostError::Allocation) => -994,
        Err(HostError::InvalidConfig) => INVALID,
        Err(HostError::Unsupported(_)) => -1000,
        _ => -997,
    }
}
macro_rules! backend_call{
 ($obj:expr,$slot:expr,$ret:ty $(,$ty:ty=>$arg:expr)*)=>{{
 let raw=$obj.raw();
 let table=*(raw as *const *const Ptr);
 let f:unsafe extern "system" fn(Ptr,$($ty),*)->$ret=std::mem::transmute(*table.add($slot));
 f(raw,$($arg),*)
 }}
}
/// Developer entry point, no COM activation or registration.
/// # Safety
/// device must be a live x64 IASIO interface on the owner thread. Profile
/// points to a readable OAS block. Caller owns the returned COM reference
/// and must serialize lifecycle operations outside audio callbacks.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateHosted(
    device: Ptr,
    profile: *const u8,
    len: usize,
    channels: i32,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    if device.is_null()
        || profile.is_null()
        || len != asio_link_core::oas::PROFILE_SIZE
        || channels <= 0
    {
        return INVALID;
    }
    let Ok(profile) =
        asio_link_core::oas::Profile::parse(std::slice::from_raw_parts(profile, len).to_vec())
    else {
        return INVALID;
    };
    let Ok(bridge) = Bridge::new(device, profile, channels as usize) else {
        return INVALID;
    };
    let code = make(false, &CLASS, out);
    if code == 0 {
        (*(*out as This)).hosted = Some(bridge);
    }
    code
}
/// Hosted stream with an injected synchronous packet transport.
/// # Safety
/// Same conditions as AsioLinkCreateHosted. send must remain callable until
/// final Release and must use the packet only for the duration of a call.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateWithTransport(
    device: Ptr,
    profile: *const u8,
    len: usize,
    channels: i32,
    devices: u32,
    send: Option<asio_link_host::Transfer>,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    let Some(send) = send else { return INVALID };
    let Some(layout) = packet_layout(devices) else {
        return INVALID;
    };
    let code = AsioLinkCreateHosted(device, profile, len, channels, out);
    if code == 0 {
        if let Some(h) = (*(*out as This)).hosted.as_mut() {
            h.transport(layout, send);
        }
    }
    code
}
/// # Safety
/// Standard COM DllGetClassObject pointers, valid through return.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    id: *const Guid,
    iid: *const Guid,
    out: *mut Ptr,
) -> i32 {
    if id.is_null() || out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    if *id != CLASS && *id != DESKTOP {
        return 0x80040111u32 as i32;
    }
    let rc = make(true, iid, out);
    if rc == 0 {
        (*(*out as This)).desktop = *id == DESKTOP;
    }
    rc
}
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> i32 {
    (LIVE.load(SeqCst) != 0 || LOCKS.load(SeqCst) != 0) as i32
}
unsafe extern "system" fn query(p: This, iid: *const Guid, out: *mut Ptr) -> i32 {
    if iid.is_null() || out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    if *iid != UNKNOWN
        && *iid
            != if (*p).is_factory {
                FACTORY
            } else if (*p).desktop {
                DESKTOP
            } else {
                CLASS
            }
    {
        return INTERFACE;
    }
    add_ref(p);
    *out = p.cast();
    0
}
unsafe extern "system" fn add_ref(p: This) -> u32 {
    (*p).refs.fetch_add(1, SeqCst) + 1
}
unsafe extern "system" fn release(p: This) -> u32 {
    let n = (*p).refs.fetch_sub(1, SeqCst) - 1;
    if n == 0 {
        if !(*p).is_factory && (*p).hosted.is_none() {
            if let Some(d) = &(*p).peer {
                d.release_buffers();
            } else {
                stop(p);
            }
        }
        drop(Box::from_raw(p));
        LIVE.fetch_sub(1, SeqCst);
    }
    n
}
unsafe extern "system" fn create_instance(
    factory: This,
    outer: Ptr,
    iid: *const Guid,
    out: *mut Ptr,
) -> i32 {
    if !outer.is_null() {
        if !out.is_null() {
            *out = null_mut()
        }
        return 0x80040110u32 as i32;
    }
    if (*factory).desktop {
        if out.is_null() || iid.is_null() {
            return POINTER;
        }
        *out = null_mut();
        if *iid != DESKTOP && *iid != UNKNOWN {
            return INTERFACE;
        }
        let inv = match asio_link_host::invite::Invite::current() {
            Ok(inv) => inv,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Enumeration is side-effect free. Start the companion only at IASIO::init.
                let rc = make(false, &CLASS, out);
                if rc == 0 {
                    let obj = &mut *(*out as This);
                    obj.desktop = true;
                    obj.primary = true;
                }
                return rc;
            }
            Err(_) => return 0x80040111u32 as i32,
        };
        let b = inv.profile.into_bytes();
        let rc = peer_asio::AsioLinkCreateMultiClient(
            &inv.key,
            inv.channels,
            inv.frames,
            inv.rate,
            b.as_ptr(),
            b.len(),
            out,
        );
        if rc != 0 {
            return 0x80004005u32 as i32;
        }
        (*(*out as This)).desktop = true;
        return 0;
    }
    make(false, iid, out)
}
unsafe extern "system" fn lock_server(_: This, lock: i32) -> i32 {
    if lock != 0 {
        LOCKS.fetch_add(1, SeqCst);
    } else {
        let _ = LOCKS.try_update(SeqCst, SeqCst, |x| x.checked_sub(1));
    }
    0
}
unsafe extern "system" fn init(p: This, window: Ptr) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,3,i32,Ptr=>window);
    }

    if (*p).primary {
        return daw::init(p);
    }
    (*p).state().driver.init();
    1
}
unsafe fn text(dst: *mut u8, s: &str) {
    if !dst.is_null() {
        ptr::copy_nonoverlapping(s.as_ptr(), dst, s.len());
        *dst.add(s.len()) = 0;
    }
}
unsafe extern "system" fn name(p: This, dst: *mut u8) {
    if (*p).desktop {
        text(dst, "ASIO Link Pro X");
        return;
    }
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,4,(),*mut u8=>dst);
    }

    text(dst, backend::NAME)
}
unsafe extern "system" fn version(p: This) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h, 5, i32).max(2);
    }

    2
}
unsafe extern "system" fn error(p: This, dst: *mut u8) {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,6,(),*mut u8=>dst);
    }

    if (*p).setup_needed {
        text(
            dst,
            "Start ASIO in ASIO Link Pro X, then retry opening the device.",
        );
        return;
    }
    text(dst, (*p).state().driver.take_error())
}
unsafe extern "system" fn tick(id: u32, _: u32, user: usize, _: usize, _: usize) {
    let obj = &*(user as This);
    let (cb, index) = {
        let mut s = obj.state();
        if s.timer != id {
            return;
        }
        let (Some(cb), Some(index)) = (s.callback, s.driver.poll(timeGetTime())) else {
            return;
        };
        (cb, index)
    };
    cb(null_mut(), index, 1);
    let mut s = obj.state();
    if s.timer == id {
        s.driver.complete()
    }
}
unsafe extern "system" fn start(p: This) -> i32 {
    if let Some(h) = &(*p).hosted {
        return mapped(h.start());
    }

    let mut s = (*p).state();
    if s.driver.running() {
        return 0;
    }
    if let Err(e) = s.driver.start(timeGetTime()) {
        return e as i32;
    }
    // TIME_PERIODIC | TIME_KILL_SYNCHRONOUS, as in 0x18000c6d0.
    s.timer = timeSetEvent(1, 1, tick, p as usize, 0x101);
    if s.timer == 0 {
        return status(s.driver.timer_failed());
    }
    0
}
unsafe extern "system" fn stop(p: This) -> i32 {
    if let Some(h) = &(*p).hosted {
        return mapped(h.stop());
    }

    let (timer, result) = {
        let mut s = (*p).state();
        (std::mem::take(&mut s.timer), s.driver.stop())
    };
    // Must not hold state across the synchronous callback barrier.
    if timer != 0 {
        timeKillEvent(timer);
    }
    status(result)
}
unsafe extern "system" fn channels(p: This, a: *mut i32, b: *mut i32) -> i32 {
    if let Some(h) = &(*p).hosted {
        return {
            if a.is_null() || b.is_null() {
                return INVALID;
            }
            *a = h.count();
            *b = h.count();
            0
        };
    }

    if a.is_null() || b.is_null() {
        return INVALID;
    }
    *a = 0;
    *b = 0;
    0
}
unsafe extern "system" fn latency(p: This, a: *mut i32, b: *mut i32) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,10,i32,*mut i32=>a,*mut i32=>b);
    }

    if a.is_null() || b.is_null() {
        return INVALID;
    }
    *a = (*p).state().driver.latency();
    *b = *a;
    0
}
unsafe extern "system" fn sizes(
    p: This,
    a: *mut i32,
    b: *mut i32,
    c: *mut i32,
    d: *mut i32,
) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,11,i32,*mut i32=>a,*mut i32=>b,*mut i32=>c,*mut i32=>d);
    }

    let Ok(values) = backend::sizes((*p).state().driver.rate()) else {
        return Error::NoClock as i32;
    };
    for (dst, v) in [a, b, c, d].into_iter().zip(values) {
        if dst.is_null() {
            return INVALID;
        }
        *dst = v;
    }
    0
}
unsafe extern "system" fn can_rate(p: This, hz: f64) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,12,i32,f64=>hz);
    }

    status(backend::sizes(hz).map(|_| ()))
}
unsafe extern "system" fn rate(p: This, out: *mut f64) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,13,i32,*mut f64=>out);
    }

    if out.is_null() {
        return INVALID;
    }
    *out = (*p).state().driver.rate();
    0
}
unsafe extern "system" fn set_rate(p: This, hz: f64) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,14,i32,f64=>hz);
    }

    status((*p).state().driver.set_rate(hz))
}
unsafe extern "system" fn clocks(p: This, out: *mut Clock, count: *mut i32) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,15,i32,*mut Clock=>out,*mut i32=>count);
    }

    if out.is_null() || count.is_null() || *count < 1 {
        return INVALID;
    }
    *count = 1;
    *out = Clock {
        index: 0,
        channel: 0,
        group: 0,
        current: 1,
        name: [0; 32],
    };
    text((*out).name.as_mut_ptr(), backend::CLOCK);
    0
}
unsafe extern "system" fn clock(p: This, index: i32) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,16,i32,i32=>index);
    }

    status((*p).state().driver.set_clock(index))
}
unsafe extern "system" fn position(
    p: This,
    samples: *mut [u32; 2],
    timestamp: *mut [u32; 2],
) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,17,i32,*mut [u32;2]=>samples,*mut [u32;2]=>timestamp);
    }

    if samples.is_null() || timestamp.is_null() {
        return INVALID;
    }
    let (n, t) = (*p).state().driver.position();
    *samples = [(n >> 32) as u32, n as u32];
    *timestamp = [(t >> 32) as u32, t as u32];
    0
}
unsafe extern "system" fn channel(p: This, info: Ptr) -> i32 {
    if let Some(h) = &(*p).hosted {
        return h.info(info.cast());
    }

    0
}
unsafe extern "system" fn create(
    p: This,
    ptr: Ptr,
    n: i32,
    frames: i32,
    callbacks: *const Callbacks,
) -> i32 {
    if let Some(h) = &(*p).hosted {
        return mapped(h.create(ptr.cast(), n, frames, callbacks.cast()));
    }

    if callbacks.is_null() || (*callbacks).time.is_none() {
        return INVALID;
    }
    let mut s = (*p).state();
    if let Err(e) = s.driver.create(frames) {
        return e as i32;
    }
    s.callback = (*callbacks).time;
    0
}
unsafe extern "system" fn dispose(p: This) -> i32 {
    if let Some(h) = &(*p).hosted {
        return mapped(h.dispose());
    }

    if (*p).state().driver.running() {
        stop(p);
    }
    let mut s = (*p).state();
    s.callback = None;
    status(s.driver.dispose())
}
unsafe extern "system" fn panel(p: This) -> i32 {
    if (*p).primary {
        return if daw::show() { 0 } else { -997 };
    }
    if let Some(h) = &(*p).hosted {
        return backend_call!(h, 21, i32);
    }
    0
}
unsafe extern "system" fn ok(_: This) -> i32 {
    0
}
unsafe extern "system" fn future(p: This, selector: i32, opt: Ptr) -> i32 {
    if let Some(h) = &(*p).hosted {
        return backend_call!(h,22,i32,i32=>selector,Ptr=>opt);
    }

    INVALID
}
// Function addresses only. The arrays have static storage and are never mutated.
struct Table<const N: usize>([Ptr; N]);
// SAFETY: immutable addresses of functions compiled into this DLL.
unsafe impl<const N: usize> Sync for Table<N> {}
static FACTORY_TABLE: Table<5> = Table([
    query as Ptr,
    add_ref as Ptr,
    release as Ptr,
    create_instance as Ptr,
    lock_server as Ptr,
]);
static DRIVER_TABLE: Table<24> = Table([
    query as Ptr,
    add_ref as Ptr,
    release as Ptr,
    init as Ptr,
    name as Ptr,
    version as Ptr,
    error as Ptr,
    start as Ptr,
    stop as Ptr,
    channels as Ptr,
    latency as Ptr,
    sizes as Ptr,
    can_rate as Ptr,
    rate as Ptr,
    set_rate as Ptr,
    clocks as Ptr,
    clock as Ptr,
    position as Ptr,
    channel as Ptr,
    create as Ptr,
    dispose as Ptr,
    panel as Ptr,
    future as Ptr,
    ok as Ptr,
]);
fn packet_layout(devices: u32) -> Option<asio_link_core::LegacyDeviceLayout> {
    match devices {
        4 => Some(asio_link_core::LegacyDeviceLayout::FourEightChannel),
        16 => Some(asio_link_core::LegacyDeviceLayout::SixteenStereo),
        _ => None,
    }
}
/// Open an ALP session. A non-null device supplies an explicit test backend
/// in place of COM activation. This does not start the stream.
/// # Safety
/// Caller supplies readable session bytes, a writable result pointer and
/// either a valid IASIO device or a trusted session and initialized COM.
/// If supplied, send must follow AsioLinkCreateWithTransport requirements.
/// Serialize lifecycle operations just as for AsioLinkCreateHosted.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateSession(
    data: *const u8,
    len: usize,
    device: Ptr,
    devices: u32,
    send: Option<asio_link_host::Transfer>,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    if data.is_null() || len != 165368 {
        return INVALID;
    }
    let preset = match asio_link_host::catalog::Preset::parse(std::slice::from_raw_parts(data, len))
    {
        Ok(p) => p,
        Err(e) => return e,
    };
    let transport = match (devices, send) {
        (0, None) => None,
        (n, Some(send)) => match packet_layout(n) {
            Some(layout) => Some((layout, send)),
            None => return INVALID,
        },
        _ => return INVALID,
    };
    let mut bridge = if device.is_null() {
        match preset.activate() {
            Ok(b) => b,
            Err(e) => return e,
        }
    } else {
        match Bridge::new(device, preset.profile, preset.channels) {
            Ok(b) => b,
            Err(_) => return INVALID,
        }
    };
    if let Some((layout, send)) = transport {
        bridge.transport(layout, send)
    }
    let code = make(false, &CLASS, out);
    if code == 0 {
        (*(*out as This)).hosted = Some(bridge)
    }
    code
}

/// Replace routing and group gains, preserving ASIO buffers and WDM transport.
/// # Safety
/// device must be a live IASIO object returned by this DLL. Supply readable
/// OAS bytes. Serialize with lifecycle calls and invoke outside callbacks.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkUpdateProfile(
    device: Ptr,
    data: *const u8,
    len: usize,
) -> i32 {
    if device.is_null() || data.is_null() || len != asio_link_core::oas::PROFILE_SIZE {
        return INVALID;
    }
    let Some(bridge) = (*device.cast::<Object>()).hosted.as_ref() else {
        return INVALID;
    };
    let Ok(profile) =
        asio_link_core::oas::Profile::parse(std::slice::from_raw_parts(data, len).to_vec())
    else {
        return INVALID;
    };
    mapped(bridge.update_profile(profile))
}

/// Explicit native activation. This is the only export opening ASIOVADPRO.
/// # Safety
/// Same conditions as AsioLinkCreateSession. devices is writable. If another
/// process owns WDM, return a valid ASIO-only instance and zero devices.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateNativeSession(
    data: *const u8,
    len: usize,
    device: Ptr,
    devices: *mut u32,
    out: *mut Ptr,
) -> i32 {
    use asio_link_host::vad::Fault;
    if out.is_null() {
        return POINTER;
    }
    *out = null_mut();
    if devices.is_null() {
        return POINTER;
    }
    *devices = 0;
    let code = AsioLinkCreateSession(data, len, device, 0, None, out);
    if code != 0 {
        return code;
    }
    let obj = (*out).cast::<Object>();
    let Some(bridge) = (*obj).hosted.as_mut() else {
        *out = null_mut();
        release(obj);
        return INVALID;
    };
    let result = bridge.attach_vad();
    match result {
        Ok(layout) => {
            *devices = layout.settings().0;
            0
        }
        Err(Fault::Busy) => 0,
        Err(e) => {
            *out = null_mut();
            release(obj);
            match e {
                Fault::System(hr) => hr,
                Fault::Version => 0x8007051au32 as i32,
                _ => INVALID,
            }
        }
    }
}
mod daw;
mod multi;
mod peer_asio;
