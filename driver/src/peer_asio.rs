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
        let mut w = self.work.lock().unwrap();
        w.buffers = None;
        if w.remote.release_driver() || w.remote.is_closed() {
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
        let h = block.half as usize;
        for lane in &mut self.lanes {
            let buf = &mut lane.data[h];
            let len = buf.len();
            let start = len * lane.index;
            if lane.input {
                let input = &src[start..start + len];
                if LOCAL {
                    // Same signed-zero normalization as Remote::process_until.
                    for (dst, sample) in buf.iter_mut().zip(input) {
                        *dst = *sample + 0.;
                    }
                } else {
                    buf.copy_from_slice(input)
                }
            } else {
                buf.fill(0.)
            }
        }
        *clock.now.lock().unwrap() = (block.position, block.timestamp);
        if let Some(cb) = self.timed {
            // ASIOTime, including its reserved words and zeroed timeCode.
            let mut time = [0u64; 20];
            time[2] = 1f64.to_bits();
            time[3] = block.timestamp.rotate_left(32);
            time[4] = block.position.rotate_left(32);
            time[5] = rate.to_bits();
            time[6] = 7;
            cb(time.as_mut_ptr().cast(), block.half, block.direct);
        } else if let Some(cb) = self.plain {
            cb(block.half, block.direct)
        }
        for lane in self.lanes.iter().filter(|l| !l.input) {
            let data = &lane.data[h];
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
    unsafe extern "system" fn copy(h: i32, _: i32) {
        let [src, dst] = LANES.get();
        std::ptr::copy_nonoverlapping(src[h as usize], dst[h as usize], 4);
    }
    let clock = ClockState {
        now: Mutex::new((0, 0)),
        latency: Mutex::new([0, 0]),
        run: AtomicBool::new(true),
    };
    let mut b = Buffers {
        rate: None,
        message: None,
        plain: Some(copy),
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
    LANES.set([ptrs(&mut b.lanes[0]), ptrs(&mut b.lanes[1])]);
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
            assert!(b.process::<false>(block, &src, &mut ipc, 48000., &clock));
            assert!(b.process::<true>(block, &src, &mut dst, 48000., &clock));
        }
        assert_eq!(dst, ipc.map(|x| 0.25 + x));
        assert_eq!(b.lanes[0].data[half as usize][0].to_bits(), 0);
        assert_eq!(*clock.now.lock().unwrap(), (456, 123));
    }
    LANES.set([[null_mut(); 2]; 2]);
}
unsafe fn device<'a>(p: This) -> &'a Device {
    (*p).peer.as_ref().unwrap()
}
pub(super) unsafe extern "system" fn init(p: This, _: Ptr) -> i32 {
    let d = device(p);
    // Secondary clients reserve a pipe in CreateInstance. Even the first
    // init may follow a format change while no worker is watching for resets.
    let secondary = (*p).desktop && !(*p).primary;
    let check_invite = (*p).desktop && (secondary || d.initialized.load(SeqCst));
    if (check_invite && d.idle_for_init()) || d.ready().is_none() {
        let invited = refresh(p).is_some();
        if !device(p).confirm_format(secondary, invited) {
            return 0;
        }
    }
    device(p).initialized.store(true, SeqCst);
    1
}
unsafe extern "system" fn name(_: This, out: *mut u8) {
    text(out, "ASIO Link Pro X")
}
unsafe extern "system" fn channels(p: This, a: *mut i32, b: *mut i32) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if a.is_null() || b.is_null() {
        return INVALID;
    }
    [*a, *b] = d.channels;
    0
}
unsafe extern "system" fn size(p: This, a: *mut i32, b: *mut i32, c: *mut i32, d: *mut i32) -> i32 {
    let Some(dev) = device(p).ready() else {
        return INVALID_MODE;
    };
    if [a, b, c, d].iter().any(|v| v.is_null()) {
        return INVALID;
    }
    *a = dev.caps.min;
    *b = dev.caps.max;
    *c = dev.frames;
    *d = dev.caps.step;
    0
}
unsafe extern "system" fn rate(p: This, out: *mut f64) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if out.is_null() {
        return INVALID;
    }
    *out = d.rate;
    0
}
unsafe extern "system" fn can_rate(p: This, r: f64) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if r == d.rate || d.caps.supports(r) {
        0
    } else {
        NO_CLOCK
    }
}

// Initial creation and replacement must reserve the same routes. A failed
// LOOPER setup drops the provisional claim before changing the live device.
fn reserve(inv: Invite) -> Result<Remote, i32> {
    let mut remote = Remote::reserve(
        inv.key,
        inv.channels as usize,
        inv.frames as usize,
        inv.rate,
        &inv.profile.main,
    )
    .map_err(|e| mapped(Err(e)))?;
    if inv.profile.has_looper() {
        let aux = inv.profile.auxiliary(false).map_err(|_| INVALID)?;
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
unsafe fn refresh(p: This) -> Option<Refresh> {
    let inv = if (*p).primary {
        Invite::daw()
    } else {
        Invite::current()
    }
    .ok()?;
    if inv.key == device(p).key {
        return Some(Refresh::Current);
    }
    let (key, rate, frames) = (inv.key, inv.rate, inv.frames);
    let next = reserve(inv).ok()?;
    let dev = (*p).peer.as_mut().unwrap();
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
unsafe fn change(p: This, hz: f64, n: i32) -> i32 {
    let d = device(p);
    if !d.can_configure() {
        return INVALID_MODE;
    }
    {
        let w = d.work.lock().unwrap();
        if w.buffers.is_some() || !w.remote.request_change(hz as u32, n) {
            return INVALID_MODE;
        }
    }
    // The host accepted the change and is retiring this mapping. Only a
    // replacement (including a rollback) makes its format usable again.
    d.retire_format();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let Some(Refresh::Replaced(rate, frames)) = refresh(p) else {
            continue;
        };
        return if rate == hz && frames == n {
            0
        } else {
            NO_CLOCK
        };
    }
    INVALID_MODE
}
unsafe extern "system" fn set_rate(p: This, r: f64) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if r == d.rate {
        return 0;
    }
    if !d.caps.supports(r) {
        return NO_CLOCK;
    }
    change(p, r, d.frames)
}
unsafe extern "system" fn position(p: This, n: *mut [u32; 2], t: *mut [u32; 2]) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if n.is_null() || t.is_null() {
        return INVALID;
    }
    let (a, b) = *d.clock.now.lock().unwrap();
    *n = [(a >> 32) as u32, a as u32];
    *t = [(b >> 32) as u32, b as u32];
    0
}
unsafe extern "system" fn info(p: This, ch: *mut Info) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    let Some(c) = ch.as_mut() else { return INVALID };
    if !(0..d.channels[usize::from(c.input != 1)]).contains(&c.index) || !matches!(c.input, 0 | 1) {
        return -1000;
    }
    c.kind = 20;
    c.group = 0;
    c.active = d
        .active
        .lock()
        .unwrap()
        .contains(&(c.input == 1, c.index as usize)) as i32;
    c.name.fill(0);
    text(
        c.name.as_mut_ptr(),
        &format!(
            "Link{}{}",
            if c.input == 1 { "In" } else { "Out" },
            c.index + 1
        ),
    );
    0
}
unsafe extern "system" fn create(
    p: This,
    b: *mut Descriptor,
    n: i32,
    f: i32,
    c: *const Callbacks,
) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if !d.can_configure() {
        return INVALID_MODE;
    }
    if b.is_null()
        || c.is_null()
        || n <= 0
        || n as i64 > i64::from(d.channels.iter().sum::<i32>())
        || (f != d.frames && !d.caps.accepts(f))
    {
        return INVALID;
    }
    if d.work.lock().unwrap().buffers.is_some() {
        return INVALID_MODE;
    }
    let timed = (*c).time;
    let plain = if (*c).buffer.is_null() {
        None
    } else {
        Some(std::mem::transmute::<Ptr, Plain>((*c).buffer))
    };
    if timed.is_none() && plain.is_none() {
        return INVALID;
    }
    let desc = std::slice::from_raw_parts_mut(b, n as usize);
    let channels = d.channels;
    let mut used = [0u64; 2];
    for (i, x) in desc.iter().enumerate() {
        let side = usize::from(x.input != 1);
        if !matches!(x.input, 0 | 1) || !(0..channels[side]).contains(&x.index) {
            return INVALID;
        }
        // OAS supports 64 lanes. Keep larger custom host layouts compatible.
        if x.index >= 64 {
            if desc[..i]
                .iter()
                .any(|other| other.input == x.input && other.index == x.index)
            {
                return INVALID;
            }
            continue;
        }
        let bit = 1u64 << x.index;
        if used[side] & bit != 0 {
            return INVALID;
        }
        used[side] |= bit;
    }
    if f != d.frames {
        let rc = change(p, d.rate, f);
        if rc != 0 {
            return rc;
        }
    }
    let d = device(p);
    // A replacement session may have a different channel layout.
    if d.channels != channels
        && desc
            .iter()
            .any(|x| x.index >= d.channels[usize::from(x.input != 1)])
    {
        return INVALID;
    }
    let mut lanes = Vec::<Lane>::with_capacity(desc.len());
    for x in desc.iter() {
        let input = x.input == 1;
        let index = x.index as usize;
        lanes.push(Lane {
            input,
            index,
            data: std::array::from_fn(|_| vec![0.; f as usize]),
        });
    }
    for (x, l) in desc.iter_mut().zip(&mut lanes) {
        x.halves = l.data.each_mut().map(|b| b.as_mut_ptr().cast())
    }
    *d.active.lock().unwrap() = lanes.iter().map(|l| (l.input, l.index)).collect();
    d.work.lock().unwrap().buffers = Some(Arc::new(Mutex::new(Buffers {
        rate: if (*c).rate.is_null() {
            None
        } else {
            Some(std::mem::transmute::<Ptr, unsafe extern "system" fn(f64)>(
                (*c).rate,
            ))
        },
        message: if (*c).message.is_null() {
            None
        } else {
            Some(std::mem::transmute::<Ptr, Message>((*c).message))
        },
        lanes,
        plain,
        timed,
    })));
    0
}
unsafe extern "system" fn start(p: This) -> i32 {
    let d = device(p);
    let mut thread = d.thread.lock().unwrap();
    if thread.is_some() {
        return if d.clock.run.load(SeqCst) {
            0
        } else {
            INVALID_MODE
        };
    }
    let embedded = (*p).primary && daw::running();
    let work = d.work.clone();
    let clock = d.clock.clone();
    let hz = d.rate;
    let wake = {
        let w = work.lock().unwrap();
        if w.buffers.is_none() {
            return INVALID_MODE;
        }
        w.remote.wake_handle()
    };
    let (ready, started) = std::sync::mpsc::sync_channel(1);
    clock.run.store(true, SeqCst);
    match std::thread::Builder::new()
        .name("ASIO Link client".into())
        .spawn(move || {
            let mut w = work.lock().unwrap();
            let Work { remote, buffers } = &mut *w;
            let buffers = buffers.as_ref().unwrap();
            let local = embedded
                && remote.bind_embedded({
                    let audio = buffers.clone();
                    let clock = clock.clone();
                    move |block, src, dst| {
                        // Never wait on a control notification from the hardware thread.
                        audio
                            .try_lock()
                            .is_ok_and(|mut b| b.process::<true>(block, src, dst, hz, &clock))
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
                    let b = control.as_deref().or(ipc.as_deref()).unwrap();
                    if flags & asio_link_host::multi::DRIVER_NOTICE != 0 {
                        remote.answer_driver(|| {
                            b.message
                                .is_some_and(|cb| cb(3, 0, null_mut(), null_mut()) == 1)
                        });
                    }
                    if rate != 0 {
                        if let Some(changed) = b.rate {
                            changed(rate as f64);
                        }
                    }
                    if flags & (1 << 6) != 0 {
                        *clock.latency.lock().unwrap() = remote.latency();
                    }
                    if let Some(message) = b.message {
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
                            if let Some(b) = ipc.as_deref_mut() {
                                b.process::<false>(block, src, dst, hz, &clock);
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
        Ok(h) => {
            if started.recv() != Ok(true) {
                let _ = h.join();
                return INVALID_MODE;
            }
            *thread = Some((h, wake));
            0
        }
        Err(_) => {
            d.clock.run.store(false, SeqCst);
            d.work.lock().unwrap().remote.pause();
            INVALID_MODE
        }
    }
}
unsafe extern "system" fn stop(p: This) -> i32 {
    device(p).halt();
    0
}
unsafe extern "system" fn dispose(p: This) -> i32 {
    let d = device(p);
    d.release_buffers();
    if (*p).desktop {
        let _ = refresh(p);
    }
    0
}
unsafe extern "system" fn latency(p: This, a: *mut i32, b: *mut i32) -> i32 {
    let Some(d) = device(p).ready() else {
        return INVALID_MODE;
    };
    if a.is_null() || b.is_null() {
        return INVALID;
    }
    let [li, lo] = *d.clock.latency.lock().unwrap();
    if li < 0 || lo < 0 {
        return INVALID_MODE;
    }
    *a = li;
    *b = lo;
    0
}
static METHODS: Table<24> = Table([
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
        return POINTER;
    }
    *out = null_mut();
    if key.is_null() || data.is_null() || !Document::supports_length(len) {
        return INVALID;
    }
    let Ok(profile) = Document::parse(std::slice::from_raw_parts(data, len).to_vec()) else {
        return INVALID;
    };
    let key = *key;
    let inv = Invite {
        key,
        channels,
        frames,
        rate: hz,
        profile,
    };
    let remote = match reserve(inv) {
        Ok(remote) => remote,
        Err(code) => return code,
    };
    let rc = make(false, &CLASS, out);
    if rc != 0 {
        return rc;
    }
    let obj = &mut *(*out as This);
    obj.table = METHODS.0.as_ptr();
    let latency = remote.latency();
    obj.peer = Some(Device {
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
