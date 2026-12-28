//! Windows can publish the endpoint list later than the kernel port. Retry
//! format matching on the COM owner, never from the audio or discovery thread.
use super::*;
use asio_link_core::wdm::Monitor;
use asio_link_host::{vad::RecoveryStatus, warm::PolicySession};

pub(super) struct FormatSync {
    recovered: u64,
    retry_at: Option<Instant>,
    retries: u8,
    // Bits 0..15 are SPEAKERS and 16..31 are MIX. Windows can publish
    // endpoints one at a time, even within the same direction.
    unchecked: u32,
}

impl FormatSync {
    pub(super) fn new(restarting: bool, policy_incomplete: bool) -> Self {
        Self {
            recovered: 0,
            retry_at: (restarting && policy_incomplete).then(Instant::now),
            retries: 0,
            // A successful policy call can cover only one published endpoint.
            unchecked: if restarting { u32::MAX } else { 0 },
        }
    }

    fn due(&mut self, status: RecoveryStatus, monitor: &Monitor, now: Instant) -> bool {
        if status.reconnecting {
            return false;
        }
        if status.recovered != self.recovered {
            self.recovered = status.recovered;
            self.unchecked = u32::MAX;
            self.retries = 0;
            self.retry_at = Some(now);
        }
        if self.unchecked == 0 && self.retry_at.is_none() {
            return false;
        }
        let mismatches = monitor
            .mismatched_hz
            .iter()
            .chain(&monitor.mix_mismatched_hz)
            .enumerate()
            .fold(0u32, |mask, (slot, rate)| {
                mask | (u32::from(rate.is_some()) << slot)
            });
        if self.retry_at.is_none() && mismatches & self.unchecked != 0 {
            self.retries = 0;
            self.retry_at = Some(now);
        }
        if !self.retry_at.is_some_and(|at| now >= at) {
            return false;
        }
        self.unchecked &= !mismatches;
        self.retry_at = None;
        true
    }

    fn unavailable(&mut self, now: Instant) {
        // Bound COM traffic even when all virtual devices are disabled.
        if self.retries < 4 {
            self.retry_at = Some(now + Duration::from_secs(1 << self.retries));
            self.retries += 1;
        }
    }
}

pub(super) unsafe fn service() {
    let due = app(|mixer| {
        if mixer.switching || !mixer.prefs.format {
            return false;
        }
        let Some(live) = mixer.live.as_mut().filter(|live| live.started) else {
            return false;
        };
        let (Some(sync), Some(status), Some(monitor)) = (
            &mut live.wdm_format,
            live.activity.wdm_recovery,
            &live.activity.wdm,
        ) else {
            return false;
        };
        sync.due(status, monitor, Instant::now())
    });
    if !due {
        return;
    }
    // COM may pump window messages. Detach Live from the UI borrow and leave
    // its original policy (including the user's previous defaults) intact.
    let _ = devices::control(|live| {
        let stream = live.stream();
        let (rate, bits) = (stream.rate() as u32, stream.pcm_bits);
        let warnings = &mut live.warnings.resync;
        warnings.clear();
        match PolicySession::apply(rate, bits, true, false, warnings) {
            Ok(Some(mut policy)) => {
                policy.commit();
                if warnings.is_empty() {
                    return Ok(());
                }
            }
            Ok(None) => {}
            Err(error) => warnings.push(format!("Windows Audio · {error}")),
        }
        if let Some(sync) = &mut live.wdm_format {
            sync.unavailable(Instant::now());
        }
        Ok(())
    });
}

#[test]
fn match_returning_endpoints_once_per_slot_after_a_confirmed_recovery() {
    let mut sync = FormatSync::new(false, false);
    let now = Instant::now();
    let mut status = RecoveryStatus::default();
    let mut monitor = Monitor::default();
    monitor.mismatched_hz[0] = Some(48000);
    assert!(!sync.due(status, &monitor, now));
    status.reconnecting = true;
    assert!(!sync.due(status, &monitor, now));
    status.reconnecting = false;
    status.recovered = 1;
    assert!(sync.due(status, &monitor, now));
    assert!(!sync.due(status, &monitor, now));
    monitor.mix_mismatched_hz[0] = Some(48000);
    assert!(sync.due(status, &monitor, now));
    assert!(!sync.due(status, &monitor, now));
    status.recovered = 2;
    assert!(sync.due(status, &monitor, now));
}

#[test]
fn a_partial_endpoint_list_can_succeed_before_mix_returns_at_the_old_rate() {
    let mut sync = FormatSync::new(true, false);
    let status = RecoveryStatus::default();
    let now = Instant::now();
    let mut monitor = Monitor::default();
    assert!(!sync.due(status, &monitor, now));
    for slot in [0, 1, 15] {
        monitor.mix_mismatched_hz[slot] = Some(48000);
        assert!(sync.due(status, &monitor, now));
        assert!(!sync.due(status, &monitor, now));
    }
    monitor.mismatched_hz[15] = Some(48000);
    assert!(sync.due(status, &monitor, now));
}

#[test]
fn missing_windows_endpoints_do_not_trigger_continuous_policy_changes() {
    let mut sync = FormatSync::new(true, true);
    let mut now = Instant::now();
    let status = RecoveryStatus::default();
    let mut monitor = Monitor::default();
    assert!(sync.due(status, &monitor, now));
    for seconds in [1, 2, 4, 8] {
        sync.unavailable(now);
        now += Duration::from_secs(seconds);
        assert!(!sync.due(status, &monitor, now - Duration::from_millis(1)));
        assert!(sync.due(status, &monitor, now));
    }
    sync.unavailable(now);
    assert!(!sync.due(status, &monitor, now + Duration::from_secs(60)));
    monitor.mix_mismatched_hz[0] = Some(48000);
    assert!(sync.due(status, &monitor, now + Duration::from_secs(61)));
}
