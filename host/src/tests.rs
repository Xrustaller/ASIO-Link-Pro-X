use super::*;
use std::sync::Arc;
struct VadLog(Arc<Mutex<Vec<u32>>>);
impl vad::Port for VadLog {
    fn invoke(
        &mut self,
        code: u32,
        _: &mut [u8],
        _: Option<std::time::Instant>,
    ) -> std::result::Result<usize, vad::Fault> {
        self.0.lock().unwrap().push(code);
        Ok(if code == vad::ATTACH { 12 } else { 0 })
    }
}

#[repr(C)]
struct FakeDriver {
    vtable: *const Ptr,
    callbacks: *mut Callbacks,
    input: [[i16; 4]; 2],
    output: [[f32; 4]; 2],
    events: Vec<usize>,
    failing_slot: usize,
}

unsafe fn device<'a>(object: Ptr, slot: usize) -> &'a mut FakeDriver {
    let driver = &mut *object.cast::<FakeDriver>();
    driver.events.push(slot);
    driver
}

unsafe extern "system" fn release(object: Ptr) -> u32 {
    device(object, 2);
    0
}

unsafe extern "system" fn init(object: Ptr, _: Ptr) -> i32 {
    device(object, 3);
    1
}

unsafe extern "system" fn rate(object: Ptr, hz: *mut f64) -> i32 {
    device(object, 13);
    *hz = 48000.;
    0
}

unsafe extern "system" fn channels(object: Ptr, inputs: *mut i32, outputs: *mut i32) -> i32 {
    device(object, 9);
    *inputs = 1;
    *outputs = 1;
    0
}

unsafe extern "system" fn create(
    object: Ptr,
    buffers: *mut Buffer,
    count: i32,
    frames: i32,
    callbacks: *mut Callbacks,
) -> i32 {
    let driver = device(object, 19);
    if count != 2
        || frames != 4
        || (*buffers).input != 1
        || (*buffers.add(1)).input != 0
        || driver.failing_slot == 19
    {
        return -997;
    }
    driver.callbacks = callbacks;
    for half in 0..2 {
        (*buffers).halves[half] = driver.input[half].as_mut_ptr().cast();
        (*buffers.add(1)).halves[half] = driver.output[half].as_mut_ptr().cast();
    }
    0
}

unsafe extern "system" fn info(object: Ptr, channel: *mut Info) -> i32 {
    let driver = device(object, 18);
    // Exercise ASIOSTInt16LSB (16) to ASIOSTFloat32LSB (19).
    // The failure path supplies an unsupported sample type.
    (*channel).kind = if driver.failing_slot == 18 {
        99
    } else if (*channel).input == 1 {
        16
    } else {
        19
    };
    0
}

unsafe extern "system" fn start(object: Ptr) -> i32 {
    let driver = device(object, 7);
    if driver.failing_slot == 7 {
        return -999;
    }
    let callbacks = driver.callbacks;
    ((*callbacks).switch)(0, 1);
    ((*callbacks).time)(null_mut(), 1, 1);
    0
}

unsafe extern "system" fn stop(object: Ptr) -> i32 {
    device(object, 8);
    0
}

unsafe extern "system" fn dispose(object: Ptr) -> i32 {
    device(object, 20).callbacks = null_mut();
    0
}

#[test]
fn lifecycle_and_mixed_sample_types() {
    unsafe extern "system" fn ready(object: Ptr) -> i32 {
        (*(object as *mut FakeDriver)).events.push(23);
        -1000
    }
    // Keep literal slot numbers in this fixture so a production mapping
    // change cannot silently move the simulated driver with it.
    let mut vtable = [null_mut(); 24];
    vtable[23] = ready as Ptr;
    for (slot, ptr) in [
        (2, release as Ptr),
        (3, init as Ptr),
        (7, start as Ptr),
        (8, stop as Ptr),
        (9, channels as Ptr),
        (13, rate as Ptr),
        (18, info as Ptr),
        (19, create as Ptr),
        (20, dispose as Ptr),
    ] {
        vtable[slot] = ptr
    }
    for failing_slot in [19, 18, 7, 0] {
        let mut driver = FakeDriver {
            vtable: vtable.as_ptr(),
            callbacks: null_mut(),
            input: [[32767, 0, -32767, 0], [0, 32767, 0, -32767]],
            output: [[99.; 4]; 2],
            events: vec![],
            failing_slot,
        };
        let ptr = (&raw mut driver).cast();
        let mix = Matrix::new(vec![(0, 0, 0.5), (1, 0, 1.)]).unwrap();
        let result = unsafe { Session::attach(ptr, null_mut(), 4, 2, 2, mix) };
        match failing_slot {
            19 => {
                assert!(matches!(result, Err(Error::Driver(19, -997))));
                assert_eq!(driver.events, [3, 13, 9, 19, 2]);
            }
            18 => {
                assert!(matches!(result, Err(Error::Unsupported(99))));
                assert_eq!(driver.events, [3, 13, 9, 19, 18, 20, 2]);
            }
            7 => {
                let mut session = result.unwrap();
                let log = Arc::new(Mutex::new(Vec::new()));
                session.vad = Some(Arc::new(
                    vad::Link::attach(Box::new(VadLog(log.clone()))).unwrap(),
                ));
                assert_eq!(session.start(), Err(Error::Driver(7, -999)));
                assert_eq!(*log.lock().unwrap(), [vad::ATTACH, vad::START, vad::STOP]);
                drop(session);
                assert_eq!(
                    *log.lock().unwrap(),
                    [vad::ATTACH, vad::START, vad::STOP, vad::DETACH]
                );
                assert_eq!(driver.events, [3, 13, 9, 19, 18, 18, 7, 20, 2]);
            }
            _ => {
                let mut session = result.unwrap();
                assert_eq!(session.sample_rate(), 48000.);
                assert_eq!(session.physical_channels(), [1, 1]);
                session.start().unwrap();
                session.start().unwrap();
                assert_eq!(session.blocks(), 2);
                assert_eq!(driver.output, [[0.5, 0., -0.5, 0.], [0., 0.5, 0., -0.5]]);
                unsafe { ((*driver.callbacks).rate)(44100.) };
                assert!(session.reset_requested());
                session.stop().unwrap();
                drop(session);
                assert_eq!(driver.events, [3, 13, 9, 19, 18, 18, 7, 23, 8, 20, 2]);
            }
        }
    }
    probe::check_tool();
}

#[test]
fn overrun_uses_exact_period_and_keeps_counters() {
    use std::time::Duration;
    let mut timing = bridge::Timing::default();
    // 256 frames at 48 kHz last 5333⅓ µs. A 1 ns overrun disappears in the UI counter.
    let period = Duration::from_secs_f64(256. / 48000.);
    timing.wdm_read = 24;
    timing.wdm_write = 35;
    timing.finish(Duration::from_micros(80), period);
    for (elapsed, count) in [
        (period, 0),
        (period + Duration::from_nanos(1), 1),
        (Duration::ZERO, 1),
    ] {
        timing.begin(Duration::ZERO);
        timing.finish(elapsed, period);
        assert_eq!(timing.overruns, count);
        assert_eq!(timing.max_processing, 5333);
        assert_eq!((timing.wdm_read, timing.wdm_write), (0, 0));
        assert_eq!((timing.max_wdm_read, timing.max_wdm_write), (24, 35));
    }
}

/// Keep the test racks unrouted. Legacy fixtures have an all-ones metadata
/// tail, while the probe requires zero delays and disabled network settings.
pub(crate) fn profile_fixture(tail: u8) -> Vec<u8> {
    let mut bytes = asio_link_core::oas::Profile::empty().bytes().to_vec();
    for rack in bytes
        .as_chunks_mut::<{ asio_link_core::oas::RECORD_SIZE }>()
        .0
    {
        // Four header words and two 64×64 matrices of 32-bit route levels.
        rack[asio_link_core::oas::METADATA..].fill(tail);
    }
    bytes
}
