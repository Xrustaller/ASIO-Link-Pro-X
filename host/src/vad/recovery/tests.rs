use super::*;
use crate::vad::{Port, ATTACH, DETACH, START, STOP};
use asio_link_core::{oas::Profile, wdm::RESPONSE};
use std::sync::{mpsc, Mutex};

const LAYOUT: LegacyDeviceLayout = LegacyDeviceLayout::SixteenStereo;
const RATE: u32 = 48_000;
const FRAMES: usize = 480;
type Log = Arc<Mutex<Vec<u32>>>;

struct TestPort {
    log: Log,
    fail: Option<u32>,
}

impl Port for TestPort {
    fn waits(&self) -> TransferWaits {
        TransferWaits {
            pending: 2,
            timeouts: 1,
            ..Default::default()
        }
    }

    fn prepare(&mut self, bytes: usize, period: Duration) -> Result<()> {
        assert_eq!(bytes, asio_link_core::wdm::HEADER + 128 * FRAMES);
        assert_eq!(period, Duration::from_millis(10));
        Ok(())
    }

    fn invoke(&mut self, code: u32, packet: &mut [u8], _: Option<Instant>) -> Result<usize> {
        self.log.lock().unwrap().push(code);
        if self.fail == Some(code) {
            return Err(Fault::Busy);
        }
        Ok(if code == ATTACH { packet.len() } else { 0 })
    }
}

fn failed_bus() -> Bus {
    let mut bus = Bus::new(LAYOUT, &Profile::empty(), FRAMES, RATE, 1).unwrap();
    bus.use_native_packets();
    for block in 0..2 * RATE as usize / FRAMES {
        bus.read(&mut [], &mut [], block as u64, |_| None).unwrap();
    }
    assert!(bus.disconnected());
    bus
}

fn finish(recovery: &mut Recovery) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while matches!(recovery.phase, Phase::Opening(_)) {
        recovery.collect();
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }
}

#[test]
fn retry_preserves_ownership_layout_and_diagnostics_until_pcm_returns() {
    let log = Log::default();
    let initial = TestPort {
        log: log.clone(),
        fail: None,
    };
    let new_log = log.clone();
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    let link = Arc::new(Link::attach(Box::new(initial)).unwrap().with_opener(
        move |rate, frames| {
            assert_eq!((rate, frames), (RATE, FRAMES));
            let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut layout = LAYOUT;
            let fail = match attempt {
                0 => return Err(Fault::System(-1)),
                1 => {
                    layout = LegacyDeviceLayout::FourEightChannel;
                    None
                }
                2 => Some(ATTACH),
                3 => Some(START),
                _ => None,
            };
            Ok((
                layout,
                Box::new(TestPort {
                    log: new_log.clone(),
                    fail,
                }),
            ))
        },
    ));
    link.start().unwrap();
    let mut recovery = Recovery::new(&link, LAYOUT, FRAMES, RATE.into()).unwrap();
    let mut bus = failed_bus();
    let mut now = Instant::now();
    for (index, error) in [Fault::System(-1), Fault::Layout, Fault::Busy, Fault::Busy]
        .into_iter()
        .enumerate()
    {
        recovery.update(&mut bus, 200, now);
        recovery.launch();
        finish(&mut recovery);
        assert_eq!(recovery.status.attempts, index as u64 + 1);
        assert_eq!(recovery.status.last_error, Some(error));
        assert!(recovery.status.offline);
        assert_eq!(recovery.waits().pending, 2);
        let Phase::RetryAt(deadline) = recovery.phase else {
            panic!("no retry")
        };
        recovery.update(&mut bus, 201, deadline - Duration::from_nanos(1));
        recovery.launch();
        assert_eq!(recovery.status.attempts, index as u64 + 1);
        now = deadline;
    }
    // Neither an incompatible layout nor an unsuccessful ATTACH grants
    // ownership. START failure, on the other hand, must release the port.
    assert_eq!(
        *log.lock().unwrap(),
        [ATTACH, START, STOP, DETACH, ATTACH, ATTACH, START, DETACH]
    );
    recovery.update(&mut bus, 202, now);
    recovery.launch();
    finish(&mut recovery);
    {
        let _busy = link.connection.lock().unwrap();
        recovery.update(&mut bus, 203, now);
        assert!(recovery.status.offline);
    }
    recovery.update(&mut bus, 204, now);
    assert!(!recovery.status.offline);
    assert_eq!(recovery.waits().pending, 4);
    recovery.update(&mut bus, 204, now);
    assert!(recovery.status.reconnecting);
    bus.read(&mut [], &mut [], 205, |_| None).unwrap();
    recovery.update(&mut bus, 205, now);
    assert_eq!(recovery.status.recovered, 0);
    bus.read(&mut [], &mut [], 206, |_| Some(RESPONSE)).unwrap();
    recovery.update(&mut bus, 206, now);
    assert_eq!(
        recovery.status,
        RecoveryStatus {
            attempts: 5,
            recovered: 1,
            ..Default::default()
        }
    );
    assert_eq!(recovery.retry_delay, FIRST_RETRY);
    link.stop().unwrap();
    drop(recovery);
    drop(link);
    assert!(log
        .lock()
        .unwrap()
        .ends_with(&[ATTACH, START, STOP, DETACH]));
}

#[test]
fn closing_while_discovery_is_blocked_prevents_a_late_attach() {
    let log = Log::default();
    let initial = TestPort {
        log: log.clone(),
        fail: None,
    };
    let new_log = log.clone();
    let (entered, entered_rx) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let link = Arc::new(
        Link::attach(Box::new(initial))
            .unwrap()
            .with_opener(move |_, _| {
                entered.send(()).unwrap();
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                Ok((
                    LAYOUT,
                    Box::new(TestPort {
                        log: new_log.clone(),
                        fail: None,
                    }),
                ))
            }),
    );
    link.start().unwrap();
    let mut recovery = Recovery::new(&link, LAYOUT, FRAMES, RATE.into()).unwrap();
    let mut bus = failed_bus();
    recovery.update(&mut bus, 1, Instant::now());
    recovery.launch();
    entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    for block in 2..100 {
        recovery.collect();
        recovery.update(&mut bus, block, Instant::now());
        recovery.launch();
    }
    assert_eq!(recovery.status.attempts, 1);
    link.stop().unwrap();
    let Phase::Opening(task) = recovery.phase else {
        panic!("no worker")
    };
    drop(recovery.lifetime);
    resume.send(()).unwrap();
    assert!(matches!(task.join().unwrap(), Err(Fault::Busy)));
    assert_eq!(*log.lock().unwrap(), [ATTACH, START, STOP, DETACH]);
}
