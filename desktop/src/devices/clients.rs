use super::*;
use asio_link_host::{multi::Key, Error};
use std::{path::Path, time::Duration};

// Owner thread only. As for the primary DAW, a running hardware callback
// may briefly own GRAPH. Never repeat file publication or other side effects.
fn client_control<T>(mut op: impl FnMut() -> Result<T, Error>) -> Result<T, Error> {
    // Bound contention waits to 20 sleeps (40 ms nominal), then try once more.
    const RETRIES: usize = 20;
    const RETRY_INTERVAL: Duration = Duration::from_millis(2);
    for _ in 0..RETRIES {
        match op() {
            Err(Error::Busy) => std::thread::sleep(RETRY_INTERVAL),
            result => return result,
        }
    }
    op()
}

impl Live {
    pub(crate) fn disconnect_client(&mut self, key: Key) -> Result<(), String> {
        let index = self
            .clients
            .iter()
            .position(|ticket| ticket.key == key)
            .ok_or(asio_link_host::tr!(SESSION_ENDED))?;
        client_control(|| self.stream().remove_peer(key)).map_err(|e| format!("{e:?}"))?;
        self.clients.remove(index);
        Ok(())
    }

    pub(crate) fn invite_client(
        &mut self,
        exe: &Path,
        profile: Document,
        to_input: bool,
    ) -> Result<(), String> {
        let stream = self.stream();
        let key = client_control(|| stream.add_realtime_peer_routed(to_input))
            .map_err(|e| format!("{e:?}"))?;
        let invite = Invite {
            key,
            rate: stream.rate(),
            channels: stream.width() as u32,
            frames: stream.frames() as u32,
            profile,
        };
        match invite.publish(exe) {
            Ok(ticket) => {
                self.clients.push(ticket);
                Ok(())
            }
            Err(e) => {
                let _ = client_control(|| stream.remove_peer(key));
                Err(e.to_string())
            }
        }
    }
}

pub(super) unsafe fn clients(win: HWND) -> Result<(), String> {
    let mut items = vec![asio_link_host::tr!(ADD_APPLICATION).to_owned()];
    // Both popups and the confirmation dialog pump messages. A reset can
    // repopulate the same row with a different client before either returns.
    let mut keys = Vec::new();
    app(|model| {
        if let Some(session) = &model.live {
            for client in &session.clients {
                let state = match session.stream().peer_status(client.key) {
                    Some(1) => asio_link_host::tr!(RUNNING),
                    Some(2) => asio_link_host::tr!(DISCONNECTED),
                    Some(3) => asio_link_host::tr!(PAUSED),
                    Some(0) => asio_link_host::tr!(WAITING),
                    _ => asio_link_host::tr!(BUSY),
                };
                keys.push(client.key);
                items.push(asio_link_host::local_format!(
                    FMT_CLIENT_ROW,
                    client.name,
                    state
                ));
            }
        }
    });
    let pick_new = items.len();
    items.push(asio_link_host::tr!(ADD_WITH_ANOTHER_PROFILE).into());
    let Some(i) = menu(win, items) else {
        return Ok(());
    };
    if i > 0 && i != pick_new {
        let key = *keys.get(i - 1).ok_or(asio_link_host::tr!(SESSION_ENDED))?;
        let on = app(|model| {
            let session = model.live.as_ref()?;
            client_control(|| session.stream().peer_input(key, None)).ok()
        })
        .ok_or(asio_link_host::tr!(CLIENT_UNAVAILABLE))?;
        match menu(
            win,
            vec![
                format!(
                    "{}{}",
                    if on { "✓  " } else { "" },
                    asio_link_host::tr!(ROUTE_TO_HOST_IN)
                ),
                asio_link_host::tr!(DISCONNECT).into(),
            ],
        ) {
            Some(0) => {
                return control(|session| {
                    client_control(|| session.stream().peer_input(key, Some(!on)))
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
        return control(|session| session.disconnect_client(key));
    }
    let Some(exe) = choose(
        win,
        asio_link_host::tr!(SELECT_ASIO_APPLICATION_X64),
        asio_link_host::tr!(FILTER_APPLICATION),
        false,
    ) else {
        return Ok(());
    };
    let key = app(|model| model.driver).and_then(|id| profiles::client_file(&exe, id).ok());
    let last = key
        .as_deref()
        .and_then(profiles::client_path)
        .filter(|path| path.is_file());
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
    let has_windows =
        crate::windows_store::load(&path, &bytes).map_err(|e| e.to_string())? != Default::default();
    let profile = Document::parse(bytes).map_err(|_| asio_link_host::tr!(INVALID_OAS_PROFILE))?;
    let target = exe.file_name().unwrap_or_default().to_string_lossy();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let looper = if profile.has_looper() {
        asio_link_host::tr!(SHARED_LOOPER)
    } else {
        ""
    };
    let mut prompt =
        asio_link_host::local_format!(FMT_CONNECT, target = target, name = name, looper = looper);
    if has_windows {
        prompt.push_str("\n\n");
        prompt.push_str(asio_link_host::tr!(WINDOWS_PRIMARY_ONLY));
    }
    if !confirm(win, &prompt) {
        return Ok(());
    }
    control(|session| session.invite_client(&exe, profile, false))?;
    if let Some(key) = key {
        profiles::save_client(&key, &path)
            .map_err(|e| asio_link_host::local_format!(FMT_CONNECTED_PROFILE_NOT_SAVED, e = e))?;
    }
    Ok(())
}

#[test]
fn client_control_retries_only_busy_and_stops_at_the_limit() {
    let mut calls = 0;
    let result = client_control(|| {
        calls += 1;
        if calls < 3 {
            Err(Error::Busy)
        } else {
            Ok(42)
        }
    });
    assert_eq!((calls, result), (3, Ok(42)));
    calls = 0;
    let result = client_control::<()>(|| {
        calls += 1;
        Err(Error::InvalidConfig)
    });
    assert_eq!((calls, result), (1, Err(Error::InvalidConfig)));
    calls = 0;
    let result = client_control::<()>(|| {
        calls += 1;
        Err(Error::Busy)
    });
    assert_eq!((calls, result), (21, Err(Error::Busy)));
}
