use super::*;

#[test]
fn only_short_realtime_waits_get_a_bounded_wake_margin() {
    for (remaining, delay) in [
        (0, 0),
        (500, 500),
        (501, 201),
        (2000, 1700),
        (2999, 2699),
        (3000, 3000),
        (5000, 5000),
    ] {
        assert_eq!(
            timer_delay(Duration::from_micros(remaining), false),
            Duration::from_micros(delay)
        );
    }
}

#[test]
fn published_return_does_not_need_the_following_event() {
    // Use a full timer wait with no early wake-up. The client was
    // preempted between FINISHED and SetEvent while we armed the timer.
    let peer = Peer::new(2, 1024, 48000., None).unwrap();
    let pipe = &peer.pipe;
    pipe.put(CLAIM, CLAIM_ACTIVE);
    pipe.put(FINISHED, 1);
    let waiting = &peer.return_wait;
    assert!(waiting.wait(pipe, 1, Instant::now(), false, 0));
    assert!(waiting.wait(pipe, 1, Instant::now(), true, 0));
    let expired = Instant::now() - Duration::from_secs(1);
    assert!(!waiting.wait(pipe, 1, expired, false, 0));
}

#[test]
fn delayed_done_event_cannot_acknowledge_the_next_block() {
    let mut peer = Peer::new(2, 32, 48000., None).unwrap();
    let mut client = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
    let mut output = [0.; 64];
    let publish = |peer: &mut Peer, value| {
        peer.publish(&[value; 64], None, Callback::default(), None);
    };
    let respond = |client: &mut Remote| {
        assert!(client
            .process(|_, input, out| out.copy_from_slice(input))
            .unwrap());
    };

    publish(&mut peer, 0.75);
    respond(&mut client);
    // FINISHED can be consumed without draining the corresponding event.
    assert!(!peer.collect(Instant::now(), &mut output, None, None));
    assert_eq!(output, [0.75; 64]);
    output.fill(0.);
    publish(&mut peer, 0.5);
    assert!(peer.collect(Instant::now(), &mut output, None, None));
    assert_eq!(output, [0.; 64]);
    respond(&mut client);
    publish(&mut peer, 0.25);
    respond(&mut client);
    assert!(!peer.collect(Instant::now(), &mut output, None, None));
    assert_eq!(output, [0.25; 64]);
}

#[test]
fn submillisecond_returns_without_a_timer_use_the_original_deadline() {
    let peer = Peer::new(2, 64, 96000., None).unwrap();
    let pipe = &peer.pipe;
    let budget = return_budget(64, 96000.);
    let fallback = ReturnWait::Realtime {
        budget,
        timer: None,
    };
    // The client publishes FINISHED before signalling the auto-reset event.
    // A sub-ms timeout must still observe that publication without a timer.
    pipe.put(CLAIM, CLAIM_ACTIVE);
    pipe.put(FINISHED, 1);
    assert!(fallback.wait(pipe, 1, Instant::now(), false, 0));
    assert!(fallback.wait(pipe, 1, Instant::now(), true, 0));

    pipe.put(CLAIM, CLAIM_PAUSED);
    assert!(!fallback.wait(pipe, 1, Instant::now(), false, 0));
    pipe.put(CLAIM, CLAIM_ACTIVE);
    assert!(!fallback.wait(pipe, 2, Instant::now(), true, 0));
    signal(&pipe.done);
    assert!(!fallback.wait(pipe, 2, Instant::now() - budget, true, 0));
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&pipe.done), 0) },
        WAIT_OBJECT_0
    );
}

#[test]
fn short_timer_advance_is_scoped_to_the_late_peer_and_resets_on_return() {
    for (us, expected) in [
        (0, 0),
        (29, 29),
        (30, 30),
        (31, 30),
        (330, 30),
        (333, 33),
        (500, 200),
        (501, 201),
        (3000, 3000),
    ] {
        assert_eq!(
            timer_delay(Duration::from_micros(us), true),
            Duration::from_micros(expected)
        );
    }
    let mut peer = Peer::new(2, 64, 96000., None).unwrap();
    let mut client = Remote::open(peer.key, 2, 64, 96000., &direct_profile(2)).unwrap();
    let mut output = [0.; 128];
    assert!(!peer.missed_last_return);
    peer.publish(&[0.; 128], None, Callback::default(), None);
    assert!(peer.collect(
        Instant::now() - Duration::from_secs(1),
        &mut output,
        None,
        None
    ));
    assert!(peer.missed_last_return);
    assert!(client.process(|_, _, dst| dst.fill(1.)).unwrap());
    peer.publish(&[0.; 128], None, Callback::default(), None);
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
        windows::Win32::Foundation::WAIT_TIMEOUT
    );
    assert!(client.process(|_, _, dst| dst.fill(0.25)).unwrap());
    assert!(!peer.collect(Instant::now(), &mut output, None, None));
    assert!(!peer.missed_last_return);
    assert_eq!(output, [0.25; 128]);
}

#[test]
fn late_input_never_replays_or_starves_a_ready_primary() {
    let profile = direct_profile(2);
    let mut input = Peer::new(2, 64, 96000., None).unwrap();
    input.to_input = true;
    let mut source = Remote::open(input.key, 2, 64, 96000., &profile).unwrap();
    let mut primary = Peer::new(2, 64, 96000., None).unwrap();
    primary.primary = true;
    let mut daw = Remote::open(primary.key, 2, 64, 96000., &profile).unwrap();
    let expired = Instant::now() - Duration::from_secs(1);
    for i in 0..5 {
        let mut mix = [0.; 128];
        mix[0] = 0.5;
        input.publish(&mix, None, Callback::default(), None);
        if i == 4 {
            assert!(source.process(|_, _, out| out[64] = 0.25).unwrap());
        }
        assert_eq!(
            input.collect_input(expired, &mut mix, None, None, true),
            i != 4
        );
        primary.publish(&mix, None, Callback::default(), None);
        assert!(daw.process(|_, src, out| out.copy_from_slice(src)).unwrap());
        let mut out = [0.; 128];
        assert!(!primary.collect(expired, &mut out, None, None));
        assert_eq!([out[0], out[64]], [0.5, if i == 4 { 0.25 } else { 0. }]);
        if i == 2 {
            // Advance during primary work. The next request gets the full budget.
            assert!(source.process(|_, _, out| out[64] = 1.).unwrap());
        }
        input.check_input_recovery(expired);
        assert_eq!(input.input_misses, [1, 2, 0, 1, 0][i]);
        if matches!(i, 0 | 1 | 3) {
            assert!(source.process(|_, _, out| out[64] = 1.).unwrap());
        }
    }
    input.input_misses = 2;
    source.pause();
    let mut mix = [0.; 128];
    input.publish(&mix, None, Callback::default(), None);
    assert!(!input.collect_input(expired, &mut mix, None, None, true));
    assert_eq!(input.input_misses, 0);
    source.enable().unwrap();
    input.publish(&mix, None, Callback::default(), None);
    assert!(input.collect_input(expired, &mut mix, None, None, false));
    assert_eq!(input.input_misses, 0);
}

#[test]
fn primary_slot_checks_are_bounded_and_reset_on_a_new_request() {
    let mut peer = Peer::new(2, 32, 48000., None).unwrap();
    peer.primary = true;
    let mut daw = Remote::open(peer.key, 2, 32, 48000., &direct_profile(2)).unwrap();
    let mut output = [0.; 64];
    let expired = Instant::now() - Duration::from_secs(1);
    let meta = Callback::default();
    peer.publish(&[0.75; 64], None, meta, None);
    assert!(peer.collect(expired, &mut output, None, None));
    let sequence = peer.sequence;
    let input = [0.25; 64];
    signal(&peer.pipe.done);
    // Keep the admission window open independently of test scheduling.
    let start = Instant::now() + Duration::from_secs(1);
    for pass in 1..=64 {
        peer.publish(&input, None, meta, None);
        peer.retry_primary(start, &input, meta);
        assert_eq!(peer.busy_checks, pass.min(3));
        assert_eq!(peer.sequence, sequence);
        assert!(peer.collect(Instant::now(), &mut output, None, None));
    }
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
        WAIT_OBJECT_0
    );
    // An exhausted polling allowance must not prevent an immediate retry
    // if the old request finishes during the following callback.
    peer.publish(&input, None, meta, None);
    assert!(daw.process(|_, _, out| out.fill(0.75)).unwrap());
    peer.retry_primary(start, &input, meta);
    assert_eq!(peer.sequence, sequence + 1);
    assert_eq!(peer.busy_checks, 0);
    assert!(daw.process(|_, src, out| out.copy_from_slice(src)).unwrap());
    assert!(!peer.collect(expired, &mut output, None, None));
    assert_eq!(output, input);
}

#[test]
fn slot_checks_respect_the_original_cutoff_and_long_buffers() {
    let peer = Peer::new(2, 32, 48000., None).unwrap();
    peer.pipe.put(CLAIM, CLAIM_ACTIVE);
    let mut checks = 0;
    let short = return_budget(32, 48000.);
    let long = return_budget(256, 48000.);
    let past = Instant::now() - Duration::from_secs(1);
    let future = Instant::now() + Duration::from_secs(1);
    assert!(!deadline::slot_released(
        &peer.pipe,
        1,
        short,
        past,
        &mut checks
    ));
    assert!(!deadline::slot_released(
        &peer.pipe,
        1,
        long,
        future,
        &mut checks
    ));
    assert_eq!(checks, 0);
    peer.pipe.put(CLAIM, CLAIM_PAUSED);
    assert!(!deadline::slot_released(
        &peer.pipe,
        1,
        short,
        future,
        &mut checks
    ));
}

#[test]
fn primary_catching_up_during_a_block_gets_only_the_current_input() {
    let mut peer = Peer::new(2, 64, 96000., None).unwrap();
    peer.primary = true;
    let mut daw = Remote::open(peer.key, 2, 64, 96000., &direct_profile(2)).unwrap();
    let expired = Instant::now() - Duration::from_secs(2);
    let mut out = [0.125; 128];
    peer.publish(&[0.75; 128], None, Callback::default(), None);
    assert!(peer.collect(expired, &mut out, None, None));

    let meta = Callback {
        half: 1,
        direct: 1,
        stamp: 812,
        position: 64,
    };
    let input = [0.25; 128];
    peer.publish(&input, None, meta, None);
    peer.retry_primary(Instant::now(), &input, meta);
    assert_eq!(peer.sequence, 1);
    assert!(daw.process(|_, src, dst| dst.copy_from_slice(src)).unwrap());

    // Use a generous test budget so scheduling cannot decide eligibility.
    peer.return_wait = ReturnWait::Realtime {
        budget: Duration::from_secs(1),
        timer: None,
    };
    peer.retry_primary(Instant::now() - Duration::from_millis(101), &input, meta);
    assert_eq!(peer.sequence, 1);
    peer.retry_primary(Instant::now(), &input, meta);
    assert_eq!(peer.sequence, 2);
    assert!(daw
        .process(|block, src, dst| {
            assert_eq!(
                (block.half, block.direct, block.timestamp, block.position),
                (1, 1, 812, 64)
            );
            assert_eq!(src, input);
            dst.copy_from_slice(src);
        })
        .unwrap());
    peer.retry_primary(Instant::now(), &input, meta);
    assert_eq!(peer.sequence, 2);
    assert!(!peer.collect(expired, &mut out, None, None));
    assert_eq!(out, [0.375; 128]);
}

#[test]
fn primary_retry_respects_cancellation_and_the_shared_deadline() {
    let mut peer = Peer::new(2, 64, 48000., Some(0)).unwrap();
    let mut daw = Remote::open(peer.key, 2, 64, 48000., &direct_profile(2)).unwrap();
    let meta = Callback::default();
    let mut out = [0.125; 128];
    let input = [0.5; 128];
    let expired = Instant::now() - Duration::from_secs(2);
    for cancelled in [true, false] {
        peer.return_wait = ReturnWait::Fixed(Duration::ZERO);
        peer.primary = true;
        peer.publish(&input, None, meta, None);
        assert!(peer.collect(expired, &mut out, None, None));
        peer.publish(&input, None, meta, None);
        let sequence = peer.sequence;
        if cancelled {
            daw.pause();
            daw.enable().unwrap();
        } else {
            assert!(daw.process(|_, _, dst| dst.fill(0.75)).unwrap());
        }
        peer.retry_primary(Instant::now(), &input, meta);
        assert_eq!(peer.sequence, sequence);
        peer.return_wait = ReturnWait::Realtime {
            budget: Duration::from_secs(1),
            timer: None,
        };
        peer.primary = false;
        peer.retry_primary(Instant::now(), &input, meta);
        assert_eq!(peer.sequence, sequence);
        peer.primary = true;
        peer.retry_primary(Instant::now(), &input, meta);
        assert_eq!(peer.sequence, sequence + u64::from(!cancelled));
        signal(&peer.pipe.done);
        assert!(peer.collect(expired, &mut out, None, None));
        assert_eq!(out, [0.125; 128]);
        assert_eq!(
            unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
            WAIT_OBJECT_0
        );
    }
}

#[test]
fn stalled_primary_does_not_count_pause_or_disconnect_as_another_miss() {
    let profile = direct_profile(2);
    for disconnect in [false, true] {
        let mut peer = Peer::new(2, 64, 48000., None).unwrap();
        peer.primary = true;
        let mut daw = Some(Remote::open(peer.key, 2, 64, 48000., &profile).unwrap());
        let mut out = [0.125; 128];
        let expired = Instant::now() - Duration::from_secs(1);
        peer.publish(&[0.75; 128], None, Callback::default(), None);
        assert!(peer.collect(expired, &mut out, None, None));
        let outstanding = peer.sequence;

        // No more requests or waits while the primary owns the only slot.
        signal(&peer.pipe.done);
        for _ in 0..32 {
            peer.publish(&[0.5; 128], None, Callback::default(), None);
            assert!(peer.collect(Instant::now(), &mut out, None, None));
            assert_eq!(peer.sequence, outstanding);
        }
        assert_eq!(
            unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
            WAIT_OBJECT_0
        );

        // The client stops between the busy-slot check and collection.
        peer.publish(&[0.5; 128], None, Callback::default(), None);
        if disconnect {
            daw = None;
        } else {
            daw.as_mut().unwrap().pause();
        }
        assert!(!peer.collect(Instant::now(), &mut out, None, None));
        assert!(!peer.missed_last_return);
        assert_eq!(out, [0.125; 128]);

        let mut daw =
            daw.unwrap_or_else(|| Remote::reserve(peer.key, 2, 64, 48000., &profile).unwrap());
        daw.enable().unwrap();
        peer.publish(&[0.25; 128], None, Callback::default(), None);
        assert!(daw.process(|_, src, dst| dst.copy_from_slice(src)).unwrap());
        assert!(!peer.collect(expired, &mut out, None, None));
        assert_eq!(out, [0.375; 128]);
    }
}

#[test]
fn stalled_input_never_waits_again_for_an_unpublished_block() {
    let mut input = Peer::new(2, 256, 48000., None).unwrap();
    input.to_input = true;
    let mut remote = Remote::open(input.key, 2, 256, 48000., &direct_profile(2)).unwrap();
    let mut mix = [0.; 512];
    input.publish(&mix, None, Callback::default(), None);
    let sequence = input.sequence;
    let expired = Instant::now() - Duration::from_secs(1);
    assert!(input.collect_input(expired, &mut mix, None, None, true));

    // A live deadline and a stale auto-reset event make any accidental wait
    // observable without relying on elapsed time or scheduler precision.
    signal(&input.pipe.done);
    for _ in 0..32 {
        input.publish(&mix, None, Callback::default(), None);
        assert_eq!(input.sequence, sequence);
        assert!(input.collect_input(Instant::now(), &mut mix, None, None, true));
        input.check_input_recovery(Instant::now());
    }
    assert_eq!(
        unsafe { WaitForSingleObject(handle(&input.pipe.done), 0) },
        WAIT_OBJECT_0
    );
    assert!(remote.process(|_, _, out| out.fill(1.)).unwrap());
    input.check_input_recovery(Instant::now());
    assert_eq!(input.input_misses, 0);
    assert!(mix.iter().all(|&x| x == 0.));
    input.publish(&mix, None, Callback::default(), None);
    assert!(remote.process(|_, _, out| out.fill(0.25)).unwrap());
    assert!(!input.collect_input(expired, &mut mix, None, None, true));
    assert!(mix.iter().all(|&x| x == 0.25));
}

#[test]
fn recovery_probe_for_fresh_requests_shares_the_original_deadline() {
    let expired = Instant::now() - Duration::from_secs(1);
    for (rate, frames, interval) in [(96000., 64, 16u8), (48000., 256, 8)] {
        let mut input = Peer::new(2, frames, rate, None).unwrap();
        input.to_input = true;
        let mut remote = Remote::open(input.key, 2, frames, rate, &direct_profile(2)).unwrap();
        let mut mix = vec![0.; frames * 2];
        input.publish(&mix, None, Callback::default(), None);
        assert!(input.collect_input(expired, &mut mix, None, None, true));
        // A late return between callbacks frees the slot but must never
        // extend the next block's deadline or enter its mix.
        for i in 0..=interval * 2 {
            assert!(remote.process(|_, _, out| out.fill(1.)).unwrap());
            input.publish(&mix, None, Callback::default(), None);
            assert!(input.collect_input(expired, &mut mix, None, None, true));
            signal(&input.pipe.done);
            input.check_input_recovery(expired);
            assert_eq!(input.sequence, u64::from(i) + 2);
            assert_eq!(input.input_misses, deadline::INPUT_BACKOFF + i % interval);
            assert_eq!(
                unsafe { WaitForSingleObject(handle(&input.pipe.done), 0) },
                WAIT_OBJECT_0
            );
        }
        assert!(mix.iter().all(|&x| x == 0.));
    }
}

#[test]
fn realtime_peers_share_the_callback_budget() {
    for rate in [44100., 48000., 96000.] {
        for frames in [64, 128, 256, 512] {
            let period = Duration::from_secs_f64(frames as f64 / rate);
            let budget = return_budget(frames, rate);
            assert!(budget >= period / 2 && budget <= period - period / 5);
            let mut peer = Peer::new(2, frames, rate, None).unwrap();
            let mut audio = vec![0.; 2 * frames];
            peer.pipe.put(CLAIM, CLAIM_ACTIVE);
            peer.publish(&audio, None, Callback::default(), None);
            // Even a signalled event must not renew an exhausted deadline.
            signal(&peer.pipe.done);
            assert!(peer.collect(Instant::now() - period, &mut audio, None, None));
            assert_eq!(
                unsafe { WaitForSingleObject(handle(&peer.pipe.done), 0) },
                WAIT_OBJECT_0
            );
        }
    }
}
