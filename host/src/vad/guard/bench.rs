//! Offline comparison of the two dispatch paths. Run this test in isolation:
//! the process CPU counter includes the callback, worker and pacing timer.
use super::*;
use crate::vad::{Connection, Port, ATTACH, DETACH, START, STOP, TRANSFER};
use asio_link_core::wdm::{HEADER, TRANSFER_FRAME_BYTES};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CreateWaitableTimerExW, GetCurrentProcess, GetProcessTimes, SetWaitableTimer,
        WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
    },
};

const SAMPLE_TIME: Duration = Duration::from_secs(2);
const STALL: Duration = Duration::from_millis(12);

struct MockPort {
    packet: Vec<u8>,
    stall_direction: Option<u8>,
    calls: usize,
    stalls: Arc<AtomicUsize>,
}

impl Port for MockPort {
    fn prepare(&mut self, bytes: usize, _: Duration) -> crate::vad::Result<()> {
        self.packet.resize(bytes, 0);
        Ok(())
    }

    fn invoke(
        &mut self,
        code: u32,
        data: &mut [u8],
        block_start: Option<Instant>,
    ) -> crate::vad::Result<usize> {
        match code {
            ATTACH => return Ok(data.len()),
            START | STOP | DETACH => return Ok(0),
            TRANSFER => assert!(block_start.is_some()),
            _ => panic!("unexpected command {code:#x}"),
        }
        // Match WindowsPort's private request copy and reply lengths. A read
        // returns audio, a MIX write only returns the device status header.
        self.packet.copy_from_slice(data);
        let direction = self.packet[16];
        if self.stall_direction == Some(direction) {
            self.calls += 1;
            if self.calls % 120 == 60 {
                self.stalls.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(STALL);
            }
        }
        // Mark this exact request. An accepted stale completion is a bug,
        // even if it arrives before the current block's deadline.
        let tag = u64::from_le_bytes(self.packet[20..28].try_into().unwrap());
        self.packet[20..28].copy_from_slice(&(!tag).to_le_bytes());
        let bytes = if direction == 0 { data.len() } else { HEADER };
        data[..bytes].copy_from_slice(&self.packet[..bytes]);
        Ok(bytes)
    }
}

fn process_cpu() -> Duration {
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut kernel,
            &mut user,
        )
        .unwrap();
    }
    // FILETIME is in 100 ns units. Short runs have coarse CPU accounting.
    Duration::from_nanos(100 * (ticks(kernel) + ticks(user)))
}

fn wait_until(timer: &OwnedHandle, target: Instant) {
    let remaining = target.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return;
    }
    // Negative due times are relative. Don't spin between blocks, since that
    // would mask the CPU consumed by dispatching the two transfers.
    let wake = -(remaining.as_nanos().div_ceil(100) as i64);
    let handle = HANDLE(timer.as_raw_handle());
    unsafe {
        SetWaitableTimer(handle, &wake, 0, None, None, false).unwrap();
        assert_eq!(WaitForSingleObject(handle, 1000), WAIT_OBJECT_0);
    }
}

#[derive(Default)]
struct Measurements {
    samples: Vec<Duration>,
    failed: usize,
}

impl Measurements {
    fn report(&mut self, label: &str) {
        self.samples.sort_unstable();
        let count = self.samples.len();
        let us = |d: Duration| d.as_secs_f64() * 1e6;
        println!(
            "  {label} failed={}/{} mean_us={:.2} p99_us={:.2} max_us={:.2}",
            self.failed,
            count,
            us(self.samples.iter().sum()) / count as f64,
            us(self.samples[(99 * count).div_ceil(100) - 1]),
            us(self.samples[count - 1]),
        );
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Dispatch {
    Direct,
    Worker,
    Adaptive,
}

fn run(rate: u32, frames: usize, stall: Option<u8>, mode: Dispatch) {
    let period = Duration::from_secs_f64(frames as f64 / f64::from(rate));
    let stalls = Arc::new(AtomicUsize::new(0));
    let mut port: Box<dyn Port> = Box::new(MockPort {
        packet: Vec::new(),
        stall_direction: stall,
        calls: 0,
        stalls: stalls.clone(),
    });
    port = match mode {
        Dispatch::Direct => port,
        Dispatch::Worker => Box::new(Guard::new(port).unwrap()),
        Dispatch::Adaptive => Box::new(Guard::spawn(port, None).unwrap()),
    };
    let mut connection = Connection::attach(port).unwrap();
    connection.prepare(frames, f64::from(rate)).unwrap();
    connection.start().unwrap();
    let timer = unsafe {
        let handle = CreateWaitableTimerExW(
            None,
            None,
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .unwrap();
        OwnedHandle::from_raw_handle(handle.0)
    };
    let mut transfers = [Measurements::default(), Measurements::default()];
    let mut blocks = Measurements::default();
    let slots = SAMPLE_TIME.as_nanos().div_ceil(period.as_nanos()) as usize;
    for stats in transfers.iter_mut().chain([&mut blocks]) {
        stats.samples.reserve(slots);
    }
    let payload = frames * TRANSFER_FRAME_BYTES;
    let mut packet = vec![0; HEADER + payload];
    packet[..4].copy_from_slice(&(frames as u32).to_le_bytes());
    packet[4..8].copy_from_slice(&(payload as u32).to_le_bytes());
    packet[8] = 1;
    packet[12] = 1;
    packet[28..32].copy_from_slice(&rate.to_le_bytes());
    let mut slot = 0;
    let cpu_before = process_cpu();
    let start = Instant::now();
    while slot < slots {
        wait_until(&timer, start + period * slot as u32);
        let block_start = Instant::now();
        // Skip missed ticks after a synchronous stall instead of issuing
        // catch-up transfers in a burst that no audio callback could sustain.
        slot =
            slot.max((block_start.duration_since(start).as_nanos() / period.as_nanos()) as usize);
        if slot >= slots {
            break;
        }
        let mut failed = false;
        for (direction, stats) in transfers.iter_mut().enumerate() {
            let tag = (2 * slot + direction) as u64;
            packet[16] = direction as u8;
            packet[20..28].copy_from_slice(&tag.to_le_bytes());
            let sent = Instant::now();
            let result = connection
                .port
                .invoke(TRANSFER, &mut packet, Some(block_start));
            stats.samples.push(sent.elapsed());
            match result {
                Ok(bytes) => {
                    assert_eq!(bytes, if direction == 0 { packet.len() } else { HEADER });
                    assert_eq!(packet[20..28], (!tag).to_le_bytes());
                }
                Err(_) => {
                    stats.failed += 1;
                    failed = true;
                }
            }
        }
        blocks.samples.push(block_start.elapsed());
        blocks.failed += usize::from(failed);
        slot += 1;
    }
    let elapsed = start.elapsed();
    let cpu = process_cpu() - cpu_before;
    let injected = stalls.load(Ordering::Relaxed);
    let overruns = blocks.samples.iter().filter(|&&d| d > period).count();
    println!(
        "WDM mode={mode:?} rate={rate} frames={frames} stall_direction={stall:?} stalls={injected} over_period={overruns} skipped={} cpu_ms={:.2} cpu_one_core_pct={:.2}",
        slots - blocks.samples.len(),
        cpu.as_secs_f64() * 1000.,
        100. * cpu.as_secs_f64() / elapsed.as_secs_f64(),
    );
    blocks.report("block");
    transfers[0].report("read");
    transfers[1].report("write");
    if mode == Dispatch::Direct {
        assert_eq!(blocks.failed, 0);
        if stall.is_some() {
            assert!(injected > 0 && overruns >= injected);
        }
    } else if mode == Dispatch::Adaptive && stall.is_some() {
        let waits = connection.port.waits();
        assert!(waits.guarded && waits.slow_transfers > 0);
    }
}

#[test]
#[ignore = "36 s offline wall-clock comparison, run alone with --nocapture"]
fn measure_synchronous_dispatch() {
    for (rate, frames, stall) in [
        (48000, 256, None),
        (48000, 64, None),
        (96000, 64, None),
        (192000, 32, None),
        (48000, 64, Some(0)),
        (48000, 64, Some(1)),
    ] {
        for mode in [Dispatch::Direct, Dispatch::Worker, Dispatch::Adaptive] {
            run(rate, frames, stall, mode);
        }
    }
}
