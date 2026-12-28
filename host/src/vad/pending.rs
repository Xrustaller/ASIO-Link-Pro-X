//! One late transfer per native port. Windows waits for the event or the
//! driver timeout. The ASIO thread only checks for a reusable request.
use super::{Request, Result, TransferWaits};
use std::sync::{Arc, Mutex};
use windows::Win32::{
    Foundation::{FILETIME, WAIT_TIMEOUT},
    System::Threading::{
        CloseThreadpoolWait, CreateThreadpoolWait, SetThreadpoolWait,
        WaitForThreadpoolWaitCallbacks, PTP_CALLBACK_INSTANCE, PTP_WAIT,
    },
};

// A negative FILETIME is a relative interval in units of 100 ns.
const TIMEOUT_TICKS: i64 = -20 * 10_000;
const TIMEOUT: FILETIME = FILETIME {
    dwLowDateTime: TIMEOUT_TICKS as u32,
    dwHighDateTime: (TIMEOUT_TICKS >> 32) as u32,
};

#[derive(Default)]
enum Slot {
    #[default]
    Empty,
    Waiting {
        request: Request,
        cancel: fn(&Request),
    },
    Finished {
        request: Option<Request>,
        timed_out: bool,
        cancelled: bool,
    },
}

impl Slot {
    // Called only on the Windows pool or while closing/reconfiguring a port.
    fn finish(&mut self, timed_out: bool) {
        let current = std::mem::take(self);
        let Self::Waiting { request, cancel } = current else {
            *self = current;
            return;
        };
        let cancelled = !request.signalled(0);
        let request = if cancelled {
            request.cancel_or_retire(cancel)
        } else {
            Some(request)
        };
        *self = Self::Finished {
            request,
            timed_out,
            cancelled,
        };
    }
}

pub(super) struct Transfer {
    wait: PTP_WAIT,
    slot: Arc<Mutex<Slot>>,
}

impl Transfer {
    pub(super) fn new() -> Result<Self> {
        unsafe extern "system" fn complete(
            _: PTP_CALLBACK_INSTANCE,
            context: *mut std::ffi::c_void,
            _: PTP_WAIT,
            result: u32,
        ) {
            // SAFETY: the port keeps the Arc alive until Drop drains callbacks.
            let slot = &*context.cast::<Mutex<Slot>>();
            slot.lock()
                .unwrap_or_else(|e| e.into_inner())
                .finish(result == WAIT_TIMEOUT.0);
        }
        let slot = Arc::new(Mutex::new(Slot::Empty));
        let context = Arc::as_ptr(&slot).cast_mut().cast();
        let wait = unsafe { CreateThreadpoolWait(Some(complete), Some(context), None)? };
        Ok(Self { wait, slot })
    }

    pub(super) fn submit(&mut self, request: Request, cancel: fn(&Request)) {
        let event = request.event();
        // The previous callback relinquished the slot before the port could
        // reclaim its only request. No callback can run until the wait is armed.
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Slot::Waiting { request, cancel };
        unsafe { SetThreadpoolWait(self.wait, Some(event), Some(&TIMEOUT)) };
    }

    pub(super) fn reclaim(&mut self, control: bool, waits: &mut TransferWaits) -> Option<Request> {
        if control {
            self.drain();
        }
        // A pool callback may be inside CancelIoEx. Don't wait for it in ASIO.
        let mut slot = self.slot.try_lock().ok()?;
        let Slot::Finished {
            request,
            timed_out,
            cancelled,
        } = &mut *slot
        else {
            return None;
        };
        let request = request.take();
        waits.timeouts = waits.timeouts.saturating_add(u64::from(*timed_out));
        waits.cancel_requests = waits.cancel_requests.saturating_add(u64::from(*cancelled));
        waits.retired = waits.retired.saturating_add(u64::from(request.is_none()));
        *slot = Slot::Empty;
        // Only the allocation is reused. invoke overwrites the entire packet
        // and resets OVERLAPPED before starting a new transfer.
        request
    }

    fn drain(&mut self) {
        unsafe {
            SetThreadpoolWait(self.wait, None, None);
            WaitForThreadpoolWaitCallbacks(self.wait, true);
        }
        self.slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish(false);
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.drain();
        unsafe { CloseThreadpoolWait(self.wait) };
    }
}
