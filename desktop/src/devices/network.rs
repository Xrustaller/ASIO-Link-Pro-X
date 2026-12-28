use super::*;
// Keep network fields in the original OAS record. The two directions
// share the address field and interpret the remaining metadata differently.
pub(crate) struct NetworkRecord<'a>(pub(crate) &'a [u8]);

impl NetworkRecord<'_> {
    pub(crate) fn address(&self) -> String {
        let field = &self.0[NETWORK_ADDRESS..NETWORK_ADDRESS + ADDRESS_BYTES];
        let length = field
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(field.len());
        String::from_utf8_lossy(&field[..length]).into_owned()
    }

    pub(crate) fn auto_sync(&self) -> bool {
        self.0[NETWORK_SYNC] != 0
    }

    pub(crate) fn delay_ms(&self) -> f64 {
        f64::from_le_bytes(
            self.0[NETWORK_DELAY..asio_link_core::oas::WDM_DELAYS]
                .try_into()
                .unwrap(),
        )
    }

    pub(crate) fn rate_hz(&self) -> u32 {
        self.word(NETWORK_RATE)
    }

    pub(crate) fn bit_depth(&self) -> u32 {
        self.word(NETWORK_BITS)
    }

    fn word(&self, offset: usize) -> u32 {
        u32::from_le_bytes(
            self.0[offset..offset + size_of::<u32>()]
                .try_into()
                .unwrap(),
        )
    }
}

pub(super) unsafe fn network(win: HWND, group: u32) -> Result<(), String> {
    let input = group == AUX_IN;
    let title = app(|model| name(group, model.tab()));
    let job_index = if input {
        live::NETWORK_IN_JOB
    } else {
        live::NETWORK_OUT_JOB
    };
    let (active, mut address, mut rate, mut bits, mut delay, sync) = app(|model| {
        let record = NetworkRecord(&model.profile.bytes()[model.block(group)..]);
        (
            model
                .live
                .as_ref()
                .is_some_and(|session| session.jobs[job_index].is_some()),
            record.address(),
            record.rate_hz(),
            record.bit_depth() as u16,
            record.delay_ms(),
            record.auto_sync(),
        )
    });
    if active {
        return control(|session| finish(session, job_index));
    }
    let mut options = vec![asio_link_host::tr!(OAS_SETTINGS).into()];
    if app(|model| model.live.is_some()) {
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
        app(|model| model.toggle_sync());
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
            &address,
        ) else {
            return Ok(());
        };
        address = net::address(&value)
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
                .filter(|value| (-MAX_NETWORK_DELAY_MS..=MAX_NETWORK_DELAY_MS).contains(value))
                .ok_or(asio_link_host::tr!(INVALID_LATENCY))?;
        } else {
            let default = if rate == 0 {
                app(|model| {
                    model
                        .live
                        .as_ref()
                        .map_or(48000, |session| session.stream().rate() as u32)
                })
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
            // Match the media worker’s sample-rate ceiling before starting a connection.
            const MAX_RATE_HZ: u32 = 655_350;
            rate = hz
                .parse()
                .ok()
                .filter(|value| *value > 0 && *value <= MAX_RATE_HZ)
                .ok_or(asio_link_host::tr!(INVALID_SAMPLE_RATE))?;
            let Some(depth_index) = menu(
                win,
                vec![
                    asio_link_host::tr!(LABEL_16_BIT).into(),
                    asio_link_host::tr!(LABEL_24_BIT).into(),
                    asio_link_host::tr!(LABEL_32_BIT).into(),
                ],
            ) else {
                return Ok(());
            };
            bits = [16, 24, 32][depth_index];
        }
        app(|model| model.network(group, &address, rate, bits, delay));
        return Ok(());
    }
    let endpoint = net::address(&address).map_err(|_| asio_link_host::tr!(CHECK_THE_ADDRESS))?;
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
    control(|session| {
        let config = if input {
            Network::Input(endpoint, delay, sync)
        } else {
            Network::Output(endpoint, rate, bits)
        };
        session
            .start_network(false, config)
            .map_err(|e| e.to_string())
    })
}

#[test]
fn legacy_network_fields_keep_their_byte_offsets() {
    // Use fixed offsets as an independent fixture for the legacy OAS layout.
    let mut bytes = vec![0u8; SIZE];
    bytes[0x8011] = 1;
    bytes[0x8012..0x801d].copy_from_slice(b"127.0.0.1\0x");
    bytes[0x8094..0x8098].copy_from_slice(&24u32.to_le_bytes());
    bytes[0x8098..0x809c].copy_from_slice(&48_000u32.to_le_bytes());
    bytes[0x80a0..0x80a8].copy_from_slice(&(-12.5f64).to_le_bytes());

    let record = NetworkRecord(&bytes);
    assert_eq!(record.address(), "127.0.0.1");
    assert_eq!(record.rate_hz(), 48_000);
    assert_eq!(record.bit_depth(), 24);
    assert_eq!(record.delay_ms(), -12.5);
    assert!(record.auto_sync());
}
