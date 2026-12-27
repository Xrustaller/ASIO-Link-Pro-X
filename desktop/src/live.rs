mod restart_limit;
use restart_limit::{RestartLimit, MAX_RESTARTS};
mod meters;
mod poll;
mod refresh;
#[cfg(test)]
pub(crate) use meters::check_fast_read;
pub(crate) use meters::sync_timer;
use poll::stopped_message;
pub use poll::{driver_reset, tick};
mod startup;
use startup::open;
#[cfg(test)]
pub use startup::start_ready;
pub use startup::{can_toggle, daw_running, launch, toggle};
pub(crate) use startup::{finish_launch, selected_driver, try_launch};
mod recovery;
use recovery::reopen;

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
const PEAK_HOLD: Duration = Duration::from_millis(700);
struct Peaks([[Option<Instant>; 64]; 12]);
impl Peaks {
    fn observe(&mut self, a: &Activity, now: Instant) {
        self.observe_rows(a.peaks.iter().chain(&a.aux_peaks), now)
    }
    fn observe_rows<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a asio_link_host::Meter>,
        now: Instant,
    ) {
        for (row, meter) in self.0.iter_mut().zip(rows) {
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
    pub(crate) windows_status: asio_link_host::wasapi::Status,
    pub(crate) windows_dirty: bool,
    windows_active: bool,
    windows_retry_at: Option<Instant>,
    driver_choice: Option<DriverChoice>,
    pub awaiting_return: bool,
    #[cfg(test)]
    pub mock_open: Option<fn(&mut asio_link_host::probe::Probe) -> bool>,
    pub driver_error: Option<String>,
    clips: Box<Peaks>,
    meters: Box<meters::Display>,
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
    observed_blocks: u64,
    daw_stalled: bool,
    pub loop_profile: Option<Profile>,
    pub secondary_profile: Option<Profile>,
    network: [Option<Network>; 4],
    deferred: Option<asio_link_host::DawReset>,
    pub primary: Option<asio_link_host::invite::Ticket>,
    pub clients: Vec<asio_link_host::invite::Ticket>,
    owner: Owner,
    pub(crate) warnings: devices::WdmWarnings,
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
            windows_status: Default::default(),
            windows_dirty: false,
            windows_active: false,
            windows_retry_at: None,
            driver_choice: None,
            awaiting_return: false,
            #[cfg(test)]
            mock_open: None,
            driver_error: None,
            clips: Box::new(Peaks([[None; 64]; 12])),
            meters: Box::default(),
            jobs: [None, None, None, None, None],
            looping: false,
            started: false,
            tone: false,
            through: false,
            wave: None,
            warnings: devices::WdmWarnings::default(),
            policy: None,
            warm: Vec::new(),
            recover: true,
            recovered: false,
            restarted_at: None,
            restarts: RestartLimit::default(),
            previous: None,
            last_progress: Instant::now(),
            last_hardware: Instant::now(),
            observed_blocks: 0,
            daw_stalled: false,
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
            return Err(asio_link_host::tr!(DAW_UNAVAILABLE).into());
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
            DriverReply::Refused => Err(asio_link_host::tr!(DAW_DECLINED_THE_DRIVER_CHANGE)),
            DriverReply::Timeout => Err(asio_link_host::tr!(DAW_DID_NOT_RESTART_ASIO)),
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
    pub(crate) fn prepared_probe(p: Profile) -> Self {
        Self::new(
            Owner::Mock(Box::new(asio_link_host::probe::Probe::new(p).unwrap())),
            true,
        )
    }
    #[cfg(test)]
    pub fn simulated(p: Profile) -> Self {
        let mut live = Self::prepared_probe(p);
        live.started = true;
        live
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
    pub(crate) fn set_windows(
        &mut self,
        cfg: &asio_link_host::wasapi::Config,
    ) -> Result<(), String> {
        let enabled = cfg.inputs.iter().chain(&cfg.outputs).any(Option::is_some);
        if self.windows_active || enabled {
            self.stream().set_windows(cfg)?;
        }
        self.windows_applied(enabled);
        Ok(())
    }

    fn windows_applied(&mut self, enabled: bool) {
        // A successful profile change or a manual clear supersedes startup.
        self.windows_retry_at = None;
        self.warnings.windows = None;
        let sessions = self.stream().windows_sessions();
        self.meters
            .retain_windows(&mut self.windows_status, sessions);
        self.windows_dirty = true;
        self.windows_active = enabled;
    }

    pub(crate) fn switch_mix(
        &mut self,
        profile: &Profile,
        cfg: &asio_link_host::wasapi::Config,
    ) -> Result<(), String> {
        if !self.started {
            return self.switch_profile(profile);
        }
        self.stream().set_mix(profile, cfg)?;
        self.pending = false;
        self.rejected = false;
        self.windows_applied(cfg.inputs.iter().chain(&cfg.outputs).any(Option::is_some));
        Ok(())
    }

    pub fn switch_profile(&mut self, profile: &Profile) -> Result<(), String> {
        for attempt in 0..=20 {
            match self.stream().update_from(profile) {
                Ok(()) => {
                    self.pending = false;
                    self.rejected = false;
                    return Ok(());
                }
                Err(Error::Busy) if attempt < 20 => {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(e) => return Err(asio_link_host::local_format!(FMT_ROUTING_ERROR, e = e)),
            }
        }
        unreachable!()
    }
    pub fn apply(&mut self, profile: &Profile) {
        let result = self.stream().update_from(profile);
        self.update_result(result);
    }
    fn update_result(&mut self, result: Result<(), Error>) {
        self.pending = matches!(result, Err(Error::Busy));
        self.rejected = result.is_err() && !self.pending;
    }
    fn expecting_blocks(&self) -> bool {
        self.started
            && (self.primary.is_none() || matches!(self.activity.daw_progress, Some((1, _))))
    }
    fn hardware_stalled(&self, now: Instant) -> bool {
        let timeout = if self.observed_blocks == 0 {
            FIRST_BLOCK_TIMEOUT
        } else {
            BLOCK_TIMEOUT
        };
        self.expecting_blocks() && now.saturating_duration_since(self.last_hardware) >= timeout
    }
    fn observe_hardware(&mut self, blocks: u64) {
        if !self.expecting_blocks() || blocks != self.observed_blocks {
            self.last_hardware = Instant::now();
        }
        self.observed_blocks = blocks;
    }
    fn busy_report(&mut self) {
        // A busy graph can mean the callback is running normally. Keep
        // the last complete report intact for DAW and WDM comparisons.
        self.observe_hardware(self.stream().completed_blocks());
    }
    fn observe_daw(&mut self, a: &Activity, now: Instant) {
        // Only a fresh report can confirm that a claimed DAW stopped replying.
        if a.daw_progress != self.activity.daw_progress || !matches!(a.daw_progress, Some((1, _))) {
            self.last_progress = now;
        }
        self.daw_stalled =
            a.blocks > 0 && now.saturating_duration_since(self.last_progress) >= BLOCK_TIMEOUT;
    }
    pub fn tick(&mut self, profile: &Profile) -> bool {
        if self.pending {
            self.apply(profile)
        }
        // Zero is a valid block count. The host rechecks it and the current
        // DAW claim under GRAPH before requesting a restart.
        let stalled = (self.hardware_stalled(Instant::now())
            && (self.recover || self.primary.is_some()))
        .then_some(self.observed_blocks);
        let poll = if self.started {
            self.stream().poll_for_restart(stalled)
        } else {
            self.stream().poll().map(|a| (a, None))
        };
        match poll {
            Ok((mut a, deferred)) => {
                // Give a newly claimed or resumed DAW a full interval.
                self.observe_hardware(a.blocks);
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
                self.observe_daw(&a, Instant::now());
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
                    let now = Instant::now();
                    self.clips.observe(&a, now);
                    self.meters.service(&mut a, now);
                }
                *self.activity = a;
                !self.activity.reset
            }
            Err(Error::Busy) => {
                self.busy_report();
                true
            }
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
    pub(crate) fn check_busy_report(&mut self) {
        self.simulate_missing_blocks();
        self.busy_report();
        assert_eq!(self.activity.blocks, 0);
        assert_eq!(self.observed_blocks, 2);
        assert!(self.waiting().is_none());
        self.simulate_missing_blocks();
        self.busy_report();
        assert!(self.hardware_stalled(Instant::now()));
        self.last_hardware = Instant::now();
    }
    #[cfg(test)]
    pub(crate) fn check_daw_timeout(&mut self) {
        let now = Instant::now();
        let mut report = Activity {
            blocks: 2,
            daw_progress: self.activity.daw_progress,
            ..Default::default()
        };
        assert_eq!(report.daw_progress, Some((1, 0)));
        self.last_progress = now - BLOCK_TIMEOUT;
        self.busy_report();
        assert!(!self.lost_row(6, now));
        self.observe_daw(&report, now);
        assert!(self.lost_row(6, now));
        report.daw_progress = Some((1, 1));
        self.observe_daw(&report, now);
        assert!(!self.lost_row(6, now));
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
        self.meters.service(&mut self.activity, now);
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
            return matches!(row, 0 | 1 | 6 | 7) || (self.wdm && matches!(row, 2 | 3));
        }
        match row {
            6 | 7 if self.primary.is_some() => match self.activity.daw_progress {
                None | Some((0 | 3, _)) => false,
                Some((2, _)) => true,
                _ => self.daw_stalled,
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
            return Some(asio_link_host::tr!(NO_ASIO_BLOCKS));
        }
        self.primary.as_ref()?;
        match self.activity.daw_progress {
            Some((3, _)) => Some(asio_link_host::tr!(DAW_PAUSED)),
            Some((2, _)) => Some(asio_link_host::tr!(DAW_DISCONNECTED)),
            Some((1, _)) if self.observed_blocks == 0 => {
                Some(asio_link_host::tr!(WAITING_FOR_ASIO))
            }
            Some((1, _)) if self.daw_stalled => Some(asio_link_host::tr!(DAW_NOT_RESPONDING)),
            Some((1, n)) if n > 0 => None,
            _ => Some(asio_link_host::tr!(WAITING_FOR_DAW)),
        }
    }
    pub fn status(&self) -> String {
        if let Some(state) = self.waiting() {
            return state.into();
        }
        if !self.started {
            return asio_link_host::local_format!(
                FMT_ASIO_READY_HZ_SAMPLES,
                self.stream().rate(),
                self.stream().frames()
            );
        }
        if self.tone || self.wave.is_some() {
            return asio_link_host::tr!(TEST_TONE_ON).into();
        }
        if self.warm.iter().any(|w| w.failed()) {
            return asio_link_host::tr!(WASAPI_ERROR).into();
        }
        if self.warm.iter().any(|w| w.stopping()) {
            return asio_link_host::tr!(WASAPI_STOPPING).into();
        }
        if self.warm.iter().any(|w| w.starting()) {
            return asio_link_host::tr!(WASAPI_STARTING).into();
        }
        if self.rejected {
            return asio_link_host::tr!(ROUTING_ERROR_CHECK_WDM_LATENCY).into();
        }
        if self.pending {
            return asio_link_host::tr!(APPLYING_ROUTES).into();
        }
        let s = self.stream();
        if let Some((i, hz)) = self.activity.wdm.as_ref().and_then(|m| {
            m.mismatched_hz
                .iter()
                .enumerate()
                .find_map(|(i, hz)| hz.map(|v| (i, v)))
        }) {
            return asio_link_host::local_format!(
                FMT_RATE_MISMATCH_WDM_HZ_ASIO_HZ,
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
            warm.push_str(asio_link_host::tr!(RECOVERED));
        }
        let delay = s
            .latency()
            .map(|[a, b]| {
                asio_link_host::local_format!(
                    FMT_IN_OUT_MS,
                    a as f64 * 1000. / s.rate(),
                    b as f64 * 1000. / s.rate()
                )
            })
            .unwrap_or_default();
        asio_link_host::local_format!(FMT_HZ_SAMPLES, s.rate(), s.frames(), delay, warm = warm)
    }
}

#[test]
#[ignore = "isolated mock ASIO and injected update failure"]
fn wdm_delay_retry_uses_the_current_profile() {
    let mut profile = Profile::empty();
    let mut l = Live::simulated(profile.clone());
    profile.set_wdm_delay(2, 0, 7.).unwrap();
    l.update_result(Err(Error::Busy));
    assert!(l.pending && !l.rejected);
    assert!(l.tick(&profile));
    assert!(!l.pending && !l.rejected);
    l.update_result(Err(Error::Busy));
    let mut replacement = Profile::empty();
    replacement.set_wdm_delay(3, 15, 11.).unwrap();
    l.switch_profile(&replacement).unwrap();
    assert!(!l.pending && !l.rejected);
    assert!(l.tick(&replacement));
    assert!(!l.pending && !l.rejected);
}

const TIMER: usize = 71;
const SERVICE_INTERVAL_MS: u32 = 80;
// Only call when discarding or replacing the owner. Temporary moves for
// control-panel calls must not count as ending a session.
pub(crate) fn detach(a: &mut App) -> Option<Live> {
    let live = a.live.take()?;
    if let Some(summary) = devices::WdmSummary::failure(&live) {
        a.last_wdm_failure = Some(summary);
    }
    Some(live)
}

pub unsafe fn stop(win: HWND) {
    meters::stop(win);
    tray::set_running(win, false);
    let _ = KillTimer(Some(win), TIMER);
    // A driver can pump window messages during stop/release. Do not hold STATE.
    let live = app(|a| {
        a.switching = true;
        a.preview = None;
        detach(a)
    });
    let mut issue = None;
    if let Some(mut live) = live {
        let provisional = !live.started && live.policy.is_some() && !live.warm.is_empty();
        if provisional && app(|a| a.daw.is_some()) {
            // Manual Init before the DAW attaches is special: RESUME_DAW
            // arrives only once. Signal all workers now, then let Live drop
            // them before the ASIO owner and the uncommitted Windows policy.
            for w in &live.warm {
                w.request_stop();
            }
        } else {
            let rollback = if provisional {
                live.policy.take()
            } else {
                None
            };
            devices::stop_outputs(win, std::mem::take(&mut live.warm), rollback);
        }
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
