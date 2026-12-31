//! ASIO callbacks share a single session. Only the desktop opts into wakeups.
use super::{asio_message, Standalone, NOTICES, RATE_CHANGED, RESET};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

static WINDOW: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GENERATION: AtomicUsize = AtomicUsize::new(0);
pub(super) const LATENCY_NOTICE: u32 = 1 << asio_message::LATENCIES_CHANGED;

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
    post(Standalone::RESET_MESSAGE);
}

pub(super) fn latency_changed() {
    // A resync can already be pending. Coalesce only other latency changes.
    if NOTICES.fetch_or(LATENCY_NOTICE, Ordering::Release) & LATENCY_NOTICE == 0 {
        post(Standalone::LATENCY_MESSAGE);
    }
}

fn post(message: u32) {
    let window = WINDOW.load(Ordering::Acquire);
    if !window.is_null() {
        let generation = GENERATION.load(Ordering::Relaxed);
        // Never wait for the owner thread. The timer can still drain the
        // flags if posting fails or the window cannot handle the message yet.
        unsafe {
            let _ = PostMessageW(Some(HWND(window)), message, WPARAM(generation), LPARAM(0));
        }
    }
}

pub(super) fn disarm() {
    WINDOW.store(null_mut(), Ordering::Release);
}

impl Standalone {
    /// Private window message. WPARAM carries the subscription generation.
    pub const RESET_MESSAGE: u32 = WM_APP + 0x15;
    /// Refresh the reported latencies without restarting the device.
    pub const LATENCY_MESSAGE: u32 = WM_APP + 0x16;

    /// Subscribe the owner window before starting the driver. A replacement
    /// stream can reuse the same HWND while an old message is still queued.
    pub fn watch_resets(&self, window: HWND) {
        GENERATION.fetch_add(1, Ordering::Relaxed);
        WINDOW.store(window.0, Ordering::Release);
    }

    fn subscribed(&self, window: HWND, generation: usize) -> bool {
        WINDOW.load(Ordering::Acquire) == window.0
            && GENERATION.load(Ordering::Relaxed) == generation
    }

    pub fn reset_pending(&self, window: HWND, generation: usize) -> bool {
        self.subscribed(window, generation) && driver_request(RESET.load(Ordering::Acquire))
    }

    pub fn handle_latency_message(&self, window: HWND, generation: usize) {
        if self.subscribed(window, generation) && RESET.load(Ordering::Acquire) == 0 {
            self.forward_latency_change();
        }
    }

    /// The window can be destroyed before the owning session is dropped.
    pub fn unwatch_resets(window: HWND) {
        let _ = WINDOW.compare_exchange(window.0, null_mut(), Ordering::AcqRel, Ordering::Relaxed);
    }
}
