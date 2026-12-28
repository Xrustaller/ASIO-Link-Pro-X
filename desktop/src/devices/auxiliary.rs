use super::*;
pub(super) unsafe fn extra(win: HWND, use_network2: bool) -> Result<(), String> {
    let Some((looping, running)) = app(|model| {
        model.live.as_ref().map(|session| {
            (
                session.looping,
                session.jobs[live::NETWORK2_IN_JOB].is_some()
                    || session.jobs[live::NETWORK2_OUT_JOB].is_some(),
            )
        })
    }) else {
        return Ok(());
    };
    if !use_network2 && looping {
        return control(|session| {
            session
                .stream()
                .looper(None)
                .map_err(|e| format!("{e:?}"))?;
            session.looping = false;
            session.loop_profile = None;
            Ok(())
        });
    }
    if use_network2 && running {
        return control(|session| {
            let stop_receive = finish(session, live::NETWORK2_IN_JOB);
            let stop_send = finish(session, live::NETWORK2_OUT_JOB);
            stop_receive.and(stop_send)
        });
    }
    let rack = if use_network2 {
        NETWORK2_TAB
    } else {
        LOOPER_TAB
    };
    let current = if app(|model| model.has_pair(rack)) {
        match menu(
            win,
            vec![
                asio_link_host::tr!(CURRENT_PROFILE).into(),
                asio_link_host::tr!(CHOOSE_ANOTHER_OAS).into(),
            ],
        ) {
            Some(i) => i == 0,
            None => return Ok(()),
        }
    } else {
        false
    };
    let bytes = if current {
        app(|model| model.encode(false))?
    } else {
        let Some(path) = choose(
            win,
            asio_link_host::tr!(ROUTES_FROM_ANOTHER_OAS),
            asio_link_host::tr!(FILTER_PROFILE),
            false,
        ) else {
            return Ok(());
        };
        read_profile(path)?
    };
    let document = Document::parse(bytes).map_err(|_| asio_link_host::tr!(INVALID_OAS_PROFILE))?;
    // Legacy five-rack files only contain the first NETWORK pair.
    // Keep explicit import possible without silently using unrelated routes.
    if document.extra.is_empty()
        && !confirm(
            win,
            if use_network2 {
                asio_link_host::tr!(USE_NETWORK_ROUTES_FOR_NETWORK_2)
            } else {
                asio_link_host::tr!(USE_NETWORK_ROUTES_FOR_LOOPER)
            },
        )
    {
        return Ok(());
    }
    let profile = document
        .auxiliary(use_network2)
        .map_err(|_| asio_link_host::tr!(THIS_OAS_LACKS_THE_REQUIRED_CHANNEL_PAIR))?;
    if !use_network2 {
        if !confirm(win, asio_link_host::tr!(ENABLE_LOOPER_FEEDBACK_IS_POSSIBLE)) {
            return Ok(());
        }
        return control(|session| {
            session
                .stream()
                .looper(Some(&profile))
                .map_err(|e| format!("{e:?}"))?;
            session.looping = true;
            session.loop_profile = Some(profile);
            Ok(())
        });
    }
    let Some(choice) = menu(
        win,
        vec![
            asio_link_host::tr!(RECEIVE).into(),
            asio_link_host::tr!(SEND).into(),
            asio_link_host::tr!(BOTH_DIRECTIONS).into(),
        ],
    ) else {
        return Ok(());
    };
    let read_endpoint = |group: u32| -> Result<_, String> {
        let record = NetworkRecord(
            profile
                .group(group)
                .ok_or(asio_link_host::tr!(MISSING_GROUP))?,
        );
        let endpoint =
            net::address(&record.address()).map_err(|_| asio_link_host::tr!(INVALID_ADDRESS))?;
        if endpoint.port() == 0 {
            return Err(asio_link_host::tr!(PORT_IS_ZERO).into());
        }
        Ok((endpoint, record))
    };
    let mut details = String::new();
    let receive = if choice != 1 {
        let (endpoint, record) = read_endpoint(AUX_IN)?;
        details.push_str(&asio_link_host::local_format!(
            FMT_RECEIVE_ON,
            ep = endpoint
        ));
        Some((endpoint, record.delay_ms(), record.auto_sync()))
    } else {
        None
    };
    let send = if choice != 0 {
        let (endpoint, record) = read_endpoint(AUX_OUT)?;
        details.push_str(&asio_link_host::local_format!(FMT_SEND_TO, ep = endpoint));
        Some((endpoint, record.rate_hz(), record.bit_depth() as u16))
    } else {
        None
    };
    if !confirm(
        win,
        &asio_link_host::local_format!(
            FMT_START_NETWORK_2_NO_ENCRYPTION_OR_SENDER,
            details = details
        ),
    ) {
        return Ok(());
    }
    control(|session| {
        session
            .stream()
            .secondary(Some(&profile))
            .map_err(|e| format!("{e:?}"))?;
        let result = (|| -> std::io::Result<()> {
            if let Some((endpoint, ms, sync)) = receive {
                session.start_network(true, Network::Input(endpoint, ms, sync))?
            }
            if let Some((endpoint, hz, bits)) = send {
                session.start_network(true, Network::Output(endpoint, hz, bits))?
            }
            Ok(())
        })();
        // Both directions use the same secondary profile. Roll back a partial start.
        if result.is_err() {
            let _ = session.stream().secondary(None);
            session.jobs[live::NETWORK2_IN_JOB] = None;
            session.jobs[live::NETWORK2_OUT_JOB] = None;
        } else {
            session.secondary_profile = Some(profile);
        }
        result.map_err(|e| e.to_string())
    })
}

pub(super) fn read_profile(path: PathBuf) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            // One byte beyond the limit distinguishes oversized input from a valid full document.
            file.take((asio_link_core::oas::MAX_DOCUMENT_SIZE + 1) as u64)
                .read_to_end(&mut bytes)
        })
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}
