//! Explicit IASIO client for an existing Rust host. No COM registration.
use super::*;
use asio_link_core::oas::Document;
use asio_link_host::{
    invite::Invite,
    multi::{Block, Key, Remote},
};
use std::{
    sync::{atomic::AtomicBool, Arc},
    thread::JoinHandle,
};
const INVALID_MODE: i32 = Error::InvalidMode as i32;
const NO_CLOCK: i32 = Error::NoClock as i32;

// Only the IPC worker processes audio. Embedded control notices do not need MMCSS.
struct AudioTask(windows::Win32::Foundation::HANDLE);
impl AudioTask {
    fn register() -> Option<Self> {
        use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let mut index = 0;
        unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut index) }
            .ok()
            .map(Self)
    }
}

impl Drop for AudioTask {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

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

impl Buffers {
    unsafe fn process<const LOCAL: bool>(
        &mut self,
        block: Block,
        src: &[f64],
        dst: &mut [f64],
        rate: f64,
        clock: &ClockState,
    ) -> bool {
        if !clock.run.load(SeqCst) || !(0..=1).contains(&block.half) {
            return false;
        }
        if block.reset {
            if let Some(message) = self.message {
                // kAsioResetRequest. Only the host decides whether to reinitialize.
                message(3, 0, null_mut(), null_mut());
            }
        }
        let half = block.half as usize;
        for lane in &mut self.lanes {
            let samples = &mut lane.data[half];
            let len = samples.len();
            let start = len * lane.index;
            if lane.input {
                let input = &src[start..start + len];
                if LOCAL {
                    // Same signed-zero normalization as Remote::process_until.
                    for (dst, sample) in samples.iter_mut().zip(input) {
                        *dst = *sample + 0.;
                    }
                } else {
                    samples.copy_from_slice(input)
                }
            } else {
                samples.fill(0.)
            }
        }
        *clock.now.lock().unwrap() = (block.position, block.timestamp);
        if let Some(callback) = self.timed {
            // ASIOTime, including its reserved words and zeroed timeCode.
            // The first two u64s are reserved. Swapping the halves below writes
            // ASIO’s high-word-first timestamps into the little-endian buffer.
            let mut time = [0u64; 20];
            time[2] = 1f64.to_bits();
            time[3] = block.timestamp.rotate_left(32);
            time[4] = block.position.rotate_left(32);
            time[5] = rate.to_bits();
            time[6] = 0b111; // System time, sample position and sample rate are valid.
            callback(time.as_mut_ptr().cast(), block.half, block.direct);
        } else if let Some(callback) = self.plain {
            callback(block.half, block.direct)
        }
        for lane in self.lanes.iter().filter(|l| !l.input) {
            let data = &lane.data[half];
            let start = data.len() * lane.index;
            let output = &mut dst[start..start + data.len()];
            if LOCAL {
                for (out, sample) in output.iter_mut().zip(data) {
                    *out += *sample + 0.;
                }
            } else {
                output.copy_from_slice(data);
            }
        }
        true
    }
}

#[test]
fn embedded_sparse_buffers_match_ipc() {
    thread_local! {static LANES: std::cell::Cell<[[*mut f64;2];2]> = const {std::cell::Cell::new([[null_mut();2];2])};}
    unsafe extern "system" fn copy_half(half: i32, _: i32) {
        let [src, dst] = LANES.get();
        std::ptr::copy_nonoverlapping(src[half as usize], dst[half as usize], 4);
    }
    let clock = ClockState {
        now: Mutex::new((0, 0)),
        latency: Mutex::new([0, 0]),
        run: AtomicBool::new(true),
    };
    let mut buffers = Buffers {
        rate: None,
        message: None,
        plain: Some(copy_half),
        timed: None,
        lanes: vec![
            Lane {
                input: true,
                index: 1,
                data: [vec![0.; 4], vec![0.; 4]],
            },
            Lane {
                input: false,
                index: 0,
                data: [vec![0.; 4], vec![0.; 4]],
            },
        ],
    };
    let ptrs = |lane: &mut Lane| lane.data.each_mut().map(|v| v.as_mut_ptr());
    LANES.set([ptrs(&mut buffers.lanes[0]), ptrs(&mut buffers.lanes[1])]);
    for half in [0, 1] {
        let block = Block {
            sequence: 1,
            half,
            reset: false,
            direct: 1,
            timestamp: 123,
            position: 456,
        };
        let src = [0.; 4]
            .into_iter()
            .chain([-0., 0.5, -1., half as f64])
            .collect::<Vec<_>>();
        let mut ipc = [0.; 8];
        let mut dst = [0.25; 8];
        unsafe {
            assert!(buffers.process::<false>(block, &src, &mut ipc, 48000., &clock));
            assert!(buffers.process::<true>(block, &src, &mut dst, 48000., &clock));
        }
        assert_eq!(dst, ipc.map(|x| 0.25 + x));
        assert_eq!(buffers.lanes[0].data[half as usize][0].to_bits(), 0);
        assert_eq!(*clock.now.lock().unwrap(), (456, 123));
    }
    LANES.set([[null_mut(); 2]; 2]);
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
    if !(0..peer.channels[usize::from(channel.input != 1)]).contains(&channel.index)
        || !matches!(channel.input, 0 | 1)
    {
        return -1000;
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
    let mut used = [0u64; 2];
    for (i, descriptor) in channels_requested.iter().enumerate() {
        let side = usize::from(descriptor.input != 1);
        if !matches!(descriptor.input, 0 | 1) || !(0..channels[side]).contains(&descriptor.index) {
            return INVALID;
        }
        // OAS supports 64 lanes. Keep larger custom host layouts compatible.
        if descriptor.index >= 64 {
            if channels_requested[..i]
                .iter()
                .any(|other| other.input == descriptor.input && other.index == descriptor.index)
            {
                return INVALID;
            }
            continue;
        }
        let bit = 1u64 << descriptor.index;
        if used[side] & bit != 0 {
            return INVALID;
        }
        used[side] |= bit;
    }
    if frames != peer.frames {
        let result_code = request_format_change(this, peer.rate, frames);
        if result_code != 0 {
            return result_code;
        }
    }
    let peer = device(this);
    // A replacement session may have a different channel layout.
    if peer.channels != channels
        && channels_requested
            .iter()
            .any(|descriptor| descriptor.index >= peer.channels[usize::from(descriptor.input != 1)])
    {
        return INVALID;
    }
    let mut lanes = Vec::<Lane>::with_capacity(channels_requested.len());
    for descriptor in channels_requested.iter() {
        let input = descriptor.input == 1;
        let index = descriptor.index as usize;
        lanes.push(Lane {
            input,
            index,
            data: std::array::from_fn(|_| vec![0.; frames as usize]),
        });
    }
    for (descriptor, lane) in channels_requested.iter_mut().zip(&mut lanes) {
        descriptor.halves = lane.data.each_mut().map(|half| half.as_mut_ptr().cast())
    }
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
    let embedded = (*this).primary && daw::running();
    let work = peer.work.clone();
    let clock = peer.clock.clone();
    let hz = peer.rate;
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
            let mut session = work.lock().unwrap();
            let Work { remote, buffers } = &mut *session;
            let buffers = buffers.as_ref().unwrap();
            let local = embedded
                && remote.bind_embedded({
                    let audio = buffers.clone();
                    let clock = clock.clone();
                    move |block, src, dst| {
                        // Never wait on a control notification from the hardware thread.
                        audio.try_lock().is_ok_and(|mut block_buffers| {
                            block_buffers.process::<true>(block, src, dst, hz, &clock)
                        })
                    }
                });
            let mut ipc = (!local).then(|| buffers.lock().unwrap());
            let _task = (!local).then(AudioTask::register);
            // Announce the first block only after the callback thread exists.
            let enabled = remote.enable().is_ok();
            if ready.send(enabled).is_err() || !enabled {
                remote.pause();
                clock.run.store(false, SeqCst);
                return;
            }
            while clock.run.load(SeqCst) {
                let (flags, rate, frames) = remote.take_events();
                if flags != 0 || rate != 0 || frames != 0 {
                    let control = local.then(|| buffers.lock().unwrap());
                    let block_buffers = control.as_deref().or(ipc.as_deref()).unwrap();
                    if flags & asio_link_host::multi::DRIVER_NOTICE != 0 {
                        remote.answer_driver(|| {
                            block_buffers
                                .message
                                .is_some_and(|cb| cb(3, 0, null_mut(), null_mut()) == 1)
                        });
                    }
                    if rate != 0 {
                        if let Some(changed) = block_buffers.rate {
                            changed(rate as f64);
                        }
                    }
                    if flags & (1 << 6) != 0 {
                        *clock.latency.lock().unwrap() = remote.latency();
                    }
                    if let Some(message) = block_buffers.message {
                        // A host that handles kAsioBufferSizeChange rebuilds its
                        // buffers itself. Otherwise request a full reset.
                        let handled = frames > 0 && message(4, frames, null_mut(), null_mut()) == 1;
                        for selector in [6, 5, 3] {
                            if selector == 3 && handled {
                                continue;
                            }
                            if flags & (1 << selector) != 0 {
                                message(selector, 0, null_mut(), null_mut());
                            }
                        }
                    }
                }
                if remote
                    .process_until(
                        || !clock.run.load(SeqCst),
                        |block, src, dst| {
                            if let Some(block_buffers) = ipc.as_deref_mut() {
                                block_buffers.process::<false>(block, src, dst, hz, &clock);
                            }
                        },
                    )
                    .is_err()
                {
                    break;
                }
            }
            remote.pause();
            clock.run.store(false, SeqCst);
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
