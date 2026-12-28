//! Control-thread ownership of pending audio work. Stop requests are sent
//! before polling, and no UI state borrow crosses a dialog or COM callback.
use super::*;
use asio_link_host::{
    media::Job,
    warm::{Endpoint, KeepOpen, PolicySession},
};

pub const FINISH_TIMER: usize = 78;
// Poll pending worker shutdowns without blocking the window message pump.
const FINALIZER_POLL_MS: u32 = 40;
#[derive(Default)]
pub(crate) struct WdmWarnings {
    pub policy: Vec<String>,
    pub resync: Vec<String>,
    pub windows: Option<String>,
    // Friendly names can change or be shared by multiple Windows outputs.
    outputs: std::collections::BTreeMap<String, String>,
}

impl WdmWarnings {
    pub fn iter(&self) -> impl Iterator<Item = &String> {
        self.windows
            .iter()
            .chain(self.outputs.values())
            .chain(&self.policy)
            .chain(&self.resync)
    }

    fn observe(&mut self, id: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.outputs.remove(id);
            }
            Err(message) => {
                self.outputs.insert(id.to_owned(), message);
            }
        }
    }
}

#[derive(Default)]
pub struct Finalizing {
    job: Option<Job>,
    warm: Vec<KeepOpen>,
    // Restore provisional format changes on this COM thread only after
    // the initialized but never started session's WASAPI clients have closed.
    rollback: Option<PolicySession>,
    pub closing: bool,
}

impl App {
    pub fn saving_flac(&self) -> bool {
        self.finalizing
            .as_ref()
            .is_some_and(|pending| pending.job.is_some())
    }

    pub fn restoring_audio(&self) -> bool {
        self.finalizing
            .as_ref()
            .is_some_and(|pending| pending.rollback.is_some())
    }

    pub(super) fn output_busy(&self, device: &Endpoint) -> bool {
        self.live.as_ref().is_none_or(|session| {
            !session.wdm || session.warm.iter().any(|output| output.matches(device))
        }) || self
            .finalizing
            .as_ref()
            .is_some_and(|pending| pending.warm.iter().any(|output| output.matches(device)))
    }
}

unsafe fn finish_timer(win: HWND) -> bool {
    app(|model| model.finalizing.is_some())
        || SetTimer(Some(win), FINISH_TIMER, FINALIZER_POLL_MS, None) != 0
}

// The worker owns the file and queued blocks. Keep it outside Live so a
// device restart can proceed while the old file is still being flushed.
pub unsafe fn stop_record(win: HWND, session: &mut Live) -> Result<(), String> {
    let Some(mut job) = session.jobs[live::RECORDING_JOB].take() else {
        return Ok(());
    };
    session.stream().stop_record();
    job.request_stop();
    if !finish_timer(win) {
        // Never abandon a recording if Windows cannot allocate a timer.
        return complete(&mut job);
    }
    app(|model| model.finalizing.get_or_insert_with(Default::default).job = Some(job));
    let _ = InvalidateRect(Some(win), None, false);
    Ok(())
}

// Signal the whole batch before waiting for any worker, including when a
// device restart fails or the window is exiting alongside FLAC finalization.
pub unsafe fn stop_outputs(win: HWND, mut outputs: Vec<KeepOpen>, rollback: Option<PolicySession>) {
    if outputs.is_empty() {
        return;
    }
    for output in &outputs {
        output.request_stop();
    }
    if finish_timer(win) {
        app(|model| {
            let tasks = model.finalizing.get_or_insert_with(Default::default);
            tasks.warm.append(&mut outputs);
            if rollback.is_some() {
                debug_assert!(tasks.rollback.is_none());
                tasks.rollback = rollback;
            }
        });
    } else {
        // A failed timer must not detach a worker or lose its COM cleanup.
        for mut output in outputs {
            if let Err(e) = output.close() {
                alert(win, &format!("WASAPI · {} · {e}", output.name));
            }
        }
    }
}

fn poll_outputs(outputs: &mut Vec<KeepOpen>, mut report: impl FnMut(&str, Result<(), String>)) {
    outputs.retain_mut(|output| match output.poll() {
        None => {
            // A retry is only successful once WASAPI has actually started.
            if !output.starting() && !output.stopping() {
                report(output.id(), Ok(()));
            }
            true
        }
        Some(result) => {
            if let Err(e) = result {
                report(output.id(), Err(format!("WASAPI · {} · {e}", output.name)));
            }
            false
        }
    });
}

pub fn poll_warm(model: &mut App) {
    if let Some(session) = &mut model.live {
        poll_outputs(&mut session.warm, |id, result| {
            session.warnings.observe(id, result)
        });
    }
}

/// Values removed from App before calling code which can pump Win32 messages.
struct Completed {
    job: Option<Job>,
    rollback: Option<PolicySession>,
    errors: Vec<String>,
    done: bool,
    closing: bool,
}

impl Finalizing {
    fn poll(&mut self, switching: bool) -> Option<Completed> {
        // Driver shutdown can dispatch nested timer messages before Live is
        // fully disposed. Wait for the next tick before restoring policy.
        if switching && !self.closing {
            return None;
        }
        // On exit, stop the timer before a rollback or error dialog can
        // dispatch a second tick and destroy the owner window underneath us.
        if self.closing
            && (self.job.as_ref().is_some_and(|job| !job.is_finished())
                || self.warm.iter().any(|output| !output.is_finished()))
        {
            return None;
        }

        let mut errors = Vec::new();
        poll_outputs(&mut self.warm, |_, result| errors.extend(result.err()));
        let job = self.job.take_if(|job| job.is_finished());
        let rollback = if self.warm.is_empty() {
            self.rollback.take()
        } else {
            None
        };
        let done = self.job.is_none() && self.warm.is_empty();
        Some(Completed {
            job,
            rollback,
            errors,
            done,
            closing: self.closing,
        })
    }
}

fn collect_finished() -> Option<Completed> {
    STATE.with(|slot| {
        let mut state = slot.try_borrow_mut().ok()?;
        let model = state.as_mut()?;
        let completed = model.finalizing.as_mut()?.poll(model.switching)?;
        if completed.done {
            model.finalizing = None;
        }
        Some(completed)
    })
}

pub unsafe fn poll_finalizers(win: HWND) {
    let Some(Completed {
        job,
        rollback,
        mut errors,
        done,
        closing,
    }) = collect_finished()
    else {
        return;
    };
    if done {
        let _ = KillTimer(Some(win), FINISH_TIMER);
    }
    let redraw = job.is_some() || rollback.is_some() || !errors.is_empty();
    if rollback.is_some() {
        // A COM call may pump window messages. Never borrow STATE across it.
        let busy = app(|model| std::mem::replace(&mut model.switching, true));
        drop(rollback);
        if busy {
            app(|model| model.switching = true);
        } else {
            app(App::finish_switch);
        }
    }
    if let Some(mut job) = job {
        if let Err(e) = complete(&mut job) {
            errors.push(format!("FLAC · {e}"));
        }
    }
    if !errors.is_empty() {
        let message = errors.join("\n");
        app(|model| model.note = message.clone());
        if closing {
            alert(win, &message);
        }
    }
    if done && closing {
        let _ = DestroyWindow(win);
    } else if redraw {
        let _ = InvalidateRect(Some(win), None, false);
    }
}

pub fn finish(session: &mut Live, job_index: usize) -> Result<(), String> {
    debug_assert_ne!(job_index, live::RECORDING_JOB);
    let Some(mut job) = session.jobs[job_index].take() else {
        return Ok(());
    };
    job.request_stop();
    // NETWORK 2 shares one secondary graph across both directions.
    if job_index >= live::NETWORK2_IN_JOB {
        for other in session.jobs[live::NETWORK2_IN_JOB..].iter().flatten() {
            other.request_stop()
        }
        session
            .stream()
            .secondary(None)
            .map_err(|e| format!("{e:?}"))?
    } else {
        session.stream().stop_net(job_index == live::NETWORK_IN_JOB)
    }
    complete(&mut job)
}

fn complete(job: &mut Job) -> Result<(), String> {
    let result = job.finish().map_err(|e| e.to_string());
    let lost = job.lost();
    if lost == 0 {
        return result;
    }
    let warning = asio_link_host::local_format!(FMT_DROPPED_BLOCKS, lost);
    Err(match result {
        Ok(()) => warning,
        Err(error) => format!("{error} · {warning}"),
    })
}

#[test]
fn retry_clears_only_the_recovered_wasapi_output() {
    let mut warnings = WdmWarnings::default();
    warnings.policy.push("format".into());
    for id in ["render-01", "render-02"] {
        warnings.observe(id, Err("WASAPI · Output · unavailable".into()));
    }
    warnings.observe("render-01", Err("WASAPI · Renamed · busy".into()));
    assert_eq!(warnings.iter().count(), 3);
    warnings.observe("render-01", Ok(()));
    assert_eq!(
        warnings.iter().map(String::as_str).collect::<Vec<_>>(),
        ["WASAPI · Output · unavailable", "format"]
    );
    warnings.observe("render-02", Ok(()));
    assert_eq!(warnings.iter().next().unwrap(), "format");
}

#[test]
fn nested_ticks_wait_for_switching_unless_closing() {
    let mut tasks = Finalizing::default();
    assert!(tasks.poll(true).is_none());
    tasks.closing = true;
    let completed = tasks.poll(true).unwrap();
    assert!(completed.done && completed.closing);
    assert!(completed.errors.is_empty());
}

#[test]
fn non_recording_cleanup_does_not_claim_the_recorder() {
    let mut model = App::new();
    model.finalizing = Some(Finalizing::default());
    assert_eq!(recording(&model), Recording::Idle);
    assert!(!model.saving_flac());
    assert!(!model.restoring_audio());
}
