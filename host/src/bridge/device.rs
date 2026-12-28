//! IASIO format negotiation and latency queries on the owner thread.
//! Driver calls can re-enter callbacks, so none may run under GRAPH.
use super::{asio_slot, check, multi, Bridge, Error, Ptr, Result, Standalone, ToolConfig};

struct BufferSizes {
    min: i32,
    max: i32,
    preferred: i32,
    step: i32,
}

impl BufferSizes {
    fn select(&self, requested: i32, rate: f64) -> Result<i32> {
        if self.min < 0 || self.max < self.min || requested < 0 {
            return Err(Error::InvalidConfig);
        }
        let frames = if requested != 0 {
            requested.clamp(self.min, self.max)
        } else if self.preferred != 0 {
            self.preferred
        } else {
            self.fallback(rate)
        };
        if frames <= 0 || !(self.min..=self.max).contains(&frames) {
            return Err(Error::InvalidConfig);
        }
        Ok(frames)
    }

    // Only round the 10 ms fallback. Explicit and driver-preferred sizes
    // keep their original negotiation rules.
    fn fallback(&self, rate: f64) -> i32 {
        let target = ((rate / 100.) as i32).clamp(self.min, self.max);
        match self.step {
            _ if self.min == self.max => self.min,
            // ASIO granularity -1 restricts the buffer to powers of two.
            -1 => {
                let upper = (target as u32).next_power_of_two();
                if upper <= self.max as u32 {
                    upper as i32
                } else {
                    (upper / 2) as i32
                }
            }
            step @ 2.. => {
                // Steps are measured from the driver minimum, not from zero.
                let lower = target - (target - self.min) % step;
                if lower < target && self.max - lower >= step {
                    lower + step
                } else {
                    lower
                }
            }
            _ => target,
        }
    }
}

impl Bridge {
    fn check_sample_rate(&self, rate: f64) -> Result<()> {
        check(asio_slot::CAN_SAMPLE_RATE, unsafe {
            call!(self.object, asio_slot::CAN_SAMPLE_RATE, i32, f64 => rate)
        })
    }

    fn buffer_sizes(&self) -> Result<BufferSizes> {
        let (mut min, mut max, mut preferred, mut step) = (0, 0, 0, 0);
        let code = unsafe {
            call!(
                self.object, asio_slot::GET_BUFFER_SIZE, i32,
                *mut i32 => &mut min,
                *mut i32 => &mut max,
                *mut i32 => &mut preferred,
                *mut i32 => &mut step,
            )
        };
        check(asio_slot::GET_BUFFER_SIZE, code)?;
        Ok(BufferSizes {
            min,
            max,
            preferred,
            step,
        })
    }

    // The sample rate must be confirmed before querying buffer sizes.
    // Some devices report different limits after a rate change.
    pub(super) unsafe fn configure_format(&self, config: ToolConfig) -> Result<i32> {
        let mut current = 0.;
        let requested = config.hz as f64;
        check(
            asio_slot::GET_SAMPLE_RATE,
            call!(self.object, asio_slot::GET_SAMPLE_RATE, i32, *mut f64 => &mut current),
        )?;
        if requested > 0. && requested != current {
            self.check_sample_rate(requested)?;
            check(
                asio_slot::SET_SAMPLE_RATE,
                call!(self.object, asio_slot::SET_SAMPLE_RATE, i32, f64 => requested),
            )?;
            check(
                asio_slot::GET_SAMPLE_RATE,
                call!(self.object, asio_slot::GET_SAMPLE_RATE, i32, *mut f64 => &mut current),
            )?;
            if current != requested {
                return Err(Error::InvalidConfig);
            }
        }
        self.buffer_sizes()?.select(config.frames, current)
    }

    pub(super) fn device_latency(&self) -> Option<[i32; 2]> {
        let (mut input, mut output) = (0, 0);
        let code = unsafe {
            call!(
                self.object, asio_slot::GET_LATENCIES, i32,
                *mut i32 => &mut input,
                *mut i32 => &mut output,
            )
        };
        (code == 0).then_some([input, output])
    }
}

impl Standalone {
    pub(super) fn daw_capabilities(&self, auto_rate: bool, auto_size: bool) -> multi::Capabilities {
        // A failed optional query must not prevent a DAW from joining at
        // the size already in use. Never query limits for a fixed-size client.
        let sizes = if auto_size {
            self.bridge.buffer_sizes().ok()
        } else {
            None
        };
        let [min, max, step] = match sizes {
            Some(sizes) if sizes.min > 0 && sizes.max >= sizes.min => {
                [sizes.min, sizes.max, sizes.step]
            }
            _ => [self.frames, self.frames, 0],
        };
        let mut rates = 0;
        if auto_rate {
            for (rate_index, &rate) in multi::RATES.iter().enumerate() {
                if self.bridge.check_sample_rate(rate as f64).is_ok() {
                    rates |= 1 << rate_index
                }
            }
        }
        multi::Capabilities {
            min,
            max,
            step,
            rates,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_and_forced_buffer() {
        let sizes = BufferSizes {
            min: 64,
            max: 1024,
            preferred: 256,
            step: -1,
        };
        assert_eq!(sizes.select(0, 48000.), Ok(256));
        assert_eq!(sizes.select(4, 48000.), Ok(64));
        assert_eq!(sizes.select(2048, 48000.), Ok(1024));
        assert_eq!(sizes.select(123, 48000.), Ok(123));
        assert_eq!(sizes.select(-1, 48000.), Err(Error::InvalidConfig));
        let invalid = BufferSizes {
            min: 512,
            max: 64,
            ..sizes
        };
        assert_eq!(invalid.select(2048, 48000.), Err(Error::InvalidConfig));
        let invalid = BufferSizes {
            min: 32,
            max: 128,
            ..sizes
        };
        assert_eq!(invalid.select(0, 48000.), Err(Error::InvalidConfig));
    }

    #[test]
    fn short_buffer_and_granularity_without_preference() {
        for (min, max, step, rate, expected) in [
            (64, 1024, 1, 44100., Ok(441)),
            (32, 32, 0, 48000., Ok(32)),
            (32, 1024, -1, 48000., Ok(512)),
            (32, 400, -1, 48000., Ok(256)),
            (24, 1024, 64, 48000., Ok(536)),
            (24, 500, 64, 48000., Ok(472)),
            (32, 1024, 32, 48000., Ok(480)),
            (33, 50, -1, 48000., Err(Error::InvalidConfig)),
            (0, 0, 0, 48000., Err(Error::InvalidConfig)),
        ] {
            let sizes = BufferSizes {
                min,
                max,
                preferred: 0,
                step,
            };
            assert_eq!(sizes.select(0, rate), expected, "{min}..={max} step {step}");
        }
    }
}
