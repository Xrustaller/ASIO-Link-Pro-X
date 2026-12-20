use super::*;
use asio_link_core::oas::Document;
use asio_link_host::{invite::Invite, media::net};
use live::{Live, Network};
pub const FLAC_TIMER: usize = 78;
pub struct Finalizing {
    job: asio_link_host::media::Job,
    pub closing: bool,
}

// The worker owns the file and queued blocks. Keep it outside Live so a
// device restart can proceed while the old file is still being flushed.
pub unsafe fn stop_record(win: HWND, l: &mut Live) -> Result<(), String> {
    let Some(mut job) = l.jobs[0].take() else {
        return Ok(());
    };
    l.stream().stop_record();
    job.request_stop();
    if SetTimer(Some(win), FLAC_TIMER, 40, None) == 0 {
        // Never abandon a recording if Windows cannot allocate a timer.
        return complete(&mut job);
    }
    app(|a| {
        a.finalizing = Some(Finalizing {
            job,
            closing: false,
        })
    });
    let _ = InvalidateRect(Some(win), None, false);
    Ok(())
}

pub unsafe fn poll_record(win: HWND) {
    let done = app(|a| {
        if a.finalizing.as_ref()?.job.is_finished() {
            a.finalizing.take()
        } else {
            None
        }
    });
    let Some(mut done) = done else { return };
    let _ = KillTimer(Some(win), FLAC_TIMER);
    if let Err(e) = complete(&mut done.job) {
        let message = format!("FLAC · {e}");
        app(|a| a.note = message.clone());
        if done.closing {
            alert(win, &message);
        }
    }
    if done.closing {
        let _ = DestroyWindow(win);
    } else {
        let _ = InvalidateRect(Some(win), None, false);
    }
}

pub fn finish(l: &mut Live, i: usize) -> Result<(), String> {
    debug_assert_ne!(i, 0);
    let Some(mut job) = l.jobs[i].take() else {
        return Ok(());
    };
    job.request_stop();
    if i >= 3 {
        for other in l.jobs[3..].iter().flatten() {
            other.request_stop()
        }
        l.stream().secondary(None).map_err(|e| format!("{e:?}"))?
    } else {
        l.stream().stop_net(i == 1)
    }
    complete(&mut job)
}
fn complete(job: &mut asio_link_host::media::Job) -> Result<(), String> {
    job.finish().map_err(|e| e.to_string())?;
    if job.lost() > 0 {
        return Err(asio_link_host::local_format!(
            "Пропущено блоков: {}",
            "Dropped blocks: {}",
            job.lost()
        ));
    }
    Ok(())
}
unsafe fn choose(win: HWND, title: &str, filter: PCWSTR, save: bool) -> Option<PathBuf> {
    let mut buf = [0u16; 32768];
    let caption = HSTRING::from(title);
    let folder = save
        .then(profiles::recording_dir)
        .flatten()
        .map(|p| HSTRING::from(p.as_os_str()));
    let mut d = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: win,
        lpstrTitle: PCWSTR(caption.as_ptr()),
        lpstrInitialDir: folder
            .as_ref()
            .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpstrFilter: filter,
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_EXPLORER
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if save {
                OFN_NOTESTFILECREATE
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    if !(if save {
        GetSaveFileNameW(&mut d)
    } else {
        GetOpenFileNameW(&mut d)
    })
    .as_bool()
    {
        return None;
    }
    let mut path = PathBuf::from(OsString::from_wide(
        &buf[..buf.iter().position(|&x| x == 0)?],
    ));
    if save && path.extension().is_none() {
        path.set_extension("flac");
    }
    Some(path)
}
pub(crate) fn control(op: impl FnOnce(&mut Live) -> Result<(), String>) -> Result<(), String> {
    let Some(mut l) = app(|a| {
        let l = a.live.take();
        a.switching = l.is_some();
        l
    }) else {
        return Err(asio_link_host::tr!("Сначала запустите ASIO.", "Start ASIO first.").into());
    };
    let result = op(&mut l);
    app(|a| {
        a.live = Some(l);
        a.switching = false;
    });
    result
}
unsafe fn clients(win: HWND) -> Result<(), String> {
    let mut items =
        vec![asio_link_host::tr!("Добавить приложение…", "Add application…").to_owned()];
    app(|a| {
        if let Some(l) = &a.live {
            for c in &l.clients {
                let state = match l.stream().peer_status(c.key) {
                    Some(1) => asio_link_host::tr!("работает", "running"),
                    Some(2) => asio_link_host::tr!("отключено", "disconnected"),
                    Some(3) => asio_link_host::tr!("пауза", "paused"),
                    Some(0) => asio_link_host::tr!("ожидание", "waiting"),
                    _ => asio_link_host::tr!("занято", "busy"),
                };
                items.push(asio_link_host::local_format!(
                    "{}  ·  {}  ▸",
                    "{}  ·  {}  ▸",
                    c.name,
                    state
                ))
            }
        }
    });
    let pick_new = items.len();
    items.push(
        asio_link_host::tr!("Добавить с другим профилем…", "Add with another profile…").into(),
    );
    let Some(i) = menu(win, items) else {
        return Ok(());
    };
    if i > 0 && i != pick_new {
        let (key, on) = app(|a| {
            let l = a.live.as_ref()?;
            let key = l.clients.get(i - 1)?.key;
            Some((key, l.stream().peer_input(key, None).ok()?))
        })
        .ok_or(asio_link_host::tr!(
            "Клиент недоступен",
            "Client unavailable"
        ))?;
        match menu(
            win,
            vec![
                format!(
                    "{}{}",
                    if on { "✓  " } else { "" },
                    asio_link_host::tr!("Направить в ASIO IN", "Route to ASIO IN")
                ),
                asio_link_host::tr!("Отключить", "Disconnect").into(),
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
        if !confirm(
            win,
            asio_link_host::tr!("Отключить приложение?", "Disconnect application?"),
        ) {
            return Ok(());
        }
        return control(|l| {
            let key = l
                .clients
                .get(i - 1)
                .ok_or(asio_link_host::tr!("Сеанс завершён", "Session ended"))?
                .key;
            l.stream().remove_peer(key).map_err(|e| format!("{e:?}"))?;
            l.clients.remove(i - 1);
            Ok(())
        });
    }
    let Some(exe) = choose(
        win,
        asio_link_host::tr!(
            "Приложение x64 для Multi-client",
            "Multi-client x64 application"
        ),
        if asio_link_host::english() {
            w!("Application\0*.exe\0")
        } else {
            w!("Программа\0*.exe\0")
        },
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
            asio_link_host::tr!("Профиль приложения", "Application profile"),
            if asio_link_host::english() {
                w!("Profile\0*.oas\0")
            } else {
                w!("Профиль\0*.oas\0")
            },
            false,
        )
    }) else {
        return Ok(());
    };
    let bytes = read_profile(path.clone())?;
    let profile = Document::parse(bytes)
        .map_err(|_| asio_link_host::tr!("Неверный профиль OAS", "Invalid OAS profile"))?;
    let target = exe.file_name().unwrap_or_default().to_string_lossy();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let looper = if profile.has_looper() {
        asio_link_host::tr!(" · общий LOOPER", " · shared LOOPER")
    } else {
        ""
    };
    if !confirm(
        win,
        &asio_link_host::local_format!(
            "Подключить {target} · {name}{looper}?",
            "Connect {target} · {name}{looper}?"
        ),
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
        profiles::save_client(&key, &path).map_err(|e| {
            asio_link_host::local_format!(
                "Приложение подключено. Профиль не запомнен · {e}",
                "Connected. Profile not saved · {e}"
            )
        })?;
    }
    Ok(())
}
unsafe fn record(win: HWND) -> Result<(), String> {
    if app(|a| a.finalizing.is_some()) {
        return Ok(());
    }
    if app(|a| a.live.as_ref().is_some_and(|s| s.jobs[0].is_some())) {
        return control(|l| stop_record(win, l));
    }
    let Some(path) = choose(
        win,
        asio_link_host::tr!(
            "Запись DRIVER OUT MIX · FLAC 24 бит",
            "Record DRIVER OUT MIX · 24-bit FLAC"
        ),
        if asio_link_host::english() {
            w!("FLAC audio\0*.flac\0")
        } else {
            w!("Аудио FLAC\0*.flac\0")
        },
        true,
    ) else {
        return Ok(());
    };
    if !path
        .extension()
        .is_some_and(|v| v.eq_ignore_ascii_case("flac"))
    {
        return Err(
            asio_link_host::tr!("Укажите расширение .flac", "Use the .flac extension").into(),
        );
    }
    control(|l| {
        l.jobs[0] = Some(l.stream().record(&path).map_err(|e| e.to_string())?);
        Ok(())
    })?;
    profiles::remember_recording(&path);
    Ok(())
}
unsafe fn network(win: HWND, g: u32) -> Result<(), String> {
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
fn wdm_report(warnings: &[String], stats: Option<String>) -> String {
    let stats = stats.unwrap_or_else(|| {
        asio_link_host::tr!(
            "Ожидание первого блока WDM",
            "Waiting for the first WDM block"
        )
        .into()
    });
    if warnings.is_empty() {
        return stats;
    }
    format!("{}\n\n{stats}", warnings.join("\n"))
}

#[test]
fn wdm_report_shows_failures_before_and_after_first_block() {
    let warnings = [
        "SOUND++ 15 · WDM · 0x80070005".into(),
        "Mix 01 · WDM · 0x80004005".into(),
    ];
    for stats in [None, Some("stats".into())] {
        let report = wdm_report(&warnings, stats.clone());
        assert!(report.starts_with(&warnings.join("\n")));
        if let Some(stats) = stats {
            assert!(report.ends_with(&stats));
        }
    }
    assert_eq!(wdm_report(&[], Some("stats".into())), "stats");
}

fn module_status(a: &App) -> String {
    use asio_link_host::tr;
    let Some(l) = &a.live else {
        return tr!("ASIO остановлен", "ASIO stopped").into();
    };
    let state = |on| {
        if on {
            tr!("Вкл.", "On")
        } else {
            tr!("Выкл.", "Off")
        }
    };
    let job = |i: usize| match &l.jobs[i] {
        Some(j) if j.status() == 3 => tr!("Ошибка", "Error"),
        Some(j) if j.lost() != 0 => tr!("Потери", "Drops"),
        Some(_) => state(true),
        None => state(false),
    };
    format!(
        "ASIO     {}\nWDM     {}\nMulti-client     {}\nLOOPER     {}\n\
         NETWORK IN / OUT     {} / {}\nNETWORK 2 IN / OUT     {} / {}\nFLAC     {}",
        state(l.started),
        state(l.wdm),
        l.clients.len(),
        state(l.looping),
        job(1),
        job(2),
        job(3),
        job(4),
        job(0)
    )
}

pub unsafe fn handle(win: HWND, act: Action) {
    let result = match act {
        Action::ResetNetwork => {
            let ms = app(|a| a.delay(4, 0));
            control(|l| l.network_delay(ms).map_err(|e| e.to_string()))
        }
        Action::ResetAsio => control(|l| {
            let key = l
                .primary
                .as_ref()
                .ok_or(asio_link_host::tr!("Нет хоста", "No host"))?
                .key;
            l.stream()
                .request_daw_reset(key)
                .map_err(|_| asio_link_host::tr!("Хост не готов", "Host not ready").into())
        }),
        Action::Net(g) => network(win, g),
        Action::Record => record(win),
        Action::Devices => {
            let mut items =
                vec![asio_link_host::tr!("Панель звука Windows…", "Windows Sound…").into()];
            app(|a| {
                if let Some(l) = &a.live {
                    items.push(asio_link_host::tr!("Панель ASIO…", "ASIO panel…").into());
                    items.push(asio_link_host::local_format!(
                        "Multi-client  ·  {} приложений…",
                        "Multi-client  ·  {} apps…",
                        l.clients.len()
                    ));
                    items.push(
                        if l.looping {
                            asio_link_host::tr!("LOOPER · выключить", "LOOPER · disable")
                        } else {
                            asio_link_host::tr!(
                                "LOOPER · загрузить маршруты…",
                                "LOOPER · load routes…"
                            )
                        }
                        .into(),
                    );
                    items.push(
                        if l.jobs[3].is_some() || l.jobs[4].is_some() {
                            asio_link_host::tr!("NETWORK 2 · остановить", "NETWORK 2 · stop")
                        } else {
                            asio_link_host::tr!(
                                "NETWORK 2 · загрузить маршруты…",
                                "NETWORK 2 · load routes…"
                            )
                        }
                        .into(),
                    );
                    items.push(
                        if live::daw_running(a) {
                            // The primary DAW handles resets. Keep the WDM menu IDs stable.
                            ""
                        } else if l.recover {
                            asio_link_host::tr!(
                                "Отключить восстановление ASIO",
                                "Disable ASIO recovery"
                            )
                        } else {
                            asio_link_host::tr!(
                                "Восстановить ASIO при сбросе…",
                                "Recover ASIO on reset…"
                            )
                        }
                        .into(),
                    );
                    if l.wdm {
                        items.push(
                            asio_link_host::tr!("Диагностика WDM…", "WDM diagnostics…").into(),
                        );
                        items.push(asio_link_host::local_format!(
                            "Короткие звуки · WASAPI ({})…",
                            "Short sounds · WASAPI ({})…",
                            l.warm.len()
                        ));
                    }
                }
            });
            let offline = app(|a| a.live.is_none());
            let tabs = app(|a| a.prefs.tabs().collect::<Vec<_>>());
            if offline {
                for &(id, label) in &tabs {
                    let action = app(|a| {
                        if a.rack == id {
                            asio_link_host::tr!("открыто", "open")
                        } else if a.has_pair(id) {
                            asio_link_host::tr!("показать", "show")
                        } else {
                            asio_link_host::tr!("добавить в OAS", "add to OAS")
                        }
                    });
                    items.push(format!("{label} · {action}"));
                }
            }
            items.push(String::new());
            let modules = items.len();
            items.push(asio_link_host::tr!("Состояние модулей…", "Module status…").into());
            if offline {
                let test = app(|a| src_label(a.source));
                items.push(asio_link_host::local_format!(
                    "Тест маршрутов · {test}…",
                    "Test routes · {test}…"
                ));
            }
            match menu(win, items) {
                Some(i) if i == modules => {
                    let report = app(|a| module_status(a));
                    parameter::notice(
                        win,
                        asio_link_host::tr!("Состояние модулей", "Module status"),
                        &report,
                        false,
                    );
                    Ok(())
                }
                Some(i) if offline && i == modules + 1 => {
                    action(win, Action::Source);
                    Ok(())
                }
                Some(i @ 1..=3) if offline && i <= tabs.len() => {
                    app(|a| a.show_pair(tabs[i - 1].0))
                }
                Some(0) => sound_panel(),
                Some(1) => control(|l| l.stream().panel().map_err(|e| format!("{e:?}"))),
                Some(2) => clients(win),
                Some(3) => extra(win, false),
                Some(4) => extra(win, true),
                Some(5) if !app(|a| live::daw_running(a)) => {
                    let enabled = app(|a| a.live.as_ref().is_some_and(|l| l.recover));
                    if enabled
                        || confirm(
                            win,
                            asio_link_host::tr!(
                                "Перезапустить ASIO при сбросе?",
                                "Restart ASIO on reset?"
                            ),
                        )
                    {
                        control(|l| {
                            l.recover = !enabled;
                            Ok(())
                        })
                    } else {
                        Ok(())
                    }
                }
                Some(7) => keep_open(win),
                Some(6) => {
                    let report = app(|a| {
                        let l = a.live.as_ref()?;
                        let stats = l.activity.wdm?;
                        let mut text = asio_link_host::local_format!(
                            "Чтение — {} · Запись — {} · Формат — {} (ошибки)\nВремя до первого сигнала\n",
                            "Read errors — {} · Write errors — {} · Format errors — {}\nTime to first signal\n",
                            stats.failed_reads,
                            stats.failed_writes,
                            stats.invalid_formats
                        );
                        for (i, r) in stats.runs[..stats.devices].iter().enumerate() {
                            if let Some(hz) = stats.mix_mismatched_hz[i] {
                                text.push_str(&format!(
                                    "\nMIX {:02}   {hz} Hz · ASIO {} Hz",
                                    i + 1,
                                    l.stream().rate()
                                ));
                            } else if stats.streams[1][i].code >= 0x80000000 {
                                text.push_str(&format!(
                                    "\nMIX {:02}   0x{:08X}",
                                    i + 1,
                                    stats.streams[1][i].code
                                ));
                            }
                            if let Some(hz) = stats.mismatched_hz[i] {
                                text.push_str(&asio_link_host::local_format!(
                                    "\n{:02}   пропуск звука · WDM {hz} Гц · ASIO {} Гц",
                                    "\n{:02}   audio skipped · WDM {hz} Hz · ASIO {} Hz",
                                    i + 1,
                                    l.stream().rate()
                                ));
                                continue;
                            }
                            if r.starts == 0 {
                                continue;
                            }
                            let t = r
                                .first
                                .map(|v| {
                                    asio_link_host::local_format!(
                                        "{:.2} мс",
                                        "{:.2} ms",
                                        v as f64 * 1000. / l.stream().rate()
                                    )
                                })
                                .unwrap_or(asio_link_host::tr!("тишина", "silence").into());
                            text.push_str(&asio_link_host::local_format!(
                                "\n{:02}   {}   ·   {}   ·   запусков {}   ·   без сигнала {}",
                                "\n{:02}   {}   ·   {}   ·   starts {}   ·   silent {}",
                                i + 1,
                                if r.running {
                                    asio_link_host::tr!("активен", "active")
                                } else {
                                    asio_link_host::tr!("пауза", "paused")
                                },
                                t,
                                r.starts,
                                r.silent_runs
                            ));
                        }
                        Some(text)
                    });
                    parameter::notice(
                        win,
                        asio_link_host::tr!("Диагностика WDM", "WDM diagnostics"),
                        &app(|a| {
                            wdm_report(
                                a.live
                                    .as_ref()
                                    .map_or(&[], |l| l.policy_warnings.as_slice()),
                                report,
                            )
                        }),
                        false,
                    );
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        _ => return,
    };
    if let Err(e) = result {
        alert(win, &e)
    }
}

unsafe fn extra(win: HWND, second: bool) -> Result<(), String> {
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
            .bytes()
            .chunks_exact(SIZE)
            .find(|b| b[8] == g)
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

fn read_profile(path: PathBuf) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take((SIZE * 9 + 1) as u64).read_to_end(&mut b))
        .map_err(|e| e.to_string())?;
    Ok(b)
}

unsafe fn keep_open(win: HWND) -> Result<(), String> {
    use asio_link_host::warm;
    let mut items = app(|a| {
        a.live
            .as_ref()
            .map(|l| {
                l.warm
                    .iter()
                    .map(|w| {
                        let state = if w.failed() {
                            asio_link_host::tr!("ошибка", "error")
                        } else {
                            asio_link_host::tr!("активен", "active")
                        };
                        asio_link_host::local_format!(
                            "Остановить · {} · {state} · пустых буферов {}",
                            "Stop · {} · {state} · empty buffers {}",
                            w.name,
                            w.empty()
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    let count = items.len();
    if count != 0 {
        items.push(
            asio_link_host::tr!("Остановить все выходы WASAPI", "Stop all WASAPI outputs").into(),
        );
        items.push(
            asio_link_host::tr!("Добавить выход ASIOVADPRO…", "Add ASIOVADPRO output…").into(),
        );
        let Some(choice) = menu(win, items) else {
            return Ok(());
        };
        if choice <= count {
            return control(|l| {
                if choice == count {
                    let mut errors = vec![];
                    for mut w in l.warm.drain(..) {
                        if let Err(e) = w.close() {
                            errors.push(e)
                        }
                    }
                    if !errors.is_empty() {
                        return Err(errors.join("\n"));
                    }
                    Ok(())
                } else if choice < l.warm.len() {
                    l.warm.remove(choice).close()
                } else {
                    Err(
                        asio_link_host::tr!("Список выходов изменился.", "Output list changed.")
                            .into(),
                    )
                }
            });
        }
    }
    let mut devices = warm::list().map_err(|e| e.to_string())?;
    devices.retain(|d| {
        app(|a| {
            a.live
                .as_ref()
                .is_some_and(|l| !l.warm.iter().any(|w| w.matches(d)))
        })
    });
    if devices.is_empty() {
        return Err(asio_link_host::tr!(
            "Нет других активных выходов ASIOVADPRO.",
            "No other active ASIOVADPRO outputs."
        )
        .into());
    }
    let Some(i) = menu(win, devices.iter().map(|d| d.name.clone()).collect()) else {
        return Ok(());
    };
    let d = devices.swap_remove(i);
    if !confirm(
        win,
        &asio_link_host::local_format!(
            "Удерживать «{}» открытым в общем режиме WASAPI?",
            "Keep “{}” open in WASAPI shared mode?",
            d.name
        ),
    ) {
        return Ok(());
    }
    control(|l| {
        if !l.wdm {
            return Err(asio_link_host::tr!(
                "Нужна сессия ASIO + WDM",
                "An ASIO + WDM session is required"
            )
            .into());
        }
        if !l.warm.iter().any(|w| w.matches(&d)) {
            l.warm.push(warm::KeepOpen::start(d)?);
        }
        Ok(())
    })
}

pub unsafe fn sound_panel() -> Result<(), String> {
    let mut dir = [0u16; 512];
    let n = windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut dir)) as usize;
    if n == 0 || n >= dir.len() {
        return Err(asio_link_host::tr!(
            "Не найден системный каталог",
            "System directory not found"
        )
        .into());
    }
    let root = PathBuf::from(OsString::from_wide(&dir[..n]));
    std::process::Command::new(root.join("control.exe"))
        .arg(root.join("mmsys.cpl"))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
