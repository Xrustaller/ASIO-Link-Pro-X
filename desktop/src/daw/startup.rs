//! Retry only a restored DAW session, before reporting failure to IASIO::init.
use super::*;

// Leave headroom in the driver's three-second initialisation window for
// process startup, the final device call and publishing the DAW invitation.
const BUDGET: Duration = Duration::from_secs(2);
const RETRY_MS: [u64; 4] = [150, 400, 900, 1600];

pub(super) struct Pending {
    id: GUID,
    schedule: Schedule,
    stage: Stage,
}

enum Stage {
    Registration,
    Open { name: String, error: String },
}

struct Schedule {
    since: Instant,
    retries: usize,
}

impl Schedule {
    fn can_retry(&self) -> bool {
        self.retries < RETRY_MS.len() && self.since.elapsed() < BUDGET
    }
}

pub(super) fn missing_driver(a: &App) -> Option<GUID> {
    let id = saved_driver(a)?;
    if a.drivers.iter().any(|entry| entry.id == id) {
        return None;
    }
    let data = fs::read(a.daw.as_ref()?.snapshot(id)).ok()?;
    saved_snapshot(&data, id)?;
    Some(id)
}

pub(super) unsafe fn start(win: HWND, auto: bool, since: Instant) -> windows::core::Result<()> {
    let schedule = Schedule { since, retries: 0 };
    if !auto && app(|a| a.driver.is_none()) {
        // Only a valid, previously saved session warrants waiting. Keep the
        // mixer hidden until discovery finishes or IASIO::init opens a picker.
        if let Some(id) = app(|a| missing_driver(a)).filter(|_| schedule.can_retry()) {
            defer(id, schedule, Stage::Registration);
            return Ok(());
        }
    }
    launch_restored(win, auto, schedule)
}

unsafe fn launch_restored(win: HWND, auto: bool, schedule: Schedule) -> windows::core::Result<()> {
    if app(|a| a.driver.is_none()) {
        return request_driver(win);
    } else if !auto {
        show_mixer(win, false);
    } else if let Some((id, name)) = app(live::selected_driver) {
        show_mixer(win, true);
        attempt(win, id, name, schedule);
    } else {
        return request_driver(win);
    }
    Ok(())
}

fn defer(id: GUID, schedule: Schedule, stage: Stage) {
    app(|a| {
        a.switching = true;
        a.daw.as_mut().unwrap().pending = Some(Pending {
            id,
            schedule,
            stage,
        });
    });
}

unsafe fn discover(win: HWND, id: GUID, schedule: Schedule) {
    if let Ok(drivers) = asio_link_host::catalog::drivers() {
        let found = drivers.iter().any(|d| d.id == id);
        app(|a| a.drivers = drivers);
        if found {
            // Re-read the profile before launching. The file may have changed
            // while Windows was registering the saved driver.
            let auto = app(|a| {
                a.switching = false;
                restore_selected(a, Some(id))
            });
            let _ = launch_restored(win, auto, schedule);
            return;
        }
    }
    if schedule.can_retry() {
        defer(id, schedule, Stage::Registration);
    } else {
        select_driver(win);
    }
}

unsafe fn select_driver(win: HWND) {
    app(|a| a.switching = false);
    let _ = request_driver(win);
}

unsafe fn attempt(win: HWND, id: GUID, name: String, schedule: Schedule) {
    let prefs = app(|a| a.prefs.clone());
    let result = live::try_launch(win, id, &name, prefs.wdm, true, prefs);
    match result {
        Ok(live) => {
            live::finish_launch(win, true, Ok(live));
            let _ = InvalidateRect(Some(win), None, false);
        }
        Err(e) if e.retryable && schedule.can_retry() => {
            // Keep switching set and NeedsSetup unset. REAPER is still waiting
            // for the original invitation. No sleep or additional timer.
            defer(
                id,
                schedule,
                Stage::Open {
                    name,
                    error: e.message,
                },
            );
            let _ = InvalidateRect(Some(win), None, false);
        }
        Err(e) => failed(win, e.message),
    }
}

unsafe fn failed(win: HWND, message: String) {
    live::finish_launch(win, true, Err(message));
    let _ = InvalidateRect(Some(win), None, false);
    rearm_picker(win);
}

pub(crate) fn waiting(a: &App) -> bool {
    a.daw.as_ref().is_some_and(|d| d.pending.is_some())
}

pub(crate) unsafe fn poll_startup(win: HWND) -> bool {
    enum Action {
        Normal,
        Wait,
        Retry(Pending),
        Expired(Stage),
    }
    // A COM driver can pump nested window messages during open or release.
    // Take the pending work out of STATE before calling into it.
    let action = STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return Action::Wait;
        };
        let Some(a) = state.as_mut().filter(|a| waiting(a)) else {
            return Action::Normal;
        };
        let d = a.daw.as_mut().unwrap();
        let mut pending = d.pending.take().unwrap();
        if WaitForSingleObject(HANDLE(d.owner.as_raw_handle()), 0) != WAIT_TIMEOUT {
            a.switching = false;
            return Action::Normal;
        }
        let elapsed = pending.schedule.since.elapsed();
        if elapsed >= BUDGET {
            return Action::Expired(pending.stage);
        }
        if elapsed < Duration::from_millis(RETRY_MS[pending.schedule.retries]) {
            d.pending = Some(pending);
            return Action::Wait;
        }
        pending.schedule.retries += 1;
        Action::Retry(pending)
    });
    match action {
        Action::Normal => return false,
        Action::Wait => (),
        Action::Retry(pending) => match pending.stage {
            Stage::Registration => discover(win, pending.id, pending.schedule),
            Stage::Open { name, .. } => attempt(win, pending.id, name, pending.schedule),
        },
        Action::Expired(Stage::Registration) => select_driver(win),
        Action::Expired(Stage::Open { error, .. }) => failed(win, error),
    }
    true
}
