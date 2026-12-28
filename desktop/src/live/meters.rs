use super::*;
use asio_link_host::{wasapi, Meter};

pub(super) const TIMER: usize = 79;
const ACTIVE_INTERVAL_MS: u32 = 15;
const IDLE_INTERVAL_MS: u32 = 30;
const SAME_BLOCK_GRACE: Duration = Duration::from_millis(100);
const LEVEL_RELEASE: Duration = Duration::from_millis(250);
const IDLE_AFTER: Duration = Duration::from_millis(500);
const PEAK_FALL: Duration = Duration::from_millis(900);
const WINDOWS_WARNING_HOLD: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Default)]
struct PeakMarker {
    // Keep the measured amplitude for the hint, even after the line has fallen.
    value: f32,
    line: f32,
    age: Duration,
}

impl PeakMarker {
    fn advance(&mut self, level: &mut f32, raw: f32, elapsed: Duration, fall: f32) -> bool {
        let previous_line = self.line;
        self.update(raw, elapsed);
        let next = raw.clamp(0., 1.).max(*level - fall);
        let changed = next != *level || self.line != previous_line;
        *level = next;
        changed
    }

    fn update(&mut self, raw: f32, elapsed: Duration) {
        self.age = self.age.saturating_add(elapsed);
        if self.age > PEAK_HOLD {
            // Smoothstep uses elapsed time so a delayed frame never extends the fall.
            let progress = ((self.age - PEAK_HOLD).as_secs_f32() / PEAK_FALL.as_secs_f32()).min(1.);
            self.line = self.value.min(1.) * (1. - progress * progress * (3. - 2. * progress));
        }
        if raw > 0. && (raw >= self.value || (self.age > PEAK_HOLD && raw >= self.line)) {
            self.value = raw;
            self.line = raw.min(1.);
            self.age = Duration::ZERO;
        }
    }
}

struct PeakRow([PeakMarker; METER_CHANNELS]);
impl Default for PeakRow {
    fn default() -> Self {
        Self([PeakMarker::default(); METER_CHANNELS])
    }
}

#[derive(Clone, Copy, Default)]
struct WindowsLane {
    level: f32,
    marker: PeakMarker,
    clip: Option<Instant>,
}

#[derive(Default)]
struct MeterClock {
    block: Option<(u64, Instant)>,
    last: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Display {
    pub(super) service_changes: [u64; METER_ROWS],
    pub(super) previous: Option<refresh::Frame>,
    levels: [Meter; METER_ROWS],
    markers: [PeakRow; METER_ROWS],
    // Fast reads drain the host. Return their maxima to the next service poll.
    pending: [Meter; METER_ROWS],
    clock: MeterClock,
    // The service timer also drains the main rows. Windows peaks are read
    // only by the fast timer, so measure elapsed time independently.
    windows_clock: MeterClock,
    windows_sessions: wasapi::SessionIds,
    windows_warnings: [[Option<Instant>; wasapi::SLOTS]; 2],
    windows: [[WindowsLane; 2 * wasapi::SLOTS]; 2],
    active: Option<Instant>,
    interval: u32,
}

impl MeterClock {
    fn step(&mut self, blocks: u64, now: Instant) -> (Duration, f32) {
        // A second read of the same block is not silence. Still decay if audio stalls.
        let hold = match self.block {
            Some((last_block, first_seen)) if last_block == blocks => {
                now.saturating_duration_since(first_seen) < SAME_BLOCK_GRACE
            }
            _ => {
                self.block = Some((blocks, now));
                false
            }
        };
        let elapsed = self.last.replace(now).map_or(LEVEL_RELEASE, |last_tick| {
            now.saturating_duration_since(last_tick)
        });
        let fall = if hold {
            0.
        } else {
            elapsed.as_secs_f32() / LEVEL_RELEASE.as_secs_f32()
        };
        (elapsed, fall)
    }
}

// Even a mono endpoint reserves two lanes so reconnecting it cannot move
// any later endpoint's meters or leave a stale right-channel peak behind.
fn windows_lanes(slot: usize) -> std::ops::Range<usize> {
    let first = 2 * slot;
    first..first + 2
}

impl Display {
    // A cable edit can reuse live workers. Conversely, a worker can reopen
    // between UI ticks without an observable change in format or online state.
    pub(super) fn retain_windows(
        &mut self,
        status: &mut wasapi::Status,
        sessions: wasapi::SessionIds,
    ) -> bool {
        if self.windows_sessions == sessions {
            return false;
        }
        for (row, ports) in [&mut status.inputs, &mut status.outputs]
            .into_iter()
            .enumerate()
        {
            for (slot, port) in ports.iter_mut().enumerate() {
                if self.windows_sessions[row][slot] != sessions[row][slot] {
                    *port = wasapi::PortStatus::default();
                    self.windows_warnings[row][slot] = None;
                    self.windows[row][windows_lanes(slot)].fill(WindowsLane::default());
                }
            }
        }
        self.windows_sessions = sessions;
        true
    }

    fn update_windows(
        &mut self,
        previous: &wasapi::Status,
        next: &wasapi::Status,
        blocks: u64,
        now: Instant,
    ) -> bool {
        let (elapsed, fall) = self.windows_clock.step(blocks, now);
        let mut dirty = previous != next;
        for (row, previous_ports, current_ports) in [
            (0, &previous.inputs, &next.inputs),
            (1, &previous.outputs, &next.outputs),
        ] {
            for (slot, (before, port)) in previous_ports.iter().zip(current_ports).enumerate() {
                let pair = &mut self.windows[row][windows_lanes(slot)];
                let warning = &mut self.windows_warnings[row][slot];
                if before.online != port.online
                    || before.rate != port.rate
                    || before.channels != port.channels
                {
                    pair.fill(WindowsLane::default());
                    *warning = None;
                } else if port.online && port.drops > before.drops && elapsed < WINDOWS_WARNING_HOLD
                {
                    // Totals survive a reopen. Warn only about new events seen
                    // during continuous polling, never history from the tray.
                    *warning = Some(now);
                } else if warning
                    .is_some_and(|at| now.saturating_duration_since(at) >= WINDOWS_WARNING_HOLD)
                {
                    *warning = None;
                    dirty = true;
                }
                if !port.online {
                    continue;
                }
                for (lane, raw) in pair.iter_mut().zip(port.peaks).take(port.channels) {
                    if raw > 0. {
                        self.active = Some(now);
                    } else if lane.level == 0. && lane.marker.line == 0. && lane.clip.is_none() {
                        continue;
                    }
                    if raw > 1. {
                        lane.clip = Some(now);
                    } else if lane
                        .clip
                        .is_some_and(|at| now.saturating_duration_since(at) >= PEAK_HOLD)
                    {
                        lane.clip = None;
                        dirty = true;
                    }
                    dirty |= lane.marker.advance(&mut lane.level, raw, elapsed, fall);
                }
            }
        }
        dirty
    }

    fn update<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a Meter>,
        blocks: u64,
        now: Instant,
        fast: bool,
    ) -> [u64; METER_ROWS] {
        let (elapsed, fall) = self.clock.step(blocks, now);
        let mut dirty = [0; METER_ROWS];
        for (row, meter) in rows.enumerate() {
            for (channel, &raw) in meter.0.iter().enumerate() {
                let shown = &mut self.levels[row].0[channel];
                let marker = &mut self.markers[row].0[channel];
                if raw > 0. {
                    self.active = Some(now);
                    if fast {
                        let peak = &mut self.pending[row].0[channel];
                        *peak = peak.max(raw);
                    }
                } else if *shown == 0. && marker.line == 0. {
                    continue;
                }
                if marker.advance(shown, raw, elapsed, fall) || raw > 1. {
                    dirty[row] |= 1 << channel;
                }
            }
        }
        dirty
    }

    pub(super) fn service(&mut self, activity: &mut Activity, now: Instant) {
        self.service_changes = self.update(
            activity.peaks.iter().chain(&activity.aux_peaks),
            activity.blocks,
            now,
            false,
        );
        for (row, meter) in activity
            .peaks
            .iter_mut()
            .chain(&mut activity.aux_peaks)
            .enumerate()
        {
            for (channel, peak) in meter.0.iter_mut().enumerate() {
                let pending = std::mem::take(&mut self.pending[row].0[channel]);
                if pending > 0. {
                    *peak = peak.max(pending);
                    if row < PRIMARY_METER_ROWS {
                        activity.rows[row] |= 1 << channel;
                    }
                }
            }
        }
    }

    fn interval(&self, now: Instant) -> u32 {
        if self
            .active
            .is_some_and(|last_signal| now.saturating_duration_since(last_signal) >= IDLE_AFTER)
        {
            IDLE_INTERVAL_MS
        } else {
            ACTIVE_INTERVAL_MS
        }
    }
}

impl Live {
    pub(crate) fn windows_warning(&self, group: u32, slot: usize) -> bool {
        self.meters.windows_warnings[usize::from(group == WINDOWS_OUT)][slot].is_some()
    }

    pub(crate) fn windows_meter(
        &self,
        Pin(group, channel): Pin,
        raw: f32,
        now: Instant,
    ) -> WindowsMeter {
        let lane = &self.meters.windows[usize::from(group == WINDOWS_OUT)][usize::from(channel)];
        WindowsMeter {
            level: lane.level.max(raw.min(1.)),
            line: lane.marker.line.max(raw.min(1.)),
            peak: lane.marker.value.max(raw),
            hot: raw > 1.
                || lane
                    .clip
                    .is_some_and(|at| now.saturating_duration_since(at) < PEAK_HOLD),
            lost: false,
        }
    }

    pub(crate) fn level(&self, row: usize, channel: usize) -> f32 {
        self.meters.levels[row].0[channel]
    }

    pub(crate) fn peak_line(&self, row: usize, channel: usize) -> f32 {
        self.meters.markers[row].0[channel].line
    }

    pub(crate) fn last_peak(&self, row: usize, channel: usize) -> f32 {
        self.meters.markers[row].0[channel].value
    }

    fn sample_meters(&mut self, now: Instant) -> [u64; METER_ROWS] {
        let (blocks, main, aux) = self.stream().take_meter_peaks();
        if self.windows_active {
            let (sessions, status) = self.stream().take_windows_readings();
            self.windows_dirty |= self
                .meters
                .retain_windows(&mut self.windows_status, sessions);
            self.windows_dirty |=
                self.meters
                    .update_windows(&self.windows_status, &status, blocks, now);
            self.windows_status = status;
        }
        let rows = main.iter().chain(&aux);
        self.clips.observe_rows(rows.clone(), now);
        self.meters.update(rows, blocks, now, true)
    }
}

pub(super) unsafe fn stop(window: HWND) {
    let _ = KillTimer(Some(window), TIMER);
}

// WM_SIZE can arrive while a dialog or a driver call has borrowed the model.
pub(crate) unsafe fn sync_timer(window: HWND) -> bool {
    let visible = IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool();
    STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        if state.as_ref().is_some_and(|mixer| mixer.switching) {
            return;
        }
        let Some(live) = state.as_mut().and_then(|mixer| mixer.live.as_mut()) else {
            stop(window);
            return;
        };
        let display = &mut live.meters;
        let now = Instant::now();
        if !visible {
            display.previous = None;
        }
        if !visible || !live.started {
            if display.interval != 0 {
                stop(window);
                display.interval = 0;
            }
            return;
        }
        display.active.get_or_insert(now);
        let interval = display.interval(now);
        if interval != display.interval && SetTimer(Some(window), TIMER, interval, None) != 0 {
            display.interval = interval;
        }
    });
    visible
}

pub(super) unsafe fn frame(window: HWND) {
    if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
        sync_timer(window);
        return;
    }
    let changes = app(|mixer| {
        mixer
            .live
            .as_mut()
            .filter(|live| live.started)
            .map(|live| live.sample_meters(Instant::now()))
    });
    sync_timer(window);
    if let Some(changes) = changes {
        surface::refresh_meters(window, changes);
    }
}

#[test]
fn windows_warnings_follow_new_events_per_session_and_expire_even_in_silence() {
    let mut display = Display::default();
    let now = Instant::now();
    let tick = Duration::from_millis(30);
    let mut sessions = wasapi::SessionIds::default();
    sessions[0][3] = 1;
    sessions[1][3] = 2;
    let mut initial = wasapi::Status::default();
    display.retain_windows(&mut initial, sessions);
    initial.inputs[3].online = true;
    initial.outputs[3].online = true;
    display.update_windows(&Default::default(), &initial, 0, now);

    let mut gaps = initial;
    gaps.inputs[3].drops = 1;
    gaps.outputs[3].drops = 2;
    assert!(display.update_windows(&initial, &gaps, 1, now + tick));
    assert_eq!(display.windows_warnings[0][3], Some(now + tick));
    assert_eq!(display.windows_warnings[1][3], Some(now + tick));
    assert_eq!(display.windows_warnings[0][0], None);

    // Both totals survive the reopen, but only the output changes session.
    let mut previous = gaps;
    sessions[1][3] = 3;
    display.retain_windows(&mut previous, sessions);
    display.update_windows(&previous, &gaps, 2, now + 2 * tick);
    assert_eq!(display.windows_warnings[1][3], None);
    assert_eq!(display.windows_warnings[0][3], Some(now + tick));

    let mut more = gaps;
    more.inputs[3].drops += 1;
    display.update_windows(&gaps, &more, 3, now + 3 * tick);
    let end = now + 3 * tick + WINDOWS_WARNING_HOLD;
    assert!(!display.update_windows(&more, &more, 4, end - tick));
    assert!(display.update_windows(&more, &more, 5, end));
    assert_eq!(display.windows_warnings[0][3], None);
    assert!(!display.update_windows(&more, &more, 6, end + tick));

    // Polling paused while minimized. The first reading is a new baseline.
    let mut resumed = more;
    resumed.inputs[3].drops += 1;
    display.update_windows(&more, &resumed, 7, end + Duration::from_secs(30));
    assert_eq!(display.windows_warnings[0][3], None);
}

#[test]
fn route_edit_preserves_live_windows_meters_and_reopen_clears_only_its_pair() {
    let mut display = Display::default();
    let now = Instant::now();
    let mut sessions = wasapi::SessionIds::default();
    sessions[0][3] = 12;
    sessions[1][3] = 18;
    let mut previous = wasapi::Status::default();
    assert!(display.retain_windows(&mut previous, sessions));
    let mut pulse = wasapi::Status::default();
    pulse.inputs[3] = wasapi::PortStatus {
        online: true,
        rate: 48000,
        channels: 2,
        peaks: [1.25, 0.5],
        ..Default::default()
    };
    pulse.outputs[3] = pulse.inputs[3];
    display.update_windows(&previous, &pulse, 1, now);
    previous = pulse;

    // A profile change kept both devices. A paint may precede the next tick.
    assert!(!display.retain_windows(&mut previous, sessions));
    assert_eq!(previous, pulse);
    let mut quiet = pulse;
    quiet.inputs[3].peaks = [0.; 2];
    quiet.outputs[3].peaks = [0.; 2];
    display.update_windows(&previous, &quiet, 2, now + Duration::from_millis(10));
    assert_eq!(display.windows[0][6].marker.value, 1.25);
    assert_eq!(display.windows[0][6].clip, Some(now));
    assert!(display.windows[0][7].level > 0.);

    // Only the playback endpoint reopened, at exactly the old format.
    previous = quiet;
    sessions[1][3] = 19;
    assert!(display.retain_windows(&mut previous, sessions));
    assert!(previous.inputs[3].online);
    assert!(!previous.outputs[3].online);
    display.update_windows(&previous, &quiet, 3, now + Duration::from_millis(20));
    assert_eq!(display.windows[0][6].clip, Some(now));
    for lane in &display.windows[1][6..8] {
        assert_eq!(lane.marker.value, 0.);
        assert_eq!(lane.level, 0.);
        assert_eq!(lane.clip, None);
    }

    assert!(display.retain_windows(&mut quiet, Default::default()));
    assert_eq!(quiet, wasapi::Status::default());
    assert_eq!(display.windows[0][6].clip, None);
}

#[test]
fn windows_levels_hold_clip_and_retain_the_last_peak_until_disconnect() {
    let mut display = Display::default();
    let now = Instant::now();
    let mut pulse = wasapi::Status::default();
    pulse.inputs[3] = wasapi::PortStatus {
        online: true,
        channels: 2,
        peaks: [1.25, 0.5],
        ..Default::default()
    };
    pulse.outputs[3] = wasapi::PortStatus {
        online: true,
        channels: 1,
        peaks: [0.75, 0.],
        ..Default::default()
    };
    assert!(display.update_windows(&Default::default(), &pulse, 1, now));
    assert_eq!(display.windows[0][6].clip, Some(now));
    assert_eq!(display.windows[0][7].clip, None);
    assert_eq!(display.windows[1][6].marker.line, 0.75);
    assert_eq!(display.windows[1][7].marker.line, 0.);
    let mut quiet = pulse;
    quiet.inputs[3].peaks = [0.; 2];
    quiet.outputs[3].peaks = [0.; 2];
    display.service(&mut Activity::default(), now + LEVEL_RELEASE / 4);
    assert!(display.update_windows(&pulse, &quiet, 2, now + LEVEL_RELEASE / 2));
    assert_eq!(display.windows[0][6].level, 0.5);
    assert!(display.update_windows(&quiet, &quiet, 3, now + LEVEL_RELEASE));
    assert_eq!(display.windows[0][6].level, 0.);
    assert_eq!(display.windows[0][6].clip, Some(now));
    let end = now + PEAK_HOLD;
    assert!(display.update_windows(&quiet, &quiet, 4, end));
    assert_eq!(display.windows[0][6].clip, None);
    assert!(display.update_windows(&quiet, &quiet, 5, end + PEAK_FALL / 2));
    assert_eq!(display.windows[0][6].marker.line, 0.5);
    assert!(display.update_windows(&quiet, &quiet, 6, end + PEAK_FALL));
    assert_eq!(display.windows[0][6].marker.line, 0.);
    assert_eq!(display.windows[0][6].marker.value, 1.25);
    let mut unplugged = quiet;
    unplugged.inputs[3].online = false;
    assert!(display.update_windows(&quiet, &unplugged, 7, end + PEAK_FALL));
    assert_eq!(display.windows[0][6].marker.value, 0.);
    assert_eq!(display.windows[1][6].marker.value, 0.75);
}

#[test]
fn marker_holds_then_falls_without_losing_the_readout() {
    let mut display = Display::default();
    let now = Instant::now();
    let mut input = [Meter::default(); METER_ROWS];
    input[7].0[63] = 1.5;
    input[11].0[63] = 0.5;
    display.update(input.iter(), 1, now, true);
    let mut report = Activity::default();
    display.service(&mut report, now + LEVEL_RELEASE);
    assert_eq!(report.peaks[7].0[63], 1.5);
    assert_eq!(display.levels[7].0[63], 0.);
    assert_eq!(display.markers[7].0[63].line, 1.);
    assert_eq!(display.markers[11].0[63].line, 0.5);
    assert_eq!(display.markers[7].0[62].line, 0.);
    let end = now + PEAK_HOLD;
    let silence = [Meter::default(); METER_ROWS];
    assert_eq!(
        display.update(silence.iter(), 2, end, true),
        [0; METER_ROWS]
    );
    // Smoothstep evaluated at each quarter of the fall interval.
    for (quarter, expected) in [(1, 0.84375), (2, 0.5), (3, 0.15625), (4, 0.)] {
        let dirty = display.update(
            silence.iter(),
            3 + u64::from(quarter),
            end + PEAK_FALL * quarter / 4,
            true,
        );
        assert_eq!(dirty[7], 1 << 63);
        assert_eq!(dirty[11], 1 << 63);
        assert!((display.markers[7].0[63].line - expected).abs() < 1e-6);
        assert!((display.markers[11].0[63].line - expected * 0.5).abs() < 1e-6);
    }
    assert_eq!(display.markers[7].0[63].value, 1.5);
    assert_eq!(
        display.update(silence.iter(), 8, end + PEAK_FALL * 2, true),
        [0; METER_ROWS]
    );
}

#[test]
fn marker_tracks_new_peaks_and_catches_up_after_a_timer_gap() {
    let mut marker = PeakMarker::default();
    marker.update(0.75, Duration::ZERO);
    marker.update(0.5, PEAK_HOLD / 2);
    assert_eq!(marker.value, 0.75);
    marker.update(1.25, PEAK_HOLD / 2);
    marker.update(1.1, PEAK_HOLD);
    assert_eq!(marker.value, 1.25);
    marker.update(0.625, PEAK_FALL / 2);
    assert_eq!((marker.value, marker.line), (0.625, 0.625));
    marker.update(0., Duration::from_secs(5));
    assert_eq!((marker.value, marker.line), (0.625, 0.));
    marker.update(0.25, Duration::ZERO);
    assert_eq!((marker.value, marker.line), (0.25, 0.25));
}

#[test]
fn fast_peaks_decay_but_service_keeps_the_original_transient() {
    let mut display = Display::default();
    let now = Instant::now();
    let mut input = [Meter::default(); METER_ROWS];
    input[7].0[63] = 1.25;
    input[11].0[2] = 0.75;
    let dirty = display.update(input.iter(), 1, now, true);
    assert_eq!(dirty[7], 1 << 63);
    assert_eq!(dirty[11], 4);
    assert_eq!(display.levels[7].0[63], 1.);
    let mut report = Activity::default();
    display.service(&mut report, now + LEVEL_RELEASE / 2);
    assert_eq!(report.rows[7], 1 << 63);
    assert_eq!(report.peaks[7].0[63], 1.25);
    assert_eq!(report.aux_peaks[3].0[2], 0.75);
    assert_eq!(display.levels[7].0[63], 0.5);
    let mut next = Activity::default();
    display.service(&mut next, now + LEVEL_RELEASE);
    assert_eq!(next.rows[7], 0);
    assert_eq!(display.levels[7].0[63], 0.);
    assert_eq!(display.interval(now + IDLE_AFTER), IDLE_INTERVAL_MS);
    display.update(input.iter(), 2, now + IDLE_AFTER, true);
    assert_eq!(display.interval(now + IDLE_AFTER), ACTIVE_INTERVAL_MS);
}

#[test]
fn repeated_poll_holds_until_next_block_or_stall() {
    let mut display = Display::default();
    let now = Instant::now();
    let mut input = [Meter::default()];
    input[0].0[0] = 1.;
    display.update(input.iter(), 9, now, true);
    input[0].0[0] = 0.;
    let dirty = display.update(input.iter(), 9, now + Duration::from_millis(30), true);
    assert_eq!(dirty, [0; METER_ROWS]);
    assert_eq!(display.levels[0].0[0], 1.);
    display.update(input.iter(), 10, now + Duration::from_millis(45), true);
    assert!(display.levels[0].0[0] < 1.);
    display.update(input.iter(), 10, now + LEVEL_RELEASE * 2, true);
    assert_eq!(display.levels[0].0[0], 0.);
}

#[cfg(test)]
pub(crate) fn check_fast_read(live: &mut Live) {
    let changes = live.sample_meters(Instant::now());
    assert_eq!(changes[2], 1);
    assert_eq!(live.level(2, 0), 1.);
    assert_eq!(live.level(7, 31), 1.);
    assert_eq!(live.activity.blocks, 0);
}

#[test]
#[ignore = "isolated window timer and simulated ASIO"]
fn measure_meter_frames() {
    use windows::Win32::System::Threading::{GetGuiResources, GR_GDIOBJECTS};
    unsafe {
        let mut mixer = App::example();
        mixer.probe = None;
        mixer.channels = 64;
        mixer.live = Some(Live::simulated(mixer.profile.clone()));
        STATE.with(|state| *state.borrow_mut() = Some(mixer));
        let window = create_window().unwrap();
        assert!(!IsWindowVisible(window).as_bool());
        let _ = InvalidateRect(Some(window), None, false);
        paint(window);
        let (dc, _, _) = surface::cached().unwrap();
        let (layout, width, height) = layout(window);
        let (left, _, _, bottom) = app(|mixer| layout.cell(Pin(SPEAKERS_IN, 0), mixer));
        let pixel = || {
            GetPixel(
                dc,
                (left + 4) * width / layout.w,
                (bottom - 5) * height / layout.h,
            )
        };
        let before = pixel();
        let count = || {
            GetGuiResources(
                windows::Win32::System::Threading::GetCurrentProcess(),
                GR_GDIOBJECTS,
            )
        };
        let mut handles = count();
        assert_ne!(SetTimer(Some(window), TIMER, ACTIVE_INTERVAL_MS, None), 0);
        let start = Instant::now();
        let mut last_service = start;
        let mut frames = 0;
        let mut services = 0;
        let mut times = Vec::new();
        while start.elapsed() < Duration::from_secs(3) {
            let mut message = MSG::default();
            assert!(GetMessageW(&mut message, Some(window), WM_TIMER, WM_TIMER).0 > 0);
            if message.wParam.0 != TIMER {
                continue;
            }
            let now = Instant::now();
            let dirty = app(|mixer| {
                let live = mixer.live.as_mut().unwrap();
                live.pulse(32 + frames % 8);
                live.sample_meters(now)
            });
            surface::refresh_meters(window, dirty);
            let _ = GdiFlush();
            if frames == 0 {
                assert_ne!(pixel(), before, "first pulse was not drawn");
            }
            times.push(now.elapsed().as_micros());
            frames += 1;
            if frames == 20 {
                handles = count();
            }
            if frames % 20 == 0 {
                println!("frame {frames} GDI {}", count());
            }
            if last_service.elapsed() >= Duration::from_millis(80) {
                last_service = now;
                app(|mixer| assert!(mixer.live.as_mut().unwrap().tick(&mixer.profile)));
                let _ = InvalidateRect(Some(window), None, false);
                paint(window);
                services += 1;
            }
        }
        stop(window);
        times.sort_unstable();
        println!(
            "METERS {:.1} polls/s, {services} service polls, partial frame median {} us, p95 {} us",
            frames as f64 / start.elapsed().as_secs_f64(),
            times[frames / 2],
            times[frames * 95 / 100]
        );
        assert_eq!(count(), handles);
        app(|mixer| mixer.live = None);
        DestroyWindow(window).unwrap();
    }
}
