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
fn choices_preserve_ids_and_offline_slots_across_refresh() {
    let a = port("a", "USB", 1);
    let b = port("b", "USB", 1);
    let mut list = List::default();
    list.refresh(Ok(vec![b.clone(), a.clone(), b.clone()]));
    assert_eq!(list.choices.len(), 2);
    assert_ne!(list.choices[0].label, list.choices[1].label);
    list.select(3, 2).unwrap();
    assert_eq!(list.slots[3].as_ref(), Some(&b));
    assert_eq!(list.options(0).count(), 1);
    list.select(0, 1).unwrap();
    assert_eq!(list.slots[0].as_ref(), Some(&a));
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
    list.refresh(Ok(vec![a, port("b", "New name", 1)]));
    assert_eq!(list.options(0).count(), 1);
    assert!(list.options(3).any(|p| p.label.contains("New name")));
    assert_eq!(list.slots[3], Some(b));
    let mut unknown = port("b", "USB", 2);
    unknown.rate = 0;
    list.refresh(Ok(vec![unknown]));
    assert_eq!(list.slots[3].as_ref().unwrap().channels, 1);
    list.refresh(Ok(vec![port("b", "USB", 2)]));
    assert_eq!(list.slots[3].as_ref().unwrap().channels, 2);
}

#[test]
#[ignore = "hidden Win32 dialog with a synthetic Windows device inventory"]
fn windows_devices_dialog_offline() {
    let original_language = i18n::language();
    let previous = STATE.replace(Some(App::new()));
    let baseline = app(|a| {
        a.assign_windows(WINDOWS_IN, 2, Some(port("missing", "USB Interface", 2)))
            .unwrap();
        a.begin(Pin(WINDOWS_IN, 4), None, (0, 0));
        a.drop_at(Some(Pin(6, 0)));
        assert_eq!(a.windows.routes.len(), 1);
        a.undo.clear();
        a.windows.clone()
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
                let command = WPARAM(id as usize | ((CBN_SELCHANGE as usize) << 16));
                SendMessageW(win, WM_COMMAND, Some(command), None);
            };
            for id in 10..=17 {
                assert_eq!(get(id, CB_GETCOUNT), if id == 12 { 4 } else { 3 });
            }
            select(10, 1);
            SendDlgItemMessageW(win, 10, CB_SETCURSEL, WPARAM(0), LPARAM(0));
            let cancel = WPARAM(10 | ((CBN_CLOSEUP as usize) << 16));
            SendMessageW(win, WM_COMMAND, Some(cancel), None);
            assert_eq!(get(11, CB_GETCOUNT), 3);
            select(10, 1);
            select(14, 1);
            select(17, 1);
            assert_eq!(get(11, CB_GETCOUNT), 2);
            assert_eq!(get(15, CB_GETCOUNT), 1);
            SendDlgItemMessageW(win, 3, BM_CLICK, WPARAM(0), LPARAM(0));
            assert_eq!(get(10, CB_GETCURSEL), 1);
            assert_eq!(get(12, CB_GETCURSEL), 2);
            assert_eq!(get(17, CB_GETCURSEL), 1);
            assert_eq!(app(|a| a.windows.clone()), baseline);
            if let Some(path) = std::env::var_os("ASIO_PREVIEW") {
                crate::tests::capture(win, PathBuf::from(path).with_file_name(file), true);
            }
            select(12, 0);
            assert!(!picker
                .apply(|prompt| {
                    assert!(
                        prompt.contains(tr!(WINDOWS_REPLACE))
                            && prompt.contains(tr!(WINDOWS_FEEDBACK))
                    );
                    false
                })
                .unwrap());
            assert_eq!(app(|a| a.windows.clone()), baseline);
            assert!(picker.apply(|_| true).unwrap());
            app(|a| {
                assert_eq!(a.tab(), WINDOWS_TAB);
                assert_eq!(a.undo.len(), 1);
                assert!(a.windows.routes.is_empty());
                assert_eq!(a.windows.outputs[3].as_ref().unwrap().id, "speaker");
                a.undo();
                assert_eq!(a.windows, baseline);
            });
            assert!(picker
                .apply(|_| {
                    app(|a| a.path = Some("different.oas".into()));
                    true
                })
                .is_err());
            app(|a| {
                assert_eq!(a.windows, baseline);
                a.path = None;
            });
            DestroyWindow(win).unwrap();
        }
    }
    STATE.set(previous);
    i18n::set_language(original_language);
}
