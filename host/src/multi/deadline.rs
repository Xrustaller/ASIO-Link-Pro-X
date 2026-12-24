use super::*;
use windows::Win32::Foundation::WAIT_TIMEOUT;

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

pub(super) const INPUT_BACKOFF: u8 = 2;
const SHORT_WAIT: Duration = Duration::from_micros(500);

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
                if input_misses < INPUT_BACKOFF {
                    return wait_return(pipe, seq, timer.as_ref(), started + *budget, missed);
                }
                // Reserve two thirds of the budget for the primary callback.
                // A short Windows timer can itself consume the whole budget.
                // Probe for recovery after the primary instead.
                let limit = *budget / 3;
                if limit <= Duration::from_micros(250) {
                    return false;
                }
                wait_return(pipe, seq, timer.as_ref(), started + limit, missed)
            }
        }
    }

    // A fast primary may return before a healthy input can finish under
    // backoff. Occasionally check the remainder of the original deadline.
    // Count callbacks so one outstanding request cannot trigger a check on
    // every block. Probe less often on short blocks to bound active polling.
    pub(super) fn probe_recovery(&self, pipe: &Pipe, seq: u64, started: Instant, misses: &mut u8) {
        let Self::Realtime { budget, timer } = self else {
            return;
        };
        let interval = if *budget <= Duration::from_millis(1) {
            16
        } else {
            8
        };
        if *misses < INPUT_BACKOFF + interval {
            return;
        }
        *misses = INPUT_BACKOFF;
        if pipe.get(FINISHED) == seq || pipe.get(CLAIM) != 1 {
            return;
        }
        let until = started + *budget;
        if until.saturating_duration_since(Instant::now()) <= SHORT_WAIT {
            spin_until(pipe, seq, until);
        } else {
            wait_return(pipe, seq, timer.as_ref(), until, true);
        }
    }
}

// Reserve up to 300 us for Windows to dispatch the timer on short blocks.
// For very short waits, advance only after a missed return. Preserve at
// least 30 us of event wait when available and never move the deadline.
// Longer waits already have enough margin and need no active polling.
pub(super) fn timer_delay(remaining: Duration, missed: bool) -> Duration {
    if remaining >= Duration::from_millis(3) || (!missed && remaining <= SHORT_WAIT) {
        return remaining;
    }
    let advance = remaining
        .saturating_sub(Duration::from_micros(30))
        .min(Duration::from_micros(300));
    remaining - advance
}

// Probe only a few callbacks per outstanding request. A stalled DAW
// must not keep the audio thread polling on every block.
pub(super) fn slot_released(
    pipe: &Pipe,
    seq: u64,
    budget: Duration,
    cutoff: Instant,
    checks: &mut u8,
) -> bool {
    if budget > SHORT_WAIT || *checks >= 3 {
        return false;
    }
    let now = Instant::now();
    if now >= cutoff {
        return false;
    }
    *checks += 1;
    spin_until(pipe, seq, cutoff.min(now + Duration::from_micros(10)))
}

fn spin_until(pipe: &Pipe, seq: u64, until: Instant) -> bool {
    while Instant::now() < until && pipe.get(CLAIM) == 1 {
        if pipe.get(FINISHED) == seq {
            return true;
        }
        std::hint::spin_loop();
    }
    false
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
    let ms = remaining.as_millis() as u32;
    let result = unsafe {
        // Negative 100 ns units select a relative one-shot timer. Rearming
        // also clears a previous timeout when the event won the last wait.
        let armed = timer
            .map(handle)
            .filter(|&t| SetWaitableTimer(t, &-ticks, 0, None, None, false).is_ok());
        // The DAW publishes FINISHED before signalling done. It can finish
        // while we arm the timer and be preempted before SetEvent.
        if pipe.get(FINISHED) == seq {
            return pipe.get(CLAIM) == 1;
        }
        match armed {
            Some(timer) => WaitForMultipleObjects(&[handle(done), timer], false, ms + 1),
            // Without a high-resolution timer, block for whole milliseconds only.
            _ => WaitForSingleObject(handle(done), ms),
        }
    };
    if result == WAIT_OBJECT_0 {
        return true;
    }
    // Even the backup millisecond timeout can fire before the monotonic
    // deadline. Finish only the remaining fraction, never retry a failed wait.
    (result == WAIT_TIMEOUT || result.0 == WAIT_OBJECT_0.0 + 1) && spin_until(pipe, seq, until)
}
