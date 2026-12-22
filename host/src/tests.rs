use super::*;
use std::sync::Arc;
struct VadLog(Arc<Mutex<Vec<u32>>>);
impl vad::Port for VadLog {
    fn invoke(
        &mut self,
        code: u32,
        _: &mut [u8],
        _: bool,
    ) -> std::result::Result<usize, vad::Fault> {
        self.0.lock().unwrap().push(code);
        Ok(if code == vad::ATTACH { 12 } else { 0 })
    }
}
#[repr(C)]
struct Fake {
    vtable: *const Ptr,
    cb: *mut Callbacks,
    input: [[i16; 4]; 2],
    output: [[f32; 4]; 2],
    events: Vec<usize>,
    fail: usize,
}
unsafe fn device<'a>(p: Ptr, n: usize) -> &'a mut Fake {
    let d = &mut *p.cast::<Fake>();
    d.events.push(n);
    d
}
unsafe extern "system" fn release(p: Ptr) -> u32 {
    device(p, 2);
    0
}
unsafe extern "system" fn init(p: Ptr, _: Ptr) -> i32 {
    device(p, 3);
    1
}
unsafe extern "system" fn rate(p: Ptr, hz: *mut f64) -> i32 {
    device(p, 13);
    *hz = 48000.;
    0
}
unsafe extern "system" fn channels(p: Ptr, a: *mut i32, b: *mut i32) -> i32 {
    device(p, 9);
    *a = 1;
    *b = 1;
    0
}
unsafe extern "system" fn create(p: Ptr, b: *mut Buffer, n: i32, f: i32, c: *mut Callbacks) -> i32 {
    let d = device(p, 19);
    if n != 2 || f != 4 || (*b).input != 1 || (*b.add(1)).input != 0 || d.fail == 19 {
        return -997;
    }
    d.cb = c;
    for i in 0..2 {
        (*b).halves[i] = d.input[i].as_mut_ptr().cast();
        (*b.add(1)).halves[i] = d.output[i].as_mut_ptr().cast();
    }
    0
}
unsafe extern "system" fn info(p: Ptr, c: *mut Info) -> i32 {
    let d = device(p, 18);
    (*c).kind = if d.fail == 18 {
        99
    } else if (*c).input == 1 {
        16
    } else {
        19
    };
    0
}
unsafe extern "system" fn start(p: Ptr) -> i32 {
    let d = device(p, 7);
    if d.fail == 7 {
        return -999;
    }
    let cb = d.cb;
    ((*cb).switch)(0, 1);
    ((*cb).time)(null_mut(), 1, 1);
    0
}
unsafe extern "system" fn stop(p: Ptr) -> i32 {
    device(p, 8);
    0
}
unsafe extern "system" fn dispose(p: Ptr) -> i32 {
    device(p, 20).cb = null_mut();
    0
}
#[test]
fn lifecycle_and_mixed_sample_types() {
    unsafe extern "system" fn ready(p: Ptr) -> i32 {
        (*(p as *mut Fake)).events.push(23);
        -1000
    }
    let mut vt = [null_mut(); 24];
    vt[23] = ready as Ptr;
    for (i, ptr) in [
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
        vt[i] = ptr
    }
    for fail in [19, 18, 7, 0] {
        let mut d = Fake {
            vtable: vt.as_ptr(),
            cb: null_mut(),
            input: [[32767, 0, -32767, 0], [0, 32767, 0, -32767]],
            output: [[99.; 4]; 2],
            events: vec![],
            fail,
        };
        let ptr = (&raw mut d).cast();
        let mix = Matrix::new(vec![(0, 0, 0.5), (1, 0, 1.)]).unwrap();
        let result = unsafe { Session::attach(ptr, null_mut(), 4, 2, 2, mix) };
        match fail {
            19 => {
                assert!(matches!(result, Err(Error::Driver(19, -997))));
                assert_eq!(d.events, [3, 13, 9, 19, 2]);
            }
            18 => {
                assert!(matches!(result, Err(Error::Unsupported(99))));
                assert_eq!(d.events, [3, 13, 9, 19, 18, 20, 2]);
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
                assert_eq!(d.events, [3, 13, 9, 19, 18, 18, 7, 20, 2]);
            }
            _ => {
                let mut session = result.unwrap();
                assert_eq!(session.sample_rate(), 48000.);
                assert_eq!(session.physical_channels(), [1, 1]);
                session.start().unwrap();
                session.start().unwrap();
                assert_eq!(session.blocks(), 2);
                assert_eq!(d.output, [[0.5, 0., -0.5, 0.], [0., 0.5, 0., -0.5]]);
                unsafe { ((*d.cb).rate)(44100.) };
                assert!(session.reset_requested());
                session.stop().unwrap();
                drop(session);
                assert_eq!(d.events, [3, 13, 9, 19, 18, 18, 7, 23, 8, 20, 2]);
            }
        }
    }
    probe::check_tool();
}

#[test]
fn overrun_uses_exact_period_and_keeps_counters() {
    use std::time::Duration;
    let mut timing = bridge::Timing::default();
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
        rack[0x8010..].fill(tail);
    }
    bytes
}
