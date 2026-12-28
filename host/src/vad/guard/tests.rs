use super::Guard;
use crate::vad::{
    command, Connection, Fault, Port, Result, ATTACH, COMMAND_BYTES, DETACH, START, STOP, TRANSFER,
    VERSION,
};
use asio_link_core::wdm::{HEADER, TRANSFER_FRAME_BYTES};
use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};

const FRAMES: usize = 480;
const RATE: u32 = 48_000;
// This only bounds a broken test. The gate, not elapsed time, proves that
// the caller returned while the simulated driver was still inside invoke.
const WATCHDOG: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
enum Scenario {
    Healthy,
    BlockOnce(u32),
    ForeignOwner,
    WrongVersion,
    StartError,
}

struct TestPort {
    scenario: Scenario,
    entered: Sender<()>,
    release: Option<Receiver<()>>,
    closed: Sender<Vec<u32>>,
    commands: Vec<u32>,
}

impl Drop for TestPort {
    fn drop(&mut self) {
        let _ = self.closed.send(std::mem::take(&mut self.commands));
    }
}

impl Port for TestPort {
    fn invoke(
        &mut self,
        code: u32,
        data: &mut [u8],
        block_start: Option<Instant>,
    ) -> Result<usize> {
        self.commands.push(code);
        if self.scenario == Scenario::BlockOnce(code) {
            self.scenario = Scenario::Healthy;
            let _ = self.entered.send(());
            // Drop this receiver on timeout, so a delayed unblock() cannot
            // succeed just because the port is still cleaning up.
            let release = self.release.take().ok_or(Fault::Busy)?;
            if release.recv_timeout(WATCHDOG).is_err() {
                return Err(Fault::Busy);
            }
        }
        if code == TRANSFER {
            if block_start.is_none() {
                return Err(Fault::Packet);
            }
            // The input byte identifies its block. A stale completion has a
            // different value even if both transfers use the same allocation.
            let sample = data.get_mut(HEADER).ok_or(Fault::Packet)?;
            *sample = sample.wrapping_add(1);
            return Ok(data.len());
        }
        if block_start.is_some()
            || data.len() != COMMAND_BYTES
            || data[..4] != VERSION.to_le_bytes()
            || data[4..8] != std::process::id().to_le_bytes()
        {
            return Err(Fault::Packet);
        }
        match (code, self.scenario) {
            (ATTACH, Scenario::ForeignOwner) => data[8] = 1,
            (ATTACH, Scenario::WrongVersion) => data[0] ^= 1,
            (START, Scenario::StartError) => return Err(Fault::System(-1)),
            _ => {}
        }
        Ok(if code == ATTACH { data.len() } else { 0 })
    }
}

struct Control {
    entered: Receiver<()>,
    release: Sender<()>,
    closed: Receiver<Vec<u32>>,
}

impl Control {
    fn finish(self) -> Vec<u32> {
        self.closed.recv_timeout(WATCHDOG).expect("port not closed")
    }

    fn unblock(&self) {
        self.release.send(()).expect("driver watchdog expired");
    }
}

fn mock(scenario: Scenario) -> (Box<dyn Port>, Control) {
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let (closed, closed_rx) = mpsc::channel();
    let port = TestPort {
        scenario,
        entered,
        release: Some(release_rx),
        closed,
        commands: vec![],
    };
    (
        Box::new(port),
        Control {
            entered: entered_rx,
            release,
            closed: closed_rx,
        },
    )
}

fn attach(scenario: Scenario) -> (Result<Connection>, Control) {
    let (port, control) = mock(scenario);
    let guard = Guard::new(port).unwrap();
    (Connection::attach(Box::new(guard)), control)
}

fn running(scenario: Scenario) -> (Connection, Control) {
    let (connection, control) = attach(scenario);
    let mut connection = connection.unwrap();
    connection.prepare(FRAMES, RATE.into()).unwrap();
    connection.start().unwrap();
    (connection, control)
}

fn packet(marker: u8) -> Vec<u8> {
    let bytes = FRAMES * TRANSFER_FRAME_BYTES;
    let mut data = vec![0; HEADER + bytes];
    data[..4].copy_from_slice(&(FRAMES as u32).to_le_bytes());
    data[4..8].copy_from_slice(&(bytes as u32).to_le_bytes());
    data[HEADER] = marker;
    data
}

fn transfer(connection: &mut Connection, data: &mut [u8]) -> Result<usize> {
    connection.port.invoke(TRANSFER, data, Some(Instant::now()))
}

fn blocked_transfer(connection: &mut Connection, control: &Control) -> Vec<u8> {
    let mut first = packet(0x11);
    let deadline = Instant::now() + WATCHDOG;
    loop {
        // A preempted worker may discard a block before entering the port.
        // Try fresh blocks until the mock explicitly acknowledges one.
        assert!(transfer(connection, &mut first).is_err());
        assert_eq!(first[HEADER], 0x11);
        match control.entered.recv_timeout(Duration::from_millis(1)) {
            Ok(()) => return first,
            Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            _ => panic!("worker never entered TRANSFER"),
        }
    }
}

#[test]
fn restart_preserves_ownership_and_final_drop_releases_it_once() {
    let (mut connection, control) = running(Scenario::Healthy);
    connection.stop().unwrap();
    connection.stop().unwrap();
    connection.start().unwrap();
    drop(connection);
    assert_eq!(control.finish(), [ATTACH, START, STOP, START, STOP, DETACH]);
}

#[test]
fn detach_requires_a_successful_attach_even_if_start_fails() {
    for (scenario, fault) in [
        (Scenario::ForeignOwner, Fault::Busy),
        (Scenario::WrongVersion, Fault::Version),
    ] {
        let (connection, control) = attach(scenario);
        assert_eq!(connection.err(), Some(fault));
        assert_eq!(control.finish(), [ATTACH]);
    }
    let (connection, control) = attach(Scenario::StartError);
    let mut connection = connection.unwrap();
    connection.prepare(FRAMES, RATE.into()).unwrap();
    assert_eq!(connection.start(), Err(Fault::System(-1)));
    drop(connection);
    assert_eq!(control.finish(), [ATTACH, START, DETACH]);
}

#[test]
fn blocked_stop_cannot_delay_drop_or_accept_a_new_start() {
    let (mut connection, control) = running(Scenario::BlockOnce(STOP));
    assert!(connection.stop().is_err());
    control.entered.recv_timeout(WATCHDOG).unwrap();
    assert!(command(&mut *connection.port, START).is_err());
    drop(connection);
    control.unblock();
    assert_eq!(control.finish(), [ATTACH, START, STOP, DETACH]);
}

#[test]
fn blocked_transfer_outlives_stop_and_drop_without_borrowing_caller_memory() {
    let (mut connection, control) = running(Scenario::BlockOnce(TRANSFER));
    let mut first = blocked_transfer(&mut connection, &control);
    assert!(connection.stop().is_err());
    drop(connection);
    first.fill(0x44);
    control.unblock();
    assert_eq!(control.finish(), [ATTACH, START, TRANSFER, STOP, DETACH]);
    assert!(first.iter().all(|&byte| byte == 0x44));
}

#[test]
fn late_transfer_cannot_replace_pcm_in_the_next_block() {
    let (mut connection, control) = running(Scenario::BlockOnce(TRANSFER));
    let first = blocked_transfer(&mut connection, &control);
    let mut next = packet(0x22);
    assert!(transfer(&mut connection, &mut next).is_err());
    control.unblock();
    let deadline = Instant::now() + WATCHDOG;
    loop {
        assert_eq!(next[HEADER], 0x22);
        if let Ok(bytes) = transfer(&mut connection, &mut next) {
            assert_eq!(bytes, next.len());
            assert_eq!(next[HEADER], 0x23);
            break;
        }
        assert!(Instant::now() < deadline, "no fresh transfer");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(first[HEADER], 0x11);
    drop(connection);
    let commands = control.finish();
    assert!(commands.starts_with(&[ATTACH, START, TRANSFER, TRANSFER]));
    assert!(commands.ends_with(&[STOP, DETACH]));
}

#[test]
fn a_late_detach_cannot_release_another_session_from_this_process() {
    let (port, control) = mock(Scenario::BlockOnce(DETACH));
    let guard = Guard::native(port).unwrap();
    let connection = Connection::attach(Box::new(guard)).unwrap();
    drop(connection);
    control.entered.recv_timeout(WATCHDOG).unwrap();
    let (competing, rejected) = mock(Scenario::Healthy);
    assert!(matches!(Guard::native(competing), Err(Fault::Busy)));
    assert!(rejected.finish().is_empty());
    control.unblock();
    assert_eq!(control.finish(), [ATTACH, DETACH]);
    let deadline = Instant::now() + WATCHDOG;
    while super::NATIVE_IN_USE.load(std::sync::atomic::Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let (next, released) = mock(Scenario::Healthy);
    drop(Connection::attach(Box::new(Guard::native(next).unwrap())).unwrap());
    assert_eq!(released.finish(), [ATTACH, DETACH]);
}

#[test]
fn stopping_during_an_active_windows_cancellation_is_bounded() {
    use crate::vad::{tests::pending_read, Request, WindowsPort};
    use std::sync::atomic::{AtomicBool, Ordering};
    static ENTERED: AtomicBool = AtomicBool::new(false);
    static RELEASE: AtomicBool = AtomicBool::new(false);
    fn cancel(request: &Request) {
        ENTERED.store(true, Ordering::Release);
        let deadline = Instant::now() + WATCHDOG;
        while !RELEASE.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        request.cancel();
    }

    // STOP of a real WindowsPort drains pending cancellation callbacks.
    // Use a pipe for the outstanding I/O and emulate only the control protocol.
    struct Pending(WindowsPort, Sender<()>);
    impl Port for Pending {
        fn invoke(&mut self, code: u32, _: &mut [u8], _: Option<Instant>) -> Result<usize> {
            match code {
                ATTACH => return Ok(COMMAND_BYTES),
                STOP => {
                    self.0.ready_request(true)?;
                }
                DETACH => {
                    let _ = self.1.send(());
                }
                _ => {}
            }
            Ok(0)
        }
    }
    let (mut port, _writer) = pending_read();
    assert_eq!(
        port.wait_pending(Some(Instant::now()), cancel),
        Err(Fault::Busy)
    );
    let deadline = Instant::now() + WATCHDOG;
    while !ENTERED.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    let (detached, done) = mpsc::channel();
    let guard = Guard::spawn(Box::new(Pending(port, detached)), None).unwrap();
    let mut connection = Connection::attach(Box::new(guard)).unwrap();
    connection.start().unwrap();
    let result = connection.stop();
    drop(connection);
    let still_pending = done.try_recv().is_err();
    RELEASE.store(true, Ordering::Release);
    assert!(result.is_err() && still_pending);
    done.recv_timeout(WATCHDOG).unwrap();
}

#[test]
fn adaptive_dispatch_returns_to_direct_only_after_the_last_slow_call() {
    let (port, control) = mock(Scenario::Healthy);
    let mut guard = Guard::spawn(port, None).unwrap();
    command(&mut guard, ATTACH).unwrap();
    let mut audio = packet(0x32);
    let period = Duration::from_secs_f64(FRAMES as f64 / RATE as f64);
    guard.prepare(audio.len(), period).unwrap();
    command(&mut guard, START).unwrap();
    guard.observe(period, Default::default());
    assert!(!guard.waits().guarded);
    guard.observe(period * 2, Default::default());
    assert!(guard.waits().guarded);
    let first = guard.guarded_until.unwrap();
    guard.observe(period * 3, Default::default());
    assert!(guard.guarded_until.unwrap() >= first);
    assert_eq!(guard.waits().slow_transfers, 2);
    // No budget remains. A guarded block may not be submitted after its deadline.
    let late = Instant::now() - period;
    assert_eq!(
        guard.invoke(TRANSFER, &mut audio, Some(late)),
        Err(Fault::Busy)
    );
    guard.guarded_until = Some(Instant::now());
    assert_eq!(
        guard.invoke(TRANSFER, &mut audio, Some(late)),
        Ok(audio.len())
    );
    assert!(!guard.waits().guarded);
    assert_eq!(audio[HEADER], 0x33);
    command(&mut guard, DETACH).unwrap();
    assert_eq!(control.finish(), [ATTACH, START, TRANSFER, STOP, DETACH]);
}

#[test]
fn expired_native_transfer_does_not_submit_to_windows() {
    use crate::vad::{tests::pending_read, Request};
    use std::io::Write;
    let (mut port, mut writer) = pending_read();
    writer.write_all(&[0x11; COMMAND_BYTES]).unwrap();
    assert!(port.request.as_ref().unwrap().signalled(1000));
    port.wait_pending(Some(Instant::now()), Request::cancel)
        .unwrap();
    let mut audio = packet(0x11);
    port.prepare(audio.len(), Duration::from_millis(10))
        .unwrap();
    let expired = Instant::now() - Duration::from_millis(1);
    assert_eq!(
        port.guarded_transfer(&mut audio, expired, expired),
        Err(Fault::Busy)
    );
    assert_eq!(port.waits().max_submit_us, 0);
    assert_eq!(audio, packet(0x11));
}

#[test]
#[ignore = "real five-second quiet interval after a slow native call"]
fn adaptive_dispatch_returns_on_the_audio_thread_after_five_seconds() {
    use std::thread;
    struct OnceSlow(Sender<thread::ThreadId>, bool);
    impl Port for OnceSlow {
        fn invoke(&mut self, code: u32, data: &mut [u8], _: Option<Instant>) -> Result<usize> {
            if code == TRANSFER {
                self.0.send(thread::current().id()).unwrap();
                if !self.1 {
                    self.1 = true;
                    thread::sleep(Duration::from_millis(12));
                }
            }
            Ok(data.len())
        }
    }
    let (send, received) = mpsc::channel();
    let mut guard = Guard::adaptive_probe(Box::new(OnceSlow(send, false))).unwrap();
    command(&mut guard, ATTACH).unwrap();
    let mut audio = packet(0x45);
    guard
        .prepare(audio.len(), Duration::from_millis(10))
        .unwrap();
    command(&mut guard, START).unwrap();
    let caller = thread::current().id();
    let call = |guard: &mut Guard, audio: &mut [u8]| {
        let deadline = Instant::now() + WATCHDOG;
        loop {
            let _ = guard.invoke(TRANSFER, audio, Some(Instant::now()));
            if let Ok(id) = received.recv_timeout(Duration::from_millis(2)) {
                return id;
            }
            assert!(Instant::now() < deadline);
        }
    };
    assert_eq!(call(&mut guard, &mut audio), caller);
    assert!(guard.waits().guarded);
    assert_ne!(call(&mut guard, &mut audio), caller);
    thread::sleep(super::RECOVERY_WINDOW);
    assert_eq!(call(&mut guard, &mut audio), caller);
    assert_eq!(guard.waits().slow_transfers, 1);
    assert!(!guard.waits().guarded);
    command(&mut guard, DETACH).unwrap();
}
