//! Optional Windows devices. Device activation, conversion and reconnects all
//! run off the ASIO thread. Only planar mixing and bounded queue I/O happen here.
use crate::{Standalone, GRAPH};
use asio_link_core::{
    matrix::Matrix,
    oas::{Route, UNITY},
};
use std::sync::Arc;

mod io;
mod queue;
mod worker;

pub use io::{list, Endpoint};
#[cfg(test)]
pub(crate) use worker::tests::install_test_rack;
use worker::Port;

pub const WINDOWS_IN: u32 = 12;
pub const WINDOWS_OUT: u32 = 13;
pub const SLOTS: usize = 4;
const CHANNELS: usize = 2 * SLOTS;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub inputs: [Option<Endpoint>; SLOTS],
    pub outputs: [Option<Endpoint>; SLOTS],
    /// Strict per-device opt-in. A failed exclusive open must never use the shared mixer.
    pub exclusive_outputs: [bool; SLOTS],
    pub routes: Vec<Route>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Access {
    Capture,
    Shared,
    Exclusive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub inputs: [PortStatus; SLOTS],
    pub outputs: [PortStatus; SLOTS],
}

/// Capture, then playback, by slot. Zero means no open stream.
pub type SessionIds = [[u32; SLOTS]; 2];

/// Counts events over the lifetime of a port, including device reopens.
/// A single event can affect any number of audio frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortEvents {
    pub underruns: u64,
    pub overflows: u64,
    pub trims: u64,
    pub discontinuities: u64,
}

impl PortEvents {
    pub fn total(self) -> u64 {
        self.underruns + self.overflows + self.trims + self.discontinuities
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PortStatus {
    pub online: bool,
    pub channels: usize,
    pub rate: u32,
    pub latency_ms: u32,
    /// Total events, retained for consumers of the original meter API.
    pub drops: u64,
    pub events: PortEvents,
    pub peaks: [f32; 2],
}

type Ports = [Option<Arc<Port>>; SLOTS];

#[derive(Default, Clone)]
pub(crate) struct Devices {
    inputs: Ports,
    outputs: Ports,
}

impl Config {
    fn validate(&self) -> Result<(), String> {
        if self
            .exclusive_outputs
            .iter()
            .zip(&self.outputs)
            .any(|(&exclusive, output)| exclusive && output.is_none())
        {
            return Err(routing_error(crate::Error::InvalidConfig));
        }
        for slots in [&self.inputs, &self.outputs] {
            for (i, endpoint) in slots.iter().enumerate() {
                let Some(endpoint) = endpoint else { continue };
                if endpoint.id.is_empty()
                    || endpoint.id.contains('\0')
                    || !(1..=2).contains(&endpoint.channels)
                    || slots[..i].iter().flatten().any(|e| e.id == endpoint.id)
                {
                    return Err(routing_error(crate::Error::InvalidConfig));
                }
            }
        }
        if self.routes.iter().any(|route| {
            let slots = match route.group {
                WINDOWS_IN => &self.inputs,
                WINDOWS_OUT => &self.outputs,
                _ => return true,
            };
            let row = usize::from(route.row);
            route.bank > 1
                || route.column >= 64
                || !(0..=UNITY).contains(&route.level)
                || slots
                    .get(row / 2)
                    .and_then(Option::as_ref)
                    .is_none_or(|e| row % 2 >= e.channels)
        }) {
            return Err(routing_error(crate::Error::InvalidConfig));
        }
        Ok(())
    }

    fn matrix(&self, group: u32, bank: u8) -> Result<Matrix, &'static str> {
        let routes = self
            .routes
            .iter()
            .filter(|route| route.group == group && route.bank == bank && route.level > 0)
            .map(|route| {
                let (device, host) = (route.row as usize, route.column as usize);
                let (source, destination) = if group == WINDOWS_IN {
                    (device, host)
                } else {
                    (host, device)
                };
                (
                    source,
                    destination,
                    f64::from(route.level) / f64::from(UNITY),
                )
            })
            .collect();
        Matrix::new(routes)
    }
}

pub(crate) struct Rack {
    devices: Devices,
    to_input: Matrix,
    to_output: Matrix,
    from_input: Matrix,
    from_output: Matrix,
    frames: usize,
    output_samples: std::ops::Range<usize>,
    scratch: Vec<f64>,
}

impl Rack {
    fn prepare(
        config: &Config,
        previous: Devices,
        frames: usize,
        mut connect: impl FnMut(&Endpoint, Access) -> Result<Arc<Port>, String>,
    ) -> Result<Option<Box<Self>>, String> {
        config.validate()?;
        if config
            .inputs
            .iter()
            .chain(&config.outputs)
            .all(Option::is_none)
        {
            return Ok(None);
        }
        let mut devices = Devices::default();
        for (input, slots, current, next) in [
            (true, &config.inputs, &previous.inputs, &mut devices.inputs),
            (
                false,
                &config.outputs,
                &previous.outputs,
                &mut devices.outputs,
            ),
        ] {
            for (i, (slot, endpoint)) in next.iter_mut().zip(slots).enumerate() {
                let Some(endpoint) = endpoint else { continue };
                let access = if input {
                    Access::Capture
                } else if config.exclusive_outputs[i] {
                    Access::Exclusive
                } else {
                    Access::Shared
                };
                *slot = Some(
                    match current
                        .iter()
                        .flatten()
                        .find(|p| p.id == endpoint.id && p.access == access)
                    {
                        Some(port) => Arc::clone(port),
                        None => connect(endpoint, access)?,
                    },
                );
            }
        }
        let pair = 2 * frames;
        let outputs = &devices.outputs;
        let first = outputs.iter().position(Option::is_some).unwrap_or(0);
        let end = outputs
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |i| i + 1);
        Ok(Some(Box::new(Self {
            devices,
            to_input: config.matrix(WINDOWS_IN, 0)?,
            to_output: config.matrix(WINDOWS_IN, 1)?,
            from_input: config.matrix(WINDOWS_OUT, 0)?,
            from_output: config.matrix(WINDOWS_OUT, 1)?,
            frames,
            output_samples: first * pair..end * pair,
            scratch: vec![0.; CHANNELS * frames],
        })))
    }

    pub(crate) fn receive(&mut self, host: &mut [f64], output: &mut [f64]) {
        let frames = self.frames;
        if self.devices.inputs.iter().all(Option::is_none) {
            return;
        }
        for (slot, lane) in self.scratch.chunks_exact_mut(2 * frames).enumerate() {
            if let Some(port) = &self.devices.inputs[slot] {
                let mut peaks = [0.; 2];
                let session = port.receive(lane, &mut peaks);
                port.publish(session, peaks);
            }
        }
        // Config validation disallows routes from missing ports. Every
        // selected input overwrites both lanes, including on an underrun.
        let _ = self.to_input.accumulate(frames, &self.scratch, host);
        let _ = self.to_output.accumulate(frames, &self.scratch, output);
    }

    pub(crate) fn send(&mut self, host: &[f64], output: &[f64]) {
        let frames = self.frames;
        if self.output_samples.is_empty() {
            return;
        }
        // Clear all selected outputs together, including any without a route.
        self.scratch[self.output_samples.clone()].fill(0.);
        let _ = self.from_input.accumulate(frames, host, &mut self.scratch);
        let _ = self
            .from_output
            .accumulate(frames, output, &mut self.scratch);
        for (slot, lane) in self.scratch.chunks_exact(2 * frames).enumerate() {
            if let Some(port) = &self.devices.outputs[slot] {
                let mut peaks = [0.; 2];
                let session = port.send(lane, &mut peaks);
                port.publish(session, peaks);
            }
        }
    }
}

impl Devices {
    fn sessions(&self) -> SessionIds {
        [&self.inputs, &self.outputs].map(|ports| {
            ports
                .each_ref()
                .map(|p| p.as_ref().map_or(0, |p| p.session()))
        })
    }

    fn status(&self) -> Status {
        self.readings().1
    }

    fn readings(&self) -> (SessionIds, Status) {
        let mut ids = SessionIds::default();
        let mut status = Status::default();
        for (row, ports, values) in [
            (0, &self.inputs, &mut status.inputs),
            (1, &self.outputs, &mut status.outputs),
        ] {
            for (slot, port) in ports.iter().enumerate() {
                if let Some(port) = port {
                    (ids[row][slot], values[slot]) = port.take_reading();
                }
            }
        }
        (ids, status)
    }

    fn from_rack(rack: &Option<Box<Rack>>) -> Self {
        rack.as_ref()
            .map(|rack| rack.devices.clone())
            .unwrap_or_default()
    }
}

fn routing_error(e: crate::Error) -> String {
    local_format!(FMT_ROUTING_ERROR, e = e)
}

fn with_client<T>(action: impl FnOnce(&mut crate::bridge::Client) -> T) -> Result<T, String> {
    for attempt in 0..=20 {
        match GRAPH.try_lock() {
            Ok(mut graph) => {
                return graph
                    .as_mut()
                    .and_then(|g| g.client.as_mut())
                    .map(action)
                    .ok_or_else(|| routing_error(crate::Error::Init))
            }
            Err(std::sync::TryLockError::WouldBlock) if attempt < 20 => {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(_) => break,
        }
    }
    Err(routing_error(crate::Error::Busy))
}

impl Standalone {
    /// Control thread only. Keep the existing graph active while creating
    /// workers. On failure it retains its previous devices and routes.
    fn prepare_windows(&self, config: &Config) -> Result<Option<Box<Rack>>, String> {
        let previous = self.windows_monitor.borrow().clone();
        let rate = self.rate().round() as u32;
        let frames = self.frames() as usize;
        Rack::prepare(config, previous, frames, |endpoint, access| {
            Port::connect(endpoint, access, rate, frames)
        })
    }

    fn publish_windows(&self, devices: Devices) {
        self.windows_monitor.replace(devices);
        let current = self.windows_monitor.borrow();
        for port in current.inputs.iter().chain(&current.outputs).flatten() {
            port.activate();
        }
    }

    pub fn set_windows(&self, config: &Config) -> Result<(), String> {
        let next = self.prepare_windows(config)?;
        let devices = Devices::from_rack(&next);
        let old = with_client(|client| std::mem::replace(&mut client.windows, next))?;
        drop(old);
        self.publish_windows(devices);
        Ok(())
    }

    pub fn set_mix(
        &self,
        profile: &asio_link_core::oas::Profile,
        cfg: &Config,
    ) -> Result<(), String> {
        let mut next = self.prepare_windows(cfg)?;
        let devices = Devices::from_rack(&next);
        for attempt in 0..=20 {
            match self.update_mix(profile, &mut next) {
                Err(crate::Error::Busy) if attempt < 20 => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Ok(()) => {
                    drop(next);
                    self.publish_windows(devices);
                    return Ok(());
                }
                Err(e) => return Err(routing_error(e)),
            }
        }
        unreachable!()
    }

    /// Fetch error details on demand. Never hold the ASIO graph lock while
    /// accessing the text shared with an endpoint worker.
    pub fn windows_failure(&self, input: bool, slot: usize) -> Option<String> {
        let devices = self.windows_monitor.borrow();
        let slots = if input {
            &devices.inputs
        } else {
            &devices.outputs
        };
        slots.get(slot)?.as_ref()?.failure()
    }

    /// The UI can drain peaks without locking or delaying an ASIO callback.
    pub fn windows_status(&self) -> Status {
        self.windows_monitor.borrow().status()
    }

    /// Check which streams survived a graph edit without draining their peaks.
    pub fn windows_sessions(&self) -> SessionIds {
        self.windows_monitor.borrow().sessions()
    }

    /// Drain peaks together with the identity that was checked for each port.
    pub fn take_windows_readings(&self) -> (SessionIds, Status) {
        self.windows_monitor.borrow().readings()
    }
}
