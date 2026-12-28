use super::*;
use std::rc::Rc;
use windows::Win32::Foundation::E_FAIL;

fn hint(rate: u32, channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        nSamplesPerSec: rate,
        nChannels: channels,
        ..Default::default()
    }
}

#[test]
fn float_mix_can_use_a_pcm_only_device_at_the_same_rate() {
    for rate in [44_100, 48_000, 96_000] {
        for (tag, bits, valid) in [
            (1, 16, 16),
            (0xfffe, 24, 24),
            (0xfffe, 32, 24),
            (0xfffe, 32, 32),
        ] {
            let wave = negotiate(&hint(rate, 2), |fmt| {
                assert!(fmt.nSamplesPerSec == rate && fmt.nChannels == 2);
                if fmt.wFormatTag == tag && fmt.wBitsPerSample == bits {
                    let layout = unsafe { Layout::parse(fmt).unwrap() };
                    if layout.valid == valid && layout.format != Format::F32 {
                        return S_OK;
                    }
                }
                AUDCLNT_E_UNSUPPORTED_FORMAT
            })
            .unwrap();
            let layout = unsafe { Layout::parse(&wave.Format).unwrap() };
            assert_eq!(layout.rate, rate);
            assert_eq!(layout.stride, bits as usize / 4);
            assert_eq!(layout.valid, valid);
            let mut packet = vec![0; layout.stride];
            layout.encode(&[0.5, -0.75], &mut packet);
            let mut pair = [0.; 2];
            layout.decode(&packet, &mut pair);
            assert_eq!(pair, [0.5, -0.75]);
        }
    }
}

#[test]
fn keep_mono_and_skip_unsupported_rates_and_inexact_matches() {
    let wave = negotiate(&hint(96_000, 1), |fmt| {
        assert!(fmt.nChannels == 1 && fmt.nBlockAlign == fmt.wBitsPerSample / 8);
        if fmt.nSamplesPerSec == 44_100 && fmt.wFormatTag == 3 {
            S_OK
        } else {
            S_FALSE
        }
    })
    .unwrap();
    let layout = unsafe { Layout::parse(&wave.Format).unwrap() };
    assert_eq!(layout.rate, 44_100);
    assert_eq!(layout.channels, 1);
    assert_eq!(layout.format, Format::F32);
    let fail = negotiate(&hint(48_000, 2), |_| S_FALSE);
    assert_eq!(fail.err().unwrap().code(), AUDCLNT_E_UNSUPPORTED_FORMAT);
}

#[test]
fn busy_or_forbidden_output_never_changes_mode_or_claims_a_new_client() {
    for code in [
        AUDCLNT_E_DEVICE_IN_USE,
        AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
        AUDCLNT_E_DEVICE_INVALIDATED,
        E_FAIL,
    ] {
        let mut probes = 0;
        let result = negotiate(&hint(48_000, 2), |_| {
            probes += 1;
            code
        });
        assert_eq!(result.err().unwrap().code(), code);
        assert_eq!(probes, 1);
        let init = initialize(
            (),
            100_000,
            48_000,
            |_, _| Err(code.into()),
            |_| panic!(),
            || panic!(),
        );
        assert_eq!(init.unwrap_err().code(), code);
    }
}

#[test]
fn aligned_retry_releases_first_client_and_rounds_once_to_nearest_tick() {
    let original = Rc::new(1);
    let first_client = Rc::downgrade(&original);
    let mut calls = Vec::new();
    let result = initialize(
        original,
        100_000,
        44_100,
        |client, ticks| {
            calls.push((**client, ticks));
            Err(AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED.into())
        },
        |_| Ok(448),
        || {
            assert!(first_client.upgrade().is_none());
            Ok(Rc::new(2))
        },
    );
    assert_eq!(
        result.unwrap_err().code(),
        AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED
    );
    // The aligned 448-frame period at 44.1 kHz rounds to 101,587 ticks of 100 ns.
    assert_eq!(calls, [(1, 100_000), (2, 101_587)]);
}

#[test]
fn exclusive_event_needs_the_entire_packet() {
    assert_eq!(render_padding(Access::Exclusive, || panic!()).unwrap(), 0);
    assert_eq!(render_padding(Access::Shared, || Ok(41)).unwrap(), 41);
    assert!(render_padding(Access::Shared, || Err(E_FAIL.into())).is_err());
}
