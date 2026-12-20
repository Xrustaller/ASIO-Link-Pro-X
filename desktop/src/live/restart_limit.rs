use super::{Activity, Duration, Instant};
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
        prev: &Activity,
        current: &Activity,
    ) {
        let wdm_failed = current.wdm.as_ref().is_some_and(|m| {
            let previous = prev.wdm.as_ref();
            m.failed_reads > previous.map_or(0, |p| p.failed_reads)
                || m.failed_writes > previous.map_or(0, |p| p.failed_writes)
        });
        let daw_ok = !managed
            || current.daw_progress.is_some_and(|(state, done)| {
                state == 1
                    && (current.blocks == prev.blocks
                        || done > prev.daw_progress.map_or(0, |(_, n)| n))
            });
        if current.reset || wdm_failed || !daw_ok {
            self.stable = None;
            return;
        }

        // Allow several missed UI polls, and slow devices with long periods.
        let max_gap = Duration::from_millis(500).max(period.saturating_mul(2));
        if self
            .stable
            .as_ref()
            .is_some_and(|s| now.duration_since(s.last) > max_gap)
        {
            self.stable = None;
        }
        if current.blocks <= prev.blocks {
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
                let done = previous.daw_progress.map_or(0, |(_, n)| n);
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
