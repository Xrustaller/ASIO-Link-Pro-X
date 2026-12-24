//! Retry only a restored DAW session, before reporting failure to IASIO::init.
use super::*;

// Leave headroom in the driver's three-second initialisation window for
// process startup, the final device call and publishing the DAW invitation.
const BUDGET: Duration = Duration::from_secs(2);
const RETRY_MS: [u64; 4] = [150, 400, 900, 1600];

pub(super) struct Pending {
    id: GUID,
    name: String,
    since: Instant,
    retries: usize,
    error: String,
}

pub(super) unsafe fn start_saved(win: HWND, since: Instant) {
    let Some((id, name)) = app(live::selected_driver) else {
        let _ = request_driver(win);
        return;
    };
    attempt(
        win,
        Pending {
            id,
            name,
            since,
            retries: 0,
            error: String::new(),
        },
    );
}

unsafe fn attempt(win: HWND, mut pending: Pending) {
    let prefs = app(|a| a.prefs.clone());
    let result = live::try_launch(win, pending.id, &pending.name, prefs.wdm, true, prefs);
    match result {
        Ok(live) => {
            live::finish_launch(win, true, Ok(live));
            let _ = InvalidateRect(Some(win), None, false);
        }
        Err(e)
            if e.retryable
                && pending.retries < RETRY_MS.len()
                && pending.since.elapsed() < BUDGET =>
        {
            // Keep switching set and NeedsSetup unset. REAPER is still waiting
            // for the original invitation. No sleep or additional timer.
            pending.error = e.message;
            app(|a| a.daw.as_mut().unwrap().pending = Some(pending));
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
        Failed(String),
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
        let elapsed = pending.since.elapsed();
        if elapsed >= BUDGET {
            return Action::Failed(pending.error);
        }
        if elapsed < Duration::from_millis(RETRY_MS[pending.retries]) {
            d.pending = Some(pending);
            return Action::Wait;
        }
        pending.retries += 1;
        Action::Retry(pending)
    });
    match action {
        Action::Normal => return false,
        Action::Wait => (),
        Action::Retry(pending) => attempt(win, pending),
        Action::Failed(error) => failed(win, error),
    }
    true
}
