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
                asio_link_host::tr!("Текущий профиль", "Current profile").into(),
                asio_link_host::tr!("Выбрать другой OAS…", "Choose another OAS…").into(),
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
            asio_link_host::tr!("Маршруты из отдельного OAS", "Routes from another OAS"),
            if asio_link_host::english() {
                w!("Profile\0*.oas\0")
            } else {
                w!("Профиль\0*.oas\0")
            },
            false,
        ) else {
            return Ok(());
        };
        read_profile(path)?
    };
    let doc = Document::parse(bytes)
        .map_err(|_| asio_link_host::tr!("Неверный профиль OAS", "Invalid OAS profile"))?;
    // Legacy five-rack files only contain the first NETWORK pair.
    // Keep explicit import possible without silently using unrelated routes.
    if doc.extra.is_empty()
        && !confirm(
            win,
            if second {
                asio_link_host::tr!(
                    "Использовать маршруты NETWORK для NETWORK 2?",
                    "Use NETWORK routes for NETWORK 2?"
                )
            } else {
                asio_link_host::tr!(
                    "Использовать маршруты NETWORK для LOOPER?",
                    "Use NETWORK routes for LOOPER?"
                )
            },
        )
    {
        return Ok(());
    }
    let p = doc.auxiliary(second).map_err(|_| {
        asio_link_host::tr!(
            "В OAS нет нужной пары каналов.",
            "This OAS lacks the required channel pair."
        )
    })?;
    if !second {
        if !confirm(
            win,
            asio_link_host::tr!(
                "Включить LOOPER? Возможна обратная связь.",
                "Enable LOOPER? Feedback is possible."
            ),
        ) {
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
            asio_link_host::tr!("Приём", "Receive").into(),
            asio_link_host::tr!("Передача", "Send").into(),
            asio_link_host::tr!("Оба направления", "Both directions").into(),
        ],
    ) else {
        return Ok(());
    };
    let addr = |g: u8| -> Result<_, String> {
        let b = p
            .group(u32::from(g))
            .ok_or(asio_link_host::tr!("Нет группы", "Missing group"))?;
        let name = String::from_utf8_lossy(&b[0x8012..0x8092]);
        let endpoint = net::address(name.split('\0').next().unwrap_or(""))
            .map_err(|_| asio_link_host::tr!("Неверный адрес", "Invalid address"))?;
        if endpoint.port() == 0 {
            return Err(asio_link_host::tr!("Нулевой порт", "Port is zero").into());
        }
        Ok((endpoint, b))
    };
    let mut details = String::new();
    let rx = if choice != 1 {
        let (ep, b) = addr(4)?;
        details.push_str(&asio_link_host::local_format!(
            "\nПриём на {ep}",
            "\nReceive on {ep}"
        ));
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
        details.push_str(&asio_link_host::local_format!(
            "\nПередача на {ep}",
            "\nSend to {ep}"
        ));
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
            "Запустить NETWORK 2?{details}\nБез шифрования и проверки отправителя.",
            "Start NETWORK 2?{details}\nNo encryption or sender verification."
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
        .and_then(|f| f.take((SIZE * 9 + 1) as u64).read_to_end(&mut b))
        .map_err(|e| e.to_string())?;
    Ok(b)
}
