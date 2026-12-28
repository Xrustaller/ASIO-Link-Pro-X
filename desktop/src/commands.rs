use super::*;
pub(super) unsafe fn discard(win: HWND) -> bool {
    !app(|model| model.dirty())
        || confirm(win, asio_link_host::tr!(CONTINUE_WITHOUT_SAVING_CHANGES))
}

pub(super) unsafe fn file(win: HWND, mode: Action) {
    let save = mode != Action::Open;
    if mode != Action::SaveAs && !discard(win) {
        return;
    }
    let mut path_buffer = vec![0u16; PATH_BUFFER_UNITS];
    let filter: Vec<_> = if mode == Action::Create {
        asio_link_host::tr!(FILTER_OAS_ONLY)
    } else if save {
        asio_link_host::tr!(FILTER_OAS_PROFILE)
    } else {
        asio_link_host::tr!(FILTER_PROFILE_OR_SESSION)
    }
    .encode_utf16()
    .collect();
    let title = HSTRING::from(if mode == Action::Create {
        asio_link_host::tr!(CREATE_PROFILE)
    } else if save {
        asio_link_host::tr!(SAVE_A_NEW_COPY)
    } else {
        asio_link_host::tr!(OPEN_PROFILE_OR_SESSION)
    });
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: win,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(path_buffer.as_mut_ptr()),
        nMaxFile: path_buffer.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | OFN_HIDEREADONLY
            | if save {
                OFN_NOTESTFILECREATE
            } else {
                OFN_FILEMUSTEXIST
            },
        lpstrTitle: PCWSTR(title.as_ptr()),
        ..Default::default()
    };
    let ok = if save {
        GetSaveFileNameW(&mut dialog)
    } else {
        GetOpenFileNameW(&mut dialog)
    };
    if !ok.as_bool() {
        return;
    }
    let length = path_buffer
        .iter()
        .position(|&x| x == 0)
        .unwrap_or(path_buffer.len());
    let mut path = PathBuf::from(OsString::from_wide(&path_buffer[..length]));
    if save && path.extension().is_none() {
        // Win32 filter indices start at one. ALP is the second Save As format.
        path.set_extension(if dialog.nFilterIndex == 2 {
            "ALP"
        } else {
            "OAS"
        });
    }
    if let Err(e) = app(|model| {
        match mode {
            Action::Create => model.create_profile(&path),
            Action::SaveAs => model.save_copy(&path),
            _ => model.load(&path),
        }
        .map(|_| {
            profiles::remember(model);
            daw::saved(model);
        })
    }) {
        alert(win, &e)
    }
}

use theme::popup as menu;
pub(super) unsafe fn action(win: HWND, act: Action) {
    use Action::*;
    if app(|model| model.switching || (model.live.is_some() && matches!(act, Create | Source))) {
        return;
    }
    match act {
        ResetNetwork | ResetAsio | Devices | Record | Net(_) => devices::handle(win, act),
        Flow => app(|model| {
            model.flow = !model.flow;
            model.hover_pin = None;
        }),
        Audio => live::toggle(win),
        Tool => tool::show(win),
        Update => updates::open(win),
        Rack(id) => {
            if let Err(e) = app(|model| model.show_pair(id)) {
                alert(win, &e)
            }
        }
        Profiles => profiles::choose(win),
        Open | Create | SaveAs => file(win, act),
        Save => {
            if app(|model| model.path.is_none()) {
                file(win, SaveAs)
            } else if app(|model| model.dirty())
                && confirm(
                    win,
                    &app(|model| asio_link_host::local_format!(FMT_SAVE_CHANGES_TO, model.label())),
                )
            {
                if let Err(e) = app(|model| model.save_current().map(|_| daw::saved(model))) {
                    alert(win, &e)
                }
            }
        }
        Undo => app(|model| model.undo()),
        Delete => app(|model| model.edit(asio_link_core::oas::DISCONNECTED)),
        List => {
            let (routes, names): (Vec<_>, Vec<_>) = app(|model| {
                model
                    .available_routes()
                    .map(|route| (route, route_text(route, model.rack, model.wdm_width())))
                    .unzip()
            });
            if let Some(i) = menu(win, names) {
                app(|model| {
                    model.selected = Some(routes[i]);
                })
            }
        }
        Source => {
            let width = app(|model| model.wdm_width());
            let mut labels = TEST_SOURCES
                .map(|group| name(group, NETWORK_TAB).to_owned())
                .to_vec();
            labels.push(asio_link_host::tr!(DISABLE_TEST).into());
            if let Some(bank) = menu(win, labels) {
                let source = if bank == TEST_SOURCES.len() {
                    None
                } else if let Some(channel) = menu(
                    win,
                    (0..PROBE_CHANNELS)
                        .map(|source| src_label(Some(bank * PROBE_CHANNELS + source), width))
                        .collect(),
                ) {
                    Some(bank * PROBE_CHANNELS + channel)
                } else {
                    return;
                };
                app(|model| {
                    model.note.clear();
                    model.source = source;
                    model.measure()
                })
            }
        }
        Delay(AUX_IN, _) => (),
        Master(_) | Gain | Delay(..) => parameter::ask(win, act),
        Map(group, bank) => {
            if let Some(i) = menu(
                win,
                vec![
                    asio_link_host::tr!(ADD_1_1_CONNECTIONS).into(),
                    asio_link_host::tr!(CLEAR_BANK).into(),
                ],
            ) {
                if i == 0 || confirm(win, asio_link_host::tr!(CLEAR_ALL_ROUTES_IN_THIS_BANK)) {
                    app(|model| model.map(group, bank, i == 1))
                }
            }
        }
    }
    let _ = InvalidateRect(Some(win), None, false);
}

pub(super) unsafe fn close_window(win: HWND) -> bool {
    if app(|model| model.dirty()) && !confirm(win, asio_link_host::tr!(EXIT_WITHOUT_SAVING)) {
        return false;
    }
    if app(|model| model.live.is_some()) {
        live::stop(win)
    }
    tool::close();
    if app(|model| {
        if let Some(pending) = &mut model.finalizing {
            pending.closing = true;
            model.switching = true;
            true
        } else {
            false
        }
    }) {
        let _ = InvalidateRect(Some(win), None, false);
        return true;
    }
    let _ = DestroyWindow(win);
    true
}
