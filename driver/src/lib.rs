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
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_POINTER,
};

type Ptr = *mut c_void;
type Guid = [u8; 16];
// Separate development CLSID {67472D87-A356-4A76-9F4F-2397B0659D52}.
const CLSID_DRIVER: Guid = [
    0x87, 0x2d, 0x47, 0x67, 0x56, 0xa3, 0x76, 0x4a, 0x9f, 0x4f, 0x23, 0x97, 0xb0, 0x65, 0x9d, 0x52,
];
// {7A8E54F6-FD54-4464-91E0-E84B6B5FB0AC} is the desktop client only.
const CLSID_DESKTOP: Guid = [
    0xf6, 0x54, 0x8e, 0x7a, 0x54, 0xfd, 0x64, 0x44, 0x91, 0xe0, 0xe8, 0x4b, 0x6b, 0x5f, 0xb0, 0xac,
];
const IID_IUNKNOWN: Guid = [0, 0, 0, 0, 0, 0, 0, 0, 192, 0, 0, 0, 0, 0, 0, 70];
const IID_CLASS_FACTORY: Guid = [1, 0, 0, 0, 0, 0, 0, 0, 192, 0, 0, 0, 0, 0, 0, 70];
const INVALID: i32 = Error::InvalidParameter as i32;
static LIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);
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

struct TimerState {
    driver: NullAsio,
    callback: Option<Switch>,
    timer: u32,
}

#[repr(C)]
struct ComObject {
    table: *const Ptr,
    refs: AtomicU32,
    is_factory: bool,
    desktop: bool,
    primary: bool,
    setup_needed: bool,
    hosted: Option<Bridge>,
    peer: Option<peer_asio::Device>,
    state: Mutex<TimerState>,
}

type This = *mut ComObject;
impl ComObject {
    fn state(&self) -> MutexGuard<'_, TimerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn status(result: backend::Result<()>) -> i32 {
    result.err().map_or(0, |e| e as i32)
}

unsafe fn allocate_object(factory: bool, iid: *const Guid, out: *mut Ptr) -> i32 {
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if iid.is_null() {
        return E_POINTER.0;
    }
    if *iid != IID_IUNKNOWN
        && *iid
            != if factory {
                IID_CLASS_FACTORY
            } else {
                CLSID_DRIVER
            }
    {
        return E_NOINTERFACE.0;
    }
    let table = if factory {
        FACTORY_TABLE.0.as_ptr()
    } else {
        DRIVER_TABLE.0.as_ptr()
    };
    let object = Box::new(ComObject {
        table,
        refs: AtomicU32::new(1),
        is_factory: factory,
        desktop: false,
        primary: false,
        setup_needed: false,
        hosted: None,
        peer: None,
        state: Mutex::new(TimerState {
            driver: NullAsio::default(),
            callback: None,
            timer: 0,
        }),
    });
    LIVE_OBJECTS.fetch_add(1, SeqCst);
    *out = Box::into_raw(object).cast();
    0
}

fn mapped(result: Result<(), HostError>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(HostError::Driver(_, code)) => code,
        Err(HostError::Allocation) => -994, // ASE_NoMemory
        Err(HostError::InvalidConfig) => INVALID,
        Err(HostError::Unsupported(_)) => -1000, // ASE_NotPresent
        _ => Error::InvalidMode as i32,
    }
}

// IASIO inherits three IUnknown entries. Only the methods forwarded directly
// to the hardware backend need slot numbers here. The rest use Bridge.
#[repr(usize)]
enum AsioMethod {
    Init = 3,
    GetDriverName = 4,
    GetDriverVersion = 5,
    GetErrorMessage = 6,
    GetLatencies = 10,
    GetBufferSize = 11,
    CanSampleRate = 12,
    GetSampleRate = 13,
    SetSampleRate = 14,
    GetClockSources = 15,
    SetClockSource = 16,
    GetSamplePosition = 17,
    ControlPanel = 21,
    Future = 22,
}

macro_rules! backend_call {
    ($bridge:expr, $method:ident, $result:ty $(, $ty:ty => $arg:expr)* $(,)?) => {{
        let device = $bridge.raw();
        let table = *(device as *const *const Ptr);
        // The slot and signature must match the driver's x64 IASIO vtable.
        let method: unsafe extern "system" fn(Ptr, $($ty),*) -> $result =
            std::mem::transmute(*table.add(AsioMethod::$method as usize));
        method(device, $($arg),*)
    }};
}

// ASIOSamples and ASIOTimeStamp are high-word first even on little-endian hosts.
fn asio_words(value: u64) -> [u32; 2] {
    [(value >> 32) as u32, value as u32]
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
        return E_POINTER.0;
    }
    *out = null_mut();
    if *id != CLSID_DRIVER && *id != CLSID_DESKTOP {
        return CLASS_E_CLASSNOTAVAILABLE.0;
    }
    let result_code = allocate_object(true, iid, out);
    if result_code == 0 {
        (*(*out as This)).desktop = *id == CLSID_DESKTOP;
    }
    result_code
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> i32 {
    (LIVE_OBJECTS.load(SeqCst) != 0 || SERVER_LOCKS.load(SeqCst) != 0 || daw::running()) as i32
}

unsafe extern "system" fn query(this: This, iid: *const Guid, out: *mut Ptr) -> i32 {
    if iid.is_null() || out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if *iid != IID_IUNKNOWN
        && *iid
            != if (*this).is_factory {
                IID_CLASS_FACTORY
            } else if (*this).desktop {
                CLSID_DESKTOP
            } else {
                CLSID_DRIVER
            }
    {
        return E_NOINTERFACE.0;
    }
    add_ref(this);
    *out = this.cast();
    0
}

unsafe extern "system" fn add_ref(this: This) -> u32 {
    (*this).refs.fetch_add(1, SeqCst) + 1
}

unsafe extern "system" fn release(this: This) -> u32 {
    let remaining_refs = (*this).refs.fetch_sub(1, SeqCst) - 1;
    if remaining_refs == 0 {
        if !(*this).is_factory && (*this).hosted.is_none() {
            if let Some(peer) = &(*this).peer {
                peer.release_buffers();
            } else {
                stop(this);
            }
        }
        drop(Box::from_raw(this));
        LIVE_OBJECTS.fetch_sub(1, SeqCst);
    }
    remaining_refs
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
        return CLASS_E_NOAGGREGATION.0;
    }
    if (*factory).desktop {
        if out.is_null() || iid.is_null() {
            return E_POINTER.0;
        }
        *out = null_mut();
        if *iid != CLSID_DESKTOP && *iid != IID_IUNKNOWN {
            return E_NOINTERFACE.0;
        }
        let invitation = match asio_link_host::invite::Invite::current() {
            Ok(invitation) => invitation,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Enumeration is side-effect free. Start the engine only at IASIO::init.
                let result_code = allocate_object(false, &CLSID_DRIVER, out);
                if result_code == 0 {
                    let object = &mut *(*out as This);
                    object.desktop = true;
                    object.primary = true;
                }
                return result_code;
            }
            Err(_) => return CLASS_E_CLASSNOTAVAILABLE.0,
        };
        let profile_bytes = invitation.profile.into_bytes();
        let result_code = peer_asio::AsioLinkCreateMultiClient(
            &invitation.key,
            invitation.channels,
            invitation.frames,
            invitation.rate,
            profile_bytes.as_ptr(),
            profile_bytes.len(),
            out,
        );
        if result_code != 0 {
            return E_FAIL.0;
        }
        (*(*out as This)).desktop = true;
        return 0;
    }
    allocate_object(false, iid, out)
}

unsafe extern "system" fn lock_server(_: This, lock: i32) -> i32 {
    if lock != 0 {
        SERVER_LOCKS.fetch_add(1, SeqCst);
    } else {
        let _ = SERVER_LOCKS.try_update(SeqCst, SeqCst, |x| x.checked_sub(1));
    }
    0
}

unsafe extern "system" fn init(this: This, window: Ptr) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, Init, i32, Ptr => window);
    }

    if (*this).primary {
        return daw::init(this, window);
    }
    (*this).state().driver.init();
    1
}

unsafe fn text(destination: *mut u8, message: &str) {
    if !destination.is_null() {
        ptr::copy_nonoverlapping(message.as_ptr(), destination, message.len());
        *destination.add(message.len()) = 0;
    }
}

unsafe extern "system" fn name(this: This, dst: *mut u8) {
    if (*this).desktop {
        text(dst, "ASIO Link Pro X");
        return;
    }
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, GetDriverName, (), *mut u8 => dst);
    }

    text(dst, backend::NAME)
}

unsafe extern "system" fn version(this: This) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, GetDriverVersion, i32).max(2);
    }

    2
}

unsafe extern "system" fn error(this: This, dst: *mut u8) {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, GetErrorMessage, (), *mut u8 => dst);
    }

    if (*this).setup_needed {
        text(
            dst,
            "ASIO Link Pro X could not start. Check the ASIO driver and retry.",
        );
        return;
    }
    text(dst, (*this).state().driver.take_error())
}

unsafe extern "system" fn tick(id: u32, _: u32, user: usize, _: usize, _: usize) {
    let object = &*(user as This);
    let (callback, buffer_index) = {
        let mut state = object.state();
        if state.timer != id {
            return;
        }
        let (Some(callback), Some(buffer_index)) =
            (state.callback, state.driver.poll(timeGetTime()))
        else {
            return;
        };
        (callback, buffer_index)
    };
    // The host can query position from inside the callback, so release state first.
    callback(null_mut(), buffer_index, 1);
    let mut state = object.state();
    if state.timer == id {
        state.driver.complete()
    }
}

unsafe extern "system" fn start(this: This) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return mapped(bridge.start());
    }

    let mut state = (*this).state();
    if state.driver.running() {
        return 0;
    }
    if let Err(e) = state.driver.start(timeGetTime()) {
        return e as i32;
    }
    // Stop waits for an in-flight WinMM callback before freeing the object.
    const TIME_PERIODIC: u32 = 1;
    const TIME_KILL_SYNCHRONOUS: u32 = 0x100;
    state.timer = timeSetEvent(
        1,
        1,
        tick,
        this as usize,
        TIME_PERIODIC | TIME_KILL_SYNCHRONOUS,
    );
    if state.timer == 0 {
        return status(state.driver.timer_failed());
    }
    0
}

unsafe extern "system" fn stop(this: This) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return mapped(bridge.stop());
    }

    let (timer, result) = {
        let mut state = (*this).state();
        (std::mem::take(&mut state.timer), state.driver.stop())
    };
    // Must not hold state across the synchronous callback barrier.
    if timer != 0 {
        timeKillEvent(timer);
    }
    status(result)
}

unsafe extern "system" fn channels(this: This, inputs: *mut i32, outputs: *mut i32) -> i32 {
    if inputs.is_null() || outputs.is_null() {
        return INVALID;
    }
    // The timer-only backend exposes no physical channels.
    let count = (*this).hosted.as_ref().map_or(0, Bridge::count);
    *inputs = count;
    *outputs = count;
    0
}

unsafe extern "system" fn latency(
    this: This,
    input_frames: *mut i32,
    output_frames: *mut i32,
) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(
            bridge,
            GetLatencies,
            i32,
            *mut i32 => input_frames,
            *mut i32 => output_frames,
        );
    }

    if input_frames.is_null() || output_frames.is_null() {
        return INVALID;
    }
    *input_frames = (*this).state().driver.latency();
    *output_frames = *input_frames;
    0
}

unsafe extern "system" fn sizes(
    this: This,
    minimum: *mut i32,
    maximum: *mut i32,
    preferred: *mut i32,
    step: *mut i32,
) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(
            bridge,
            GetBufferSize,
            i32,
            *mut i32 => minimum,
            *mut i32 => maximum,
            *mut i32 => preferred,
            *mut i32 => step,
        );
    }

    let Ok(values) = backend::sizes((*this).state().driver.rate()) else {
        return Error::NoClock as i32;
    };
    for (dst, value) in [minimum, maximum, preferred, step].into_iter().zip(values) {
        if dst.is_null() {
            return INVALID;
        }
        *dst = value;
    }
    0
}

unsafe extern "system" fn can_rate(this: This, hz: f64) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, CanSampleRate, i32, f64 => hz);
    }

    status(backend::sizes(hz).map(|_| ()))
}

unsafe extern "system" fn rate(this: This, out: *mut f64) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, GetSampleRate, i32, *mut f64 => out);
    }

    if out.is_null() {
        return INVALID;
    }
    *out = (*this).state().driver.rate();
    0
}

unsafe extern "system" fn set_rate(this: This, hz: f64) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, SetSampleRate, i32, f64 => hz);
    }

    status((*this).state().driver.set_rate(hz))
}

unsafe extern "system" fn clocks(this: This, out: *mut Clock, count: *mut i32) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(
            bridge,
            GetClockSources,
            i32,
            *mut Clock => out,
            *mut i32 => count,
        );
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

unsafe extern "system" fn clock(this: This, index: i32) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, SetClockSource, i32, i32 => index);
    }

    status((*this).state().driver.set_clock(index))
}

unsafe extern "system" fn position(
    this: This,
    samples: *mut [u32; 2],
    timestamp: *mut [u32; 2],
) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(
            bridge,
            GetSamplePosition,
            i32,
            *mut [u32; 2] => samples,
            *mut [u32; 2] => timestamp,
        );
    }

    if samples.is_null() || timestamp.is_null() {
        return INVALID;
    }
    let (sample_position, time_ns) = (*this).state().driver.position();
    *samples = asio_words(sample_position);
    *timestamp = asio_words(time_ns);
    0
}

unsafe extern "system" fn channel(this: This, info: Ptr) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return bridge.info(info.cast());
    }

    0
}

unsafe extern "system" fn create(
    this: This,
    descriptors: Ptr,
    buffer_count: i32,
    frames: i32,
    callbacks: *const Callbacks,
) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return mapped(bridge.create(descriptors.cast(), buffer_count, frames, callbacks.cast()));
    }

    if callbacks.is_null() || (*callbacks).time.is_none() {
        return INVALID;
    }
    let mut state = (*this).state();
    if let Err(e) = state.driver.create(frames) {
        return e as i32;
    }
    state.callback = (*callbacks).time;
    0
}

unsafe extern "system" fn dispose(this: This) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return mapped(bridge.dispose());
    }

    if (*this).state().driver.running() {
        stop(this);
    }
    let mut state = (*this).state();
    state.callback = None;
    status(state.driver.dispose())
}

unsafe extern "system" fn panel(this: This) -> i32 {
    if (*this).primary {
        return if daw::show() {
            0
        } else {
            Error::InvalidMode as i32
        };
    }
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, ControlPanel, i32);
    }
    0
}

unsafe extern "system" fn ok(_: This) -> i32 {
    0
}

unsafe extern "system" fn future(this: This, selector: i32, opt: Ptr) -> i32 {
    if let Some(bridge) = &(*this).hosted {
        return backend_call!(bridge, Future, i32, i32 => selector, Ptr => opt);
    }

    INVALID
}

// Function addresses only. The arrays have static storage and are never mutated.
struct VTable<const N: usize>([Ptr; N]);
// SAFETY: immutable addresses of functions compiled into this DLL.
unsafe impl<const N: usize> Sync for VTable<N> {}

static FACTORY_TABLE: VTable<5> = VTable([
    query as Ptr,
    add_ref as Ptr,
    release as Ptr,
    create_instance as Ptr,
    lock_server as Ptr,
]);
static DRIVER_TABLE: VTable<24> = VTable([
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
mod session;
pub use session::*;
mod daw;
mod multi;
mod peer_asio;
