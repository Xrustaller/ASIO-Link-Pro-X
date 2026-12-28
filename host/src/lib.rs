//! ASIO x64 host. A caller supplies an owned, already activated IASIO object.
//! No device selection, COM registration or activation at load time.
#![cfg(all(windows, target_arch = "x86_64"))]
#[macro_use]
pub mod i18n;
use asio_link_core::{
    matrix::Matrix,
    oas::UNITY as UNITY_GAIN,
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

// Check sizes against ASIOBufferInfo, ASIOChannelInfo and ASIOCallbacks on x64.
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

// Zero-based indices in the Windows x64 IASIO vtable, including the three
// IUnknown entries. Driver errors carry the same slot number for diagnostics.
mod asio_slot {
    pub(super) const ADD_REF: usize = 1;
    pub(super) const RELEASE: usize = 2;
    pub(super) const INIT: usize = 3;
    pub(super) const START: usize = 7;
    pub(super) const STOP: usize = 8;
    pub(super) const GET_CHANNELS: usize = 9;
    pub(super) const GET_LATENCIES: usize = 10;
    pub(super) const GET_BUFFER_SIZE: usize = 11;
    pub(super) const CAN_SAMPLE_RATE: usize = 12;
    pub(super) const GET_SAMPLE_RATE: usize = 13;
    pub(super) const SET_SAMPLE_RATE: usize = 14;
    pub(super) const GET_CHANNEL_INFO: usize = 18;
    pub(super) const CREATE_BUFFERS: usize = 19;
    pub(super) const DISPOSE_BUFFERS: usize = 20;
    pub(super) const CONTROL_PANEL: usize = 21;
    pub(super) const OUTPUT_READY: usize = 23;
}

// ASIO message selectors are also bit positions in NOTICES and the peer protocol.
mod asio_message {
    pub(super) const SELECTOR_SUPPORTED: i32 = 1;
    pub(super) const ENGINE_VERSION: i32 = 2;
    pub(super) const RESET_REQUEST: i32 = 3;
    pub(super) const BUFFER_SIZE_CHANGE: i32 = 4;
    pub(super) const RESYNC_REQUEST: i32 = 5;
    pub(super) const LATENCIES_CHANGED: i32 = 6;
    pub(super) const SUPPORTS_TIME_INFO: i32 = 7;
    pub(super) const SUPPORTS_TIME_CODE: i32 = 8;
}

// The OAS channel index and the UI activity bitmap each cover 64 lanes.
const MAX_ROUTED_CHANNELS: usize = 64;
const WDM_CHANNELS: usize = 32;

// SAFETY: Each caller supplies a live COM object and the exact signature
// for the selected slot. Evaluate the receiver only once.
macro_rules! call {
    ($receiver:expr, $slot:expr, $result:ty $(, $arg_type:ty => $argument:expr)* $(,)?) => {{
        let receiver = $receiver;
        let vtable = *(receiver as *const *const Ptr);
        let method: unsafe extern "system" fn(Ptr, $($arg_type),*) -> $result =
            std::mem::transmute(*vtable.add($slot));
        method(receiver, $($argument),*)
    }};
}

struct DriverChannel {
    input: bool,
    index: usize,
    halves: [*mut u8; 2],
    codec: Channel,
}

mod bridge;
mod reset;
pub use bridge::{
    Activity, Bridge, ClientCallbacks, DawReset, Meter, ResetReason, Standalone, ToolConfig,
    Transfer,
};
struct Graph {
    output_ready_driver: Ptr,
    lanes: Vec<DriverChannel>,
    frames: usize,
    driver_inputs: Vec<f64>,
    output_mix: Vec<f64>,
    input_to_output: Matrix,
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
        time_info: Ptr,
        direct: i32,
        callback_start: std::time::Instant,
    ) {
        // The lane set is immutable until disposal. Missing lanes stay at
        // their allocation-time zero; every present lane is overwritten by
        // decode(add=false). Never publish a partially decoded block.
        for lane in self.lanes.iter().filter(|lane| lane.input) {
            let channel_start = lane.index * self.frames;
            let raw =
                std::slice::from_raw_parts(lane.halves[half], self.frames * lane.codec.stride);
            if lane
                .codec
                .decode(
                    raw,
                    &mut self.driver_inputs[channel_start..channel_start + self.frames],
                    UNITY_GAIN,
                    false,
                    None,
                )
                .is_err()
            {
                return;
            }
        }
        // Activity.peaks is collected separately in Client::process.
        // The host never reads the extra source peaks from this pass.
        // if self.input_to_output.render_metered(
        //     self.frames, &self.driver_inputs, &mut self.output_mix, &mut self.meters,
        // ).is_err() {
        if self
            .input_to_output
            .render(self.frames, &self.driver_inputs, &mut self.output_mix)
            .is_err()
        {
            return;
        }
        if let Some(client) = &mut self.client {
            client.process(
                half,
                time_info,
                direct,
                &self.driver_inputs,
                &mut self.output_mix,
                callback_start,
            );
        }
        let output_start = self
            .client
            .as_ref()
            .and_then(|client| client.period)
            .map(|_| std::time::Instant::now());
        let mut overload = false;
        let hardware = match &mut self.client {
            Some(client) => match client.device_output(&self.output_mix) {
                Ok(samples) => samples,
                Err(_) => return,
            },
            None => &self.output_mix[..],
        };
        for lane in self.lanes.iter().filter(|lane| !lane.input) {
            let channel_start = lane.index * self.frames;
            let raw =
                std::slice::from_raw_parts_mut(lane.halves[half], self.frames * lane.codec.stride);
            if channel_start >= hardware.len() {
                // Every supported ASIO format encodes positive zero as zero
                // bytes. Clear the actual driver half, including on hot mute.
                raw.fill(0);
                continue;
            }
            match lane
                .codec
                .encode_device(&hardware[channel_start..channel_start + self.frames], raw)
            {
                Ok(peak) => overload |= peak,
                Err(_) => return,
            }
        }
        if let Some(client) = self.client.as_mut().filter(|_| overload) {
            client.timing.overloads = client.timing.overloads.saturating_add(1);
        }
        // IASIO::outputReady, once per encoded block until the driver declines.
        if !self.output_ready_driver.is_null()
            && call!(self.output_ready_driver, asio_slot::OUTPUT_READY, i32) != 0
        {
            self.output_ready_driver = null_mut();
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
    *CLIENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Single process-wide IASIO owner. Callbacks only signal the UI thread.
static RESET: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static NOTICES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
// Positive values are ASIO selectors. Negative values identify local reset sources.
const RATE_CHANGED: i32 = -1;
const CLOCK_RESET: i32 = -2;
unsafe extern "system" fn buffer_switch(index: i32, direct: i32) {
    dispatch(index, direct, null_mut())
}

unsafe fn dispatch(index: i32, direct: i32, time_info: Ptr) {
    let callback_start = std::time::Instant::now();
    if !(0..=1).contains(&index) {
        return;
    }
    if let Ok(mut guard) = GRAPH.lock() {
        if let Some(graph) = guard.as_mut() {
            if let Some(client) = graph
                .client
                .as_mut()
                .filter(|client| client.period.is_some())
            {
                client.timing.begin(callback_start.elapsed());
            }
            graph.render(index as usize, time_info, direct, callback_start);
            if let Some(client) = &mut graph.client {
                if let Some(period) = client.period {
                    client.timing.finish(callback_start.elapsed(), period);
                }
            }
        }
    }
}

unsafe extern "system" fn buffer_switch_time_info(time_info: Ptr, index: i32, direct: i32) -> Ptr {
    dispatch(index, direct, time_info);
    time_info
}

unsafe extern "system" fn sample_rate_changed(sample_rate: f64) {
    reset::request(RATE_CHANGED);
    if let Some(rate_changed) = client_callbacks().and_then(|callbacks| callbacks.rate) {
        rate_changed(sample_rate)
    }
}

unsafe extern "system" fn asio_driver_message(
    selector: i32,
    value: i32,
    data: Ptr,
    option: *mut f64,
) -> i32 {
    use asio_message::*;
    if selector == RESET_REQUEST {
        reset::request(selector);
    }
    if let Some(callbacks) = client_callbacks() {
        let Some(notify) = callbacks.message else {
            return 0;
        };
        let answer = notify(selector, value, data, option);
        // AsioLink::asioMessage, 0x1800176e0: on a positive time-info
        // response probe time-code support as well.
        if selector == SUPPORTS_TIME_INFO && answer == 1 && callbacks.timed.is_some() {
            notify(SUPPORTS_TIME_CODE, 0, null_mut(), null_mut());
        }
        return answer;
    }
    match selector {
        SELECTOR_SUPPORTED => matches!(
            value,
            ENGINE_VERSION
                | RESET_REQUEST
                | RESYNC_REQUEST
                | LATENCIES_CHANGED
                | SUPPORTS_TIME_INFO
        ) as i32,
        ENGINE_VERSION => 2,
        RESET_REQUEST | RESYNC_REQUEST | LATENCIES_CHANGED | SUPPORTS_TIME_INFO => 1,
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

fn zeros<T: Default + Clone>(sample_count: usize) -> Result<Vec<T>> {
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(sample_count)
        .map_err(|_| Error::Allocation)?;
    buffer.resize(sample_count, T::default());
    Ok(buffer)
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
            call!(object, asio_slot::RELEASE, u32);
            return Err(Error::Busy);
        }
        // Session owns the COM reference from this point. Drop rolls back partial setup.
        let mut session = Self {
            object,
            callbacks: Box::new(Callbacks {
                switch: buffer_switch,
                rate: sample_rate_changed,
                message: asio_driver_message,
                time: buffer_switch_time_info,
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
        if window.is_some_and(|window_handle| {
            call!(object, asio_slot::INIT, i32, Ptr => window_handle) == 0
        }) {
            return Err(Error::Init);
        }
        check(
            asio_slot::GET_SAMPLE_RATE,
            call!(object, asio_slot::GET_SAMPLE_RATE, i32, *mut f64 => &mut session.rate),
        )?;
        let (mut physical_inputs, mut physical_outputs) = (0, 0);
        check(
            asio_slot::GET_CHANNELS,
            call!(
                object, asio_slot::GET_CHANNELS, i32,
                *mut i32 => &mut physical_inputs,
                *mut i32 => &mut physical_outputs,
            ),
        )?;
        if physical_inputs < 0
            || physical_outputs < 0
            || !session.rate.is_finite()
            || session.rate <= 0.
        {
            return Err(Error::InvalidConfig);
        }
        session.channels = [physical_inputs, physical_outputs];
        // The desktop owns the physical device. Hosted ASIO clients still
        // open only the descriptors they requested.
        let mixer = client
            .as_ref()
            .is_some_and(|client| client.buffer_use == bridge::BufferUse::Mixer);
        let hardware_outputs =
            if mixer { MAX_ROUTED_CHANNELS } else { outputs }.min(physical_outputs as usize);
        let count = inputs.min(physical_inputs as usize) + hardware_outputs;
        if count > i32::MAX as usize {
            return Err(Error::InvalidConfig);
        }
        session
            .buffers
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        if let Some(client) = &client {
            for lane in client.channels.iter().filter(|lane| !mixer || lane.input) {
                if lane.index
                    < if lane.input {
                        physical_inputs as usize
                    } else {
                        physical_outputs as usize
                    }
                {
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
            for (input, limit) in [
                (1, inputs.min(physical_inputs as usize)),
                (0, outputs.min(physical_outputs as usize)),
            ] {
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
        let buffer_ptr = if count == 0 {
            null_mut()
        } else {
            session.buffers.as_mut_ptr()
        };
        *CLIENT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            client.as_ref().map(|client| client.callbacks);
        check(
            asio_slot::CREATE_BUFFERS,
            call!(
                object, asio_slot::CREATE_BUFFERS, i32,
                *mut Buffer => buffer_ptr,
                i32 => count as i32,
                i32 => frames,
                *mut Callbacks => &mut *session.callbacks,
            ),
        )?;
        session.allocated = true;
        let mut lanes = Vec::new();
        lanes
            .try_reserve_exact(count)
            .map_err(|_| Error::Allocation)?;
        for buffer in &session.buffers {
            if buffer.halves.iter().any(|half| half.is_null())
                || buffer.index < 0
                || buffer.index as usize
                    >= if buffer.input == 1 {
                        inputs
                    } else {
                        hardware_outputs
                    }
            {
                return Err(Error::BadBuffers);
            }
            let mut info = Info {
                index: buffer.index,
                input: buffer.input,
                ..Default::default()
            };
            check(
                asio_slot::GET_CHANNEL_INFO,
                call!(object, asio_slot::GET_CHANNEL_INFO, i32, *mut Info => &mut info),
            )?;
            let format = Format::from_asio(info.kind).ok_or(Error::Unsupported(info.kind))?;
            lanes.push(DriverChannel {
                input: buffer.input == 1,
                index: buffer.index as usize,
                halves: buffer.halves,
                codec: Channel {
                    format,
                    stride: format.width(),
                },
            })
        }
        let frames_per_channel = frames as usize;
        if let Some(client) = &mut client {
            client.hardware = zeros(hardware_outputs * frames_per_channel)?;
            // Sparse IASIO descriptors need the highest input index, not the
            // number of descriptors. The graph still routes the full bus.
            client.input_meter_samples = lanes
                .iter()
                .filter(|lane| lane.input)
                .map(|lane| (lane.index + 1) * frames_per_channel)
                .max()
                .unwrap_or(0);
        }
        let graph = Graph {
            output_ready_driver: if (*(*(object as *const *const Ptr)).add(asio_slot::OUTPUT_READY))
                .is_null()
            {
                null_mut()
            } else {
                object
            },
            lanes,
            frames: frames_per_channel,
            driver_inputs: zeros(inputs * frames_per_channel)?,
            output_mix: zeros(outputs * frames_per_channel)?,
            input_to_output: mix,
            // meters: zeros(inputs)?,
            processed: 0,
            client,
        };
        *GRAPH
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(graph);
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
            .and_then(|guard| guard.as_ref().map(|graph| graph.processed))
            .unwrap_or_default()
    }

    pub fn start(&mut self) -> Result<()> {
        if !self.running {
            if let Some(link) = &self.vad {
                link.start().map_err(|_| Error::Init)?
            }
            if let Err(error) = check(asio_slot::START, unsafe {
                call!(self.object, asio_slot::START, i32)
            }) {
                if let Some(link) = &self.vad {
                    let _ = link.stop();
                }
                return Err(error);
            }
            self.running = true
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        if self.running {
            check(asio_slot::STOP, unsafe {
                call!(self.object, asio_slot::STOP, i32)
            })?;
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
        reset::disarm();
        let _ = self.stop();
        let graph = GRAPH
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(graph);
        unsafe {
            if self.allocated {
                call!(self.object, asio_slot::DISPOSE_BUFFERS, i32);
            }
            call!(self.object, asio_slot::RELEASE, u32);
        }
        *CLIENT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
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
pub mod wasapi;
