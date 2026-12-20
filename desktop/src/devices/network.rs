use super::*;
pub(super) unsafe fn network(win: HWND, g: u32) -> Result<(), String> {
    let input = g == 4;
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
    let mut options = vec![asio_link_host::tr!("Настройки OAS…", "OAS settings…").into()];
    if app(|a| a.live.is_some()) {
        options.push(
            if input {
                asio_link_host::tr!("Принимать по TCP…", "Receive via TCP…")
            } else {
                asio_link_host::tr!("Передавать по TCP…", "Send via TCP…")
            }
            .into(),
        )
    }
    let sync_index = options.len();
    if input {
        options.push(
            if sync {
                asio_link_host::tr!("Выключить автосинхронизацию", "Disable auto sync")
            } else {
                asio_link_host::tr!("Включить автосинхронизацию", "Enable auto sync")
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
                asio_link_host::tr!("Локальный адрес", "Local address")
            } else {
                asio_link_host::tr!("Адрес получателя", "Remote address")
            },
            asio_link_host::tr!(
                "IPv4 или IPv4:порт  ·  по умолчанию 5050",
                "IPv4 or IPv4:port  ·  default 5050"
            ),
            &addr,
        ) else {
            return Ok(());
        };
        addr = net::address(&value)
            .map_err(|_| {
                asio_link_host::tr!("Неверный IPv4 или порт", "Invalid IPv4 address or port")
            })?
            .to_string();
        if input {
            let Some(ms) = parameter::prompt(
                win,
                "NETWORK IN",
                asio_link_host::tr!("Задержка, мс", "Latency, ms"),
                &delay.to_string(),
            ) else {
                return Ok(());
            };
            delay = ms
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .filter(|v| (-250. ..=250.).contains(v))
                .ok_or(asio_link_host::tr!("Неверная задержка", "Invalid latency"))?;
        } else {
            let default = if rate == 0 {
                app(|a| a.live.as_ref().map_or(48000, |l| l.stream().rate() as u32))
            } else {
                rate
            };
            let Some(hz) = parameter::prompt(
                win,
                "NETWORK OUT",
                asio_link_host::tr!("Частота, Гц", "Rate, Hz"),
                &default.to_string(),
            ) else {
                return Ok(());
            };
            rate =
                hz.parse()
                    .ok()
                    .filter(|v| *v > 0 && *v <= 655350)
                    .ok_or(asio_link_host::tr!(
                        "Неверная частота",
                        "Invalid sample rate"
                    ))?;
            let Some(idx) = menu(
                win,
                vec![
                    asio_link_host::tr!("16 бит", "16 bit").into(),
                    asio_link_host::tr!("24 бита", "24 bit").into(),
                    asio_link_host::tr!("32 бита", "32 bit").into(),
                ],
            ) else {
                return Ok(());
            };
            bits = [16, 24, 32][idx];
        }
        app(|a| a.network(g, &addr, rate, bits, delay));
        return Ok(());
    }
    let endpoint = net::address(&addr)
        .map_err(|_| asio_link_host::tr!("Проверьте адрес", "Check the address"))?;
    if endpoint.port() == 0 {
        return Err(asio_link_host::tr!("Укажите ненулевой порт", "Enter a nonzero port").into());
    }
    let msg = if input {
        asio_link_host::local_format!(
            "Принимать звук на {endpoint} без проверки отправителя?",
            "Receive audio on {endpoint} without verifying the sender?"
        )
    } else {
        asio_link_host::local_format!(
            "Передавать звук на {endpoint} без шифрования?",
            "Send unencrypted audio to {endpoint}?"
        )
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
