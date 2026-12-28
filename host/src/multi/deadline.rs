use super::*;
use windows::Win32::Foundation::WAIT_TIMEOUT;

pub(super) fn wait(event: &OwnedHandle, until: Instant) -> bool {
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return false;
    }
    let timeout_ms = remaining.as_nanos().div_ceil(1_000_000) as u32;
    unsafe { WaitForSingleObject(handle(event), timeout_ms) == WAIT_OBJECT_0 }
}

// Leave time for WDM, mixing and device encoding after the last return.
// Short periods also need room for Windows to wake the callback thread.
pub(super) fn return_budget(frames: usize, rate: f64) -> Duration {
    let period = Duration::from_secs_f64((frames as f64 / rate).min(1.));
    // Reserve 20% for the rest of the callback, at least 650 µs where
    // possible, but always leave at least half the period to the DAW.
    let reserve = (period / 5).max(Duration::from_micros(650)).min(period / 2);
    period - reserve
}

// Consecutive input misses before switching to shorter waits.
pub(super) const INPUT_BACKOFF: u8 = 2;
const SHORT_WAIT: Duration = Duration::from_micros(500);
const MAX_SLOT_PROBES: u8 = 3;
const MAX_PROBE_TIME: Duration = Duration::from_micros(10);
const MIN_EVENT_WAIT: Duration = Duration::from_micros(30);
const MAX_TIMER_ADVANCE: Duration = Duration::from_micros(300);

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
        sequence: u64,
        started: Instant,
        missed: bool,
        input_misses: u8,
    ) -> bool {
        match self {
            Self::Fixed(timeout) => wait(&pipe.done, started + *timeout),
            Self::Realtime { budget, timer } => {
                if input_misses < INPUT_BACKOFF {
                    return wait_return(pipe, sequence, timer.as_ref(), started + *budget, missed);
                }
                // Reserve two thirds of the budget for the primary callback.
                // A short Windows timer can itself consume the whole budget.
                // Probe for recovery after the primary instead.
                let limit = *budget / 3;
                if limit <= Duration::from_micros(250) {
                    return false;
                }
                wait_return(pipe, sequence, timer.as_ref(), started + limit, missed)
            }
        }
    }

    // A fast primary may return before a healthy input can finish under
    // backoff. Occasionally check the remainder of the original deadline.
    // Count callbacks so one outstanding request cannot trigger a check on
    // every block. Probe less often on short blocks to bound active polling.
    pub(super) fn probe_recovery(
        &self,
        pipe: &Pipe,
        sequence: u64,
        started: Instant,
        misses: &mut u8,
    ) {
        let Self::Realtime { budget, timer } = self else {
            return;
        };
        let interval_blocks = if *budget <= Duration::from_millis(1) {
            16
        } else {
            8
        };
        if *misses < INPUT_BACKOFF + interval_blocks {
            return;
        }
        *misses = INPUT_BACKOFF;
        if pipe.get(FINISHED) == sequence || pipe.get(CLAIM) != CLAIM_ACTIVE {
            return;
        }
        let until = started + *budget;
        if until.saturating_duration_since(Instant::now()) <= SHORT_WAIT {
            spin_until(pipe, sequence, until);
        } else {
            wait_return(pipe, sequence, timer.as_ref(), until, true);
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
        .saturating_sub(MIN_EVENT_WAIT)
        .min(MAX_TIMER_ADVANCE);
    remaining - advance
}

// Probe only a few callbacks per outstanding request. A stalled DAW
// must not keep the audio thread polling on every block.
pub(super) fn slot_released(
    pipe: &Pipe,
    sequence: u64,
    budget: Duration,
    cutoff: Instant,
    checks: &mut u8,
) -> bool {
    if budget > SHORT_WAIT || *checks >= MAX_SLOT_PROBES {
        return false;
    }
    let now = Instant::now();
    if now >= cutoff {
        return false;
    }
    *checks += 1;
    spin_until(pipe, sequence, cutoff.min(now + MAX_PROBE_TIME))
}

fn spin_until(pipe: &Pipe, sequence: u64, until: Instant) -> bool {
    while Instant::now() < until && pipe.get(CLAIM) == CLAIM_ACTIVE {
        if pipe.get(FINISHED) == sequence {
            return true;
        }
        std::hint::spin_loop();
    }
    false
}

fn wait_return(
    pipe: &Pipe,
    sequence: u64,
    timer: Option<&OwnedHandle>,
    until: Instant,
    missed: bool,
) -> bool {
    let remaining = until.saturating_duration_since(Instant::now());
    let done = &pipe.done;
    let delay = timer_delay(remaining, missed);
    let relative_ticks = (delay.as_nanos() / 100) as i64;
    if relative_ticks == 0 {
        return false;
    }
    let timeout_ms = remaining.as_millis() as u32;
    let result = unsafe {
        // Negative 100 ns units select a relative one-shot timer. Rearming
        // also clears a previous timeout when the event won the last wait.
        let armed = timer.map(handle).filter(|&timer_handle| {
            SetWaitableTimer(timer_handle, &-relative_ticks, 0, None, None, false).is_ok()
        });
        // The DAW publishes FINISHED before signalling done. It can finish
        // while we arm the timer and be preempted before SetEvent.
        if pipe.get(FINISHED) == sequence {
            return pipe.get(CLAIM) == CLAIM_ACTIVE;
        }
        match armed {
            // The backup timeout rounds up to give the high-resolution timer
            // priority over the coarse millisecond wait.
            Some(timer) => WaitForMultipleObjects(&[handle(done), timer], false, timeout_ms + 1),
            // Without a high-resolution timer, block for whole milliseconds only.
            _ => WaitForSingleObject(handle(done), timeout_ms),
        }
    };
    if result == WAIT_OBJECT_0 {
        return true;
    }
    // Even the backup millisecond timeout can fire before the monotonic
    // deadline. Finish only the remaining fraction, never retry a failed wait.
    // The timer is the second handle, so its status is WAIT_OBJECT_0 + 1.
    (result == WAIT_TIMEOUT || result.0 == WAIT_OBJECT_0.0 + 1) && spin_until(pipe, sequence, until)
}
