use super::*;
use asio_link_host::i18n::{self, Language};

fn port(id: &str, name: &str, channels: usize) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: name.into(),
        channels,
        rate: 48000,
    }
}

fn inventory(input: bool) -> Result<Vec<Endpoint>, String> {
    Ok(if input {
        vec![
            port("mic", "Studio Mic (USB Audio)", 1),
            port("line", "USB Line In", 2),
        ]
    } else {
        vec![
            port("speaker", "Speakers (Realtek Audio)", 2),
            port("usb", "Headphones (USB Audio)", 2),
        ]
    })
}

#[test]
fn choices_number_duplicate_names_even_when_case_variants_interleave_by_id() {
    let mut list = DeviceList::default();
    list.refresh(Ok(vec![
        port("c", "USB", 2),
        port("b", "usb", 2),
        port("a", "USB", 2),
    ]));
    let [first, second, other] = list.choices.as_slice() else {
        panic!("expected three devices");
    };
    assert_eq!(first.port.id, "a");
    assert!(first.label.starts_with("#1  USB"));
    assert_eq!(second.port.id, "c");
    assert!(second.label.starts_with("#2  USB"));
    assert_eq!(other.port.id, "b");
    assert!(other.label.starts_with("usb"));
}

#[test]
fn choices_preserve_ids_and_offline_slots_across_refresh() {
    let first = port("a", "USB", 1);
    let second = port("b", "USB", 1);
    let mut list = DeviceList::default();
    list.refresh(Ok(vec![second.clone(), first.clone(), second.clone()]));
    assert_eq!(list.choices.len(), 2);
    assert_ne!(list.choices[0].label, list.choices[1].label);
    list.select(3, 2).unwrap();
    assert_eq!(list.slots[3].as_ref(), Some(&second));
    assert_eq!(list.options(0).count(), 1);
    list.select(0, 1).unwrap();
    assert_eq!(list.slots[0].as_ref(), Some(&first));
    list.refresh(Err("offline".into()));
    assert_eq!(list.options(0).count(), 1);
    assert_eq!(list.options(1).count(), 0);
    assert!(list
        .options(3)
        .next()
        .unwrap()
        .label
        .contains(tr!(WINDOWS_UNAVAILABLE)));
    list.select(0, 0).unwrap();
    assert_eq!(list.slots[0], None);
    list.refresh(Ok(vec![first, port("b", "New name", 1)]));
    assert_eq!(list.options(0).count(), 1);
    assert!(list
        .options(3)
        .any(|choice| choice.label.contains("New name")));
    assert_eq!(list.slots[3], Some(second));
    let mut unknown = port("b", "USB", 2);
    unknown.rate = 0;
    list.refresh(Ok(vec![unknown]));
    assert_eq!(list.choices[0].label, "USB");
    assert_eq!(list.slots[3].as_ref().unwrap().channels, 1);
    list.refresh(Ok(vec![port("b", "USB", 2)]));
    assert_eq!(list.slots[3].as_ref().unwrap().channels, 2);
}

#[test]
fn exclusive_mode_follows_the_selected_output_only() {
    let mut model = App::new();
    model.windows.outputs[1] = Some(port("usb", "Headphones (USB Audio)", 2));
    model.windows.exclusive_outputs[1] = true;
    let mut draft = DeviceDraft::new(&model);
    draft.lists[CAPTURE].refresh(inventory(true));
    draft.lists[PLAYBACK].refresh(Err("offline".into()));
    assert_eq!(draft.plan(&model).unwrap(), model.windows);
    draft.lists[PLAYBACK].refresh(inventory(false));
    draft.select(PLAYBACK, 1, 1).unwrap();
    assert!(draft.warning(&draft.plan(&model).unwrap()).is_none());
    draft.select(CAPTURE, 1, 1).unwrap();
    assert!(draft.plan(&model).unwrap().exclusive_outputs[1]);
    draft.select(PLAYBACK, 1, 2).unwrap();
    let replaced = draft.plan(&model).unwrap();
    assert_eq!(replaced.outputs[1].as_ref().unwrap().id, "speaker");
    assert!(!replaced.exclusive_outputs[1]);
    draft.select(PLAYBACK, 1, 1).unwrap();
    assert!(draft.plan(&model).unwrap().exclusive_outputs[1]);
    draft.select(PLAYBACK, 1, 2).unwrap();
    assert!(!draft.plan(&model).unwrap().exclusive_outputs[1]);
    draft.exclusive_outputs[1] = true;
    assert!(draft
        .warning(&draft.plan(&model).unwrap())
        .unwrap()
        .contains(tr!(WINDOWS_EXCLUSIVE_CONFIRM)));
    draft.select(PLAYBACK, 1, 0).unwrap();
    assert!(!draft.plan(&model).unwrap().exclusive_outputs[1]);
}

#[test]
#[ignore = "hidden Win32 dialog with a synthetic Windows device inventory"]
fn windows_devices_dialog_offline() {
    let original_language = i18n::language();
    let previous = STATE.replace(Some(App::new()));
    let baseline = app(|model| {
        model
            .assign_windows(WINDOWS_IN, 2, Some(port("missing", "USB Interface", 2)))
            .unwrap();
        model.begin(Pin(WINDOWS_IN, 4), None, (0, 0));
        model.drop_at(Some(Pin(HOST_IN, 0)));
        assert_eq!(model.windows.routes.len(), 1);
        model.undo.clear();
        model.windows.clone()
    });
    for (lang, file) in [
        ("ru", "windows-devices-ru.bmp"),
        ("en", "windows-devices-en.bmp"),
    ] {
        i18n::set_language(Language::from_code(lang).unwrap());
        let picker = dialog::Picker::new(inventory);
        let data = dialog::template();
        unsafe {
            let win = CreateDialogIndirectParamW(
                None,
                data.as_ptr().cast(),
                None,
                Some(dialog::dialog),
                LPARAM((&raw const picker) as isize),
            )
            .unwrap();
            assert!(!IsWindowVisible(win).as_bool());
            let get = |id, msg| SendDlgItemMessageW(win, id, msg, WPARAM(0), LPARAM(0)).0;
            let select = |id, index| {
                let result = SendDlgItemMessageW(win, id, CB_SETCURSEL, WPARAM(index), LPARAM(0));
                assert_eq!(result.0, index as isize);
                let command = WPARAM(id as usize | ((CBN_SELCHANGE as usize) << u16::BITS));
                SendMessageW(win, WM_COMMAND, Some(command), None);
            };
            // Pin the dialog ID contract independently of the template builder.
            for id in 10..=17 {
                assert_eq!(get(id, CB_GETCOUNT), if id == 12 { 4 } else { 3 });
            }
            let enabled = |id| IsWindowEnabled(GetDlgItem(Some(win), id).unwrap()).as_bool();
            for id in 20..=23 {
                assert!(!enabled(id));
                assert_eq!(get(id, BM_GETCHECK), 0);
            }
            select(10, 1);
            SendDlgItemMessageW(win, 10, CB_SETCURSEL, WPARAM(0), LPARAM(0));
            let cancel = WPARAM(10 | ((CBN_CLOSEUP as usize) << u16::BITS));
            SendMessageW(win, WM_COMMAND, Some(cancel), None);
            assert_eq!(get(11, CB_GETCOUNT), 3);
            select(10, 1);
            select(14, 1);
            assert!(enabled(20));
            get(20, BM_CLICK);
            assert_eq!(get(20, BM_GETCHECK), 1);
            select(14, 0);
            assert!(!enabled(20));
            assert_eq!(get(20, BM_GETCHECK), 0);
            select(14, 1);
            select(17, 1);
            get(23, BM_CLICK);
            assert_eq!(get(11, CB_GETCOUNT), 2);
            assert_eq!(get(15, CB_GETCOUNT), 1);
            SendDlgItemMessageW(win, 3, BM_CLICK, WPARAM(0), LPARAM(0));
            assert_eq!(get(10, CB_GETCURSEL), 1);
            assert_eq!(get(12, CB_GETCURSEL), 2);
            assert_eq!(get(17, CB_GETCURSEL), 1);
            assert_eq!(get(23, BM_GETCHECK), 1);
            assert_eq!(app(|model| model.windows.clone()), baseline);
            if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
                crate::tests::capture(win, PathBuf::from(path).with_file_name(file), true);
            }
            select(12, 0);
            assert!(!picker
                .apply(|prompt| {
                    assert!(
                        prompt.contains(tr!(WINDOWS_REPLACE))
                            && prompt.contains(tr!(WINDOWS_FEEDBACK))
                            && prompt.contains(tr!(WINDOWS_EXCLUSIVE_CONFIRM))
                    );
                    false
                })
                .unwrap());
            assert_eq!(app(|model| model.windows.clone()), baseline);
            assert!(picker.apply(|_| true).unwrap());
            app(|model| {
                assert_eq!(model.tab(), WINDOWS_TAB);
                assert_eq!(model.undo.len(), 1);
                assert!(model.windows.routes.is_empty());
                assert_eq!(model.windows.outputs[3].as_ref().unwrap().id, "speaker");
                assert_eq!(model.windows.exclusive_outputs, [false, false, false, true]);
                model.undo();
                assert_eq!(model.windows, baseline);
            });
            assert!(picker
                .apply(|_| {
                    app(|model| model.path = Some("different.oas".into()));
                    true
                })
                .is_err());
            app(|model| {
                assert_eq!(model.windows, baseline);
                model.path = None;
            });
            DestroyWindow(win).unwrap();
        }
    }
    STATE.set(previous);
    i18n::set_language(original_language);
}
