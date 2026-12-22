use super::*;
pub(super) fn wait(h: &OwnedHandle, until: Instant) -> bool {
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return false;
    }
    let ms = remaining.as_nanos().div_ceil(1_000_000) as u32;
    unsafe { WaitForSingleObject(handle(h), ms) == WAIT_OBJECT_0 }
}
// Leave time for WDM, mixing and device encoding after the last return.
// Short periods also need room for Windows to wake the callback thread.
pub(super) fn return_budget(frames: usize, rate: f64) -> Duration {
    let period = Duration::from_secs_f64((frames as f64 / rate).min(1.));
    let reserve = (period / 5).max(Duration::from_micros(650)).min(period / 2);
    period - reserve
}

pub(super) enum ReturnWait {
    Fixed(Duration),
    Realtime {
        budget: Duration,
        timer: Option<OwnedHandle>,
    },
}
impl ReturnWait {
    pub(super) fn wait(
        &self,
        pipe: &Pipe,
        seq: u64,
        started: Instant,
        missed: bool,
        input_misses: u8,
    ) -> bool {
        match self {
            Self::Fixed(timeout) => wait(&pipe.done, started + *timeout),
            Self::Realtime { budget, timer } => {
                if input_misses < 2 {
                    return wait_return(pipe, seq, timer.as_ref(), started + *budget, missed);
                }
                // Reserve at least half the time for the primary callback.
                // On short blocks a Windows timer can itself consume the whole
                // budget. Check for recovery without blocking, with a bounded
                // probe every eighth request so slower inputs can return too.
                let limit = if *budget <= Duration::from_micros(500) {
                    *budget / 2
                } else {
                    *budget / 3
                };
                let until = started + limit;
                if limit <= Duration::from_micros(250) {
                    if seq.is_multiple_of(8) {
                        while Instant::now() < until && pipe.get(CLAIM) == 1 {
                            if pipe.get(FINISHED) == seq {
                                return true;
                            }
                            std::hint::spin_loop();
                        }
                    }
                    return false;
                }
                wait_return(pipe, seq, timer.as_ref(), until, missed)
            }
        }
    }
}

// Reserve up to 300 us for Windows to dispatch the timer on short blocks.
// For very short waits, advance only after a missed return. Preserve at
// least 30 us of event wait when available and never move the deadline.
// Longer waits already have enough margin and need no active polling.
pub(super) fn timer_delay(remaining: Duration, missed: bool) -> Duration {
    if remaining >= Duration::from_millis(3) || (!missed && remaining <= Duration::from_micros(500))
    {
        return remaining;
    }
    let advance = remaining
        .saturating_sub(Duration::from_micros(30))
        .min(Duration::from_micros(300));
    remaining - advance
}

fn wait_return(
    pipe: &Pipe,
    seq: u64,
    timer: Option<&OwnedHandle>,
    until: Instant,
    missed: bool,
) -> bool {
    let remaining = until.saturating_duration_since(Instant::now());
    let done = &pipe.done;
    let delay = timer_delay(remaining, missed);
    let ticks = (delay.as_nanos() / 100) as i64;
    if ticks == 0 {
        return false;
    }
    unsafe {
        if let Some(timer) = timer {
            let timer = handle(timer);
            // Negative 100 ns units select a relative one-shot timer. Rearming
            // also clears a previous timeout when the event won the last wait.
            if SetWaitableTimer(timer, &-ticks, 0, None, None, false).is_ok() {
                let handles = [handle(done), timer];
                let result =
                    WaitForMultipleObjects(&handles, false, remaining.as_millis() as u32 + 1);
                if delay < remaining && result.0 == WAIT_OBJECT_0.0 + 1 {
                    // Only the timer won. A normal event return never spins.
                    while Instant::now() < until && pipe.get(CLAIM) == 1 {
                        if pipe.get(FINISHED) == seq {
                            return true;
                        }
                        std::hint::spin_loop();
                    }
                }
                return result == WAIT_OBJECT_0;
            }
        }
        // Older Windows without high-resolution timers: never round up.
        WaitForSingleObject(handle(done), remaining.as_millis() as u32) == WAIT_OBJECT_0
    }
}
