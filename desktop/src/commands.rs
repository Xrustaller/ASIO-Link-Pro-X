use super::*;
pub(super) unsafe fn discard(win: HWND) -> bool {
    !app(|a| a.dirty()) || confirm(win, asio_link_host::tr!(CONTINUE_WITHOUT_SAVING_CHANGES))
}
pub(super) unsafe fn file(win: HWND, mode: Action) {
    let save = mode != Action::Open;
    if mode != Action::SaveAs && !discard(win) {
        return;
    }
    let mut buf = vec![0u16; 32768];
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
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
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
    let n = buf.iter().position(|&x| x == 0).unwrap_or(buf.len());
    let mut path = PathBuf::from(OsString::from_wide(&buf[..n]));
    if save && path.extension().is_none() {
        path.set_extension(if dialog.nFilterIndex == 2 {
            "ALP"
        } else {
            "OAS"
        });
    }
    if let Err(e) = app(|a| {
        match mode {
            Action::Create => a.create_profile(&path),
            Action::SaveAs => a.save_copy(&path),
            _ => a.load(&path),
        }
        .map(|_| {
            profiles::remember(a);
            daw::saved(a);
        })
    }) {
        alert(win, &e)
    }
}
use theme::popup as menu;
pub(super) unsafe fn action(win: HWND, act: Action) {
    use Action::*;
    if app(|a| a.switching || (a.live.is_some() && matches!(act, Create | Source))) {
        return;
    }
    match act {
        ResetNetwork | ResetAsio | Devices | Record | Net(_) => devices::handle(win, act),
        Flow => app(|a| {
            a.flow = !a.flow;
            a.hover_bus = None;
        }),
        Audio => live::toggle(win),
        Tool => tool::show(win),
        Update => updates::open(win),
        Rack(id) => {
            if let Err(e) = app(|a| a.show_pair(id)) {
                alert(win, &e)
            }
        }
        Profiles => profiles::choose(win),
        Open | Create | SaveAs => file(win, act),
        Save => {
            if app(|a| a.path.is_none()) {
                file(win, SaveAs)
            } else if app(|a| a.dirty())
                && confirm(
                    win,
                    &app(|a| asio_link_host::local_format!(FMT_SAVE_CHANGES_TO, a.label())),
                )
            {
                if let Err(e) = app(|a| a.save_current().map(|_| daw::saved(a))) {
                    alert(win, &e)
                }
            }
        }
        Undo => app(|a| a.undo()),
        Delete => app(|a| a.edit(-1)),
        List => {
            let names = app(|a| {
                a.routes
                    .iter()
                    .copied()
                    .map(|r| route_text(r, a.rack))
                    .collect::<Vec<_>>()
            });
            if let Some(i) = menu(win, names) {
                app(|a| {
                    let r = a.routes[i];
                    a.selected = Some(r);
                })
            }
        }
        Source => {
            if let Some(i) = menu(
                win,
                [
                    "ASIO IN",
                    "WDM IN",
                    "DAW OUT",
                    asio_link_host::tr!(DISABLE_TEST),
                ]
                .map(String::from)
                .to_vec(),
            ) {
                let n = if i == 3 {
                    None
                } else if let Some(j) =
                    menu(win, (0..32).map(|n| src_label(Some(i * 32 + n))).collect())
                {
                    Some(i * 32 + j)
                } else {
                    return;
                };
                app(|a| {
                    a.note.clear();
                    a.source = n;
                    a.measure()
                })
            }
        }
        Delay(4, _) => (),
        Master(_) | Gain | Delay(..) => parameter::ask(win, act),
        Map(g, k) => {
            if let Some(i) = menu(
                win,
                vec![
                    asio_link_host::tr!(ADD_1_1_CONNECTIONS).into(),
                    asio_link_host::tr!(CLEAR_BANK).into(),
                ],
            ) {
                if i == 0 || confirm(win, asio_link_host::tr!(CLEAR_ALL_ROUTES_IN_THIS_BANK)) {
                    app(|a| a.map(g, k, i == 1))
                }
            }
        }
    }
    let _ = InvalidateRect(Some(win), None, false);
}
pub(super) unsafe fn close_window(win: HWND) -> bool {
    if app(|a| a.dirty()) && !confirm(win, asio_link_host::tr!(EXIT_WITHOUT_SAVING)) {
        return false;
    }
    if app(|a| a.live.is_some()) {
        live::stop(win)
    }
    tool::close();
    if app(|a| {
        if let Some(pending) = &mut a.finalizing {
            pending.closing = true;
            a.switching = true;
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
