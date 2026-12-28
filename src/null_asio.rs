//! Internal NullAsio, 2.4.4.2 x64. One call to poll corresponds to one
//! WinMM timer event. A delayed tick never emits a burst of callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Error {
    Hardware = -999,
    InvalidParameter = -998,
    InvalidMode = -997,
    NoClock = -995,
}

pub type Result<T> = std::result::Result<T, Error>;
pub const NAME: &str = "ASIO Link Null Driver";
pub const CLOCK: &str = "ASIOLink Clock";

pub fn sizes(rate: f64) -> Result<[i32; 4]> {
    // The original null driver rounds 44.1 kHz and its multiples up to the
    // corresponding 48 kHz family for buffer sizing only.
    let nominal_rate = match rate {
        44100. | 48000. => 48000,
        88200. | 96000. => 96000,
        176400. | 192000. => 192000,
        _ => return Err(Error::NoClock),
    };
    // ASIO order: minimum (1 ms), maximum (20 ms), preferred (10 ms), step in frames.
    Ok([
        nominal_rate / 1000,
        nominal_rate / 50,
        nominal_rate / 100,
        8,
    ])
}

#[derive(Debug)]
pub struct NullAsio {
    initialized: bool,
    allocated: bool,
    rate: f64,
    frames: i32,
    start_ns: Option<u64>,
    time_ns: u64,
    position: u64,
    switches: u64,
    error: &'static str,
}

impl Default for NullAsio {
    fn default() -> Self {
        Self {
            initialized: false,
            allocated: false,
            rate: 44100.,
            frames: 0,
            start_ns: None,
            time_ns: 0,
            position: 0,
            switches: 0,
            error: "",
        }
    }
}

impl NullAsio {
    pub fn init(&mut self) {
        self.initialized = true
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn latency(&self) -> i32 {
        self.frames
    }

    pub fn position(&self) -> (u64, u64) {
        (self.position, self.time_ns)
    }

    pub fn take_error(&mut self) -> &'static str {
        std::mem::take(&mut self.error)
    }

    fn fail(&mut self, code: Error, message: &'static str) -> Result<()> {
        self.error = message;
        Err(code)
    }

    pub fn set_clock(&mut self, index: i32) -> Result<()> {
        if index != 0 {
            return self.fail(Error::InvalidParameter, "Clock index invalid");
        }
        Ok(())
    }

    pub fn set_rate(&mut self, hz: f64) -> Result<()> {
        if sizes(hz).is_err() {
            return self.fail(Error::NoClock, "Cant do samplerate");
        }
        self.rate = hz;
        Ok(())
    }

    pub fn create(&mut self, frames: i32) -> Result<()> {
        if self.allocated {
            return self.fail(Error::InvalidMode, "Already have buffers");
        }
        if !self.initialized {
            return self.fail(Error::InvalidMode, "Driver not initialised");
        }
        if frames <= 0 {
            return self.fail(Error::InvalidParameter, "Invalid buffer size");
        }
        self.frames = frames;
        self.position = 0;
        self.allocated = true;
        Ok(())
    }

    pub fn running(&self) -> bool {
        self.start_ns.is_some()
    }

    pub fn start(&mut self, tick_ms: u32) -> Result<()> {
        if !self.allocated {
            return self.fail(Error::InvalidMode, "No buffers created");
        }
        if !self.running() {
            self.time_ns = tick_ms as u64 * 1_000_000;
            self.start_ns = Some(self.time_ns);
            self.position = 0;
            self.switches = 0;
        }
        Ok(())
    }

    pub fn timer_failed(&mut self) -> Result<()> {
        self.start_ns = None;
        self.fail(Error::Hardware, "Cant create timer")
    }

    pub fn stop(&mut self) -> Result<()> {
        if !self.initialized {
            return self.fail(Error::InvalidMode, "Driver not initialised");
        }
        self.start_ns = None;
        Ok(())
    }

    pub fn dispose(&mut self) -> Result<()> {
        if !self.allocated {
            return self.fail(Error::InvalidMode, "No buffers to dispose");
        }
        self.stop()?;
        self.allocated = false;
        Ok(())
    }

    pub fn poll(&mut self, tick_ms: u32) -> Option<i32> {
        let start = self.start_ns?;
        self.time_ns = tick_ms as u64 * 1_000_000;
        let elapsed = self.time_ns.wrapping_sub(start) / 1_000_000;
        let blocks_due = (elapsed as f64 / (self.frames as f64 * 1000. / self.rate)) as u64;
        (self.switches < blocks_due).then_some((self.switches & 1) as i32)
    }

    /// Original increments position after bufferSwitchTimeInfo returns.
    pub fn complete(&mut self) {
        self.position = self.position.wrapping_add(self.frames as u64);
        self.switches = self.switches.wrapping_add(1);
    }
}
