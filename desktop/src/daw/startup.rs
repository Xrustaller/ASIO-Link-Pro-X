//! Retry only a restored DAW session, before reporting failure to IASIO::init.
use super::*;
use setup::{rearm_picker, refresh_catalog, request_driver};

// Leave headroom in the driver's three-second initialisation window for
// process startup, the final device call and publishing the DAW invitation.
const STARTUP_BUDGET: Duration = Duration::from_secs(2);
// Deadlines relative to initial launch, not delays between attempts.
const RETRY_AT_MS: [u64; 4] = [150, 400, 900, 1600];

pub(super) struct PendingStartup {
    id: GUID,
    schedule: RetrySchedule,
    stage: StartupStage,
}

enum StartupStage {
    Registration,
    Open { name: String, error: String },
}

struct RetrySchedule {
    started_at: Instant,
    retries: usize,
}

impl RetrySchedule {
    fn can_retry(&self) -> bool {
        self.retries < RETRY_AT_MS.len() && self.started_at.elapsed() < STARTUP_BUDGET
    }
}

pub(super) fn missing_driver(mixer: &App) -> Option<GUID> {
    let id = saved_driver(mixer)?;
    if mixer.drivers.iter().any(|entry| entry.id == id) {
        return None;
    }
    let snapshot = fs::read(mixer.daw.as_ref()?.snapshot(id)).ok()?;
    saved_snapshot(&snapshot, id)?;
    Some(id)
}

pub(super) unsafe fn start(
    window: HWND,
    auto_start: bool,
    started_at: Instant,
) -> windows::core::Result<()> {
    let schedule = RetrySchedule {
        started_at,
        retries: 0,
    };
    if !auto_start && app(|mixer| mixer.driver.is_none()) {
        // Only a valid, previously saved session warrants waiting. Keep the
        // mixer hidden until discovery finishes or IASIO::init opens a picker.
        if let Some(id) = app(|mixer| missing_driver(mixer)).filter(|_| schedule.can_retry()) {
            defer(id, schedule, StartupStage::Registration);
            return Ok(());
        }
    }
    launch_restored(window, auto_start, schedule)
}

unsafe fn launch_restored(
    window: HWND,
    auto_start: bool,
    schedule: RetrySchedule,
) -> windows::core::Result<()> {
    if app(|mixer| mixer.driver.is_none()) {
        return request_driver(window);
    } else if !auto_start {
        show_mixer(window, false);
    } else if let Some((id, name)) = app(live::selected_driver) {
        show_mixer(window, true);
        attempt(window, id, name, schedule);
    } else {
        return request_driver(window);
    }
    Ok(())
}

fn defer(id: GUID, schedule: RetrySchedule, stage: StartupStage) {
    app(|mixer| {
        mixer.switching = true;
        mixer.daw.as_mut().unwrap().pending = Some(PendingStartup {
            id,
            schedule,
            stage,
        });
    });
}

unsafe fn discover(window: HWND, id: GUID, schedule: RetrySchedule) {
    if refresh_catalog(id) {
        // Re-read the profile before launching. The file may have changed
        // while Windows was registering the saved driver.
        let auto_start = app(|mixer| {
            mixer.finish_switch();
            restore_selected(mixer, Some(id))
        });
        let _ = launch_restored(window, auto_start, schedule);
    } else if schedule.can_retry() {
        defer(id, schedule, StartupStage::Registration);
    } else {
        select_driver(window);
    }
}

unsafe fn select_driver(window: HWND) {
    app(App::finish_switch);
    let _ = request_driver(window);
}

unsafe fn attempt(window: HWND, id: GUID, name: String, schedule: RetrySchedule) {
    let prefs = app(|mixer| mixer.prefs.clone());
    let result = live::try_launch(window, id, &name, prefs.wdm, true, prefs);
    match result {
        Ok(live) => {
            live::finish_launch(window, true, Ok(live));
            let _ = InvalidateRect(Some(window), None, false);
        }
        Err(error) if error.retryable && schedule.can_retry() => {
            // Keep switching set and NeedsSetup unset. REAPER is still waiting
            // for the original invitation. No sleep or additional timer.
            defer(
                id,
                schedule,
                StartupStage::Open {
                    name,
                    error: error.message,
                },
            );
            let _ = InvalidateRect(Some(window), None, false);
        }
        Err(error) => failed(window, error.message),
    }
}

unsafe fn failed(window: HWND, message: String) {
    live::finish_launch(window, true, Err(message));
    let _ = InvalidateRect(Some(window), None, false);
    rearm_picker(window);
}

pub(crate) fn waiting(mixer: &App) -> bool {
    mixer
        .daw
        .as_ref()
        .is_some_and(|session| session.pending.is_some())
}

pub(crate) unsafe fn poll_startup(window: HWND) -> bool {
    enum Action {
        Normal,
        Wait,
        Retry(PendingStartup),
        Expired(StartupStage),
    }
    // A COM driver can pump nested window messages during open or release.
    // Take the pending work out of STATE before calling into it.
    let action = STATE.with(|state| {
        let Ok(mut state) = state.try_borrow_mut() else {
            return Action::Wait;
        };
        let Some(mixer) = state.as_mut().filter(|mixer| waiting(mixer)) else {
            return Action::Normal;
        };
        let session = mixer.daw.as_mut().unwrap();
        let mut pending = session.pending.take().unwrap();
        if WaitForSingleObject(HANDLE(session.owner.as_raw_handle()), 0) != WAIT_TIMEOUT {
            mixer.finish_switch();
            return Action::Normal;
        }
        let elapsed = pending.schedule.started_at.elapsed();
        if elapsed >= STARTUP_BUDGET {
            return Action::Expired(pending.stage);
        }
        if elapsed < Duration::from_millis(RETRY_AT_MS[pending.schedule.retries]) {
            session.pending = Some(pending);
            return Action::Wait;
        }
        pending.schedule.retries += 1;
        Action::Retry(pending)
    });
    match action {
        Action::Normal => return false,
        Action::Wait => (),
        Action::Retry(pending) => match pending.stage {
            StartupStage::Registration => discover(window, pending.id, pending.schedule),
            StartupStage::Open { name, .. } => attempt(window, pending.id, name, pending.schedule),
        },
        Action::Expired(StartupStage::Registration) => select_driver(window),
        Action::Expired(StartupStage::Open { error, .. }) => failed(window, error),
    }
    true
}
