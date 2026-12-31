//! Explicit IASIO client for an existing Rust host. No COM registration.
use super::*;
use asio_link_core::oas::Document;
use asio_link_host::{
    invite::Invite,
    multi::{Key, Remote},
};
use std::{
    sync::{atomic::AtomicBool, Arc},
    thread::JoinHandle,
};

mod buffers;
mod worker;

const INVALID_MODE: i32 = Error::InvalidMode as i32;
const NO_CLOCK: i32 = Error::NoClock as i32;

type Plain = unsafe extern "system" fn(i32, i32);
#[repr(C)]
struct Descriptor {
    input: i32,
    index: i32,
    halves: [Ptr; 2],
}

#[repr(C)]
struct Info {
    index: i32,
    input: i32,
    active: i32,
    group: i32,
    kind: i32,
    name: [u8; 32],
}

struct Lane {
    input: bool,
    index: usize,
    data: [Vec<f64>; 2],
}

type Message = unsafe extern "system" fn(i32, i32, Ptr, *mut f64) -> i32;
struct Buffers {
    rate: Option<unsafe extern "system" fn(f64)>,
    message: Option<Message>,
    lanes: Vec<Lane>,
    plain: Option<Plain>,
    timed: Option<Switch>,
}

struct Work {
    remote: Remote,
    buffers: Option<Arc<Mutex<Buffers>>>,
}

struct ClockState {
    latency: Mutex<[i32; 2]>,
    now: Mutex<(u64, u64)>,
    run: AtomicBool,
}

pub(super) struct Device {
    key: Key,
    caps: asio_link_host::multi::Capabilities,
    channels: [i32; 2],
    frames: i32,
    rate: f64,
    work: Arc<Mutex<Work>>,
    clock: Arc<ClockState>,
    thread: Mutex<Option<(JoinHandle<()>, asio_link_host::multi::Wake)>>,
    initialized: AtomicBool,
    awaiting_driver: AtomicBool,
    active: Mutex<Vec<(bool, usize)>>,
}

impl Device {
    // Format queries also work before init. Once the host retires the pipe,
    // the cached rate, buffer size, channel layout and clock are all stale.
    fn ready(&self) -> Option<&Self> {
        (!self.awaiting_driver.load(SeqCst)).then_some(self)
    }

    fn retire_format(&self) {
        self.awaiting_driver.store(true, SeqCst);
    }

    fn can_configure(&self) -> bool {
        self.initialized.load(SeqCst) && self.thread.lock().unwrap().is_none()
    }

    fn idle_for_init(&self) -> bool {
        // halt holds the thread lock while joining. A callback re-entering
        // init must never wait on its worker or the work it still owns.
        self.thread.try_lock().is_ok_and(|worker| worker.is_none())
            && self.work.lock().unwrap().buffers.is_none()
    }

    fn confirm_format(&self, secondary: bool, invited: bool) -> bool {
        // During handoff the previous pipe may still be open. Secondary
        // clients must confirm their invitation, even on the first init.
        if (secondary && !invited) || self.work.lock().unwrap().remote.is_closed() {
            self.retire_format();
            return false;
        }
        if secondary {
            self.awaiting_driver.store(false, SeqCst);
            return true;
        }
        // A primary that accepted a format change needs a replacement key.
        self.ready().is_some()
    }

    pub(super) fn release_buffers(&self) {
        self.halt();
        self.active.lock().unwrap().clear();
        let mut work = self.work.lock().unwrap();
        work.buffers = None;
        if work.remote.release_driver() || work.remote.is_closed() {
            self.retire_format();
        }
    }

    pub(super) fn halt(&self) {
        let mut thread = self.thread.lock().unwrap();
        self.clock.run.store(false, SeqCst);
        if let Some((worker, wake)) = thread.take() {
            wake.signal();
            let _ = worker.join();
        }
    }
}

unsafe fn device<'a>(this: This) -> &'a Device {
    (*this).peer.as_ref().unwrap()
}

pub(super) unsafe extern "system" fn init(this: This, _: Ptr) -> i32 {
    let peer = device(this);
    // Secondary clients reserve a pipe in CreateInstance. Even the first
    // init may follow a format change while no worker is watching for resets.
    let secondary = (*this).desktop && !(*this).primary;
    let check_invite = (*this).desktop && (secondary || peer.initialized.load(SeqCst));
    if (check_invite && peer.idle_for_init()) || peer.ready().is_none() {
        let invited = refresh(this).is_some();
        if !device(this).confirm_format(secondary, invited) {
            return 0;
        }
    }
    device(this).initialized.store(true, SeqCst);
    1
}

unsafe extern "system" fn name(_: This, out: *mut u8) {
    text(out, "ASIO Link Pro X")
}

unsafe extern "system" fn channels(this: This, inputs: *mut i32, outputs: *mut i32) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if inputs.is_null() || outputs.is_null() {
        return INVALID;
    }
    [*inputs, *outputs] = peer.channels;
    0
}

unsafe extern "system" fn size(
    this: This,
    minimum: *mut i32,
    maximum: *mut i32,
    preferred: *mut i32,
    step: *mut i32,
) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if [minimum, maximum, preferred, step]
        .iter()
        .any(|v| v.is_null())
    {
        return INVALID;
    }
    *minimum = peer.caps.min;
    *maximum = peer.caps.max;
    *preferred = peer.frames;
    *step = peer.caps.step;
    0
}

unsafe extern "system" fn rate(this: This, out: *mut f64) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if out.is_null() {
        return INVALID;
    }
    *out = peer.rate;
    0
}

unsafe extern "system" fn can_rate(this: This, requested_rate: f64) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if requested_rate == peer.rate || peer.caps.supports(requested_rate) {
        0
    } else {
        NO_CLOCK
    }
}

// Initial creation and replacement must reserve the same routes. A failed
// LOOPER setup drops the provisional claim before changing the live device.
fn reserve(invitation: Invite) -> Result<Remote, i32> {
    let mut remote = Remote::reserve(
        invitation.key,
        invitation.channels as usize,
        invitation.frames as usize,
        invitation.rate,
        &invitation.profile.main,
    )
    .map_err(|e| mapped(Err(e)))?;
    if invitation.profile.has_looper() {
        let aux = invitation.profile.auxiliary(false).map_err(|_| INVALID)?;
        remote.set_looper(&aux).map_err(|e| mapped(Err(e)))?;
    }
    Ok(remote)
}

enum Refresh {
    Current,
    Replaced(f64, i32),
}

// Only while idle, without a worker or outstanding DAW buffers.
// None means the invitation was unavailable or could not be claimed.
unsafe fn refresh(this: This) -> Option<Refresh> {
    let invitation = if (*this).primary {
        Invite::daw()
    } else {
        Invite::current()
    }
    .ok()?;
    if invitation.key == device(this).key {
        return Some(Refresh::Current);
    }
    let (key, rate, frames) = (invitation.key, invitation.rate, invitation.frames);
    let next = reserve(invitation).ok()?;
    let dev = (*this).peer.as_mut().unwrap();
    dev.key = key;
    dev.rate = rate;
    dev.frames = frames as i32;
    dev.channels = next.widths();
    dev.caps = next.capabilities();
    *dev.clock.latency.lock().unwrap() = next.latency();
    *dev.clock.now.lock().unwrap() = (0, 0);
    dev.work.lock().unwrap().remote = next;
    dev.awaiting_driver.store(false, SeqCst);
    Some(Refresh::Replaced(dev.rate, dev.frames))
}

// Only the primary, idle DAW can replace the negotiated stream. Never
// change mappings underneath buffers held by the client or its audio thread.
unsafe fn request_format_change(this: This, requested_rate: f64, requested_frames: i32) -> i32 {
    let peer = device(this);
    if !peer.can_configure() {
        return INVALID_MODE;
    }
    {
        let work = peer.work.lock().unwrap();
        if work.buffers.is_some()
            || !work
                .remote
                .request_change(requested_rate as u32, requested_frames)
        {
            return INVALID_MODE;
        }
    }
    // The host accepted the change and is retiring this mapping. Only a
    // replacement (including a rollback) makes its format usable again.
    peer.retire_format();
    const RECONFIGURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
    let deadline = std::time::Instant::now() + RECONFIGURE_TIMEOUT;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let Some(Refresh::Replaced(rate, frames)) = refresh(this) else {
            continue;
        };
        return if rate == requested_rate && frames == requested_frames {
            0
        } else {
            NO_CLOCK
        };
    }
    INVALID_MODE
}

unsafe extern "system" fn set_rate(this: This, requested_rate: f64) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if requested_rate == peer.rate {
        return 0;
    }
    if !peer.caps.supports(requested_rate) {
        return NO_CLOCK;
    }
    request_format_change(this, requested_rate, peer.frames)
}

unsafe extern "system" fn position(
    this: This,
    samples: *mut [u32; 2],
    timestamp: *mut [u32; 2],
) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if samples.is_null() || timestamp.is_null() {
        return INVALID;
    }
    let (sample_position, time_ns) = *peer.clock.now.lock().unwrap();
    *samples = asio_words(sample_position);
    *timestamp = asio_words(time_ns);
    0
}

unsafe extern "system" fn info(this: This, info: *mut Info) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    let Some(channel) = info.as_mut() else {
        return INVALID;
    };
    if buffers::channel_side(peer.channels, channel.input, channel.index).is_none() {
        return -1000; // ASE_NotPresent
    }
    channel.kind = 20; // ASIOSTFloat64LSB matches the peer’s planar f64 buffers.
    channel.group = 0;
    channel.active = peer
        .active
        .lock()
        .unwrap()
        .contains(&(channel.input == 1, channel.index as usize)) as i32;
    channel.name.fill(0);
    text(
        channel.name.as_mut_ptr(),
        &format!(
            "Link{}{}",
            if channel.input == 1 { "In" } else { "Out" },
            channel.index + 1
        ),
    );
    0
}

unsafe extern "system" fn create(
    this: This,
    descriptors: *mut Descriptor,
    buffer_count: i32,
    frames: i32,
    callbacks: *const Callbacks,
) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if !peer.can_configure() {
        return INVALID_MODE;
    }
    if descriptors.is_null()
        || callbacks.is_null()
        || buffer_count <= 0
        || buffer_count as i64 > i64::from(peer.channels.iter().sum::<i32>())
        || (frames != peer.frames && !peer.caps.accepts(frames))
    {
        return INVALID;
    }
    if peer.work.lock().unwrap().buffers.is_some() {
        return INVALID_MODE;
    }
    let timed = (*callbacks).time;
    let plain = if (*callbacks).buffer.is_null() {
        None
    } else {
        Some(std::mem::transmute::<Ptr, Plain>((*callbacks).buffer))
    };
    if timed.is_none() && plain.is_none() {
        return INVALID;
    }
    let channels_requested = std::slice::from_raw_parts_mut(descriptors, buffer_count as usize);
    let channels = peer.channels;
    if !buffers::valid_descriptors(channels_requested, channels) {
        return INVALID;
    }
    if frames != peer.frames {
        let result_code = request_format_change(this, peer.rate, frames);
        if result_code != 0 {
            return result_code;
        }
    }
    let peer = device(this);
    // A replacement session may have a different channel layout.
    if peer.channels != channels && !buffers::valid_descriptors(channels_requested, peer.channels) {
        return INVALID;
    }
    let lanes = buffers::allocate_lanes(channels_requested, frames as usize);
    *peer.active.lock().unwrap() = lanes.iter().map(|lane| (lane.input, lane.index)).collect();
    peer.work.lock().unwrap().buffers = Some(Arc::new(Mutex::new(Buffers {
        rate: if (*callbacks).rate.is_null() {
            None
        } else {
            Some(std::mem::transmute::<Ptr, unsafe extern "system" fn(f64)>(
                (*callbacks).rate,
            ))
        },
        message: if (*callbacks).message.is_null() {
            None
        } else {
            Some(std::mem::transmute::<Ptr, Message>((*callbacks).message))
        },
        lanes,
        plain,
        timed,
    })));
    0
}

unsafe extern "system" fn start(this: This) -> i32 {
    let peer = device(this);
    let mut thread = peer.thread.lock().unwrap();
    if thread.is_some() {
        return if peer.clock.run.load(SeqCst) {
            0
        } else {
            INVALID_MODE
        };
    }
    let prefer_embedded = (*this).primary && daw::running();
    let work = peer.work.clone();
    let clock = peer.clock.clone();
    let sample_rate = peer.rate;
    let wake = {
        let session = work.lock().unwrap();
        if session.buffers.is_none() {
            return INVALID_MODE;
        }
        session.remote.wake_handle()
    };
    let (ready, started) = std::sync::mpsc::sync_channel(1);
    clock.run.store(true, SeqCst);
    match std::thread::Builder::new()
        .name("ASIO Link client".into())
        .spawn(move || {
            work.lock()
                .unwrap()
                .run(prefer_embedded, sample_rate, &clock, ready)
        }) {
        Ok(worker) => {
            if started.recv() != Ok(true) {
                let _ = worker.join();
                return INVALID_MODE;
            }
            *thread = Some((worker, wake));
            0
        }
        Err(_) => {
            peer.clock.run.store(false, SeqCst);
            peer.work.lock().unwrap().remote.pause();
            INVALID_MODE
        }
    }
}

unsafe extern "system" fn stop(this: This) -> i32 {
    device(this).halt();
    0
}

unsafe extern "system" fn dispose(this: This) -> i32 {
    let peer = device(this);
    peer.release_buffers();
    if (*this).desktop {
        let _ = refresh(this);
    }
    0
}

unsafe extern "system" fn latency(this: This, inputs: *mut i32, outputs: *mut i32) -> i32 {
    let Some(peer) = device(this).ready() else {
        return INVALID_MODE;
    };
    if inputs.is_null() || outputs.is_null() {
        return INVALID;
    }
    let [input_latency, output_latency] = *peer.clock.latency.lock().unwrap();
    if input_latency < 0 || output_latency < 0 {
        return INVALID_MODE;
    }
    *inputs = input_latency;
    *outputs = output_latency;
    0
}

static METHODS: VTable<24> = VTable([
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
    size as Ptr,
    can_rate as Ptr,
    rate as Ptr,
    set_rate as Ptr,
    clocks as Ptr,
    clock as Ptr,
    position as Ptr,
    info as Ptr,
    create as Ptr,
    dispose as Ptr,
    panel as Ptr,
    future as Ptr,
    ok as Ptr,
]);
/// # Safety
/// Caller provides a live 16-byte invitation, readable OAS and writable out.
/// Serialize controls outside callbacks, and keep callbacks alive up to dispose.
/// The client is a normal reference-counted IASIO with planar Float64LSB.
#[no_mangle]
pub unsafe extern "system" fn AsioLinkCreateMultiClient(
    key: *const Key,
    channels: u32,
    frames: u32,
    hz: f64,
    data: *const u8,
    len: usize,
    out: *mut Ptr,
) -> i32 {
    if out.is_null() {
        return E_POINTER.0;
    }
    *out = null_mut();
    if key.is_null() || data.is_null() || !Document::supports_length(len) {
        return INVALID;
    }
    let Ok(profile) = Document::parse(std::slice::from_raw_parts(data, len).to_vec()) else {
        return INVALID;
    };
    let key = *key;
    let invitation = Invite {
        key,
        channels,
        frames,
        rate: hz,
        profile,
    };
    let remote = match reserve(invitation) {
        Ok(remote) => remote,
        Err(code) => return code,
    };
    let result_code = allocate_object(false, &CLSID_DRIVER, out);
    if result_code != 0 {
        return result_code;
    }
    let object = &mut *(*out as This);
    object.table = METHODS.0.as_ptr();
    let latency = remote.latency();
    object.peer = Some(Device {
        key,
        caps: remote.capabilities(),
        channels: remote.widths(),
        frames: frames as i32,
        rate: hz,
        work: Arc::new(Mutex::new(Work {
            remote,
            buffers: None,
        })),
        clock: Arc::new(ClockState {
            latency: Mutex::new(latency),
            now: Mutex::new((0, 0)),
            run: AtomicBool::new(false),
        }),
        thread: Mutex::new(None),
        initialized: AtomicBool::new(false),
        awaiting_driver: AtomicBool::new(false),
        active: Mutex::new(Vec::new()),
    });
    0
}
