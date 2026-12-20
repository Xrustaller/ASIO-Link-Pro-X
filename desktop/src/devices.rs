mod clients;
use clients::clients;
mod network;
use network::network;
mod auxiliary;
use auxiliary::{extra, read_profile};

use super::*;
use asio_link_core::oas::Document;
use asio_link_host::{invite::Invite, media::net};
use live::{Live, Network};
use theme::popup as menu;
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
