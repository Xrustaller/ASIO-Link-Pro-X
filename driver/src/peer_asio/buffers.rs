//! ASIO double-buffer transfers. Every path uses the same callback sequence.
use super::*;
use asio_link_host::{
    asio_message::RESET_REQUEST,
    multi::{Block, ClientAudio},
};

// IASIO uses 1 for an input and 0 for an output. The negotiated widths
// and the channel masks both store inputs first.
pub(super) fn channel_side(widths: [i32; 2], input: i32, index: i32) -> Option<usize> {
    let side = match input {
        1 => 0,
        0 => 1,
        _ => return None,
    };
    (0..widths[side]).contains(&index).then_some(side)
}

pub(super) fn valid_descriptors(descriptors: &[Descriptor], widths: [i32; 2]) -> bool {
    let mut used = [0u64; 2];
    for (position, descriptor) in descriptors.iter().enumerate() {
        let Some(side) = channel_side(widths, descriptor.input, descriptor.index) else {
            return false;
        };
        // Most requests fit the OAS mask. Larger custom layouts need a
        // duplicate check beyond channel 64 without allocating another mask.
        if descriptor.index >= u64::BITS as i32 {
            if descriptors[..position]
                .iter()
                .any(|other| other.input == descriptor.input && other.index == descriptor.index)
            {
                return false;
            }
            continue;
        }
        let bit = 1u64 << descriptor.index;
        if used[side] & bit != 0 {
            return false;
        }
        used[side] |= bit;
    }
    true
}

pub(super) fn allocate_lanes(descriptors: &mut [Descriptor], frames: usize) -> Vec<Lane> {
    let mut lanes = Vec::with_capacity(descriptors.len());
    for descriptor in descriptors.iter() {
        lanes.push(Lane {
            input: descriptor.input == 1,
            index: descriptor.index as usize,
            data: std::array::from_fn(|_| vec![0.; frames]),
        });
    }
    // Publish the pointers only after all allocations have succeeded.
    // These halves stay allocated until disposeBuffers joins the worker.
    for (descriptor, lane) in descriptors.iter_mut().zip(&mut lanes) {
        descriptor.halves = lane.data.each_mut().map(|half| half.as_mut_ptr().cast());
    }
    lanes
}

// The DAW can open sparse buffers in any order. Address each plane by its channel.
fn plane(channel: usize, frames: usize) -> std::ops::Range<usize> {
    let start = channel * frames;
    start..start + frames
}

impl Buffers {
    pub(super) unsafe fn process_ipc(
        &mut self,
        block: Block,
        audio: ClientAudio<'_>,
        rate: f64,
        clock: &ClockState,
    ) -> bool {
        match audio {
            ClientAudio::Mixed(input, output) => self.process_lanes(
                block,
                rate,
                clock,
                |channel, samples| {
                    samples.copy_from_slice(&input[plane(channel, samples.len())]);
                },
                |channel, samples| {
                    output[plane(channel, samples.len())].copy_from_slice(samples);
                },
            ),
            ClientAudio::Direct(input, mut output) => self.process_lanes(
                block,
                rate,
                clock,
                |channel, samples| input.read(channel, samples),
                |channel, samples| output.write(channel, samples),
            ),
        }
    }

    pub(super) unsafe fn process_embedded(
        &mut self,
        block: Block,
        input: &[f64],
        output: &mut [f64],
        rate: f64,
        clock: &ClockState,
    ) -> bool {
        // Fold in the same silent contributions as IPC to normalize signed
        // zero. The hardware mix may already contain other clients' audio.
        self.process_lanes(
            block,
            rate,
            clock,
            |channel, samples| {
                let source = &input[plane(channel, samples.len())];
                for (destination, sample) in samples.iter_mut().zip(source) {
                    *destination = *sample + 0.;
                }
            },
            |channel, samples| {
                let mix = &mut output[plane(channel, samples.len())];
                for (destination, sample) in mix.iter_mut().zip(samples) {
                    *destination += *sample + 0.;
                }
            },
        )
    }

    unsafe fn process_lanes(
        &mut self,
        block: Block,
        rate: f64,
        clock: &ClockState,
        read: impl Fn(usize, &mut [f64]),
        mut write: impl FnMut(usize, &[f64]),
    ) -> bool {
        if !clock.run.load(SeqCst) || !(0..=1).contains(&block.half) {
            return false;
        }
        if block.reset {
            if let Some(message) = self.message {
                message(RESET_REQUEST, 0, null_mut(), null_mut());
            }
        }
        let half = block.half as usize;
        for lane in &mut self.lanes {
            let samples = &mut lane.data[half];
            if lane.input {
                read(lane.index, samples);
            } else {
                samples.fill(0.);
            }
        }
        // The DAW may query getSamplePosition inside the buffer switch.
        // Publish the new clock and release its lock before entering the DAW.
        *clock.now.lock().unwrap() = (block.position, block.timestamp);
        Self::switch(self.timed, self.plain, block, rate);
        for lane in self.lanes.iter().filter(|lane| !lane.input) {
            write(lane.index, &lane.data[half]);
        }
        true
    }

    unsafe fn switch(timed: Option<Switch>, plain: Option<Plain>, block: Block, rate: f64) {
        if let Some(callback) = timed {
            // ASIOTime, including its reserved words and zeroed timeCode.
            // The first two u64s are reserved. Swapping the halves below writes
            // ASIO's high-word-first timestamps into the little-endian buffer.
            let mut time = [0u64; 20];
            time[2] = 1f64.to_bits();
            time[3] = block.timestamp.rotate_left(32);
            time[4] = block.position.rotate_left(32);
            time[5] = rate.to_bits();
            time[6] = 0b111; // System time, sample position and sample rate are valid.
            callback(time.as_mut_ptr().cast(), block.half, block.direct);
        } else if let Some(callback) = plain {
            callback(block.half, block.direct);
        }
    }
}

#[test]
fn embedded_sparse_buffers_match_ipc() {
    thread_local! {
        static LANES: std::cell::Cell<[[*mut f64; 2]; 2]> =
            const { std::cell::Cell::new([[null_mut(); 2]; 2]) };
    }
    unsafe extern "system" fn copy_half(half: i32, _: i32) {
        let [src, dst] = LANES.get();
        std::ptr::copy_nonoverlapping(src[half as usize], dst[half as usize], 4);
    }
    let clock = ClockState {
        now: Mutex::new((0, 0)),
        latency: Mutex::new([0, 0]),
        run: AtomicBool::new(true),
    };
    let mut buffers = Buffers {
        rate: None,
        message: None,
        plain: Some(copy_half),
        timed: None,
        lanes: vec![
            Lane {
                input: true,
                index: 1,
                data: [vec![0.; 4], vec![0.; 4]],
            },
            Lane {
                input: false,
                index: 0,
                data: [vec![0.; 4], vec![0.; 4]],
            },
        ],
    };
    let ptrs = |lane: &mut Lane| lane.data.each_mut().map(|v| v.as_mut_ptr());
    LANES.set([ptrs(&mut buffers.lanes[0]), ptrs(&mut buffers.lanes[1])]);
    for half in [0, 1] {
        let block = Block {
            sequence: 1,
            half,
            reset: false,
            direct: 1,
            timestamp: 123,
            position: 456,
        };
        let src = [0.; 4]
            .into_iter()
            .chain([-0., 0.5, -1., half as f64])
            .collect::<Vec<_>>();
        let mut ipc = [0.; 8];
        let mut dst = [0.25; 8];
        unsafe {
            assert!(buffers.process_ipc(block, ClientAudio::Mixed(&src, &mut ipc), 48000., &clock));
            assert!(buffers.process_embedded(block, &src, &mut dst, 48000., &clock));
        }
        assert_eq!(dst, ipc.map(|x| 0.25 + x));
        assert_eq!(buffers.lanes[0].data[half as usize][0].to_bits(), 0);
        assert_eq!(*clock.now.lock().unwrap(), (456, 123));
    }
    LANES.set([[null_mut(); 2]; 2]);
}

#[test]
fn validate_each_direction_against_its_own_channel_count() {
    let lane = |input, index| Descriptor {
        input,
        index,
        halves: [null_mut(); 2],
    };
    let requested = [lane(1, 0), lane(0, 0), lane(0, 64), lane(1, 1)];
    assert!(valid_descriptors(&requested, [2, 65]));
    assert!(!valid_descriptors(&requested, [1, 65]));
    assert!(!valid_descriptors(&requested, [2, 64]));
    for index in [0, 63, 64] {
        assert!(!valid_descriptors(
            &[lane(0, index), lane(0, index)],
            [0, 65]
        ));
    }
    assert!(!valid_descriptors(&[lane(2, 0)], [1, 1]));
    assert!(!valid_descriptors(&[lane(1, -1)], [1, 1]));
}
