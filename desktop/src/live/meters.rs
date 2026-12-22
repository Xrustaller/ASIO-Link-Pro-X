use super::*;
use asio_link_host::Meter;

pub(super) const TIMER: usize = 79;
const FAST: u32 = 15;
const IDLE: u32 = 30;
const RELEASE: Duration = Duration::from_millis(250);
const IDLE_AFTER: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct Display {
    pub(super) service_changes: [u64; 12],
    pub(super) previous: Option<refresh::Frame>,
    levels: [Meter; 12],
    // Fast reads drain the host. Return their maxima to the next service poll.
    pending: [Meter; 12],
    block: Option<(u64, Instant)>,
    last: Option<Instant>,
    active: Option<Instant>,
    interval: u32,
}

impl Display {
    fn update<'a>(
        &mut self,
        rows: impl Iterator<Item = &'a Meter>,
        blocks: u64,
        now: Instant,
        fast: bool,
    ) -> [u64; 12] {
        // A second read of the same block is not silence. Still decay if audio stalls.
        let hold = match self.block {
            Some((id, at)) if id == blocks => {
                now.saturating_duration_since(at) < Duration::from_millis(100)
            }
            _ => {
                self.block = Some((blocks, now));
                false
            }
        };
        let elapsed = self
            .last
            .replace(now)
            .map_or(RELEASE, |t| now.saturating_duration_since(t));
        let fall = if hold {
            0.
        } else {
            elapsed.as_secs_f32() / RELEASE.as_secs_f32()
        };
        let mut dirty = [0; 12];
        for (r, meter) in rows.enumerate() {
            for (ch, &raw) in meter.0.iter().enumerate() {
                let shown = &mut self.levels[r].0[ch];
                if raw > 0. {
                    self.active = Some(now);
                    if fast {
                        let peak = &mut self.pending[r].0[ch];
                        *peak = peak.max(raw);
                    }
                } else if *shown == 0. {
                    continue;
                }
                let next = raw.clamp(0., 1.).max(*shown - fall);
                if next != *shown || raw > 1. {
                    dirty[r] |= 1 << ch;
                    *shown = next;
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
        for (r, meter) in activity
            .peaks
            .iter_mut()
            .chain(&mut activity.aux_peaks)
            .enumerate()
        {
            for (ch, peak) in meter.0.iter_mut().enumerate() {
                let pending = std::mem::take(&mut self.pending[r].0[ch]);
                if pending > 0. {
                    *peak = peak.max(pending);
                    if r < 8 {
                        activity.rows[r] |= 1 << ch;
                    }
                }
            }
        }
    }

    fn interval(&self, now: Instant) -> u32 {
        if self
            .active
            .is_some_and(|t| now.saturating_duration_since(t) >= IDLE_AFTER)
        {
            IDLE
        } else {
            FAST
        }
    }
}

impl Live {
    pub(crate) fn level(&self, row: usize, channel: usize) -> f32 {
        self.meters.levels[row].0[channel]
    }

    fn sample_meters(&mut self, now: Instant) -> [u64; 12] {
        let (blocks, main, aux) = self.stream().take_meter_peaks();
        let rows = main.iter().chain(&aux);
        self.clips.observe_rows(rows.clone(), now);
        self.meters.update(rows, blocks, now, true)
    }
}

pub(super) unsafe fn stop(win: HWND) {
    let _ = KillTimer(Some(win), TIMER);
}

// WM_SIZE can arrive while a dialog or a driver call has borrowed the model.
pub(crate) unsafe fn sync_timer(win: HWND) -> bool {
    let visible = IsWindowVisible(win).as_bool() && !IsIconic(win).as_bool();
    STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return;
        };
        if state.as_ref().is_some_and(|a| a.switching) {
            return;
        }
        let Some(live) = state.as_mut().and_then(|a| a.live.as_mut()) else {
            stop(win);
            return;
        };
        let display = &mut live.meters;
        let now = Instant::now();
        if !visible {
            display.previous = None;
        }
        if !visible || !live.started {
            if display.interval != 0 {
                stop(win);
                display.interval = 0;
            }
            return;
        }
        display.active.get_or_insert(now);
        let interval = display.interval(now);
        if interval != display.interval && SetTimer(Some(win), TIMER, interval, None) != 0 {
            display.interval = interval;
        }
    });
    visible
}

pub(super) unsafe fn frame(win: HWND) {
    if !IsWindowVisible(win).as_bool() || IsIconic(win).as_bool() {
        sync_timer(win);
        return;
    }
    let changes = app(|a| {
        a.live
            .as_mut()
            .filter(|l| l.started)
            .map(|l| l.sample_meters(Instant::now()))
    });
    sync_timer(win);
    if let Some(changes) = changes {
        surface::refresh_meters(win, changes);
    }
}

#[test]
fn fast_peaks_decay_but_service_keeps_the_original_transient() {
    let mut display = Display::default();
    let now = Instant::now();
    let mut input = [Meter::default(); 12];
    input[7].0[63] = 1.25;
    input[11].0[2] = 0.75;
    let dirty = display.update(input.iter(), 1, now, true);
    assert_eq!(dirty[7], 1 << 63);
    assert_eq!(dirty[11], 4);
    assert_eq!(display.levels[7].0[63], 1.);
    let mut report = Activity::default();
    display.service(&mut report, now + RELEASE / 2);
    assert_eq!(report.rows[7], 1 << 63);
    assert_eq!(report.peaks[7].0[63], 1.25);
    assert_eq!(report.aux_peaks[3].0[2], 0.75);
    assert_eq!(display.levels[7].0[63], 0.5);
    let mut next = Activity::default();
    display.service(&mut next, now + RELEASE);
    assert_eq!(next.rows[7], 0);
    assert_eq!(display.levels[7].0[63], 0.);
    assert_eq!(display.interval(now + IDLE_AFTER), IDLE);
    display.update(input.iter(), 2, now + IDLE_AFTER, true);
    assert_eq!(display.interval(now + IDLE_AFTER), FAST);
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
    assert_eq!(dirty, [0; 12]);
    assert_eq!(display.levels[0].0[0], 1.);
    display.update(input.iter(), 10, now + Duration::from_millis(45), true);
    assert!(display.levels[0].0[0] < 1.);
    display.update(input.iter(), 10, now + RELEASE * 2, true);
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
        let mut a = App::example();
        a.probe = None;
        a.channels = 64;
        a.live = Some(Live::simulated(a.profile.clone()));
        STATE.with(|s| *s.borrow_mut() = Some(a));
        let win = create_window().unwrap();
        assert!(!IsWindowVisible(win).as_bool());
        let _ = InvalidateRect(Some(win), None, false);
        paint(win);
        let (dc, _, _) = surface::cached().unwrap();
        let (layout, w, h) = layout(win);
        let (left, _, _, bottom) = app(|a| layout.cell(Pin(2, 0), a));
        let pixel = || GetPixel(dc, (left + 4) * w / layout.w, (bottom - 5) * h / layout.h);
        let before = pixel();
        let count = || {
            GetGuiResources(
                windows::Win32::System::Threading::GetCurrentProcess(),
                GR_GDIOBJECTS,
            )
        };
        let mut handles = count();
        assert_ne!(SetTimer(Some(win), TIMER, FAST, None), 0);
        let start = Instant::now();
        let mut last_service = start;
        let mut frames = 0;
        let mut services = 0;
        let mut times = Vec::new();
        while start.elapsed() < Duration::from_secs(3) {
            let mut msg = MSG::default();
            assert!(GetMessageW(&mut msg, Some(win), WM_TIMER, WM_TIMER).0 > 0);
            if msg.wParam.0 != TIMER {
                continue;
            }
            let now = Instant::now();
            let dirty = app(|a| {
                let l = a.live.as_mut().unwrap();
                l.pulse(32 + frames % 8);
                l.sample_meters(now)
            });
            surface::refresh_meters(win, dirty);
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
                app(|a| assert!(a.live.as_mut().unwrap().tick(&a.profile)));
                let _ = InvalidateRect(Some(win), None, false);
                paint(win);
                services += 1;
            }
        }
        stop(win);
        times.sort_unstable();
        println!(
            "METERS {:.1} polls/s, {services} service polls, partial frame median {} us, p95 {} us",
            frames as f64 / start.elapsed().as_secs_f64(),
            times[frames / 2],
            times[frames * 95 / 100]
        );
        assert_eq!(count(), handles);
        app(|a| a.live = None);
        DestroyWindow(win).unwrap();
    }
}
