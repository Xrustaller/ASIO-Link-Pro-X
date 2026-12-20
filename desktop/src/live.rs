use super::*;
use asio_link_core::oas::Profile;
use asio_link_host::{catalog::Preset, Activity, Error, ResetReason, Standalone};
use std::time::{Duration, Instant};

enum Owner {
    Device(Box<Standalone>),
    #[cfg(test)]
    Mock(Box<asio_link_host::probe::Probe>),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Network {
    Input(std::net::SocketAddrV4, f64, bool),
    Output(std::net::SocketAddrV4, u32, u16),
}

const FIRST_BLOCK_TIMEOUT: Duration = Duration::from_secs(3);
const BLOCK_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESTARTS: u8 = 5;
const STABLE_AUDIO: Duration = Duration::from_secs(3);

#[derive(Default)]
struct RestartLimit {
    attempts: u8,
    stable: Option<StableAudio>,
}

struct StableAudio {
    since: Instant,
    last: Instant,
    blocks: u64,
}

impl RestartLimit {
    fn observe(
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

const PEAK_HOLD: Duration = Duration::from_millis(700);
struct Peaks([[Option<Instant>; 64]; 12]);
impl Peaks {
    fn observe(&mut self, a: &Activity, now: Instant) {
        for (row, meter) in self.0.iter_mut().zip(a.peaks.iter().chain(&a.aux_peaks)) {
            for (last, &level) in row.iter_mut().zip(&meter.0) {
                if level > 1. {
                    *last = Some(now);
                }
            }
        }
    }
    fn hot(&self, row: usize, ch: usize, now: Instant) -> bool {
        self.0[row][ch].is_some_and(|at| now.saturating_duration_since(at) < PEAK_HOLD)
    }
}
#[test]
fn clip_hold_is_local_to_rack_and_channel() {
    let mut peaks = Peaks([[None; 64]; 12]);
    let mut a = Activity::default();
    a.peaks[7].0[63] = 1.;
    a.aux_peaks[3].0[2] = 1.01;
    let now = Instant::now();
    peaks.observe(&a, now);
    peaks.observe(&Activity::default(), now + Duration::from_millis(80));
    assert!(!peaks.hot(7, 63, now));
    assert!(!peaks.hot(5, 2, now));
    assert!(!peaks.hot(11, 3, now));
    assert!(peaks.hot(11, 2, now + Duration::from_millis(600)));
    assert!(!peaks.hot(11, 2, now + PEAK_HOLD));
}

type DriverId = windows::core::GUID;
struct DriverChoice {
    id: DriverId,
    requested: Instant,
    sent: bool,
}
pub struct Live {
    driver_choice: Option<DriverChoice>,
    pub awaiting_return: bool,
    #[cfg(test)]
    pub mock_open: Option<fn(&mut asio_link_host::probe::Probe) -> bool>,
    pub driver_error: Option<String>,
    clips: Box<Peaks>,
    pub jobs: [Option<asio_link_host::media::Job>; 5],
    pub looping: bool,
    pub started: bool,
    pub tone: bool,
    pub through: bool,
    pub wave: Option<asio_link_host::warm::WaveTone>,
    pub warm: Vec<asio_link_host::warm::KeepOpen>,
    pub recover: bool,

    recovered: bool,
    restarted_at: Option<Instant>,
    restarts: RestartLimit,
    previous: Option<asio_link_host::DawReset>,
    last_progress: Instant,
    last_hardware: Instant,
    pub loop_profile: Option<Profile>,
    pub secondary_profile: Option<Profile>,
    network: [Option<Network>; 4],
    deferred: Option<asio_link_host::DawReset>,
    pub primary: Option<asio_link_host::invite::Ticket>,
    pub clients: Vec<asio_link_host::invite::Ticket>,
    owner: Owner,
    pub policy_warnings: Vec<String>,
    policy: Option<asio_link_host::warm::PolicySession>,
    pub wdm: bool,
    pub initial_flags: [bool; 12],
    pub activity: Box<Activity>,
    pending: bool,
    pub rejected: bool,
}
impl Live {
    fn new(owner: Owner, wdm: bool) -> Self {
        Self {
            driver_choice: None,
            awaiting_return: false,
            #[cfg(test)]
            mock_open: None,
            driver_error: None,
            clips: Box::new(Peaks([[None; 64]; 12])),
            jobs: [None, None, None, None, None],
            looping: false,
            started: true,
            tone: false,
            through: false,
            wave: None,
            policy_warnings: Vec::new(),
            policy: None,
            warm: Vec::new(),
            recover: true,
            recovered: false,
            restarted_at: None,
            restarts: RestartLimit::default(),
            previous: None,
            last_progress: Instant::now(),
            last_hardware: Instant::now(),
            loop_profile: None,
            secondary_profile: None,
            network: [None; 4],
            deferred: None,

            primary: None,
            clients: vec![],
            owner,
            wdm,
            initial_flags: tool::Prefs::default().flags(),
            activity: Box::default(),
            pending: false,
            rejected: false,
        }
    }
    pub fn requested_driver(&self) -> Option<DriverId> {
        self.driver_choice.as_ref().map(|c| c.id)
    }
    pub fn select_driver(&mut self, id: DriverId) -> Result<(), String> {
        if self.primary.is_none() || !self.started || self.driver_choice.is_some() {
            return Err(asio_link_host::tr!("DAW недоступна", "DAW unavailable").into());
        }
        self.driver_error = None;
        self.driver_choice = Some(DriverChoice {
            id,
            requested: Instant::now(),
            sent: false,
        });
        Ok(())
    }
    fn poll_driver(&mut self) -> Option<Result<DriverId, &'static str>> {
        use asio_link_host::multi::DriverReply;
        let choice = self.driver_choice.as_ref()?;
        let key = self.primary.as_ref()?.key;
        let expired = choice.requested.elapsed() >= Duration::from_secs(5);
        let id = choice.id;
        let reply = if !choice.sent {
            if !expired {
                if self.stream().ask_driver(key).is_ok() {
                    self.driver_choice.as_mut()?.sent = true;
                }
                return None;
            }
            DriverReply::Timeout
        } else {
            match self.stream().driver_reply(key, expired) {
                Ok((reply, held)) => {
                    self.deferred = held;
                    reply
                }
                Err(Error::Busy) => return None,
                Err(_) => DriverReply::Refused,
            }
        };
        let outcome = match reply {
            DriverReply::Waiting => return None,
            DriverReply::Released => Ok(id),
            DriverReply::Refused => Err(asio_link_host::tr!(
                "DAW отклонила смену драйвера",
                "DAW declined the driver change"
            )),
            DriverReply::Timeout => Err(asio_link_host::tr!(
                "DAW не перезапустила ASIO",
                "DAW did not restart ASIO"
            )),
        };
        self.driver_choice = None;
        Some(outcome)
    }
    pub fn start_network(&mut self, second: bool, config: Network) -> std::io::Result<()> {
        let (output, job) = match config {
            Network::Input(addr, ms, sync) => (0, self.stream().listen(second, addr, ms, sync)?),
            Network::Output(addr, hz, bits) => (1, self.stream().transmit(second, addr, hz, bits)?),
        };
        let index = usize::from(second) * 2 + output;
        self.network[index] = Some(config);
        self.jobs[index + 1] = Some(job);
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn network_settings(&self) -> [Option<Network>; 4] {
        self.network
    }
    pub fn network_delay(&mut self, ms: f64) -> std::io::Result<()> {
        self.stream().reset_network_input(false, ms)?;
        if let Some(Network::Input(_, delay, _)) = &mut self.network[0] {
            *delay = ms;
        }
        Ok(())
    }
    pub fn stream(&self) -> &Standalone {
        match &self.owner {
            Owner::Device(s) => s,
            #[cfg(test)]
            Owner::Mock(p) => p.stream(),
        }
    }
    #[cfg(test)]
    pub fn simulated(p: Profile) -> Self {
        Self::new(
            Owner::Mock(Box::new(asio_link_host::probe::Probe::new(p).unwrap())),
            true,
        )
    }
    #[cfg(test)]
    pub fn pulse(&mut self, source: usize) -> [f32; 96] {
        let Owner::Mock(p) = &mut self.owner else {
            panic!()
        };
        p.measure(source).unwrap()
    }
    #[cfg(test)]
    pub fn mock(&mut self) -> &mut asio_link_host::probe::Probe {
        let Owner::Mock(p) = &mut self.owner else {
            panic!()
        };
        p
    }
    pub fn switch_profile(&mut self, profile: &Profile) -> Result<(), String> {
        for attempt in 0..=20 {
            let copy = profile.clone();
            match self.stream().update(copy) {
                Ok(()) => {
                    self.pending = false;
                    self.rejected = false;
                    return Ok(());
                }
                Err(Error::Busy) if attempt < 20 => {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(e) => {
                    return Err(asio_link_host::local_format!(
                        "Ошибка маршрутизации · {e:?}",
                        "Routing error · {e:?}"
                    ))
                }
            }
        }
        unreachable!()
    }
    pub fn apply(&mut self, profile: &Profile) {
        let result = self.stream().update(profile.clone());
        self.pending = matches!(result, Err(Error::Busy));
        self.rejected = result.is_err() && !self.pending;
    }
    fn expecting_blocks(&self) -> bool {
        self.started
            && (self.primary.is_none() || matches!(self.activity.daw_progress, Some((1, _))))
    }
    fn hardware_stalled(&self, now: Instant) -> bool {
        let timeout = if self.activity.blocks == 0 {
            FIRST_BLOCK_TIMEOUT
        } else {
            BLOCK_TIMEOUT
        };
        self.expecting_blocks() && now.saturating_duration_since(self.last_hardware) >= timeout
    }
    pub fn tick(&mut self, profile: &Profile) -> bool {
        if self.pending {
            self.apply(profile)
        }
        // Zero is a valid block count. The host rechecks it and the current
        // DAW claim under GRAPH before requesting a restart.
        let stalled = (self.hardware_stalled(Instant::now())
            && (self.recover || self.primary.is_some()))
        .then_some(self.activity.blocks);
        let poll = if self.started {
            self.stream().poll_for_restart(stalled)
        } else {
            self.stream().poll().map(|a| (a, None))
        };
        match poll {
            Ok((a, deferred)) => {
                // Give a newly claimed or resumed DAW a full interval.
                if !self.expecting_blocks() || a.blocks != self.activity.blocks {
                    self.last_hardware = Instant::now();
                }
                if self.restarts.attempts > 0 {
                    let stream = self.stream();
                    let period = Duration::from_secs_f64(stream.frames() as f64 / stream.rate());
                    self.restarts.observe(
                        Instant::now(),
                        period,
                        self.primary.is_some(),
                        &self.activity,
                        &a,
                    );
                }
                if a.daw_progress != self.activity.daw_progress
                    || matches!(a.daw_progress, Some((3, _)))
                {
                    self.last_progress = Instant::now();
                }
                if let Some(old) = self.previous.as_ref() {
                    if a.daw_progress
                        .is_some_and(|(state, done)| state == 1 && done > 0)
                    {
                        self.previous = None;
                        self.recovered = true;
                    } else if self
                        .restarted_at
                        .is_some_and(|t| t.elapsed() > Duration::from_secs(2))
                    {
                        if matches!(a.daw_progress, Some((0, _))) {
                            old.retry();
                        }
                        self.previous = None;
                    }
                }
                self.deferred = deferred;
                if self.started {
                    self.clips.observe(&a, Instant::now());
                }
                *self.activity = a;
                !self.activity.reset
            }
            Err(Error::Busy) => true,
            Err(_) => false,
        }
    }
    pub fn can_recover(&self) -> bool {
        self.started
            && (self.recover || self.primary.is_some())
            && !self.rejected
            && self.restarts.attempts < MAX_RESTARTS
            && (self.activity.reset || self.jobs.iter().all(Option::is_none))
    }
    #[cfg(test)]
    pub(crate) fn simulate_missing_blocks(&mut self) {
        self.last_hardware = Instant::now() - Duration::from_secs(4);
    }
    #[cfg(test)]
    pub(crate) fn simulate_indicators(&mut self) {
        let now = Instant::now();
        self.activity.peaks[7].0[0] = 1.25;
        self.activity.peaks[7].0[1] = 1.;
        self.activity.peaks[5].0[..2].copy_from_slice(&[1.5, 1.]);
        self.activity.aux_peaks[3].0[..2].copy_from_slice(&[1., 1.5]);
        self.clips.observe(&self.activity, now);
        self.activity.wdm.as_mut().unwrap().streams[0][1].code = 0x80000064;
        assert!(self.lost_row(1, now + Duration::from_secs(3)));
        assert!(!self.lost_row(1, now));
    }
    pub fn hot(&self, row: usize, ch: usize, now: Instant) -> bool {
        self.started && self.clips.hot(row, ch, now)
    }
    pub fn lost_row(&self, row: usize, now: Instant) -> bool {
        if !self.started {
            return false;
        }
        if self.hardware_stalled(now) {
            return matches!(row, 1 | 6 | 7) || (self.wdm && matches!(row, 2 | 3));
        }
        match row {
            6 | 7 if self.primary.is_some() => match self.activity.daw_progress {
                None | Some((0 | 3, _)) => false,
                Some((2, _)) => true,
                _ => {
                    self.activity.blocks > 0
                        && now.saturating_duration_since(self.last_progress) >= BLOCK_TIMEOUT
                }
            },
            4 | 5 | 10 | 11 => {
                let job = if row < 6 { row - 3 } else { row - 7 };
                self.jobs[job].as_ref().is_some_and(|j| j.status() == 3)
            }
            _ => false,
        }
    }
    pub fn waiting(&self) -> Option<&'static str> {
        if !self.started {
            return None;
        }
        if self.hardware_stalled(Instant::now()) {
            return Some(asio_link_host::tr!("Нет блоков ASIO", "No ASIO blocks"));
        }
        self.primary.as_ref()?;
        match self.activity.daw_progress {
            Some((3, _)) => Some(asio_link_host::tr!("DAW · пауза", "DAW paused")),
            Some((2, _)) => Some(asio_link_host::tr!("DAW отключена", "DAW disconnected")),
            Some((1, _)) if self.activity.blocks == 0 => {
                Some(asio_link_host::tr!("Ожидание ASIO", "Waiting for ASIO"))
            }
            Some((1, _)) if self.last_progress.elapsed() >= BLOCK_TIMEOUT => {
                Some(asio_link_host::tr!("DAW не отвечает", "DAW not responding"))
            }
            Some((1, n)) if n > 0 => None,
            _ => Some(asio_link_host::tr!("Ожидание DAW", "Waiting for DAW")),
        }
    }
    pub fn status(&self) -> String {
        if let Some(state) = self.waiting() {
            return state.into();
        }
        if !self.started {
            return asio_link_host::local_format!(
                "ASIO готов · {} Гц · {} сэмплов",
                "ASIO ready · {} Hz · {} samples",
                self.stream().rate(),
                self.stream().frames()
            );
        }
        if self.tone || self.wave.is_some() {
            return asio_link_host::tr!("Тестовый тон включён", "Test tone on").into();
        }
        if self.warm.iter().any(|w| w.failed()) {
            return asio_link_host::tr!("Ошибка WASAPI", "WASAPI error").into();
        }
        if self.rejected {
            return asio_link_host::tr!(
                "Ошибка маршрутизации · проверьте задержки WDM",
                "Routing error · check WDM latency"
            )
            .into();
        }
        if self.pending {
            return asio_link_host::tr!("Применение маршрутов…", "Applying routes…").into();
        }
        let s = self.stream();
        if let Some((i, hz)) = self.activity.wdm.as_ref().and_then(|m| {
            m.mismatched_hz
                .iter()
                .enumerate()
                .find_map(|(i, hz)| hz.map(|v| (i, v)))
        }) {
            return asio_link_host::local_format!(
                "Несовпадение частот · WDM {:02} — {} Гц · ASIO — {} Гц",
                "Rate mismatch · WDM {:02} — {} Hz · ASIO — {} Hz",
                i + 1,
                hz,
                s.rate()
            );
        }
        let mut warm = String::new();
        if !self.warm.is_empty() {
            warm.push_str(&format!("  ·  WASAPI ×{}", self.warm.len()));
        }
        if self.recovered && self.activity.blocks > 0 {
            warm.push_str(asio_link_host::tr!("  ·  восстановлено", "  ·  recovered"));
        }
        let delay = s
            .latency()
            .map(|[a, b]| {
                asio_link_host::local_format!(
                    "  ·  вход {:.1} / выход {:.1} мс",
                    "  ·  in {:.1} / out {:.1} ms",
                    a as f64 * 1000. / s.rate(),
                    b as f64 * 1000. / s.rate()
                )
            })
            .unwrap_or_default();
        asio_link_host::local_format!(
            "{} Гц  ·  {} сэмплов{}{warm}",
            "{} Hz  ·  {} samples{}{warm}",
            s.rate(),
            s.frames(),
            delay
        )
    }
}

const TIMER: usize = 71;
pub unsafe fn stop(win: HWND) {
    tray::set_running(win, false);
    let _ = KillTimer(Some(win), TIMER);
    // A driver can pump window messages during stop/release. Do not hold STATE.
    let live = app(|a| {
        a.switching = true;
        a.preview = None;
        a.live.take()
    });
    let mut issue = None;
    if let Some(mut live) = live {
        issue = devices::stop_record(win, &mut live).err();
        for i in 1..5 {
            if live.jobs[i].is_some() {
                if let Err(msg) = crate::devices::finish(&mut live, i) {
                    issue = Some(msg)
                }
            }
        }
        drop(live)
    }
    app(|a| {
        a.switching = false;
        a.sync_tabs();
        a.measure()
    });
    if let Some(msg) = issue {
        alert(win, &msg)
    }
}
// A primary client can negotiate before createBuffers or after dispose.
// Do not stop a recording, another client, a test tone or network job.
mod poll;
use poll::stopped_message;
pub use poll::tick;
mod startup;
use startup::open;
#[cfg(test)]
pub use startup::start_ready;
pub use startup::{can_toggle, daw_running, launch, toggle};
mod recovery;
use recovery::reopen;
