use super::*;
pub(super) unsafe fn extra(win: HWND, second: bool) -> Result<(), String> {
    let Some((looping, running)) = app(|a| {
        a.live
            .as_ref()
            .map(|l| (l.looping, l.jobs[3].is_some() || l.jobs[4].is_some()))
    }) else {
        return Ok(());
    };
    if !second && looping {
        return control(|l| {
            l.stream().looper(None).map_err(|e| format!("{e:?}"))?;
            l.looping = false;
            l.loop_profile = None;
            Ok(())
        });
    }
    if second && running {
        return control(|l| {
            let a = finish(l, 3);
            let b = finish(l, 4);
            a.and(b)
        });
    }
    let rack = if second { 8 } else { 6 };
    let current = if app(|a| a.has_pair(rack)) {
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
        app(|a| a.encode(false))?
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
    let doc = Document::parse(bytes).map_err(|_| asio_link_host::tr!(INVALID_OAS_PROFILE))?;
    // Legacy five-rack files only contain the first NETWORK pair.
    // Keep explicit import possible without silently using unrelated routes.
    if doc.extra.is_empty()
        && !confirm(
            win,
            if second {
                asio_link_host::tr!(USE_NETWORK_ROUTES_FOR_NETWORK_2)
            } else {
                asio_link_host::tr!(USE_NETWORK_ROUTES_FOR_LOOPER)
            },
        )
    {
        return Ok(());
    }
    let p = doc
        .auxiliary(second)
        .map_err(|_| asio_link_host::tr!(THIS_OAS_LACKS_THE_REQUIRED_CHANNEL_PAIR))?;
    if !second {
        if !confirm(win, asio_link_host::tr!(ENABLE_LOOPER_FEEDBACK_IS_POSSIBLE)) {
            return Ok(());
        }
        return control(|l| {
            l.stream().looper(Some(&p)).map_err(|e| format!("{e:?}"))?;
            l.looping = true;
            l.loop_profile = Some(p);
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
    let addr = |g: u8| -> Result<_, String> {
        let b = p
            .group(u32::from(g))
            .ok_or(asio_link_host::tr!(MISSING_GROUP))?;
        let name = String::from_utf8_lossy(&b[0x8012..0x8092]);
        let endpoint = net::address(name.split('\0').next().unwrap_or(""))
            .map_err(|_| asio_link_host::tr!(INVALID_ADDRESS))?;
        if endpoint.port() == 0 {
            return Err(asio_link_host::tr!(PORT_IS_ZERO).into());
        }
        Ok((endpoint, b))
    };
    let mut details = String::new();
    let rx = if choice != 1 {
        let (ep, b) = addr(4)?;
        details.push_str(&asio_link_host::local_format!(FMT_RECEIVE_ON, ep = ep));
        Some((
            ep,
            f64::from_le_bytes(b[0x80a0..0x80a8].try_into().unwrap()),
            b[0x8011] != 0,
        ))
    } else {
        None
    };
    let tx = if choice != 0 {
        let (ep, b) = addr(5)?;
        details.push_str(&asio_link_host::local_format!(FMT_SEND_TO, ep = ep));
        Some((
            ep,
            u32::from_le_bytes(b[0x8098..0x809c].try_into().unwrap()),
            u16::from_le_bytes(b[0x8094..0x8096].try_into().unwrap()),
        ))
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
    control(|l| {
        l.stream()
            .secondary(Some(&p))
            .map_err(|e| format!("{e:?}"))?;
        let result = (|| -> std::io::Result<()> {
            if let Some((ep, ms, sync)) = rx {
                l.start_network(true, Network::Input(ep, ms, sync))?
            }
            if let Some((ep, hz, bits)) = tx {
                l.start_network(true, Network::Output(ep, hz, bits))?
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = l.stream().secondary(None);
            l.jobs[3] = None;
            l.jobs[4] = None;
        } else {
            l.secondary_profile = Some(p);
        }
        result.map_err(|e| e.to_string())
    })
}

pub(super) fn read_profile(path: PathBuf) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| {
            f.take((asio_link_core::oas::MAX_DOCUMENT_SIZE + 1) as u64)
                .read_to_end(&mut b)
        })
        .map_err(|e| e.to_string())?;
    Ok(b)
}
