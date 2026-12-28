use super::*;

#[inline(never)]
pub(super) fn driver_panel_tab_change_keeps_primary_rack() {
    windows_tab_keeps_the_live_primary_rack();
    for rack in [6, 8] {
        let mut mixer = App::new();
        mixer.prefs.looper = rack == LOOPER_TAB;
        mixer.prefs.net2 = rack == NETWORK2_TAB;
        mixer.map(4, 0, false);
        mixer.show_pair(rack).unwrap();
        mixer.map(5, 1, false);
        mixer.show_pair(NETWORK_TAB).unwrap();
        let original = mixer.encode(false).unwrap();
        let primary = mixer.profile.clone();
        mixer.live = Some(live::Live::simulated(primary.clone()));
        let previous = STATE.replace(Some(mixer));
        // A modal ASIO panel can process shared settings while Live is on
        // the stack of devices::control instead of in the application model.
        devices::control(|_| {
            app(|mixer| {
                assert!(mixer.switching && mixer.live.is_none());
                mixer.prefs.network = false;
                mixer.sync_tabs();
            });
            Ok(())
        })
        .unwrap();
        let mut mixer = STATE.replace(previous).unwrap();
        assert_eq!((mixer.rack, mixer.preview), (4, Some(rack)));
        assert!(mixer.profile.bytes() == primary.bytes());
        mixer.parameter(SPEAKERS_IN, Some(0), 11.);
        for group in [4, 5] {
            assert!(mixer.profile.group(group) == primary.group(group));
        }
        mixer.undo();
        assert!(mixer.encode(false).unwrap() == original);
        assert_eq!((mixer.rack, mixer.preview), (4, Some(rack)));

        // Returning from an unrelated control operation with every tab already
        // hidden must not cancel a drag on the main rack.
        mixer.prefs.looper = false;
        mixer.prefs.net2 = false;
        mixer.sync_tabs();
        mixer.knob = Some(Knob {
            group: SPEAKERS_IN,
            pair: Some(0),
            initial: mixer.delay(SPEAKERS_IN, 0),
            y: 0,
        });
        assert!(mixer.turn(24));
        let previous = STATE.replace(Some(mixer));
        devices::control(|_| Ok(())).unwrap();
        let mut mixer = STATE.replace(previous).unwrap();
        assert!(mixer.knob.is_some());
        mixer.finish_turn(true);
        assert!(mixer.encode(false).unwrap() == original);
    }
}

#[inline(never)]
fn windows_tab_keeps_the_live_primary_rack() {
    let mut mixer = App::new();
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    for rack in [6, 8, 4] {
        mixer.show_pair(rack).unwrap();
        mixer.map(4, 0, false);
    }
    mixer
        .assign_windows(
            WINDOWS_IN,
            0,
            Some(asio_link_host::wasapi::Endpoint {
                id: "fixture".into(),
                name: "USB".into(),
                channels: 1,
                rate: 48000,
            }),
        )
        .unwrap();
    mixer.begin(Pin(WINDOWS_IN, 0), None, (0, 0));
    mixer.drop_at(Some(Pin(HOST_IN, 12)));
    let saved = mixer.encode(false).unwrap();
    let devices = mixer.windows.clone();
    let undo = mixer.undo.len();
    // Install the probe only after the offline edits. A visual tab switch
    // must not open endpoints or swap NETWORK records in the live graph.
    mixer.live = Some(live::Live::simulated(mixer.profile.clone()));
    for id in [8, WINDOWS_TAB, 4, 6, WINDOWS_TAB] {
        mixer.show_pair(id).unwrap();
        assert_eq!((mixer.rack, mixer.tab()), (4, id));
        assert_eq!(mixer.preview, matches!(id, 6 | 8).then_some(id));
        assert_eq!(mixer.windows, devices);
        assert_eq!(mixer.encode(false).unwrap(), saved);
        assert_eq!(mixer.undo.len(), undo);
        assert_eq!(
            mixer.live.as_ref().unwrap().stream().windows_status(),
            Default::default()
        );
        assert_eq!(mixer.editable_group(WINDOWS_IN), id == WINDOWS_TAB);
        assert_eq!(mixer.editable_group(4), id == 4);
    }
}
