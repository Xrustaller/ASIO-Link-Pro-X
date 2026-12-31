mod restart_limit;
use restart_limit::{RestartLimit, MAX_RESTARTS};
mod meters;
mod poll;
mod refresh;
#[cfg(test)]
pub(crate) use meters::check_fast_read;
pub(crate) use meters::sync_timer;
use poll::stopped_message;
pub use poll::{driver_notification, tick};
mod startup;
use startup::open;
#[cfg(test)]
pub use startup::start_ready;
pub use startup::{can_toggle, daw_running, launch, toggle};
pub(crate) use startup::{finish_launch, selected_driver, try_launch};
mod recovery;
mod wdm_format;
use recovery::reopen;

use super::*;
use asio_link_core::oas::Profile;
use asio_link_host::{catalog::Preset, Activity, Error, ResetReason, Standalone};
use std::time::{Duration, Instant};

// Keep the job slots stable. Recording is followed by a receive/send pair
// for each NETWORK. The network settings array omits the recording slot.
pub(crate) const RECORDING_JOB: usize = 0;
pub(crate) const NETWORK_IN_JOB: usize = 1;
pub(crate) const NETWORK_OUT_JOB: usize = 2;
pub(crate) const NETWORK2_IN_JOB: usize = 3;
pub(crate) const NETWORK2_OUT_JOB: usize = 4;
const JOB_COUNT: usize = NETWORK2_OUT_JOB + 1;
const NETWORK_DIRECTIONS: usize = 2;

// Eight primary rows and two auxiliary pairs. A bit mask covers a whole row.
const PRIMARY_METER_ROWS: usize = 8;
const METER_ROWS: usize = PRIMARY_METER_ROWS + 4;
const METER_CHANNELS: usize = u64::BITS as usize;

enum StreamOwner {
    Device(Box<Standalone>),
    #[cfg(test)]
    Mock(Box<asio_link_host::probe::Probe>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Network {
    Input(std::net::SocketAddrV4, f64, bool),
    Output(std::net::SocketAddrV4, u32, u16),
}

// A graph change may collide with the callback. Retry on the UI thread only.
pub(super) const GRAPH_RETRIES: u8 = 20;
pub(super) const GRAPH_RETRY_INTERVAL: Duration = Duration::from_millis(2);

// Values published in the multi-client claim word. They differ from job status codes.
const DAW_UNCLAIMED: u64 = 0;
const DAW_ACTIVE: u64 = 1;
pub(super) const DAW_RELEASED: u64 = 2;
const DAW_PAUSED: u64 = 3;
const MEDIA_JOB_FAILED: u8 = 3;

const FIRST_BLOCK_TIMEOUT: Duration = Duration::from_secs(3);
const BLOCK_TIMEOUT: Duration = Duration::from_secs(2);
const PEAK_HOLD: Duration = Duration::from_millis(700);
struct ClipHistory([[Option<Instant>; METER_CHANNELS]; METER_ROWS]);
impl ClipHistory {
    fn observe(&mut self, activity: &Activity, now: Instant) {
        self.observe_rows(activity.peaks.iter().chain(&activity.aux_peaks), now)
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

    fn hot(&self, row: usize, channel: usize, now: Instant) -> bool {
        self.0[row][channel].is_some_and(|at| now.saturating_duration_since(at) < PEAK_HOLD)
    }
}

#[test]
fn clip_hold_is_local_to_rack_and_channel() {
    let mut peaks = ClipHistory([[None; METER_CHANNELS]; METER_ROWS]);
    let mut activity = Activity::default();
    activity.peaks[7].0[63] = 1.;
    activity.aux_peaks[3].0[2] = 1.01;
    let now = Instant::now();
    peaks.observe(&activity, now);
    peaks.observe(&Activity::default(), now + Duration::from_millis(80));
    assert!(!peaks.hot(7, 63, now));
    assert!(!peaks.hot(5, 2, now));
    assert!(!peaks.hot(11, 3, now));
    assert!(peaks.hot(11, 2, now + Duration::from_millis(600)));
    assert!(!peaks.hot(11, 2, now + PEAK_HOLD));
}

type DriverId = windows::core::GUID;
struct PendingDriverChange {
    id: DriverId,
    requested: Instant,
    sent: bool,
}

pub struct Live {
    pub(crate) windows_status: asio_link_host::wasapi::Status,
    pub(crate) windows_dirty: bool,
    windows_active: bool,
    windows_retry_at: Option<Instant>,
    driver_choice: Option<PendingDriverChange>,
    pub awaiting_return: bool,
    #[cfg(test)]
    pub mock_open: Option<fn(&mut asio_link_host::probe::Probe) -> bool>,
    pub driver_error: Option<String>,
    clips: Box<ClipHistory>,
    meters: Box<meters::Display>,
    pub jobs: [Option<asio_link_host::media::Job>; JOB_COUNT],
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
    // Keep the previous callback alive until the replacement DAW reports progress.
    previous_reset: Option<asio_link_host::DawReset>,
    last_progress: Instant,
    last_hardware: Instant,
    observed_blocks: u64,
    daw_stalled: bool,
    pub loop_profile: Option<Profile>,
    pub secondary_profile: Option<Profile>,
    network: [Option<Network>; 4],
    deferred_reset: Option<asio_link_host::DawReset>,
    pub primary: Option<asio_link_host::invite::Ticket>,
    pub clients: Vec<asio_link_host::invite::Ticket>,
    owner: StreamOwner,
    pub(crate) warnings: devices::WdmWarnings,
    policy: Option<asio_link_host::warm::PolicySession>,
    wdm_format: Option<wdm_format::FormatSync>,
    pub wdm: bool,
    pub initial_flags: [bool; 12],
    pub activity: Box<Activity>,
    // A busy graph is retried from the current profile on the next service tick.
    routes_pending: bool,
    pub rejected: bool,
}

impl Live {
    fn new(owner: StreamOwner, wdm: bool) -> Self {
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
            clips: Box::new(ClipHistory([[None; METER_CHANNELS]; METER_ROWS])),
            meters: Box::default(),
            jobs: [None, None, None, None, None],
            looping: false,
            started: false,
            tone: false,
            through: false,
            wave: None,
            warnings: devices::WdmWarnings::default(),
            policy: None,
            wdm_format: None,
            warm: Vec::new(),
            recover: true,
            recovered: false,
            restarted_at: None,
            restarts: RestartLimit::default(),
            previous_reset: None,
            last_progress: Instant::now(),
            last_hardware: Instant::now(),
            observed_blocks: 0,
            daw_stalled: false,
            loop_profile: None,
            secondary_profile: None,
            network: [None; 4],
            deferred_reset: None,

            primary: None,
            clients: vec![],
            owner,
            wdm,
            initial_flags: tool::Prefs::default().flags(),
            activity: Box::default(),
            routes_pending: false,
            rejected: false,
        }
    }

    pub fn requested_driver(&self) -> Option<DriverId> {
        self.driver_choice.as_ref().map(|choice| choice.id)
    }

    pub fn select_driver(&mut self, id: DriverId) -> Result<(), String> {
        if self.primary.is_none() || !self.started || self.driver_choice.is_some() {
            return Err(asio_link_host::tr!(DAW_UNAVAILABLE).into());
        }
        self.driver_error = None;
        self.driver_choice = Some(PendingDriverChange {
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
        const DRIVER_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
        let expired = choice.requested.elapsed() >= DRIVER_REPLY_TIMEOUT;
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
                    self.deferred_reset = held;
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
        let (direction, job) = match config {
            Network::Input(address, delay_ms, sync) => {
                (0, self.stream().listen(second, address, delay_ms, sync)?)
            }
            Network::Output(address, sample_rate, bits) => (
                1,
                self.stream().transmit(second, address, sample_rate, bits)?,
            ),
        };
        let index = usize::from(second) * NETWORK_DIRECTIONS + direction;
        self.network[index] = Some(config);
        self.jobs[NETWORK_IN_JOB + index] = Some(job);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn network_settings(&self) -> [Option<Network>; 4] {
        self.network
    }

    pub fn network_delay(&mut self, delay_ms: f64) -> std::io::Result<()> {
        self.stream().reset_network_input(false, delay_ms)?;
        if let Some(Network::Input(_, delay, _)) = &mut self.network[0] {
            *delay = delay_ms;
        }
        Ok(())
    }

    pub fn stream(&self) -> &Standalone {
        match &self.owner {
            StreamOwner::Device(device) => device,
            #[cfg(test)]
            StreamOwner::Mock(probe) => probe.stream(),
        }
    }

    #[cfg(test)]
    pub(crate) fn prepared_probe(profile: Profile) -> Self {
        Self::new(
            StreamOwner::Mock(Box::new(
                asio_link_host::probe::Probe::new(profile).unwrap(),
            )),
            true,
        )
    }

    #[cfg(test)]
    pub fn simulated(profile: Profile) -> Self {
        let mut live = Self::prepared_probe(profile);
        live.started = true;
        live
    }

    #[cfg(test)]
    pub fn pulse(&mut self, source: usize) -> [f32; 96] {
        let StreamOwner::Mock(probe) = &mut self.owner else {
            panic!()
        };
        probe.measure(source).unwrap()
    }

    #[cfg(test)]
    pub fn mock(&mut self) -> &mut asio_link_host::probe::Probe {
        let StreamOwner::Mock(probe) = &mut self.owner else {
            panic!()
        };
        probe
    }

    pub(crate) fn set_windows(
        &mut self,
        config: &asio_link_host::wasapi::Config,
    ) -> Result<(), String> {
        let enabled = config
            .inputs
            .iter()
            .chain(&config.outputs)
            .any(Option::is_some);
        if self.windows_active || enabled {
            self.stream().set_windows(config)?;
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
        config: &asio_link_host::wasapi::Config,
    ) -> Result<(), String> {
        if !self.started {
            return self.switch_profile(profile);
        }
        self.stream().set_mix(profile, config)?;
        self.routes_pending = false;
        self.rejected = false;
        self.windows_applied(
            config
                .inputs
                .iter()
                .chain(&config.outputs)
                .any(Option::is_some),
        );
        Ok(())
    }

    pub fn switch_profile(&mut self, profile: &Profile) -> Result<(), String> {
        for attempt in 0..=GRAPH_RETRIES {
            match self.stream().update_from(profile) {
                Ok(()) => {
                    self.routes_pending = false;
                    self.rejected = false;
                    return Ok(());
                }
                Err(Error::Busy) if attempt < GRAPH_RETRIES => {
                    std::thread::sleep(GRAPH_RETRY_INTERVAL)
                }
                Err(error) => {
                    return Err(asio_link_host::local_format!(FMT_ROUTING_ERROR, e = error))
                }
            }
        }
        unreachable!()
    }

    pub fn apply(&mut self, profile: &Profile) {
        let result = self.stream().update_from(profile);
        self.update_result(result);
    }

    fn update_result(&mut self, result: Result<(), Error>) {
        self.routes_pending = matches!(result, Err(Error::Busy));
        self.rejected = result.is_err() && !self.routes_pending;
    }

    fn expecting_blocks(&self) -> bool {
        self.started
            && (self.primary.is_none()
                || matches!(self.activity.daw_progress, Some((DAW_ACTIVE, _))))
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

    fn observe_daw(&mut self, activity: &Activity, now: Instant) {
        // Only a fresh report can confirm that a claimed DAW stopped replying.
        if activity.daw_progress != self.activity.daw_progress
            || !matches!(activity.daw_progress, Some((DAW_ACTIVE, _)))
        {
            self.last_progress = now;
        }
        self.daw_stalled = activity.blocks > 0
            && now.saturating_duration_since(self.last_progress) >= BLOCK_TIMEOUT;
    }

    pub fn tick(&mut self, profile: &Profile) -> bool {
        if self.routes_pending {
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
            self.stream().poll().map(|activity| (activity, None))
        };
        match poll {
            Ok((mut activity, deferred_reset)) => {
                // Give a newly claimed or resumed DAW a full interval.
                self.observe_hardware(activity.blocks);
                if self.restarts.attempts > 0 {
                    let stream = self.stream();
                    let period = Duration::from_secs_f64(stream.frames() as f64 / stream.rate());
                    self.restarts.observe(
                        Instant::now(),
                        period,
                        self.primary.is_some(),
                        &self.activity,
                        &activity,
                    );
                }
                self.observe_daw(&activity, Instant::now());
                if let Some(prior_reset) = self.previous_reset.as_ref() {
                    if activity
                        .daw_progress
                        .is_some_and(|(state, done)| state == DAW_ACTIVE && done > 0)
                    {
                        self.previous_reset = None;
                        self.recovered = true;
                    } else if self
                        .restarted_at
                        .is_some_and(|restart_time| restart_time.elapsed() > Duration::from_secs(2))
                    {
                        if matches!(activity.daw_progress, Some((0, _))) {
                            prior_reset.retry();
                        }
                        self.previous_reset = None;
                    }
                }
                self.deferred_reset = deferred_reset;
                if self.started {
                    let now = Instant::now();
                    self.clips.observe(&activity, now);
                    self.meters.service(&mut activity, now);
                }
                *self.activity = activity;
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

    pub fn hot(&self, row: usize, channel: usize, now: Instant) -> bool {
        self.started && self.clips.hot(row, channel, now)
    }

    pub(crate) fn wdm_reconnecting(&self) -> bool {
        self.started
            && self.wdm
            && self
                .activity
                .wdm_recovery
                .is_some_and(|state| state.reconnecting)
    }

    pub fn lost_row(&self, row: usize, now: Instant) -> bool {
        if !self.started {
            return false;
        }
        // Meter row 0 is DRIVER OUT. Other primary rows follow the OAS/UI IDs.
        const DRIVER_OUTPUT_ROW: usize = 0;
        const DRIVER_INPUT_ROW: usize = DRIVER_IN as usize;
        const HOST_INPUT_ROW: usize = HOST_IN as usize;
        const HOST_OUTPUT_ROW: usize = HOST_OUT as usize;
        const SPEAKERS_ROW: usize = SPEAKERS_IN as usize;
        const MIX_ROW: usize = MIX_OUT as usize;
        if self.hardware_stalled(now) {
            return matches!(
                row,
                DRIVER_OUTPUT_ROW | DRIVER_INPUT_ROW | HOST_INPUT_ROW | HOST_OUTPUT_ROW
            ) || (self.wdm && matches!(row, SPEAKERS_ROW | MIX_ROW));
        }
        match row {
            // Once the port is back, use each endpoint's own status even
            // while the opposite direction is still being verified.
            SPEAKERS_ROW | MIX_ROW => {
                self.wdm
                    && self
                        .activity
                        .wdm_recovery
                        .is_some_and(|state| state.offline)
            }
            HOST_INPUT_ROW | HOST_OUTPUT_ROW if self.primary.is_some() => {
                match self.activity.daw_progress {
                    None | Some((DAW_UNCLAIMED | DAW_PAUSED, _)) => false,
                    Some((DAW_RELEASED, _)) => true,
                    _ => self.daw_stalled,
                }
            }
            // LOOPER occupies rows 8 and 9 but does not have network jobs.
            4 => self.job_failed(NETWORK_IN_JOB),
            5 => self.job_failed(NETWORK_OUT_JOB),
            10 => self.job_failed(NETWORK2_IN_JOB),
            11 => self.job_failed(NETWORK2_OUT_JOB),
            _ => false,
        }
    }

    fn job_failed(&self, job_index: usize) -> bool {
        self.jobs[job_index]
            .as_ref()
            .is_some_and(|worker| worker.status() == MEDIA_JOB_FAILED)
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
            Some((DAW_PAUSED, _)) => Some(asio_link_host::tr!(DAW_PAUSED)),
            Some((DAW_RELEASED, _)) => Some(asio_link_host::tr!(DAW_DISCONNECTED)),
            Some((DAW_ACTIVE, _)) if self.observed_blocks == 0 => {
                Some(asio_link_host::tr!(WAITING_FOR_ASIO))
            }
            Some((DAW_ACTIVE, _)) if self.daw_stalled => {
                Some(asio_link_host::tr!(DAW_NOT_RESPONDING))
            }
            Some((DAW_ACTIVE, processed)) if processed > 0 => None,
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
        // waiting() also controls the ASIO tray icon. WDM can be offline
        // while the physical driver and every DAW continue rendering.
        if self.wdm_reconnecting() {
            return format!("WDM · {}", asio_link_host::tr!(RECONNECTING));
        }
        if self.tone || self.wave.is_some() {
            return asio_link_host::tr!(TEST_TONE_ON).into();
        }
        if self.warm.iter().any(|worker| worker.failed()) {
            return asio_link_host::tr!(WASAPI_ERROR).into();
        }
        if self.warm.iter().any(|worker| worker.stopping()) {
            return asio_link_host::tr!(WASAPI_STOPPING).into();
        }
        if self.warm.iter().any(|worker| worker.starting()) {
            return asio_link_host::tr!(WASAPI_STARTING).into();
        }
        if self.rejected {
            return asio_link_host::tr!(ROUTING_ERROR_CHECK_WDM_LATENCY).into();
        }
        if self.routes_pending {
            return asio_link_host::tr!(APPLYING_ROUTES).into();
        }
        let stream = self.stream();
        if let Some((device, device_rate)) = self.activity.wdm.as_ref().and_then(|monitor| {
            monitor
                .mismatched_hz
                .iter()
                .enumerate()
                .find_map(|(device, device_rate)| device_rate.map(|rate| (device, rate)))
        }) {
            return asio_link_host::local_format!(
                FMT_RATE_MISMATCH_WDM_HZ_ASIO_HZ,
                device + 1,
                device_rate,
                stream.rate()
            );
        }
        let mut status_suffix = String::new();
        if !self.warm.is_empty() {
            status_suffix.push_str(&format!("  ·  WASAPI ×{}", self.warm.len()));
        }
        if self.recovered && self.activity.blocks > 0 {
            status_suffix.push_str(asio_link_host::tr!(RECOVERED));
        }
        let delay = stream
            .latency()
            .map(|[input_frames, output_frames]| {
                asio_link_host::local_format!(
                    FMT_IN_OUT_MS,
                    input_frames as f64 * 1000. / stream.rate(),
                    output_frames as f64 * 1000. / stream.rate()
                )
            })
            .unwrap_or_default();
        asio_link_host::local_format!(
            FMT_HZ_SAMPLES,
            stream.rate(),
            stream.frames(),
            delay,
            warm = status_suffix
        )
    }
}

#[test]
#[ignore = "isolated mock ASIO and injected update failure"]
fn wdm_delay_retry_uses_the_current_profile() {
    let mut profile = Profile::empty();
    let mut live = Live::simulated(profile.clone());
    profile.set_wdm_delay(2, 0, 7.).unwrap();
    live.update_result(Err(Error::Busy));
    assert!(live.routes_pending && !live.rejected);
    assert!(live.tick(&profile));
    assert!(!live.routes_pending && !live.rejected);
    live.update_result(Err(Error::Busy));
    let mut replacement = Profile::empty();
    replacement.set_wdm_delay(3, 15, 11.).unwrap();
    live.switch_profile(&replacement).unwrap();
    assert!(!live.routes_pending && !live.rejected);
    assert!(live.tick(&replacement));
    assert!(!live.routes_pending && !live.rejected);
}

pub(super) const TIMER: usize = 71;
const SERVICE_INTERVAL_MS: u32 = 80;
// Only call when discarding or replacing the owner. Temporary moves for
// control-panel calls must not count as ending a session.
pub(crate) fn detach(mixer: &mut App) -> Option<Live> {
    let live = mixer.live.take()?;
    if let Some(summary) = devices::WdmSummary::failure(&live) {
        mixer.last_wdm_failure = Some(summary);
    }
    Some(live)
}

pub unsafe fn stop(window: HWND) {
    meters::stop(window);
    tray::set_running(window, false);
    let _ = KillTimer(Some(window), TIMER);
    // A driver can pump window messages during stop/release. Do not hold STATE.
    let live = app(|mixer| {
        mixer.switching = true;
        mixer.preview = None;
        detach(mixer)
    });
    let mut issue = None;
    if let Some(mut live) = live {
        let provisional = !live.started && live.policy.is_some() && !live.warm.is_empty();
        if provisional && app(|mixer| mixer.daw.is_some()) {
            // Manual Init before the DAW attaches is special: RESUME_DAW
            // arrives only once. Signal all workers now, then let Live drop
            // them before the ASIO owner and the uncommitted Windows policy.
            for worker in &live.warm {
                worker.request_stop();
            }
        } else {
            let rollback = if provisional {
                live.policy.take()
            } else {
                None
            };
            devices::stop_outputs(window, std::mem::take(&mut live.warm), rollback);
        }
        issue = devices::stop_record(window, &mut live).err();
        for job_index in NETWORK_IN_JOB..JOB_COUNT {
            if live.jobs[job_index].is_some() {
                if let Err(message) = crate::devices::finish(&mut live, job_index) {
                    issue = Some(message)
                }
            }
        }
        drop(live)
    }
    app(|mixer| {
        mixer.switching = false;
        mixer.sync_tabs();
        mixer.measure()
    });
    if let Some(message) = issue {
        alert(window, &message)
    }
}

// A primary client can negotiate before createBuffers or after dispose.
// Do not stop a recording, another client, a test tone or network job.
