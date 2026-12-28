use super::*;
use asio_link_host::{local_format, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    AsioPanel,
    WindowsSound,
    Clients,
    Looper,
    Network2,
    Recovery,
    KeepOpen,
    Rack(u8),
    Test,
    Status,
    Diagnostics,
    Separator,
}

fn counted(label: &str, count: usize) -> String {
    if count == 0 {
        format!("{label}…")
    } else {
        format!("{label} ({count})…")
    }
}

fn entries(model: &App) -> Vec<(Command, String)> {
    use Command::*;
    let mut rows = Vec::new();
    if model.live.is_some() {
        rows.push((AsioPanel, tr!(ASIO_CONTROL_PANEL).into()));
    }
    rows.push((WindowsSound, tr!(WINDOWS_SOUND).into()));
    if let Some(session) = &model.live {
        rows.push((Separator, String::new()));
        rows.push((Clients, counted(tr!(ASIO_CLIENTS), session.clients.len())));
        rows.push((
            Looper,
            if session.looping {
                tr!(DISABLE_LOOPER)
            } else {
                tr!(ENABLE_LOOPER)
            }
            .into(),
        ));
        rows.push((
            Network2,
            if session.jobs[live::NETWORK2_IN_JOB].is_some()
                || session.jobs[live::NETWORK2_OUT_JOB].is_some()
            {
                tr!(STOP_NETWORK_2)
            } else {
                tr!(START_NETWORK_2)
            }
            .into(),
        ));

        let managed = live::daw_running(model);
        if !managed || session.wdm {
            rows.push((Separator, String::new()));
        }
        if !managed {
            rows.push((
                Recovery,
                if session.recover {
                    tr!(DISABLE_ASIO_RECOVERY)
                } else {
                    tr!(ENABLE_ASIO_RECOVERY)
                }
                .into(),
            ));
        }
        if session.wdm {
            rows.push((
                KeepOpen,
                counted(tr!(KEEP_WASAPI_OUTPUTS_OPEN), session.warm.len()),
            ));
        }
    } else {
        let mut tabs = model.prefs.tabs().peekable();
        if tabs.peek().is_some() {
            rows.push((Separator, String::new()));
        }
        for (id, label) in tabs {
            let text = if model.tab() == id {
                format!("✓  {label}")
            } else if model.has_pair(id) {
                local_format!(FMT_SHOW, label = label)
            } else {
                local_format!(FMT_ADD_TO_PROFILE, label = label)
            };
            rows.push((Rack(id), text));
        }
    }
    rows.push((Separator, String::new()));
    if model.live.is_none() {
        rows.push((Test, test_label(model.source, model.wdm_width())));
    }
    rows.push((Status, tr!(SHOW_MODULE_STATUS).into()));
    if model.last_wdm_failure.is_some() || model.live.as_ref().is_some_and(|session| session.wdm) {
        rows.push((Diagnostics, tr!(SHOW_WDM_DIAGNOSTICS).into()));
    }
    rows
}

fn test_label(source: Option<usize>, width: u8) -> String {
    let test = tr!(TEST_ROUTING);
    match source {
        Some(_) => format!("{test} ({})…", src_label(source, width)),
        None => format!("{test}…"),
    }
}

pub(super) unsafe fn select(win: HWND) -> Option<Command> {
    let (actions, labels): (Vec<_>, Vec<_>) = app(|model| entries(model)).into_iter().unzip();
    let index = menu(win, labels)?;
    actions.get(index).copied()
}

#[cfg(test)]
pub(crate) fn check_tools(model: &mut App, managed: bool) {
    use Command::*;
    let original = model.live.as_ref().unwrap().wdm;
    for wdm in [false, true] {
        model.live.as_mut().unwrap().wdm = wdm;
        let rows = entries(model);
        assert!(rows
            .iter()
            .all(|(cmd, label)| (*cmd == Separator) == label.is_empty() && !label.contains("(0)")));
        let commands: Vec<_> = rows.into_iter().map(|(cmd, _)| cmd).collect();
        assert_eq!(commands.contains(&Recovery), !managed);
        assert_eq!(commands.contains(&KeepOpen), wdm);
        assert_eq!(commands.contains(&Diagnostics), wdm);
        assert_eq!(
            &commands[..6],
            &[
                AsioPanel,
                WindowsSound,
                Separator,
                Clients,
                Looper,
                Network2
            ]
        );
        assert!(!commands
            .windows(2)
            .any(|pair| pair == [Separator, Separator]));
    }
    model.live.as_mut().unwrap().wdm = original;
}

#[test]
#[ignore = "isolated mock ASIO owner"]
fn wdm_failure_survives_replacement_and_clean_stop() {
    use asio_link_host::i18n::{self, Language};
    use asio_link_host::vad::{Fault, RecoveryStatus, TransferWaits};
    let mut model = App::new();
    let mut failed = Live::simulated(model.profile.clone());
    failed.mock().silence().unwrap();
    assert!(failed.tick(&model.profile));
    // A synchronous stall can precede any pending I/O or transfer error.
    failed.activity.wdm_waits = Some(TransferWaits {
        max_submit_us: 9217,
        slow_transfers: 3,
        ..Default::default()
    });
    assert!(WdmSummary::failure(&failed).is_some());
    failed.activity.wdm_waits = Some(TransferWaits {
        pending: 23,
        timeouts: 7,
        cancel_requests: 7,
        retired: 1,
        max_submit_us: 9217,
        slow_transfers: 3,
        guarded: true,
    });
    failed.activity.timing.max_wdm_read = 22654;
    failed.activity.timing.max_wdm_write = 177;
    failed.activity.wdm.as_mut().unwrap().failed_reads = 7;
    model.live = Some(failed);
    let active = asio_status(&model);
    let language = i18n::language();
    let labels = [
        ("ru", "9217 мкс", "WDM в отдельном потоке"),
        ("en", "9217 µs", "Separate WDM thread"),
    ];
    for (code, time, isolation) in labels {
        i18n::set_language(Language::from_code(code).unwrap());
        let report = wdm_diagnostics(&model);
        assert!(report.contains(time));
        assert!(report.contains(&local_format!(FMT_WDM_SUBMIT, 9217, 3)));
        assert!(report.contains(&format!("{isolation} · {}", tr!(ON))));
    }
    i18n::set_language(language);
    let session = model.live.as_mut().unwrap();
    session.activity.wdm_recovery = Some(RecoveryStatus {
        reconnecting: true,
        offline: true,
        attempts: 2,
        recovered: 0,
        last_error: Some(Fault::System(0x80070005u32 as i32)),
    });
    assert!(session.status().contains(tr!(RECONNECTING)));
    assert!(session.waiting().is_none());
    let now = std::time::Instant::now();
    for row in 0..12 {
        assert_eq!(
            session.lost_row(row, now),
            matches!(row as u32, SPEAKERS_IN | MIX_OUT)
        );
    }
    assert_eq!(asio_status(&model), active);
    assert!(module_status(&model).contains(tr!(RECONNECTING)));
    let ongoing = wdm_diagnostics(&model);
    assert!(ongoing.contains(&local_format!(FMT_WDM_RECOVERY, 2, 0)));
    assert!(ongoing.contains("0x80070005"));

    let session = model.live.as_mut().unwrap();
    session.activity.wdm_recovery.as_mut().unwrap().offline = false;
    assert!(session.status().contains(tr!(RECONNECTING)));
    assert!(!session.lost_row(SPEAKERS_IN as usize, now));
    assert!(!session.lost_row(MIX_OUT as usize, now));
    session.activity.wdm_recovery = Some(RecoveryStatus {
        attempts: 3,
        recovered: 1,
        ..Default::default()
    });
    assert!(!session.status().contains(tr!(RECONNECTING)));
    assert!(!session.lost_row(SPEAKERS_IN as usize, now));
    assert!(!session.lost_row(MIX_OUT as usize, now));
    assert_eq!(asio_status(&model), active);
    assert!(!wdm_diagnostics(&model).contains("0x80070005"));
    drop(live::detach(&mut model));
    for (code, time, isolation) in labels {
        i18n::set_language(Language::from_code(code).unwrap());
        let report = wdm_diagnostics(&model);
        assert!(report.contains(time));
        assert!(report.contains(&local_format!(FMT_WDM_SUBMIT, 9217, 3)));
        assert!(!report.contains(isolation));
    }
    i18n::set_language(language);
    let saved = wdm_diagnostics(&model);
    assert!(saved.contains(&local_format!(FMT_WDM_RECOVERY, 3, 1)));
    assert!(saved.contains(&local_format!(FMT_WDM_WAITS, 23, 7, 7, 1)));
    assert!(saved.contains(&local_format!(FMT_WDM_MAXIMUM, 22654, 177)));
    assert!(saved.contains(&local_format!(FMT_WDM_ERRORS, 7, 0, 0)));
    assert!(!saved.contains(tr!(WAITING_FOR_THE_FIRST_WDM_BLOCK)));
    assert!(entries(&model)
        .iter()
        .any(|(c, _)| *c == Command::Diagnostics));
    model.live = Some(Live::simulated(model.profile.clone()));
    assert!(wdm_diagnostics(&model).contains(tr!(WAITING_FOR_THE_FIRST_WDM_BLOCK)));
    let current = model.live.as_mut().unwrap();
    current.mock().silence().unwrap();
    assert!(current.tick(&model.profile));
    current.activity.wdm_waits = Some(TransferWaits {
        pending: 18,
        max_submit_us: 17,
        ..Default::default()
    });
    let report = wdm_diagnostics(&model);
    assert!(report.starts_with(&saved));
    assert!(report.contains(tr!(WDM_CURRENT_SESSION)));
    assert!(report.contains(&local_format!(FMT_WDM_WAITS, 18, 0, 0, 0)));
    assert!(report.contains(&local_format!(FMT_WDM_SUBMIT, 17, 0)));
    assert_eq!(report.matches(tr!(WDM_ISOLATION)).count(), 1);
    assert!(report.contains(&format!("{} · {}", tr!(WDM_ISOLATION), tr!(OFF))));
    drop(live::detach(&mut model));
    assert_eq!(wdm_diagnostics(&model), saved);
}

#[test]
fn offline_tools_follow_enabled_tabs() {
    use Command::*;
    let mut model = App::new();
    model.prefs.network = false;
    model.prefs.looper = false;
    model.prefs.net2 = false;
    let actions = |model: &App| {
        entries(model)
            .into_iter()
            .map(|(cmd, _)| cmd)
            .collect::<Vec<_>>()
    };
    assert_eq!(actions(&model), [WindowsSound, Separator, Test, Status]);
    model.prefs.net2 = true;
    assert_eq!(
        actions(&model),
        [
            WindowsSound,
            Separator,
            Rack(NETWORK2_TAB),
            Separator,
            Test,
            Status
        ]
    );
}
