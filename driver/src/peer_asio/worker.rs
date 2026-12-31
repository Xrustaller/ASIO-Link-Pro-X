//! The client worker owns the session from start until pause. In embedded
//! mode the host renders on the hardware thread and this worker handles notices.
use super::*;
use asio_link_host::{
    asio_message::{BUFFER_SIZE_CHANGE, LATENCIES_CHANGED, RESET_REQUEST, RESYNC_REQUEST},
    multi::DRIVER_NOTICE,
};
use std::sync::mpsc::SyncSender;

// MMCSS registration belongs to the calling thread, including on startup failure.
struct AudioTask(windows::Win32::Foundation::HANDLE);
impl AudioTask {
    fn register() -> Option<Self> {
        use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
        let mut index = 0;
        unsafe { AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut index) }
            .ok()
            .map(Self)
    }
}

impl Drop for AudioTask {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

impl Work {
    pub(super) unsafe fn run(
        &mut self,
        prefer_embedded: bool,
        rate: f64,
        clock: &Arc<ClockState>,
        ready: SyncSender<bool>,
    ) {
        let buffers = self.buffers.as_ref().unwrap();
        let remote = &mut self.remote;
        let embedded = prefer_embedded
            && remote.bind_embedded({
                let audio = buffers.clone();
                let clock = clock.clone();
                move |block, input, output| {
                    // A control callback must never block the hardware thread.
                    audio.try_lock().is_ok_and(|mut buffers| {
                        buffers.process_embedded(block, input, output, rate, &clock)
                    })
                }
            });
        // IPC has a single reader/writer. Keep the guard across blocks, even
        // when an embedded session was requested but binding was unavailable.
        let mut ipc = (!embedded).then(|| buffers.lock().unwrap());
        let _task = (!embedded).then(AudioTask::register);

        // Only announce a live client after the render path is installed.
        let enabled = remote.enable().is_ok();
        if ready.send(enabled).is_ok() && enabled {
            while clock.run.load(SeqCst) {
                let notices = remote.take_events();
                if notices != (0, 0, 0) {
                    let control = embedded.then(|| buffers.lock().unwrap());
                    let callbacks = control.as_deref().or(ipc.as_deref()).unwrap();
                    callbacks.handle_notices(remote, clock, notices);
                }

                let result = remote.process_asio_until(
                    || !clock.run.load(SeqCst),
                    |block, audio| {
                        if let Some(buffers) = ipc.as_deref_mut() {
                            buffers.process_ipc(block, audio, rate, clock);
                        }
                    },
                );
                if result.is_err() {
                    break;
                }
            }
        }

        // Stop publishing audio and detach the embedded callback before the
        // worker releases its session, including on a failed start handshake.
        remote.pause();
        clock.run.store(false, SeqCst);
    }
}

impl Buffers {
    unsafe fn handle_notices(
        &self,
        remote: &Remote,
        clock: &ClockState,
        (flags, rate, frames): (u32, u32, i32),
    ) {
        if flags & DRIVER_NOTICE != 0 {
            remote.answer_driver(|| {
                self.message
                    .is_some_and(|message| message(RESET_REQUEST, 0, null_mut(), null_mut()) == 1)
            });
        }
        if rate != 0 {
            if let Some(changed) = self.rate {
                changed(f64::from(rate));
            }
        }
        // getLatencies may be called synchronously from the DAW's callback.
        if flags & (1 << LATENCIES_CHANGED) != 0 {
            *clock.latency.lock().unwrap() = remote.latency();
        }
        if let Some(message) = self.message {
            notify_format_change(message, flags, frames);
        }
    }
}

unsafe fn notify_format_change(message: Message, flags: u32, frames: i32) {
    // A DAW accepting the new size rebuilds its buffers itself. Only the
    // redundant reset is suppressed, never the latency or resync notice.
    let resized = frames > 0 && message(BUFFER_SIZE_CHANGE, frames, null_mut(), null_mut()) == 1;
    for selector in [LATENCIES_CHANGED, RESYNC_REQUEST, RESET_REQUEST] {
        if selector == RESET_REQUEST && resized {
            continue;
        }
        if flags & (1 << selector) != 0 {
            message(selector, 0, null_mut(), null_mut());
        }
    }
}

#[test]
fn accepting_a_buffer_change_suppresses_only_the_reset() {
    thread_local! {
        static NOTICES: std::cell::RefCell<Vec<(i32, i32)>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }

    unsafe extern "system" fn on_message(selector: i32, value: i32, _: Ptr, _: *mut f64) -> i32 {
        NOTICES.with_borrow_mut(|messages| messages.push((selector, value)));
        i32::from(selector == BUFFER_SIZE_CHANGE && value == 512)
    }

    let flags = (1 << RESET_REQUEST) | (1 << RESYNC_REQUEST) | (1 << LATENCIES_CHANGED);
    for frames in [0, 256, 512] {
        unsafe { notify_format_change(on_message, flags, frames) };
        let mut expected = Vec::new();
        if frames > 0 {
            expected.push((BUFFER_SIZE_CHANGE, frames));
        }
        expected.extend([(LATENCIES_CHANGED, 0), (RESYNC_REQUEST, 0)]);
        if frames != 512 {
            expected.push((RESET_REQUEST, 0));
        }
        assert_eq!(NOTICES.take(), expected);
    }
}
