use super::*;
pub(super) unsafe fn network(win: HWND, g: u32) -> Result<(), String> {
    let input = g == 4;
    let title = app(|a| name(g, a.tab()));
    let i = if input { 1 } else { 2 };
    let (active, mut addr, mut rate, mut bits, mut delay, sync) = app(|a| {
        let b = &a.profile.bytes()[a.block(g)..];
        let word = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        (
            a.live.as_ref().is_some_and(|l| l.jobs[i].is_some()),
            String::from_utf8_lossy(&b[0x8012..0x8092])
                .split('\0')
                .next()
                .unwrap_or("")
                .to_string(),
            word(0x8098),
            word(0x8094) as u16,
            f64::from_le_bytes(b[0x80a0..0x80a8].try_into().unwrap()),
            b[0x8011] != 0,
        )
    });
    if active {
        return control(|l| finish(l, i));
    }
    let mut options = vec![asio_link_host::tr!(OAS_SETTINGS).into()];
    if app(|a| a.live.is_some()) {
        options.push(
            if input {
                asio_link_host::tr!(RECEIVE_VIA_TCP)
            } else {
                asio_link_host::tr!(SEND_VIA_TCP)
            }
            .into(),
        )
    }
    let sync_index = options.len();
    if input {
        options.push(
            if sync {
                asio_link_host::tr!(DISABLE_AUTO_SYNC)
            } else {
                asio_link_host::tr!(ENABLE_AUTO_SYNC)
            }
            .into(),
        )
    }
    let Some(choice) = menu(win, options) else {
        return Ok(());
    };
    if input && choice == sync_index {
        app(|a| a.toggle_sync());
        return Ok(());
    }
    if choice == 0 {
        let Some(value) = parameter::prompt(
            win,
            if input {
                asio_link_host::tr!(LOCAL_ADDRESS)
            } else {
                asio_link_host::tr!(REMOTE_ADDRESS)
            },
            asio_link_host::tr!(IPV4_OR_IPV4_PORT_DEFAULT_5050),
            &addr,
        ) else {
            return Ok(());
        };
        addr = net::address(&value)
            .map_err(|_| asio_link_host::tr!(INVALID_IPV4_ADDRESS_OR_PORT))?
            .to_string();
        if input {
            let Some(ms) = parameter::prompt(
                win,
                title,
                asio_link_host::tr!(LATENCY_MS),
                &delay.to_string(),
            ) else {
                return Ok(());
            };
            delay = ms
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .filter(|v| (-250. ..=250.).contains(v))
                .ok_or(asio_link_host::tr!(INVALID_LATENCY))?;
        } else {
            let default = if rate == 0 {
                app(|a| a.live.as_ref().map_or(48000, |l| l.stream().rate() as u32))
            } else {
                rate
            };
            let Some(hz) = parameter::prompt(
                win,
                title,
                asio_link_host::tr!(RATE_HZ),
                &default.to_string(),
            ) else {
                return Ok(());
            };
            rate = hz
                .parse()
                .ok()
                .filter(|v| *v > 0 && *v <= 655350)
                .ok_or(asio_link_host::tr!(INVALID_SAMPLE_RATE))?;
            let Some(idx) = menu(
                win,
                vec![
                    asio_link_host::tr!(LABEL_16_BIT).into(),
                    asio_link_host::tr!(LABEL_24_BIT).into(),
                    asio_link_host::tr!(LABEL_32_BIT).into(),
                ],
            ) else {
                return Ok(());
            };
            bits = [16, 24, 32][idx];
        }
        app(|a| a.network(g, &addr, rate, bits, delay));
        return Ok(());
    }
    let endpoint = net::address(&addr).map_err(|_| asio_link_host::tr!(CHECK_THE_ADDRESS))?;
    if endpoint.port() == 0 {
        return Err(asio_link_host::tr!(ENTER_A_NONZERO_PORT).into());
    }
    let msg = if input {
        asio_link_host::local_format!(
            FMT_RECEIVE_AUDIO_ON_WITHOUT_VERIFYING_THE_SENDER,
            endpoint = endpoint
        )
    } else {
        asio_link_host::local_format!(FMT_SEND_UNENCRYPTED_AUDIO_TO, endpoint = endpoint)
    };
    if !confirm(win, &msg) {
        return Ok(());
    }
    control(|l| {
        let config = if input {
            Network::Input(endpoint, delay, sync)
        } else {
            Network::Output(endpoint, rate, bits)
        };
        l.start_network(false, config).map_err(|e| e.to_string())
    })
}
