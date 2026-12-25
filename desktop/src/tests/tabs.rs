use super::*;

#[inline(never)]
pub(super) fn driver_panel_tab_change_keeps_primary_rack() {
    for rack in [6, 8] {
        let mut a = App::new();
        a.prefs.looper = rack == 6;
        a.prefs.net2 = rack == 8;
        a.map(4, 0, false);
        a.show_pair(rack).unwrap();
        a.map(5, 1, false);
        a.show_pair(4).unwrap();
        let original = a.encode(false).unwrap();
        let primary = a.profile.clone();
        a.live = Some(live::Live::simulated(primary.clone()));
        let previous = STATE.replace(Some(a));
        // A modal ASIO panel can process shared settings while Live is on
        // the stack of devices::control instead of in the application model.
        devices::control(|_| {
            app(|a| {
                assert!(a.switching && a.live.is_none());
                a.prefs.network = false;
                a.sync_tabs();
            });
            Ok(())
        })
        .unwrap();
        let mut a = STATE.replace(previous).unwrap();
        assert_eq!((a.rack, a.preview), (4, Some(rack)));
        assert!(a.profile.bytes() == primary.bytes());
        a.parameter(2, Some(0), 11.);
        for g in [4, 5] {
            assert!(a.profile.group(g) == primary.group(g));
        }
        a.undo();
        assert!(a.encode(false).unwrap() == original);
        assert_eq!((a.rack, a.preview), (4, Some(rack)));

        // Returning from an unrelated control operation with every tab already
        // hidden must not cancel a drag on the main rack.
        a.prefs.looper = false;
        a.prefs.net2 = false;
        a.sync_tabs();
        a.knob = Some(Knob {
            group: 2,
            pair: Some(0),
            initial: a.delay(2, 0),
            y: 0,
        });
        assert!(a.turn(24));
        let previous = STATE.replace(Some(a));
        devices::control(|_| Ok(())).unwrap();
        let mut a = STATE.replace(previous).unwrap();
        assert!(a.knob.is_some());
        a.finish_turn(true);
        assert!(a.encode(false).unwrap() == original);
    }
}
