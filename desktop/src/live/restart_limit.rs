use super::{Activity, Duration, Instant, DAW_ACTIVE};
pub(super) const MAX_RESTARTS: u8 = 5;
const STABLE_AUDIO: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct RestartLimit {
    pub(super) attempts: u8,
    stable: Option<StableAudio>,
}

struct StableAudio {
    since: Instant,
    last: Instant,
    blocks: u64,
}

impl RestartLimit {
    pub(super) fn observe(
        &mut self,
        now: Instant,
        period: Duration,
        managed: bool,
        prior_activity: &Activity,
        current: &Activity,
    ) {
        // Only a transport without independent recovery can still require
        // restarting ASIO after a sustained WDM failure.
        let wdm_failed = current.wdm_recovery.is_none()
            && current.wdm.as_ref().is_some_and(|current_wdm| {
                let previous = prior_activity.wdm.as_ref();
                current_wdm.failed_reads
                    > previous.map_or(0, |previous_wdm| previous_wdm.failed_reads)
                    || current_wdm.failed_writes
                        > previous.map_or(0, |previous_wdm| previous_wdm.failed_writes)
            });
        let client_progressing = !managed
            || current.daw_progress.is_some_and(|(state, done)| {
                state == DAW_ACTIVE
                    && (current.blocks == prior_activity.blocks
                        || done
                            > prior_activity
                                .daw_progress
                                .map_or(0, |(_, completed)| completed))
            });
        if current.reset || wdm_failed || !client_progressing {
            self.stable = None;
            return;
        }

        // Allow several missed UI polls, and slow devices with long periods.
        const UI_POLL_GRACE: Duration = Duration::from_millis(500);
        let max_gap = UI_POLL_GRACE.max(period.saturating_mul(2));
        if self
            .stable
            .as_ref()
            .is_some_and(|streak| now.duration_since(streak.last) > max_gap)
        {
            self.stable = None;
        }
        if current.blocks <= prior_activity.blocks {
            return;
        }
        let stable = self.stable.get_or_insert(StableAudio {
            since: now,
            last: now,
            blocks: current.blocks,
        });
        stable.last = now;
        // Require both elapsed time and actual rendered audio. A burst after
        // a long pause or a trickle of isolated callbacks cannot clear the limit.
        let elapsed = now.duration_since(stable.since);
        let blocks = current.blocks.saturating_sub(stable.blocks);
        let audio = period.saturating_mul(u32::try_from(blocks).unwrap_or(u32::MAX));
        if elapsed.abs_diff(audio) > max_gap {
            self.stable = None;
        } else if elapsed >= STABLE_AUDIO && audio >= STABLE_AUDIO {
            *self = Self::default();
        }
    }
}

#[test]
fn independent_wdm_failure_does_not_consume_the_asio_restart_budget() {
    for independent in [false, true] {
        let mut limit = RestartLimit {
            attempts: MAX_RESTARTS,
            stable: None,
        };
        let mut previous = Activity::default();
        let mut now = Instant::now();
        for poll in 1..=31 {
            now += Duration::from_millis(100);
            let blocks = poll * 10;
            let current = Activity {
                blocks,
                daw_progress: Some((DAW_ACTIVE, blocks)),
                wdm: Some(asio_link_core::wdm::Monitor {
                    failed_reads: blocks,
                    failed_writes: blocks,
                    ..Default::default()
                }),
                wdm_recovery: independent.then_some(asio_link_host::vad::RecoveryStatus {
                    reconnecting: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            limit.observe(now, Duration::from_millis(10), true, &previous, &current);
            previous = current;
        }
        assert_eq!(limit.attempts, if independent { 0 } else { MAX_RESTARTS });
    }
}

#[test]
fn restart_limit_requires_sustained_audio() {
    // At 48 kHz with 480 frames, ten blocks account for one 100 ms poll.
    for managed in [false, true] {
        let mut limit = RestartLimit {
            attempts: MAX_RESTARTS,
            stable: None,
        };
        let mut previous = Activity::default();
        let mut now = Instant::now();
        let mut poll = |blocks: u64, reply: bool, reset: bool| {
            now += Duration::from_millis(100);
            let mut current = Activity {
                blocks: previous.blocks + blocks,
                reset,
                ..Default::default()
            };
            if managed {
                let done = previous.daw_progress.map_or(0, |(_, completed)| completed);
                current.daw_progress = Some((1, if reply { current.blocks } else { done }));
            }
            limit.observe(now, Duration::from_millis(10), managed, &previous, &current);
            previous = current;
            limit.attempts
        };
        // Repeated failures over more than 15 seconds never restore the budget.
        for ticks in [10, 12, 20].into_iter().cycle().take(15) {
            for _ in 1..ticks {
                assert_eq!(poll(10, true, false), MAX_RESTARTS);
            }
            assert_eq!(poll(10, true, true), MAX_RESTARTS);
        }
        // Sparse callbacks eventually total three seconds, but cannot sustain playback.
        for _ in 0..350 {
            assert_eq!(poll(1, true, false), MAX_RESTARTS);
        }
        if managed {
            for _ in 0..40 {
                assert_eq!(poll(10, false, false), MAX_RESTARTS);
            }
        }
        assert_eq!(poll(0, false, true), MAX_RESTARTS);
        for _ in 0..30 {
            assert_eq!(poll(10, true, false), MAX_RESTARTS);
        }
        assert_eq!(poll(10, true, false), 0);
    }
}
