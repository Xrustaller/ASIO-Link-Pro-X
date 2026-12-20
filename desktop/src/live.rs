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
            let mut current = Activity::default();
            current.blocks = previous.blocks + blocks;
            current.reset = reset;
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
            let copy = Profile::parse(profile.bytes().to_vec()).unwrap();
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
        let result = self
            .stream()
            .update(Profile::parse(profile.bytes().to_vec()).unwrap());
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
#[inline(never)]
unsafe fn negotiate(win: HWND) -> bool {
    let request = app(|a| {
        if a.switching || a.daw.is_none() {
            return None;
        }
        let l = a.live.as_ref()?;
        let key = l.primary.as_ref()?.key;
        let allowed = l.started
            && !l.looping
            && l.jobs.iter().all(Option::is_none)
            && !l.tone
            && !l.through
            && l.wave.is_none()
            && l.clients.is_empty()
            && !l.rejected
            && !l.pending
            && a.driver.is_some();
        let change = l.stream().change_request(key, allowed)?;
        let prior = (l.stream().rate() as u32, l.stream().frames());
        let wdm = l.wdm;
        let id = a.driver?;
        a.switching = true;
        Some((
            Box::new(a.live.take().unwrap()),
            change,
            prior,
            wdm,
            id,
            a.channels,
            a.prefs.clone(),
        ))
    });
    let Some((mut old, wanted, prior, wdm, id, channels, prefs)) = request else {
        return false;
    };
    let awaiting_return = old.awaiting_return;
    let warm = std::mem::take(&mut old.warm);
    let initial = old.initial_flags;
    drop(old);
    let build = |(hz, frames)| -> Result<Box<Live>, String> {
        let mut settings = prefs.clone();
        settings.hz = hz;
        settings.frames = frames;
        let profile = app(|a| Profile::parse(a.profile.bytes().to_vec()).unwrap());
        let mut l = open(
            win,
            Preset {
                id,
                channels,
                profile,
            },
            "ASIO",
            wdm,
            true,
            settings,
        )?;
        if l.stream().rate() != hz as f64 || l.stream().frames() != frames {
            return Err(
                asio_link_host::tr!("Формат ASIO недоступен", "ASIO format unavailable").into(),
            );
        }
        l.initial_flags = initial;
        l.awaiting_return = awaiting_return;
        app(|a| daw::attach(a, &mut l))?;
        Ok(Box::new(l))
    };
    let next = build(wanted).or_else(|_| build(prior));
    let running = next.is_ok();
    app(|a| {
        a.switching = false;
        match next {
            Ok(mut l) => {
                l.warm = warm;
                a.live = Some(*l);
            }
            Err(e) => a.note = e,
        }
    });
    if !running {
        let _ = KillTimer(Some(win), TIMER);
        daw::needs_setup(win);
        tray::set_running(win, false);
    }
    true
}
fn stopped_message(why: &str, recording: bool) -> String {
    if recording {
        asio_link_host::local_format!(
            "ASIO и запись остановлены · {why}",
            "ASIO and recording stopped · {why}"
        )
    } else {
        asio_link_host::local_format!("ASIO остановлен · {why}", "ASIO stopped · {why}")
    }
}

pub unsafe fn tick(win: HWND, id: usize) {
    if id != TIMER {
        return;
    }
    if app(|a| {
        a.live
            .as_ref()
            .and_then(|l| l.jobs[0].as_ref())
            .is_some_and(|job| job.status() == 3)
    }) {
        if let Err(e) = devices::control(|l| devices::stop_record(win, l)) {
            app(|a| a.note = format!("FLAC · {e}"));
        }
    }
    if let Some(result) = app(|a| a.live.as_mut()?.poll_driver()) {
        match result {
            Ok(id) => reopen(
                win,
                asio_link_host::tr!("смена драйвера", "driver change"),
                Some(id),
            ),
            Err(msg) => app(|a| {
                a.note = msg.into();
                if let Some(l) = a.live.as_mut() {
                    l.driver_error = Some(msg.into());
                }
            }),
        }
        tool::driver_finished();
        let _ = InvalidateRect(Some(win), None, false);
        return;
    }
    if negotiate(win) {
        return;
    }
    let event = app(|a| {
        let live = a.live.as_mut()?;
        if live.tick(&a.profile) {
            // Opening hardware and publishing an invitation do not prove
            // that the DAW accepted the new format and returned audio.
            if live.awaiting_return && live.activity.daw_progress.is_some_and(|(_, done)| done > 0)
            {
                live.awaiting_return = false;
                daw::saved(a);
            }
            return None;
        }
        let reason = live.activity.reset_reason;
        Some((
            reason,
            reason.is_some() && live.can_recover(),
            live.wdm,
            live.jobs[0].is_some(),
        ))
    });
    if let Some((reason, retry, wdm, recording)) = event {
        let why = match reason {
            Some(ResetReason::Stalled) => asio_link_host::tr!("нет блоков ASIO", "no ASIO blocks"),
            Some(ResetReason::Wdm) => {
                asio_link_host::tr!("потеряна связь с ASIOVADPRO", "ASIOVADPRO disconnected")
            }
            Some(ResetReason::Clock) => {
                asio_link_host::tr!("сбой синхронизации", "clock discontinuity")
            }
            Some(ResetReason::Rate) => {
                asio_link_host::tr!("изменилась частота", "sample rate changed")
            }
            Some(ResetReason::Buffer) => {
                asio_link_host::tr!("изменился размер буфера", "buffer size changed")
            }
            Some(ResetReason::Driver) => {
                asio_link_host::tr!("драйвер запросил сброс", "driver requested a reset")
            }
            None => asio_link_host::tr!("ошибка опроса ASIO", "ASIO polling failed"),
        };
        if retry {
            let interrupted = app(|a| {
                a.live
                    .as_ref()
                    .is_some_and(|l| l.requested_driver().is_some())
            });
            reopen(win, why, None);
            if interrupted {
                tool::driver_finished();
            }
        } else {
            stop(win);
            app(|a| {
                a.failed_stream = Some(wdm);
                a.note = stopped_message(why, recording);
            });
        }
    }
    tray::set_running(
        win,
        app(|a| {
            a.live
                .as_ref()
                .is_some_and(|l| l.started && l.waiting().is_none())
        }),
    );
    let _ = InvalidateRect(Some(win), None, false);
}
pub fn daw_running(a: &App) -> bool {
    a.daw.is_some() && a.live.as_ref().is_some_and(|l| l.started)
}
pub fn can_toggle(a: &App) -> bool {
    !a.switching && !daw_running(a)
}
pub unsafe fn toggle(win: HWND) {
    if !app(|a| can_toggle(a)) {
        return;
    }
    if app(|a| a.live.as_ref().is_some_and(|l| l.started)) {
        stop(win);
        return;
    }
    if app(|a| a.live.is_some()) {
        start_ready(win);
        return;
    }
    if tool::prepare_start(win) {
        launch(win, app(|a| a.prefs.wdm), true, false)
    }
}
pub unsafe fn start_ready(win: HWND) {
    let result = devices::control(|l| {
        match &mut l.owner {
            Owner::Device(s) => s.begin().map_err(|e| format!("{e:?}"))?,
            #[cfg(test)]
            Owner::Mock(_) => (),
        }
        l.started = true;
        l.last_hardware = Instant::now();
        l.last_progress = l.last_hardware;
        app(|a| daw::attach(a, l))?;
        if let Some(p) = l.policy.as_mut() {
            p.commit()
        }
        Ok(())
    });
    if let Err(e) = result {
        stop(win);
        alert(win, &e)
    } else {
        tray::set_running(win, true);
    }
}
pub unsafe fn launch(win: HWND, wdm: bool, start: bool, automatic: bool) {
    if app(|a| a.live.is_some() || a.switching) {
        return;
    }
    let Some((id, name)) = app(|a| {
        a.drivers
            .iter()
            .find(|d| Some(d.id) == a.driver)
            .map(|d| (d.id, d.name.clone()))
    }) else {
        alert(
            win,
            asio_link_host::tr!("Выберите драйвер ASIO x64.", "Select an x64 ASIO driver."),
        );
        return;
    };
    let settings = app(|a| a.prefs.clone());
    let warning = format!(
        "{} {} · {name}?{}{}",
        if start {
            asio_link_host::tr!("Запустить", "Start")
        } else {
            asio_link_host::tr!("Подготовить", "Initialize")
        },
        if wdm { "ASIO + WDM" } else { "ASIO" },
        if wdm && settings.format {
            asio_link_host::tr!(
                "\nИзменится формат ASIOVADPRO.",
                "\nThe ASIOVADPRO format will change."
            )
        } else {
            ""
        },
        if wdm && settings.default_audio {
            asio_link_host::tr!(
                "\nЕсли оба устройства ASIOVADPRO 01 доступны, они станут основными до остановки ASIO.",
                "\nIf both ASIOVADPRO 01 devices are available, they will be the defaults until ASIO stops."
            )
        } else {
            ""
        }
    );
    if !automatic && wdm && (settings.format || settings.default_audio) && !confirm(win, &warning) {
        return;
    }
    let preset = app(|a| {
        a.show_pair(4).unwrap();
        a.switching = true;
        a.probe = None;
        a.levels = None;
        Preset {
            id,
            channels: a.channels,
            profile: Profile::parse(a.profile.bytes().to_vec()).unwrap(),
        }
    });
    let result = open(win, preset, &name, wdm, start, settings).and_then(|mut live| {
        if start {
            app(|a| daw::attach(a, &mut live))?;
        }
        Ok(live)
    });
    app(|a| a.switching = false);
    match result {
        Ok(live) => {
            app(|a| {
                a.note.clear();
                a.failed_stream = None;
                a.live = Some(live);
                a.sync_tabs()
            });
            tray::set_running(win, start);
        }
        Err(e) => {
            let _ = KillTimer(Some(win), TIMER);
            app(|a| a.measure());
            if app(|a| a.daw.is_some()) {
                daw::needs_setup(win);
                let _ = ShowWindow(win, SW_SHOWNOACTIVATE);
            }
            alert(win, &e)
        }
    }
}

#[inline(never)]
unsafe fn open(
    win: HWND,
    preset: Preset,
    name: &str,
    wdm: bool,
    start: bool,
    settings: tool::Prefs,
) -> Result<Live, String> {
    #[cfg(test)]
    if name == "ASIO resume probe" {
        return Ok(Live::simulated(preset.profile));
    }
    let config = settings.config(preset.channels);
    let mut bridge = preset.activate().map_err(|e| {
        asio_link_host::local_format!(
            "Ошибка открытия {name} (0x{e:08X}).",
            "Could not open {name} (0x{e:08X})."
        )
    })?;
    if wdm {
        bridge.attach_vad().map_err(|e| {
            asio_link_host::local_format!(
                "Не удалось подключить ASIOVADPRO ({e:?}).",
                "Could not connect to ASIOVADPRO ({e:?})."
            )
        })?;
    }
    let mut stream = Standalone::prepare(bridge, win.0, config).map_err(|e| {
        asio_link_host::local_format!(
            "Ошибка подготовки {name} ({e:?}).",
            "Could not initialize {name} ({e:?})."
        )
    })?;
    let mut policy_warnings = Vec::new();
    let mut policy = if wdm {
        asio_link_host::warm::PolicySession::apply(
            stream.rate() as u32,
            stream.pcm_bits,
            settings.format,
            settings.default_audio,
            &mut policy_warnings,
        )
        .unwrap_or_else(|e| {
            policy_warnings.push(format!("Windows Audio · {e}"));
            None
        })
    } else {
        None
    };
    if start {
        stream.begin().map_err(|e| {
            asio_link_host::local_format!(
                "Ошибка запуска {name} ({e:?}).",
                "Could not start {name} ({e:?})."
            )
        })?;
    }

    if SetTimer(Some(win), TIMER, 80, None) == 0 {
        return Err(
            asio_link_host::tr!("Ошибка мониторинга ASIO.", "ASIO monitoring failed.").into(),
        );
    }
    if start {
        if let Some(p) = policy.as_mut() {
            p.commit()
        }
    }
    let mut l = Live::new(Owner::Device(Box::new(stream)), wdm);
    l.started = start;
    l.initial_flags = settings.flags();
    l.policy_warnings = policy_warnings;
    l.policy = policy;
    Ok(l)
}

// Recreate buffers on the controlling thread only. Hold the old DAW callback
// until the next invitation is published, even when hardware callbacks stop.
// Keep WASAPI streams alive. Only resume already enabled network endpoints,
// using the approved address rather than re-reading potentially edited profiles.
unsafe fn reopen(win: HWND, why: &str, target: Option<DriverId>) {
    let _ = KillTimer(Some(win), TIMER);
    let (mut old, profile, id, channels) = app(|a| {
        a.switching = true;
        (
            a.live.take().unwrap(),
            Profile::parse(a.profile.bytes().to_vec()).unwrap(),
            a.driver,
            a.channels,
        )
    });
    let mut warnings = Vec::new();
    let recording = old.jobs[0].is_some();
    let mut network = old.network;
    // TCP reads can time out before the ASIO watchdog fires. Resume only
    // endpoints that were still connected when the audio blocks stopped.
    let stalled = old.activity.reset_reason == Some(ResetReason::Stalled);
    // Snapshot both directions before closing either end of a local pair.
    let mut interrupted = [false; 5];
    for (i, spec) in network.iter_mut().enumerate() {
        let slot = i + 1;
        match &old.jobs[slot] {
            Some(job) if job.status() != 3 => {}
            Some(job) if stalled && spec.is_some() && job.disconnected_since(old.last_hardware) => {
                interrupted[slot] = true;
            }
            _ => *spec = None,
        }
    }
    if let Err(e) = devices::stop_record(win, &mut old) {
        warnings.push(e);
    }
    for (i, retry) in interrupted.into_iter().enumerate().skip(1) {
        if let Err(e) = devices::finish(&mut old, i) {
            if !retry {
                warnings.push(e);
            }
        }
    }
    let Live {
        clients,
        secondary_profile,
        loop_profile,
        tone,
        through,
        wave,
        restarts,
        warm,
        owner,
        wdm,
        policy,
        primary,
        #[cfg(test)]
        mock_open,
        awaiting_return,
        mut deferred,
        ..
    } = old;
    let daw_restart = primary.is_some();
    drop(primary); // release the per-process invitation path before republishing
    let prior = match &owner {
        Owner::Device(device) => Some((device.rate() as u32, device.frames())),
        #[cfg(test)]
        Owner::Mock(_) => None,
    };
    let mut owner: Option<Owner> = match owner {
        Owner::Device(device) => {
            drop(device);
            None
        }
        #[cfg(test)]
        mock @ Owner::Mock(_) => Some(mock),
    };
    drop(policy);
    let mut build = |driver: Option<DriverId>, rollback: bool| -> Result<Live, String> {
        let copy = Profile::parse(profile.bytes().to_vec()).unwrap();
        let mut next = match owner.take() {
            #[cfg(test)]
            Some(Owner::Mock(mut probe)) => {
                if mock_open.is_some_and(|open| !open(&mut probe))
                    || (target.is_some() && driver == Some(DriverId::zeroed()))
                {
                    owner = Some(Owner::Mock(probe));
                    return Err("Mock driver unavailable".into());
                }
                Live::new(
                    Owner::Mock(Box::new(probe.reopen(copy).map_err(|e| format!("{e:?}"))?)),
                    wdm,
                )
            }
            device => {
                drop(device);
                let driver = driver.ok_or_else(|| {
                    asio_link_host::tr!("Не выбран драйвер", "No driver selected").to_owned()
                })?;
                let (name, mut prefs) = app(|a| {
                    (
                        a.drivers
                            .iter()
                            .find(|d| d.id == driver)
                            .map_or_else(|| "ASIO".into(), |d| d.name.clone()),
                        a.prefs.clone(),
                    )
                });
                if let Some((hz, frames)) = prior.filter(|_| rollback) {
                    prefs.hz = hz;
                    prefs.frames = frames;
                }
                open(
                    win,
                    Preset {
                        id: driver,
                        channels,
                        profile: copy,
                    },
                    &name,
                    wdm,
                    true,
                    prefs,
                )?
            }
        };
        if let Some(p) = loop_profile.as_ref() {
            next.stream()
                .looper(Some(p))
                .map_err(|e| format!("{e:?}"))?;
            next.looping = true;
        }
        if tone || through {
            next.stream()
                .test_signal(tone, through)
                .map_err(|e| format!("{e:?}"))?;
            next.tone = tone;
            next.through = through;
        }
        if daw_restart {
            app(|a| daw::publish(a, &mut next, false))?;
        }
        Ok(next)
    };
    let mut switched = false;
    let result = match (target, id) {
        (Some(requested), Some(previous)) => match build(Some(requested), false) {
            Ok(next) => {
                switched = true;
                Ok(next)
            }
            Err(e) => {
                warnings.push(e.clone());
                build(Some(previous), true).map_err(|err| format!("{e} · {err}"))
            }
        },
        (None, previous) => build(previous, false),
        _ => Err(asio_link_host::tr!("Не выбран драйвер", "No driver selected").into()),
    };
    let result = result.map(|mut next| {
        next.loop_profile = loop_profile;
        next.wave = wave;
        if let Some(p) = secondary_profile.filter(|_| network[2..].iter().any(Option::is_some)) {
            match next.stream().secondary(Some(&p)) {
                Ok(()) => next.secondary_profile = Some(p),
                Err(e) => warnings.push(format!("NETWORK 2 · {e:?}")),
            }
        }
        // Bind both listeners before connecting local senders.
        for i in [0, 2, 1, 3] {
            if let Some(spec) = network[i] {
                if let Err(e) = next.start_network(i >= 2, spec) {
                    warnings.push(format!("NETWORK {} · {e}", i / 2 + 1));
                }
            }
        }
        for ticket in clients {
            let input = deferred
                .as_ref()
                .is_some_and(|old| old.to_input(ticket.key));
            if let Some((exe, data)) = ticket.into_client() {
                if let Err(e) = reinvite(&mut next, &exe, data, input) {
                    warnings.push(e);
                }
            }
        }
        next
    });
    match result {
        Ok(mut next) => {
            if recording {
                warnings.insert(
                    0,
                    asio_link_host::local_format!(
                        "Запись остановлена · {why}",
                        "Recording stopped · {why}"
                    ),
                );
            }
            let now = Instant::now();
            next.restarted_at = Some(now);
            // Manual driver selection is not an automatic recovery attempt.
            next.restarts.attempts = if target.is_none() {
                restarts.attempts.saturating_add(1)
            } else {
                restarts.attempts
            };
            if target.is_some() && !switched {
                next.driver_error = Some(
                    asio_link_host::tr!(
                        "Не удалось сменить драйвер. Восстановлен предыдущий.",
                        "Driver change failed. Previous driver restored."
                    )
                    .into(),
                );
            }
            next.warm = warm;
            next.recovered = !daw_restart;
            next.awaiting_return = switched || awaiting_return;
            if let Some(old) = deferred.as_mut() {
                if target.is_some() {
                    old.release_primary();
                }
                old.replacement(next.stream().rate() as u32, next.stream().frames() as u32);
            }
            if daw_restart && target.is_none() {
                next.previous = deferred.take();
            }
            app(|a| {
                a.failed_stream = None;
                a.live = Some(next);
                a.switching = false;
                a.note = warnings.join(" · ");
                if switched {
                    a.driver = target;
                }
            });
        }
        Err(e) => {
            let _ = KillTimer(Some(win), TIMER);
            if daw_restart {
                daw::needs_setup(win);
            }
            drop(warm);
            app(|a| {
                a.switching = false;
                a.failed_stream = Some(wdm);
                a.measure();
                a.note = format!("{}. {e}", stopped_message(why, recording));
                if recording && !warnings.is_empty() {
                    a.note.push_str(" · ");
                    a.note.push_str(&warnings.join(" · "));
                }
            });
        }
    }
    drop(deferred);
}

fn reinvite(
    next: &mut Live,
    exe: &std::path::Path,
    data: Vec<u8>,
    input: bool,
) -> Result<(), String> {
    let s = next.stream();
    let profile = asio_link_core::oas::Document::parse(data).map_err(str::to_owned)?;
    let key = s.add_realtime_peer().map_err(|e| format!("{e:?}"))?;
    let result = (|| {
        if input {
            s.peer_input(key, Some(true))
                .map_err(|e| format!("{e:?}"))?;
        }
        asio_link_host::invite::Invite {
            key,
            rate: s.rate(),
            frames: s.frames() as u32,
            channels: s.width() as u32,
            profile,
        }
        .publish(exe)
        .map_err(|e| e.to_string())
    })();
    match result {
        Ok(t) => {
            next.clients.push(t);
            Ok(())
        }
        Err(e) => {
            let _ = s.remove_peer(key);
            Err(e)
        }
    }
}
