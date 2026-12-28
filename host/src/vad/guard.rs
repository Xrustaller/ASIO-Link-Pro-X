//! DeviceIoControl can block even before it reports ERROR_IO_PENDING.
//! Keep control calls, late requests and final cleanup on a worker.
use super::{
    probe_budget, Connection, Fault, Port, Result, TransferWaits, ATTACH, COMMAND_BYTES,
    CONTROL_TIMEOUT_MS, DETACH, START, STOP, TRANSFER,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender, TryRecvError},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{FreeLibrary, ERROR_TIMEOUT, HMODULE},
        System::{
            LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS},
            Threading::{
                CallbackMayRunLong, FreeLibraryWhenCallbackReturns, TrySubmitThreadpoolCallback,
                PTP_CALLBACK_INSTANCE,
            },
        },
    },
};

#[cfg(test)]
mod bench;
#[cfg(test)]
mod tests;

// ASIOVADPRO ownership is by PID. A late DETACH must never release the
// replacement session's claim. Also bounds the number of stuck workers.
static NATIVE_IN_USE: AtomicBool = AtomicBool::new(false);
// A scheduling hiccup at 192 kHz / 32 frames should not change transport
// mode. Isolate calls that cost a whole block AND at least two milliseconds.
const SLOW_FLOOR: Duration = Duration::from_millis(2);
const RECOVERY_WINDOW: Duration = Duration::from_secs(5);
struct Lease;

impl Drop for Lease {
    fn drop(&mut self) {
        NATIVE_IN_USE.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Control(u32),
    Prepare(Duration),
    Transfer(Instant),
}

struct Job {
    // The audio thread may borrow an idle port. Only the worker owns its
    // lifetime, including when a control call finishes after its deadline.
    connection: Weak<Mutex<Connection>>,
    operation: Operation,
    deadline: Instant,
    elapsed: Duration,
    packet: Vec<u8>,
    result: Result<usize>,
    waits: TransferWaits,
}

pub(super) struct Guard {
    send: Option<SyncSender<Box<Job>>>,
    receive: Receiver<Box<Job>>,
    // Exactly one reusable job. None means the worker still owns the packet.
    idle: Option<Box<Job>>,
    period: Duration,
    waits: TransferWaits,
    guarded_until: Option<Instant>,
    slow_transfers: u64,
}

impl Guard {
    pub(super) fn native(port: Box<dyn Port>) -> Result<Self> {
        if NATIVE_IN_USE.swap(true, Ordering::Acquire) {
            return Err(Fault::Busy);
        }
        Self::spawn(port, Some(Lease))
    }

    #[cfg(test)]
    fn new(port: Box<dyn Port>) -> Result<Self> {
        let mut guard = Self::spawn(port, None)?;
        // Force the worker path for tests that deliberately block the first call.
        guard.guarded_until = Some(Instant::now() + Duration::from_secs(60));
        Ok(guard)
    }

    #[cfg(test)]
    pub(super) fn adaptive_probe(port: Box<dyn Port>) -> Result<Self> {
        Self::spawn(port, None)
    }

    fn spawn(port: Box<dyn Port>, lease: Option<Lease>) -> Result<Self> {
        let (send, input) = sync_channel(1);
        let (output, receive) = sync_channel(1);
        Worker {
            port,
            input,
            output,
            lease,
        }
        .start()?;
        Ok(Self {
            send: Some(send),
            receive,
            idle: Some(Box::new(Job {
                connection: Weak::new(),
                operation: Operation::Control(ATTACH),
                deadline: Instant::now(),
                elapsed: Duration::ZERO,
                packet: vec![0; COMMAND_BYTES],
                result: Err(Fault::Busy),
                waits: TransferWaits::default(),
            })),
            period: Duration::ZERO,
            waits: TransferWaits::default(),
            guarded_until: None,
            slow_transfers: 0,
        })
    }

    fn timed_out(&mut self) -> Fault {
        // A late control result cannot be trusted. Closing the input tells
        // the worker to stop and detach as soon as the driver returns.
        self.send = None;
        Fault::System(ERROR_TIMEOUT.to_hresult().0)
    }

    fn control_reply(&mut self, deadline: Instant) -> Result<Box<Job>> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match self.receive.recv_timeout(remaining) {
            Ok(job) if Instant::now() < deadline => Ok(job),
            _ => Err(self.timed_out()),
        }
    }

    fn control(&mut self, operation: Operation, bytes: usize) -> Result<usize> {
        if self.send.is_none() {
            return Err(Fault::Busy);
        }
        let deadline = Instant::now() + Duration::from_millis(CONTROL_TIMEOUT_MS.into());
        let mut job = match self.idle.take() {
            Some(job) => job,
            None => {
                let late = self.control_reply(deadline)?;
                self.observe(late.elapsed, late.waits);
                late
            }
        };
        if let Operation::Prepare(period) = operation {
            job.packet.resize(bytes.max(COMMAND_BYTES), 0);
            self.period = period;
        }
        job.operation = operation;
        job.deadline = deadline;
        self.send
            .as_ref()
            .unwrap()
            .try_send(job)
            .map_err(|_| Fault::Busy)?;
        let job = self.control_reply(deadline)?;
        let result = job.result;
        self.waits = job.waits;
        self.idle = Some(job);
        result
    }

    fn observe(&mut self, elapsed: Duration, waits: TransferWaits) {
        self.waits = waits;
        if elapsed > self.period.max(SLOW_FLOOR) {
            self.slow_transfers = self.slow_transfers.saturating_add(1);
            self.guarded_until = Some(Instant::now() + RECOVERY_WINDOW);
        }
    }

    fn transfer(&mut self, data: &mut [u8], block: Instant) -> Result<usize> {
        if self.send.is_none() {
            return Err(Fault::Busy);
        }
        if self.idle.is_none() {
            // Reclaim before checking the deadline. A slow completion extends
            // protection, but its samples always belong to an earlier block.
            let late = self.receive.try_recv().map_err(|_| Fault::Busy)?;
            self.observe(late.elapsed, late.waits);
            self.idle = Some(late);
        }
        let job = self.idle.as_ref().unwrap();
        if data.len() != job.packet.len() {
            return Err(Fault::Packet);
        }
        let now = Instant::now();
        if self.guarded_until.is_none_or(|until| now >= until) {
            self.guarded_until = None;
            let owner = job.connection.upgrade().ok_or(Fault::Busy)?;
            let mut connection = owner.try_lock().map_err(|_| Fault::Busy)?;
            let result = connection.port.invoke(TRANSFER, data, Some(block));
            self.observe(now.elapsed(), connection.port.waits());
            return result;
        }
        self.dispatch(data, block, now)
    }

    fn dispatch(&mut self, data: &mut [u8], block: Instant, now: Instant) -> Result<usize> {
        let deadline = now + probe_budget(self.period, now.saturating_duration_since(block));
        if deadline == now {
            return Err(Fault::Busy);
        }
        let mut job = self.idle.take().ok_or(Fault::Busy)?;
        job.operation = Operation::Transfer(block);
        job.deadline = deadline;
        job.packet.copy_from_slice(data);
        self.send
            .as_ref()
            .ok_or(Fault::Busy)?
            .try_send(job)
            .map_err(|_| Fault::Busy)?;
        while Instant::now() < deadline {
            match self.receive.try_recv() {
                Ok(job) => {
                    self.observe(job.elapsed, job.waits);
                    let result = if Instant::now() < deadline {
                        job.result
                    } else {
                        Err(Fault::Busy)
                    };
                    if let Ok(bytes) = result {
                        if bytes <= data.len() {
                            data[..bytes].copy_from_slice(&job.packet[..bytes]);
                        }
                    }
                    self.idle = Some(job);
                    return result;
                }
                Err(TryRecvError::Disconnected) => return Err(Fault::Busy),
                Err(TryRecvError::Empty) => std::hint::spin_loop(),
            }
        }
        Err(Fault::Busy)
    }
}

impl Port for Guard {
    fn waits(&self) -> TransferWaits {
        TransferWaits {
            slow_transfers: self.slow_transfers,
            guarded: self.guarded_until.is_some(),
            ..self.waits
        }
    }

    fn prepare(&mut self, bytes: usize, period: Duration) -> Result<()> {
        self.control(Operation::Prepare(period), bytes).map(|_| ())
    }

    fn invoke(&mut self, code: u32, data: &mut [u8], block: Option<Instant>) -> Result<usize> {
        if code == TRANSFER {
            self.transfer(data, block.ok_or(Fault::Packet)?)
        } else {
            self.control(Operation::Control(code), COMMAND_BYTES)
        }
    }
}

struct Worker {
    port: Box<dyn Port>,
    input: Receiver<Box<Job>>,
    output: SyncSender<Box<Job>>,
    lease: Option<Lease>,
}

impl Worker {
    fn start(self) -> Result<()> {
        // Hosts can release the DLL while a driver call is still blocked.
        // Ask Windows to drop the module reference only after returning.
        unsafe extern "system" fn run(
            instance: PTP_CALLBACK_INSTANCE,
            context: *mut std::ffi::c_void,
        ) {
            let (worker, module) = *Box::from_raw(context.cast::<(Worker, HMODULE)>());
            FreeLibraryWhenCallbackReturns(instance, module);
            let _ = CallbackMayRunLong(instance);
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run()));
        }
        unsafe {
            let mut module = HMODULE::default();
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                PCWSTR(run as *const () as *const u16),
                &mut module,
            )?;
            let context = Box::into_raw(Box::new((self, module)));
            if let Err(error) = TrySubmitThreadpoolCallback(Some(run), Some(context.cast()), None) {
                drop(Box::from_raw(context));
                let _ = FreeLibrary(module);
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn run(self) {
        let Self {
            port,
            input,
            output,
            lease,
        } = self;
        let Ok(mut first) = input.recv() else { return };
        if !matches!(first.operation, Operation::Control(ATTACH))
            || Instant::now() >= first.deadline
        {
            return;
        }
        // The real Connection validates the ATTACH reply before taking
        // ownership. Its destructor is the only code that sends DETACH.
        let connection = match Connection::attach(port) {
            Ok(connection) => connection,
            Err(error) => {
                first.result = Err(error);
                drop(lease);
                let _ = output.try_send(first);
                return;
            }
        };
        let owner = Arc::new(Mutex::new(connection));
        first.connection = Arc::downgrade(&owner);
        first.result = Ok(COMMAND_BYTES);
        if output.try_send(first).is_err() {
            return;
        }
        while let Ok(mut job) = input.recv() {
            if matches!(job.operation, Operation::Control(DETACH)) {
                drop(owner);
                drop(lease);
                job.result = Ok(0);
                let _ = output.try_send(job);
                return;
            }
            let mut connection = owner.lock().unwrap_or_else(|e| e.into_inner());
            job.elapsed = Duration::ZERO;
            job.result = match job.operation {
                Operation::Control(START) | Operation::Prepare(_)
                    if Instant::now() >= job.deadline =>
                {
                    // Closing the queue does not remove a command already in it.
                    // Never start a stream that the caller has abandoned.
                    return;
                }
                Operation::Control(START) => connection.start().map(|_| 0),
                Operation::Control(STOP) => connection.stop().map(|_| 0),
                Operation::Control(_) => Err(Fault::Packet),
                Operation::Prepare(period) => {
                    connection.port.prepare(job.packet.len(), period).map(|_| 0)
                }
                Operation::Transfer(block) if Instant::now() < job.deadline => {
                    let start = Instant::now();
                    let result =
                        connection
                            .port
                            .guarded_transfer(&mut job.packet, block, job.deadline);
                    job.elapsed = start.elapsed();
                    result
                }
                Operation::Transfer(_) => Err(Fault::Busy),
            };
            job.waits = connection.port.waits();
            drop(connection);
            if output.try_send(job).is_err() {
                return;
            }
        }
        drop(owner);
        drop(lease);
    }
}
