//! Explicit IASIO client for an existing Rust host. No COM registration.
use super::*;
use asio_link_core::oas::Document;
use asio_link_host::multi::{Block, Key, Remote};
use std::{
    sync::{atomic::AtomicBool, Arc},
    thread::JoinHandle,
};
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
    message: Option<Message>,
    lanes: Vec<Lane>,
    plain: Option<Plain>,
    timed: Option<Switch>,
}
struct Work {
    remote: Remote,
    buffers: Option<Buffers>,
}
struct ClockState {
    now: Mutex<(u64, u64)>,
    run: AtomicBool,
}
pub(super) struct Device {
    latency: [i32; 2],
    channels: i32,
    frames: i32,
    rate: f64,
    work: Arc<Mutex<Work>>,
    clock: Arc<ClockState>,
    thread: Mutex<Option<JoinHandle<()>>>,
    initialized: AtomicBool,
    active: Mutex<Vec<(bool, usize)>>,
}
impl Device {
    pub(super) fn halt(&self) {
        let mut thread = self.thread.lock().unwrap();
        self.clock.run.store(false, SeqCst);
        if let Some(worker) = thread.take() {
            let _ = worker.join();
        }
    }
}
impl Buffers {
    unsafe fn process(
        &mut self,
        block: Block,
        src: &[f64],
        dst: &mut [f64],
        rate: f64,
        clock: &ClockState,
    ) {
        if !clock.run.load(SeqCst) || !(0..=1).contains(&block.half) {
            return;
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
                buf.copy_from_slice(&src[start..start + len])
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
            dst[start..start + data.len()].copy_from_slice(data);
        }
    }
}
unsafe fn device<'a>(p: This) -> &'a Device {
    (*p).peer.as_ref().unwrap()
}
pub(super) unsafe extern "system" fn init(p: This, _: Ptr) -> i32 {
    device(p).initialized.store(true, SeqCst);
    1
}
unsafe extern "system" fn name(_: This, out: *mut u8) {
    text(out, "ASIO Link Pro X")
}
unsafe extern "system" fn channels(p: This, a: *mut i32, b: *mut i32) -> i32 {
    if a.is_null() || b.is_null() {
        return INVALID;
    }
    *a = device(p).channels;
    *b = *a;
    0
}
unsafe extern "system" fn size(p: This, a: *mut i32, b: *mut i32, c: *mut i32, d: *mut i32) -> i32 {
    if [a, b, c, d].iter().any(|v| v.is_null()) {
        return INVALID;
    }
    *a = device(p).frames;
    *b = *a;
    *c = *a;
    *d = -1;
    0
}
unsafe extern "system" fn rate(p: This, out: *mut f64) -> i32 {
    if out.is_null() {
        return INVALID;
    }
    *out = device(p).rate;
    0
}
unsafe extern "system" fn can_rate(p: This, r: f64) -> i32 {
    if r == device(p).rate {
        0
    } else {
        -995
    }
}
unsafe extern "system" fn position(p: This, n: *mut [u32; 2], t: *mut [u32; 2]) -> i32 {
    if n.is_null() || t.is_null() {
        return INVALID;
    }
    let (a, b) = *device(p).clock.now.lock().unwrap();
    *n = [(a >> 32) as u32, a as u32];
    *t = [(b >> 32) as u32, b as u32];
    0
}
unsafe extern "system" fn info(p: This, ch: *mut Info) -> i32 {
    let Some(c) = ch.as_mut() else { return INVALID };
    if !(0..device(p).channels).contains(&c.index) || !matches!(c.input, 0 | 1) {
        return -1000;
    }
    c.kind = 20;
    c.group = 0;
    c.active = device(p)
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
    let d = device(p);
    if !d.initialized.load(SeqCst) || d.thread.lock().unwrap().is_some() {
        return -997;
    }
    if b.is_null() || c.is_null() || n <= 0 || n as i64 > d.channels as i64 * 2 || f != d.frames {
        return INVALID;
    }
    let mut work = d.work.lock().unwrap();
    if work.buffers.is_some() {
        return -997;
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
    let mut lanes = Vec::<Lane>::new();
    for x in desc.iter() {
        let input = x.input == 1;
        let index = x.index as usize;
        if !matches!(x.input, 0 | 1)
            || index >= d.channels as usize
            || lanes.iter().any(|l| l.index == index && l.input == input)
        {
            return INVALID;
        }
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
    work.buffers = Some(Buffers {
        message: if (*c).message.is_null() {
            None
        } else {
            Some(std::mem::transmute::<Ptr, Message>((*c).message))
        },
        lanes,
        plain,
        timed,
    });
    0
}
unsafe extern "system" fn start(p: This) -> i32 {
    let d = device(p);
    let mut thread = d.thread.lock().unwrap();
    if thread.is_some() {
        return if d.clock.run.load(SeqCst) { 0 } else { -997 };
    }
    let work = d.work.clone();
    let clock = d.clock.clone();
    let hz = d.rate;
    {
        let mut w = work.lock().unwrap();
        if w.buffers.is_none() || w.remote.enable().is_err() {
            return -997;
        }
    }
    clock.run.store(true, SeqCst);
    match std::thread::Builder::new()
        .name("ASIO Link client".into())
        .spawn(move || {
            let mut w = work.lock().unwrap();
            let Work { remote, buffers } = &mut *w;
            let b = buffers.as_mut().unwrap();
            while clock.run.load(SeqCst) {
                if remote
                    .process(|block, src, dst| b.process(block, src, dst, hz, &clock))
                    .is_err()
                {
                    break;
                }
            }
            remote.pause();
            clock.run.store(false, SeqCst);
        }) {
        Ok(h) => {
            *thread = Some(h);
            0
        }
        Err(_) => {
            d.clock.run.store(false, SeqCst);
            d.work.lock().unwrap().remote.pause();
            -997
        }
    }
}
unsafe extern "system" fn stop(p: This) -> i32 {
    device(p).halt();
    0
}
unsafe extern "system" fn dispose(p: This) -> i32 {
    let d = device(p);
    d.halt();
    d.work.lock().unwrap().buffers = None;
    d.active.lock().unwrap().clear();
    0
}
unsafe extern "system" fn latency(p: This, a: *mut i32, b: *mut i32) -> i32 {
    if a.is_null() || b.is_null() {
        return INVALID;
    }
    let [li, lo] = device(p).latency;
    if li < 0 || lo < 0 {
        return -997;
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
    can_rate as Ptr,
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
    if key.is_null() || data.is_null() || !matches!(len, 165320 | 231448 | 297576) {
        return INVALID;
    }
    let Ok(profile) = Document::parse(std::slice::from_raw_parts(data, len).to_vec()) else {
        return INVALID;
    };
    let mut remote =
        match Remote::reserve(*key, channels as usize, frames as usize, hz, &profile.main) {
            Ok(r) => r,
            Err(e) => return mapped(Err(e)),
        };
    if profile.has_looper() {
        let Ok(aux) = profile.auxiliary(false) else {
            return INVALID;
        };
        if let Err(e) = remote.set_looper(&aux) {
            return mapped(Err(e));
        }
    }
    let rc = make(false, &CLASS, out);
    if rc != 0 {
        return rc;
    }
    let obj = &mut *(*out as This);
    obj.table = METHODS.0.as_ptr();
    obj.peer = Some(Device {
        latency: remote.latency(),
        channels: channels as i32,
        frames: frames as i32,
        rate: hz,
        work: Arc::new(Mutex::new(Work {
            remote,
            buffers: None,
        })),
        clock: Arc::new(ClockState {
            now: Mutex::new((0, 0)),
            run: AtomicBool::new(false),
        }),
        thread: Mutex::new(None),
        initialized: AtomicBool::new(false),
        active: Mutex::new(Vec::new()),
    });
    0
}
