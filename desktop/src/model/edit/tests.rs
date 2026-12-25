use super::*;

fn drag(a: &mut App, from: Pin, to: Pin) {
    a.begin(from, None, (0, 0));
    a.drop_at(Some(to));
}

#[test]
fn moving_either_end_of_a_wire_preserves_gain_and_is_one_undo_step() {
    let mut a = App::new();
    let input = Pin(2, 0);
    let host = Pin(6, 0);
    drag(&mut a, host, input);
    a.edit(120);
    let original = a.selected.unwrap();
    for (from, to, expected) in [
        (input, Pin(1, 1), [Pin(1, 1), host]),
        (host, Pin(7, 2), [input, Pin(7, 2)]),
    ] {
        a.begin(from, Some(original), (0, 0));
        a.drop_at(Some(to));
        let moved = a.selected.unwrap();
        assert_eq!(ends(moved), expected);
        assert_eq!(moved.level, 120);
        assert_eq!(a.routes, [moved]);
        a.undo();
        assert_eq!(a.routes, [original]);
    }
}

#[test]
fn one_to_one_mapping_preserves_adjusted_levels_and_other_banks() {
    let mut a = App::new();
    let input = Pin(1, 0);
    drag(&mut a, input, Pin(6, 0));
    a.edit(120);
    let adjusted = a.selected.unwrap();
    drag(&mut a, input, Pin(7, 3));
    let other = a.selected.unwrap();
    a.map(1, 0, false);
    assert_eq!(a.routes.len(), 3);
    assert!(a.routes.contains(&adjusted) && a.routes.contains(&other));
    a.map(1, 0, true);
    assert_eq!(a.routes, [other]);
    a.undo();
    assert!(a.routes.contains(&adjusted));
}

#[test]
fn branch_input_to_outputs_without_replacing_the_feed() {
    let mut a = App::new();
    let input = Pin(1, 0);
    let bus = Pin(6, 3);
    drag(&mut a, input, bus);
    a.edit(128);
    let feed = a.selected.unwrap();
    let base = a.encode(false).unwrap();
    for target in [Pin(DRIVER_OUT, 0), Pin(DRIVER_OUT, 1), Pin(3, 5)] {
        let before = a.routes.clone();
        drag(&mut a, input, target);
        assert!(a.routes.contains(&feed), "lost DRIVER IN -> HOST IN");
        assert!(before.iter().all(|r| a.routes.contains(r)));
        let branch = a.selected.unwrap();
        assert_eq!(ends(branch), [target, bus]);
        assert_eq!(branch.level, 256);
        a.edit(64);
        drag(&mut a, input, target);
        assert_eq!(a.selected.unwrap().level, 64);
        assert_eq!(a.routes.len(), before.len() + 1);
    }
    let disk = a.encode(false).unwrap();
    let mut restored = App::new();
    restored.restore_tool(&disk);
    assert_eq!(restored.routes, a.routes);
    for _ in 0..6 {
        a.undo();
    }
    assert!(a.profile.bytes() == base);
}

#[test]
fn shared_input_and_returns_survive_reverse_drags_and_duplicate_moves() {
    let mut a = App::with_profile(Profile::empty(), None);
    let speakers = Pin(2, 14);
    let mic = Pin(1, 0);
    let bus = Pin(6, 14);
    let out = Pin(DRIVER_OUT, 0);
    drag(&mut a, mic, bus);
    drag(&mut a, speakers, mic);
    let feed = a.selected.unwrap();
    assert_eq!(ends(feed), [speakers, bus]);
    drag(&mut a, speakers, out);
    let monitor = a.selected.unwrap();
    assert_eq!(ends(monitor), [out, bus]);
    assert!(a.routes.iter().any(|r| ends(*r) == [out, Pin(7, 0)]));
    let before = a.encode(false).unwrap();
    drag(&mut a, out, speakers);
    assert_eq!(a.selected, Some(monitor));
    a.begin(bus, Some(monitor), (0, 0));
    a.drop_at(Some(Pin(7, 0)));
    assert!(a.profile.bytes() == before);
    a.undo();
    assert!(a.profile.legacy_outputs());
    assert!(a.routes.contains(&feed));
    drag(&mut a, out, speakers);
    assert!(a.profile.bytes() == before);
    a.edit(-1);
    assert!(a.routes.contains(&feed) && !a.routes.contains(&monitor));
    a.undo();
    assert!(a.profile.bytes() == before);
}

#[test]
fn ambiguous_feed_needs_a_selection_and_hidden_channels_are_ignored() {
    let mut a = App::new();
    a.channels = 64;
    let speakers = Pin(2, 31);
    let out = Pin(DRIVER_OUT, 1);
    drag(&mut a, speakers, Pin(6, 31));
    drag(&mut a, Pin(7, 63), speakers);
    let selected = a.selected.take().unwrap();
    drag(&mut a, speakers, out);
    assert_eq!(a.routes.len(), 2);
    assert!(!a.note.is_empty());
    a.selected = Some(selected);
    drag(&mut a, speakers, out);
    assert_eq!(ends(a.selected.unwrap()), [out, Pin(7, 63)]);
    a.channels = 32;
    a.selected = Some(selected);
    drag(&mut a, speakers, out);
    assert_eq!(ends(a.selected.unwrap()), [out, Pin(6, 31)]);
    assert_eq!(a.routes.len(), 4);
}

#[test]
fn fan_out_in_each_auxiliary_rack_uses_only_its_own_host_bus() {
    let mut a = App::new();
    a.prefs.network = true;
    a.prefs.looper = true;
    a.prefs.net2 = true;
    a.channels = 64;
    for (rack, i) in [(4, 1), (6, 63), (8, 15)] {
        a.show_pair(rack).unwrap();
        let bus = Pin(7, i);
        drag(&mut a, Pin(4, i), bus);
        drag(&mut a, Pin(4, i), Pin(5, i));
        assert_eq!(ends(a.selected.unwrap()), [Pin(5, i), bus]);
    }
    let disk = a.encode(false).unwrap();
    a.restore_tool(&disk);
    for (rack, i) in [(8, 15), (4, 1), (6, 63)] {
        a.show_pair(rack).unwrap();
        assert_eq!(a.routes.len(), 2);
        for g in [4, 5] {
            assert!(a.routes.iter().any(|r| ends(*r) == [Pin(g, i), Pin(7, i)]));
        }
    }
}

#[test]
#[ignore = "isolated mock ASIO delay edit benchmark"]
fn measure_wdm_delay_step() {
    use std::{hint::black_box, time::Instant};
    let mut a = App::new();
    a.live = Some(crate::live::Live::simulated(a.profile.clone()));
    let k = Knob {
        group: 2,
        pair: Some(0),
        y: 0,
        initial: 0.,
    };
    let mut baseline = [0; 7];
    let mut edited = [0; 7];
    for (before, after) in baseline.iter_mut().zip(&mut edited) {
        for (optimized, elapsed) in [(false, before), (true, after)] {
            let original = a.profile.bytes().as_ptr();
            let start = Instant::now();
            for i in 0..4000 {
                let value = black_box((i % 51) as f64);
                if optimized {
                    a.write_knob(k, value);
                } else {
                    a.profile = Profile::parse(a.knob_bytes(k, value)).unwrap();
                    a.live
                        .as_ref()
                        .unwrap()
                        .stream()
                        .update(a.profile.clone())
                        .unwrap();
                }
            }
            *elapsed = start.elapsed().as_nanos() / 4000;
            if optimized {
                assert_eq!(a.profile.bytes().as_ptr(), original);
            }
            assert_eq!(a.delay(2, 0), (3999 % 51) as f64);
            assert!(!a.live.as_ref().unwrap().rejected);
        }
    }
    for (optimized, mut t) in [(false, baseline), (true, edited)] {
        t.sort_unstable();
        println!("WDM optimized={optimized} ns/step {t:?}");
    }
}
