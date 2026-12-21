use super::*;
pub(super) unsafe fn clients(win: HWND) -> Result<(), String> {
    let mut items = vec![asio_link_host::tr!(ADD_APPLICATION).to_owned()];
    app(|a| {
        if let Some(l) = &a.live {
            for c in &l.clients {
                let state = match l.stream().peer_status(c.key) {
                    Some(1) => asio_link_host::tr!(RUNNING),
                    Some(2) => asio_link_host::tr!(DISCONNECTED),
                    Some(3) => asio_link_host::tr!(PAUSED),
                    Some(0) => asio_link_host::tr!(WAITING),
                    _ => asio_link_host::tr!(BUSY),
                };
                items.push(asio_link_host::local_format!(FMT_CLIENT_ROW, c.name, state))
            }
        }
    });
    let pick_new = items.len();
    items.push(asio_link_host::tr!(ADD_WITH_ANOTHER_PROFILE).into());
    let Some(i) = menu(win, items) else {
        return Ok(());
    };
    if i > 0 && i != pick_new {
        let (key, on) = app(|a| {
            let l = a.live.as_ref()?;
            let key = l.clients.get(i - 1)?.key;
            Some((key, l.stream().peer_input(key, None).ok()?))
        })
        .ok_or(asio_link_host::tr!(CLIENT_UNAVAILABLE))?;
        match menu(
            win,
            vec![
                format!(
                    "{}{}",
                    if on { "✓  " } else { "" },
                    asio_link_host::tr!(ROUTE_TO_ASIO_IN)
                ),
                asio_link_host::tr!(DISCONNECT).into(),
            ],
        ) {
            Some(0) => {
                return control(|l| {
                    l.stream()
                        .peer_input(key, Some(!on))
                        .map(|_| ())
                        .map_err(|e| format!("{e:?}"))
                })
            }
            Some(1) => (),
            _ => return Ok(()),
        }
        if !confirm(win, asio_link_host::tr!(DISCONNECT_APPLICATION)) {
            return Ok(());
        }
        return control(|l| {
            let key = l
                .clients
                .get(i - 1)
                .ok_or(asio_link_host::tr!(SESSION_ENDED))?
                .key;
            l.stream().remove_peer(key).map_err(|e| format!("{e:?}"))?;
            l.clients.remove(i - 1);
            Ok(())
        });
    }
    let Some(exe) = choose(
        win,
        asio_link_host::tr!(SELECT_ASIO_APPLICATION_X64),
        asio_link_host::tr!(FILTER_APPLICATION),
        false,
    ) else {
        return Ok(());
    };
    let key = app(|a| a.driver).and_then(|id| profiles::client_file(&exe, id).ok());
    let last = key
        .as_deref()
        .and_then(profiles::client_path)
        .filter(|p| p.is_file());
    let selected = last.filter(|_| i != pick_new);
    let Some(path) = selected.or_else(|| {
        choose(
            win,
            asio_link_host::tr!(APPLICATION_PROFILE),
            asio_link_host::tr!(FILTER_PROFILE),
            false,
        )
    }) else {
        return Ok(());
    };
    let bytes = read_profile(path.clone())?;
    let profile = Document::parse(bytes).map_err(|_| asio_link_host::tr!(INVALID_OAS_PROFILE))?;
    let target = exe.file_name().unwrap_or_default().to_string_lossy();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let looper = if profile.has_looper() {
        asio_link_host::tr!(SHARED_LOOPER)
    } else {
        ""
    };
    if !confirm(
        win,
        &asio_link_host::local_format!(FMT_CONNECT, target = target, name = name, looper = looper),
    ) {
        return Ok(());
    }
    control(|l| {
        let s = l.stream();
        let key = s.add_realtime_peer().map_err(|e| format!("{e:?}"))?;
        let invite = Invite {
            key,
            rate: s.rate(),
            channels: s.width() as u32,
            frames: s.frames() as u32,
            profile,
        };
        match invite.publish(&exe) {
            Ok(t) => {
                l.clients.push(t);
                Ok(())
            }
            Err(e) => {
                let _ = s.remove_peer(key);
                Err(e.to_string())
            }
        }
    })?;
    if let Some(key) = key {
        profiles::save_client(&key, &path)
            .map_err(|e| asio_link_host::local_format!(FMT_CONNECTED_PROFILE_NOT_SAVED, e = e))?;
    }
    Ok(())
}
