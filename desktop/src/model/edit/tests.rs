use super::*;

fn drag(mixer: &mut App, from: Pin, to: Pin) {
    mixer.begin(from, None, (0, 0));
    mixer.drop_at(Some(to));
}

#[test]
fn moving_either_end_of_a_wire_preserves_gain_and_is_one_undo_step() {
    let mut mixer = App::new();
    let input = Pin(SPEAKERS_IN, 0);
    let host = Pin(HOST_IN, 0);
    drag(&mut mixer, host, input);
    mixer.edit(120);
    let original = mixer.selected.unwrap();
    for (from, to, expected) in [
        (input, Pin(DRIVER_IN, 1), [Pin(DRIVER_IN, 1), host]),
        (host, Pin(HOST_OUT, 2), [input, Pin(HOST_OUT, 2)]),
    ] {
        mixer.begin(from, Some(original), (0, 0));
        mixer.drop_at(Some(to));
        let moved = mixer.selected.unwrap();
        assert_eq!(ends(moved), expected);
        assert_eq!(moved.level, 120);
        assert_eq!(mixer.routes, [moved]);
        mixer.undo();
        assert_eq!(mixer.routes, [original]);
    }
}

#[test]
fn one_to_one_mapping_preserves_adjusted_levels_and_other_banks() {
    let mut mixer = App::new();
    let input = Pin(DRIVER_IN, 0);
    drag(&mut mixer, input, Pin(HOST_IN, 0));
    mixer.edit(120);
    let adjusted = mixer.selected.unwrap();
    drag(&mut mixer, input, Pin(HOST_OUT, 3));
    let other = mixer.selected.unwrap();
    mixer.map(1, 0, false);
    assert_eq!(mixer.routes.len(), 3);
    assert!(mixer.routes.contains(&adjusted) && mixer.routes.contains(&other));
    mixer.map(1, 0, true);
    assert_eq!(mixer.routes, [other]);
    mixer.undo();
    assert!(mixer.routes.contains(&adjusted));
}

#[test]
fn branch_input_to_outputs_without_replacing_the_feed() {
    let mut mixer = App::new();
    let input = Pin(DRIVER_IN, 0);
    let bus = Pin(HOST_IN, 3);
    drag(&mut mixer, input, bus);
    mixer.edit(128);
    let feed = mixer.selected.unwrap();
    let base = mixer.encode(false).unwrap();
    for target in [Pin(DRIVER_OUT, 0), Pin(DRIVER_OUT, 1), Pin(MIX_OUT, 5)] {
        let before = mixer.routes.clone();
        drag(&mut mixer, input, target);
        assert!(mixer.routes.contains(&feed), "lost DRIVER IN -> HOST IN");
        assert!(before.iter().all(|route| mixer.routes.contains(route)));
        let branch = mixer.selected.unwrap();
        assert_eq!(ends(branch), [target, bus]);
        assert_eq!(branch.level, 256);
        mixer.edit(64);
        drag(&mut mixer, input, target);
        assert_eq!(mixer.selected.unwrap().level, 64);
        assert_eq!(mixer.routes.len(), before.len() + 1);
    }
    let disk = mixer.encode(false).unwrap();
    let mut restored = App::new();
    restored.restore_tool(&disk);
    assert_eq!(restored.routes, mixer.routes);
    for _ in 0..6 {
        mixer.undo();
    }
    assert!(mixer.profile.bytes() == base);
}

#[test]
fn shared_input_and_returns_survive_reverse_drags_and_duplicate_moves() {
    let mut mixer = App::with_profile(Profile::empty(), None);
    let speakers = Pin(SPEAKERS_IN, 14);
    let mic = Pin(DRIVER_IN, 0);
    let bus = Pin(HOST_IN, 14);
    let out = Pin(DRIVER_OUT, 0);
    drag(&mut mixer, mic, bus);
    drag(&mut mixer, speakers, mic);
    let feed = mixer.selected.unwrap();
    assert_eq!(ends(feed), [speakers, bus]);
    drag(&mut mixer, speakers, out);
    let monitor = mixer.selected.unwrap();
    assert_eq!(ends(monitor), [out, bus]);
    assert!(mixer
        .routes
        .iter()
        .any(|route| ends(*route) == [out, Pin(HOST_OUT, 0)]));
    let before = mixer.encode(false).unwrap();
    drag(&mut mixer, out, speakers);
    assert_eq!(mixer.selected, Some(monitor));
    mixer.begin(bus, Some(monitor), (0, 0));
    mixer.drop_at(Some(Pin(HOST_OUT, 0)));
    assert!(mixer.profile.bytes() == before);
    mixer.undo();
    assert!(mixer.profile.legacy_outputs());
    assert!(mixer.routes.contains(&feed));
    drag(&mut mixer, out, speakers);
    assert!(mixer.profile.bytes() == before);
    mixer.edit(-1);
    assert!(mixer.routes.contains(&feed) && !mixer.routes.contains(&monitor));
    mixer.undo();
    assert!(mixer.profile.bytes() == before);
}

#[test]
fn ambiguous_feed_needs_a_selection_and_hidden_channels_are_ignored() {
    let mut mixer = App::new();
    mixer.channels = 64;
    let speakers = Pin(SPEAKERS_IN, 31);
    let out = Pin(DRIVER_OUT, 1);
    drag(&mut mixer, speakers, Pin(HOST_IN, 31));
    drag(&mut mixer, Pin(HOST_OUT, 63), speakers);
    let selected = mixer.selected.take().unwrap();
    drag(&mut mixer, speakers, out);
    assert_eq!(mixer.routes.len(), 2);
    assert!(!mixer.note.is_empty());
    mixer.selected = Some(selected);
    drag(&mut mixer, speakers, out);
    assert_eq!(ends(mixer.selected.unwrap()), [out, Pin(HOST_OUT, 63)]);
    mixer.channels = 32;
    mixer.selected = Some(selected);
    drag(&mut mixer, speakers, out);
    assert_eq!(ends(mixer.selected.unwrap()), [out, Pin(HOST_IN, 31)]);
    assert_eq!(mixer.routes.len(), 4);
}

#[test]
fn fan_out_in_each_auxiliary_rack_uses_only_its_own_host_bus() {
    let mut mixer = App::new();
    mixer.prefs.network = true;
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    mixer.channels = 64;
    for (rack, channel) in [(4, 1), (6, 63), (8, 15)] {
        mixer.show_pair(rack).unwrap();
        let bus = Pin(HOST_OUT, channel);
        drag(&mut mixer, Pin(AUX_IN, channel), bus);
        drag(&mut mixer, Pin(AUX_IN, channel), Pin(AUX_OUT, channel));
        assert_eq!(ends(mixer.selected.unwrap()), [Pin(AUX_OUT, channel), bus]);
    }
    let disk = mixer.encode(false).unwrap();
    mixer.restore_tool(&disk);
    for (rack, channel) in [(8, 15), (4, 1), (6, 63)] {
        mixer.show_pair(rack).unwrap();
        assert_eq!(mixer.routes.len(), 2);
        for group in [4, 5] {
            assert!(mixer
                .routes
                .iter()
                .any(|route| ends(*route) == [Pin(group, channel), Pin(HOST_OUT, channel)]));
        }
    }
}

#[test]
#[ignore = "isolated mock ASIO delay edit benchmark"]
fn measure_wdm_delay_step() {
    use std::{hint::black_box, time::Instant};
    let mut mixer = App::new();
    mixer.live = Some(crate::live::Live::simulated(mixer.profile.clone()));
    let knob = Knob {
        group: SPEAKERS_IN,
        pair: Some(0),
        y: 0,
        initial: 0.,
    };
    let mut baseline = [0; 7];
    let mut edited = [0; 7];
    for (before, after) in baseline.iter_mut().zip(&mut edited) {
        for (optimized, elapsed) in [(false, before), (true, after)] {
            let original = mixer.profile.bytes().as_ptr();
            let start = Instant::now();
            for iteration in 0..4000 {
                let value = black_box((iteration % 51) as f64);
                if optimized {
                    mixer.write_knob(knob, value);
                } else {
                    mixer.profile = Profile::parse(mixer.knob_bytes(knob, value)).unwrap();
                    mixer
                        .live
                        .as_ref()
                        .unwrap()
                        .stream()
                        .update(mixer.profile.clone())
                        .unwrap();
                }
            }
            *elapsed = start.elapsed().as_nanos() / 4000;
            if optimized {
                assert_eq!(mixer.profile.bytes().as_ptr(), original);
            }
            assert_eq!(mixer.delay(SPEAKERS_IN, 0), (3999 % 51) as f64);
            assert!(!mixer.live.as_ref().unwrap().rejected);
        }
    }
    for (optimized, mut started) in [(false, baseline), (true, edited)] {
        started.sort_unstable();
        println!("WDM optimized={optimized} ns/step {started:?}");
    }
}
