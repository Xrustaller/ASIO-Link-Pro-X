//! ASIO callbacks share a single session. Only the desktop opts into wakeups.
use super::{asio_message, Standalone, RATE_CHANGED, RESET};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GENERATION: AtomicUsize = AtomicUsize::new(0);

fn driver_request(reason: i32) -> bool {
    matches!(
        reason,
        RATE_CHANGED | asio_message::RESET_REQUEST | asio_message::BUFFER_SIZE_CHANGE
    )
}

pub(super) fn request(reason: i32) {
    // Keep the latest reason, but only post once per burst. A clock fault
    // detected during rendering has no queued message of its own.
    if driver_request(RESET.swap(reason, Ordering::AcqRel)) {
        return;
    }
    let window = WINDOW.load(Ordering::Acquire);
    if !window.is_null() {
        let generation = GENERATION.load(Ordering::Relaxed);
        // Never wait for the owner thread. The timer still sees RESET if
        // posting fails or the window cannot handle the message yet.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(window)),
                Standalone::RESET_MESSAGE,
                WPARAM(generation),
                LPARAM(0),
            );
        }
    }
}

pub(super) fn disarm() {
    WINDOW.store(null_mut(), Ordering::Release);
}

impl Standalone {
    /// Private window message. WPARAM carries the subscription generation.
    pub const RESET_MESSAGE: u32 = WM_APP + 0x15;

    /// Subscribe the owner window before starting the driver. A replacement
    /// stream can reuse the same HWND while an old message is still queued.
    pub fn watch_resets(&self, window: HWND) {
        GENERATION.fetch_add(1, Ordering::Relaxed);
        WINDOW.store(window.0, Ordering::Release);
    }

    pub fn reset_pending(&self, window: HWND, generation: usize) -> bool {
        WINDOW.load(Ordering::Acquire) == window.0
            && GENERATION.load(Ordering::Relaxed) == generation
            && driver_request(RESET.load(Ordering::Acquire))
    }

    /// The window can be destroyed before the owning session is dropped.
    pub fn unwatch_resets(window: HWND) {
        let _ = WINDOW.compare_exchange(window.0, null_mut(), Ordering::AcqRel, Ordering::Relaxed);
    }
}
