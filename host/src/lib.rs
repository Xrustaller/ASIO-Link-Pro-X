//! ASIO x64 host. A caller supplies an owned, already activated IASIO object.
//! No device selection, COM registration or activation at load time.
#![cfg(all(windows, target_arch = "x86_64"))]
#[macro_use]
pub mod i18n;
use asio_link_core::{
    matrix::Matrix,
    pcm::{Channel, Format},
};
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
type Ptr = *mut c_void;
#[repr(C)]
pub struct Buffer {
    input: i32,
    index: i32,
    halves: [*mut u8; 2],
}
#[repr(C)]
#[derive(Default)]
pub struct Info {
    index: i32,
    input: i32,
    active: i32,
    group: i32,
    kind: i32,
    name: [u8; 32],
}
#[repr(C)]
struct Callbacks {
    switch: unsafe extern "system" fn(i32, i32),
    rate: unsafe extern "system" fn(f64),
    message: unsafe extern "system" fn(i32, i32, Ptr, *mut f64) -> i32,
    time: unsafe extern "system" fn(Ptr, i32, i32) -> Ptr,
}
const _: () =
    assert!(size_of::<Buffer>() == 24 && size_of::<Info>() == 52 && size_of::<Callbacks>() == 32);

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Busy,
    Init,
    InvalidConfig,
    Driver(usize, i32),
    BadBuffers,
    Unsupported(i32),
    Allocation,
}
type Result<T> = std::result::Result<T, Error>;
fn check(slot: usize, code: i32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::Driver(slot, code))
    }
}
macro_rules! call {
 ($p:expr,$slot:expr,$ret:ty $(,$ty:ty=>$arg:expr)*)=>{{
 let p=$p;
 let table=*(p as *const *const Ptr);
 let f:unsafe extern "system" fn(Ptr,$($ty),*)->$ret=std::mem::transmute(*table.add($slot));
 f(p,$($arg),*)
 }}
}
struct Lane {
    input: bool,
    index: usize,
    halves: [*mut u8; 2],
    codec: Channel,
}
mod bridge;
pub use bridge::{
    Activity, Bridge, ClientCallbacks, DawReset, Meter, ResetReason, Standalone, ToolConfig,
    Transfer,
};
struct Graph {
    ready: Ptr,
    lanes: Vec<Lane>,
    frames: usize,
    src: Vec<f64>,
    dst: Vec<f64>,
    mix: Matrix,
    // meters: Vec<i64>,
    processed: u64,
    client: Option<bridge::Client>,
}
// SAFETY: driver storage lives until disposeBuffers. Only the driver callback
// accesses the selected half. The graph is removed under the lock before disposal.
unsafe impl Send for Graph {}
impl Graph {
    unsafe fn render(
        &mut self,
        half: usize,
        time: Ptr,
        direct: i32,
        callback_start: std::time::Instant,
    ) {
        // The lane set is immutable until disposal. Missing lanes stay at
        // their allocation-time zero; every present lane is overwritten by
        // decode(add=false). Never publish a partially decoded block.
        for l in self.lanes.iter().filter(|l| l.input) {
            let n = l.index * self.frames;
            let raw = std::slice::from_raw_parts(l.halves[half], self.frames * l.codec.stride);
            if l.codec
                .decode(raw, &mut self.src[n..n + self.frames], 256, false, None)
                .is_err()
            {
                return;
            }
        }
        // Activity.peaks is collected separately in Client::process.
        // The host never reads the extra source peaks from this pass.
        // if self.mix.render_metered(self.frames, &self.src, &mut self.dst, &mut self.meters).is_err() {
        if self
            .mix
            .render(self.frames, &self.src, &mut self.dst)
            .is_err()
        {
            return;
        }
        if let Some(client) = &mut self.client {
            client.process(half, time, direct, &self.src, &mut self.dst, callback_start);
        }
        let output_start = self
            .client
            .as_ref()
            .and_then(|c| c.period)
            .map(|_| std::time::Instant::now());
        let mut overload = false;
        let hardware = match &mut self.client {
            Some(client) => match client.device_output(&self.dst) {
                Ok(samples) => samples,
                Err(_) => return,
            },
            None => &self.dst[..],
        };
        for l in self.lanes.iter().filter(|l| !l.input) {
            let n = l.index * self.frames;
            let raw = std::slice::from_raw_parts_mut(l.halves[half], self.frames * l.codec.stride);
            if n >= hardware.len() {
                // Every supported ASIO format encodes positive zero as zero
                // bytes. Clear the actual driver half, including on hot mute.
                raw.fill(0);
                continue;
            }
            match l.codec.encode_device(&hardware[n..n + self.frames], raw) {
                Ok(peak) => overload |= peak,
                Err(_) => return,
            }
        }
        if let Some(c) = self.client.as_mut().filter(|_| overload) {
            c.timing.overloads = c.timing.overloads.saturating_add(1);
        }
        // IASIO::outputReady, once per encoded block until the driver declines.
        if !self.ready.is_null() && call!(self.ready, 23, i32) != 0 {
            self.ready = null_mut();
        }
        if let (Some(start), Some(client)) = (output_start, &mut self.client) {
            client.timing.output = start.elapsed().as_micros() as u64;
        }
        self.processed = self.processed.wrapping_add(1);
        if let Some(client) = &mut self.client {
            client.publish_meters(self.processed);
        }
    }
}
// ASIO callbacks have no user-data argument. Never redirect a live stream
// into a different session.
static IN_USE: AtomicBool = AtomicBool::new(false);
static GRAPH: Mutex<Option<Graph>> = Mutex::new(None);
// A driver may negotiate time info during createBuffers, before GRAPH exists.
// Copy the callbacks out before calling application code (position queries
// and nested messages must not contend with the render lock).
static CLIENT: Mutex<Option<ClientCallbacks>> = Mutex::new(None);
fn client_callbacks() -> Option<ClientCallbacks> {
    *CLIENT.lock().unwrap_or_else(|e| e.into_inner())
}
// Single process-wide IASIO owner. Callbacks only signal the UI thread.
static RESET: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static NOTICES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
const RATE_CHANGED: i32 = -1;
const CLOCK_RESET: i32 = -2;
unsafe extern "system" fn switch(index: i32, direct: i32) {
    dispatch(index, direct, null_mut())
}
unsafe fn dispatch(index: i32, direct: i32, t: Ptr) {
    let callback_start = std::time::Instant::now();
    if !(0..=1).contains(&index) {
        return;
    }
    if let Ok(mut guard) = GRAPH.lock() {
        if let Some(g) = guard.as_mut() {
            if let Some(c) = g.client.as_mut().filter(|c| c.period.is_some()) {
                c.timing.begin(callback_start.elapsed());
            }
            g.render(index as usize, t, direct, callback_start);
            if let Some(c) = &mut g.client {
                if let Some(period) = c.period {
                    c.timing.finish(callback_start.elapsed(), period);
                }
            }
        }
    }
}
unsafe extern "system" fn time(t: Ptr, index: i32, direct: i32) -> Ptr {
    dispatch(index, direct, t);
    t
}
unsafe extern "system" fn changed(_rate: f64) {
    RESET.store(RATE_CHANGED, Ordering::Release);
    if let Some(cb) = client_callbacks().and_then(|c| c.rate) {
        cb(_rate)
    }
}
unsafe extern "system" fn message(selector: i32, value: i32, data: Ptr, opt: *mut f64) -> i32 {
    if let Some(c) = client_callbacks() {
        if selector == 3 {
            RESET.store(selector, Ordering::Release)
        }
        let Some(cb) = c.message else { return 0 };
        let answer = cb(selector, value, data, opt);
        // AsioLink::asioMessage, 0x1800176e0: on a positive time-info
        // response probe time-code support as well.
        if selector == 7 && answer == 1 && c.timed.is_some() {
            cb(8, 0, null_mut(), null_mut());
        }
        return answer;
    }
    match selector {
        1 => matches!(value, 2 | 3 | 5 | 6 | 7) as i32,
        2 => 2,
        5 | 6 => 1,
        3 => {
            RESET.store(selector, Ordering::Release);
            1
        }
        7 => 1,
        _ => 0,
    }
}
pub struct Session {
    vad: Option<std::sync::Arc<vad::Link>>,
    object: Ptr,
    callbacks: Box<Callbacks>,
    buffers: Vec<Buffer>,
    allocated: bool,
    running: bool,
    rate: f64,
    channels: [i32; 2],
}
fn zeros<T: Default + Clone>(n: usize) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| Error::Allocation)?;
    v.resize(n, T::default());
    Ok(v)
}
impl Session {
    /// # Safety
    /// Supply a valid x64 IASIO COM reference on its owner thread and the host
    /// window (or null). The reference is consumed, including on failure.
    /// The driver must provide buffers for the negotiated frame count, serialize
    /// callbacks and stop calling them before disposeBuffers returns.
    pub unsafe fn attach(
        object: Ptr,
        window: Ptr,
        frames: i32,
        inputs: usize,
        outputs: usize,
        mix: Matrix,
    ) -> Result<Self> {
        Self::open(object, Some(window), frames, inputs, outputs, mix, None)
    }
    unsafe fn open(
        object: Ptr,
        window: Option<Ptr>,
        frames: i32,
        inputs: usize,
        outputs: usize,
        mix: Matrix,
        mut client: Option<bridge::Client>,
    ) -> Result<Self> {
        if object.is_null() {
            return Err(Error::Init);
        }
        if IN_USE.swap(true, Ordering::AcqRel) {
            call!(object, 2, u32);
            return Err(Error::Busy);
        }
        let mut session = Self {
            object,
            callbacks: Box::new(Callbacks {
                switch,
                rate: changed,
                message,
                time,
            }),
            buffers: vec![],
            vad: None,
            allocated: false,
            running: false,
            rate: 0.,
            channels: [0; 2],
        };
        RESET.store(0, Ordering::Release);
        NOTICES.store(0, Ordering::Release);
        if frames <= 0 || inputs > i32::MAX as usize || outputs > i32::MAX as usize {
            return Err(Error::InvalidConfig);
        }
        if window.is_some_and(|w| call!(object,3,i32,Ptr=>w) == 0) {
            return Err(Error::Init);
        }
        check(13, call!(object,13,i32,*mut f64=>&mut session.rate))?;
        let (mut ni, mut no) = (0, 0);
        check(9, call!(object,9,i32,*mut i32=>&mut ni,*mut i32=>&mut no))?;
        if ni < 0 || no < 0 || !session.rate.is_finite() || session.rate <= 0. {
            return Err(Error::InvalidConfig);
        }
        session.channels = [ni, no];
        // The desktop owns the physical device. Hosted ASIO clients still
        // open only the descriptors they requested.
        let mixer = client
            .as_ref()
            .is_some_and(|c| c.buffer_use == bridge::BufferUse::Mixer);
        let hardware_outputs = if mixer { 64 } else { outputs }.min(no as usize);
        let count = inputs.min(ni as usize) + hardware_outputs;
        if count > i32::MAX as usize {
            return Err(Error::InvalidConfig);
        }
        session
            .buffers
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        if let Some(c) = &client {
            for lane in c.channels.iter().filter(|lane| !mixer || lane.input) {
                if lane.index < if lane.input { ni as usize } else { no as usize } {
                    session.buffers.push(Buffer {
                        input: lane.input as i32,
                        index: lane.index as i32,
                        halves: [null_mut(); 2],
                    });
                }
            }
            if mixer {
                for index in 0..hardware_outputs {
                    session.buffers.push(Buffer {
                        input: 0,
                        index: index as i32,
                        halves: [null_mut(); 2],
                    });
                }
            }
        } else {
            for (input, limit) in [(1, inputs.min(ni as usize)), (0, outputs.min(no as usize))] {
                for index in 0..limit {
                    session.buffers.push(Buffer {
                        input,
                        index: index as i32,
                        halves: [null_mut(); 2],
                    })
                }
            }
        }
        let count = session.buffers.len();
        let raw = if count == 0 {
            null_mut()
        } else {
            session.buffers.as_mut_ptr()
        };
        *CLIENT.lock().unwrap_or_else(|e| e.into_inner()) = client.as_ref().map(|c| c.callbacks);
        check(
            19,
            call!(object,19,i32,*mut Buffer=>raw,i32=>count as i32,i32=>frames,*mut Callbacks=>&mut *session.callbacks),
        )?;
        session.allocated = true;
        let mut lanes = Vec::new();
        lanes
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        for b in &session.buffers {
            if b.halves.iter().any(|p| p.is_null())
                || b.index < 0
                || b.index as usize
                    >= if b.input == 1 {
                        inputs
                    } else {
                        hardware_outputs
                    }
            {
                return Err(Error::BadBuffers);
            }
            let mut info = Info {
                index: b.index,
                input: b.input,
                ..Default::default()
            };
            check(18, call!(object,18,i32,*mut Info=>&mut info))?;
            let format = Format::from_asio(info.kind).ok_or(Error::Unsupported(info.kind))?;
            lanes.push(Lane {
                input: b.input == 1,
                index: b.index as usize,
                halves: b.halves,
                codec: Channel {
                    format,
                    stride: format.width(),
                },
            })
        }
        let f = frames as usize;
        if let Some(client) = &mut client {
            client.hardware = zeros(hardware_outputs * f)?;
            // Sparse IASIO descriptors need the highest input index, not the
            // number of descriptors. The graph still routes the full bus.
            client.input_meter_samples = lanes
                .iter()
                .filter(|lane| lane.input)
                .map(|lane| (lane.index + 1) * f)
                .max()
                .unwrap_or(0);
        }
        let graph = Graph {
            ready: if (*(*(object as *const *const Ptr)).add(23)).is_null() {
                null_mut()
            } else {
                object
            },
            lanes,
            frames: f,
            src: zeros(inputs * f)?,
            dst: zeros(outputs * f)?,
            mix,
            // meters: zeros(inputs)?,
            processed: 0,
            client,
        };
        *GRAPH.lock().unwrap_or_else(|e| e.into_inner()) = Some(graph);
        Ok(session)
    }
    pub fn sample_rate(&self) -> f64 {
        self.rate
    }
    pub fn physical_channels(&self) -> [i32; 2] {
        self.channels
    }
    pub fn reset_requested(&self) -> bool {
        RESET.load(Ordering::Acquire) != 0
    }
    pub fn blocks(&self) -> u64 {
        GRAPH
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|g| g.processed))
            .unwrap_or_default()
    }
    pub fn start(&mut self) -> Result<()> {
        if !self.running {
            if let Some(link) = &self.vad {
                link.start().map_err(|_| Error::Init)?
            }
            if let Err(e) = check(7, unsafe { call!(self.object, 7, i32) }) {
                if let Some(link) = &self.vad {
                    let _ = link.stop();
                }
                return Err(e);
            }
            self.running = true
        }
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        if self.running {
            check(8, unsafe { call!(self.object, 8, i32) })?;
            self.running = false
        }
        if let Some(link) = &self.vad {
            link.stop().map_err(|_| Error::Init)?
        }
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop();
        GRAPH.lock().unwrap_or_else(|e| e.into_inner()).take();
        unsafe {
            if self.allocated {
                call!(self.object, 20, i32);
            }
            call!(self.object, 2, u32);
        }
        *CLIENT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        IN_USE.store(false, Ordering::Release);
    }
}
pub mod catalog;
pub mod multi;
pub mod probe;
#[cfg(test)]
mod tests;
pub mod vad;

pub mod media;

pub mod invite;

pub mod warm;
