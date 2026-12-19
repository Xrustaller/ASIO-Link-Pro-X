use asio_link_core::{wdm::*, LegacyDeviceLayout};
#[test]
fn packet_reference() {
    for line in include_str!("wdm.txt").lines() {
        let mut fields = line.split_whitespace();
        let direction = if fields.next() == Some("write") {
            Direction::Write
        } else {
            Direction::Read
        };
        let mut num = || fields.next().unwrap().parse::<u32>().unwrap();
        let count = num();
        let connected = num() != 0;
        let flag = num();
        let mode = num();
        let offsets: Vec<_> = (0..count as i32).map(|i| i - 8).collect();
        let mut packet = Packet::new(
            LegacyDeviceLayout::from_settings(count, 32 / count).unwrap(),
            1024,
        )
        .unwrap();
        let req = Request {
            direction,
            frames: 256,
            rate: 48000,
            timestamp: 0x1122334455667788,
            flag,
            mode,
            strict: true,
            offsets: &offsets,
        };
        let mut called = false;
        let outcome = packet
            .exchange(req, connected, |_| {
                called = true;
                Some(RESPONSE)
            })
            .unwrap();
        let deferred = direction == Direction::Read && flag != 0 && mode == 0;
        assert_eq!(called, connected && !deferred);
        assert_eq!(
            outcome,
            if !connected {
                Outcome::Missing
            } else if deferred {
                Outcome::Deferred
            } else {
                Outcome::Complete
            }
        );
        let mut expected = [0u8; HEADER];
        for part in fields {
            let (i, x) = part.split_once(':').unwrap();
            let pos = i.parse::<usize>().unwrap() * 4;
            expected[pos..pos + 4].copy_from_slice(&x.parse::<u32>().unwrap().to_le_bytes());
        }
        assert_eq!(&packet.bytes()[..HEADER], &expected, "{}", line);
    }
}
#[test]
fn response_codes() {
    let mut packet = Packet::new(LegacyDeviceLayout::SixteenStereo, 1024).unwrap();
    let req = || Request {
        direction: Direction::Write,
        frames: 256,
        rate: 48000,
        timestamp: 1,
        flag: 0,
        mode: 0,
        strict: false,
        offsets: &[0; 16],
    };
    assert_eq!(packet.exchange(req(), true, |_| None), Ok(Outcome::Failed));
    assert_eq!(packet.status(15), Some(0x80000064));
    assert_eq!(
        packet.exchange(req(), true, |b| {
            b[0x1c8] = 5;
            Some(RESPONSE)
        }),
        Ok(Outcome::Reported(5))
    );
    assert_eq!(packet.status(0), Some(0x80000066));
    assert_eq!(
        packet.exchange(req(), true, |b| {
            b[0x1c8] = 0;
            b[0x50c] = 1;
            Some(0)
        }),
        Ok(Outcome::Short)
    );
    assert!(packet.changed());
    packet.exchange(req(), false, |_| unreachable!()).unwrap();
    assert!(!packet.changed());
}

#[test]
fn latency_frames_preserve_sign_and_truncate() {
    use asio_link_core::oas::Profile;
    let mut raw = vec![0u8; 5 * 0x8128];
    for (i, b) in raw.chunks_exact_mut(0x8128).enumerate() {
        for (j, val) in [0x404a7f_u32, 0x8128, (i + 1) as u32, 256]
            .iter()
            .enumerate()
        {
            b[j * 4..j * 4 + 4].copy_from_slice(&val.to_le_bytes());
        }
        b[0x80a8..0x80b0].copy_from_slice(&25f64.to_le_bytes());
        b[0x8120..0x8128].copy_from_slice(&(-1.25f64).to_le_bytes());
    }
    let p = Profile::parse(raw.clone()).unwrap();
    let a = p.wdm_offsets(2, 44100).unwrap();
    let b = p.wdm_offsets(3, 44100).unwrap();
    assert_eq!((a[0], b[0], a[15], b[15]), (-1102, 1102, 55, -55));
    raw[0x8128 + 0x80a8..0x8128 + 0x80b0].copy_from_slice(&f64::NAN.to_le_bytes());
    assert!(Profile::parse(raw).unwrap().wdm_offsets(2, 48000).is_none());
}
