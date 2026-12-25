use super::*;
use asio_link_host::{local_format, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    AsioPanel,
    WindowsSound,
    WindowsAudio,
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

fn entries(a: &App) -> Vec<(Command, String)> {
    use Command::*;
    let mut rows = Vec::new();
    if a.live.is_some() {
        rows.push((AsioPanel, tr!(ASIO_CONTROL_PANEL).into()));
    }
    rows.push((WindowsSound, tr!(WINDOWS_SOUND).into()));
    rows.push((WindowsAudio, tr!(WINDOWS_AUDIO_DEVICES).into()));
    if let Some(l) = &a.live {
        rows.push((Separator, String::new()));
        rows.push((Clients, counted(tr!(ASIO_CLIENTS), l.clients.len())));
        rows.push((
            Looper,
            if l.looping {
                tr!(DISABLE_LOOPER)
            } else {
                tr!(ENABLE_LOOPER)
            }
            .into(),
        ));
        rows.push((
            Network2,
            if l.jobs[3].is_some() || l.jobs[4].is_some() {
                tr!(STOP_NETWORK_2)
            } else {
                tr!(START_NETWORK_2)
            }
            .into(),
        ));

        let managed = live::daw_running(a);
        if !managed || l.wdm {
            rows.push((Separator, String::new()));
        }
        if !managed {
            rows.push((
                Recovery,
                if l.recover {
                    tr!(DISABLE_ASIO_RECOVERY)
                } else {
                    tr!(ENABLE_ASIO_RECOVERY)
                }
                .into(),
            ));
        }
        if l.wdm {
            rows.push((
                KeepOpen,
                counted(tr!(KEEP_WASAPI_OUTPUTS_OPEN), l.warm.len()),
            ));
        }
    } else {
        let mut tabs = a.prefs.tabs().peekable();
        if tabs.peek().is_some() {
            rows.push((Separator, String::new()));
        }
        for (id, label) in tabs {
            let text = if a.rack == id {
                format!("✓  {label}")
            } else if a.has_pair(id) {
                local_format!(FMT_SHOW, label = label)
            } else {
                local_format!(FMT_ADD_TO_PROFILE, label = label)
            };
            rows.push((Rack(id), text));
        }
    }
    rows.push((Separator, String::new()));
    if a.live.is_none() {
        rows.push((Test, test_label(a.source, a.wdm_width())));
    }
    rows.push((Status, tr!(SHOW_MODULE_STATUS).into()));
    if a.last_wdm_failure.is_some() || a.live.as_ref().is_some_and(|l| l.wdm) {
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
    let (actions, labels): (Vec<_>, Vec<_>) = app(|a| entries(a)).into_iter().unzip();
    let index = menu(win, labels)?;
    actions.get(index).copied()
}

#[cfg(test)]
pub(crate) fn check_tools(a: &mut App, managed: bool) {
    use Command::*;
    let original = a.live.as_ref().unwrap().wdm;
    for wdm in [false, true] {
        a.live.as_mut().unwrap().wdm = wdm;
        let rows = entries(a);
        assert!(rows
            .iter()
            .all(|(cmd, label)| (*cmd == Separator) == label.is_empty() && !label.contains("(0)")));
        let commands: Vec<_> = rows.into_iter().map(|(cmd, _)| cmd).collect();
        assert_eq!(commands.contains(&Recovery), !managed);
        assert_eq!(commands.contains(&KeepOpen), wdm);
        assert_eq!(commands.contains(&Diagnostics), wdm);
        assert_eq!(
            &commands[..7],
            &[
                AsioPanel,
                WindowsSound,
                WindowsAudio,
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
    a.live.as_mut().unwrap().wdm = original;
}

#[test]
#[ignore = "isolated mock ASIO owner"]
fn wdm_failure_survives_replacement_and_clean_stop() {
    use asio_link_host::vad::TransferWaits;
    let mut a = App::new();
    let mut failed = Live::simulated(a.profile.clone());
    failed.mock().silence().unwrap();
    assert!(failed.tick(&a.profile));
    failed.activity.wdm_waits = Some(TransferWaits {
        pending: 23,
        timeouts: 7,
        cancel_requests: 7,
        retired: 1,
    });
    failed.activity.timing.max_wdm_read = 22654;
    failed.activity.timing.max_wdm_write = 177;
    failed.activity.wdm.as_mut().unwrap().failed_reads = 7;
    failed.activity.reset_reason = Some(asio_link_host::ResetReason::Wdm);
    a.live = Some(failed);
    drop(live::detach(&mut a));
    let saved = wdm_diagnostics(&a);
    assert!(saved.contains(&local_format!(FMT_WDM_WAITS, 23, 7, 7, 1)));
    assert!(saved.contains(&local_format!(FMT_WDM_MAXIMUM, 22654, 177)));
    assert!(saved.contains(&local_format!(FMT_WDM_ERRORS, 7, 0, 0)));
    assert!(!saved.contains(tr!(WAITING_FOR_THE_FIRST_WDM_BLOCK)));
    assert!(entries(&a).iter().any(|(c, _)| *c == Command::Diagnostics));
    a.live = Some(Live::simulated(a.profile.clone()));
    assert!(wdm_diagnostics(&a).contains(tr!(WAITING_FOR_THE_FIRST_WDM_BLOCK)));
    let current = a.live.as_mut().unwrap();
    current.mock().silence().unwrap();
    assert!(current.tick(&a.profile));
    current.activity.wdm_waits = Some(TransferWaits {
        pending: 18,
        ..Default::default()
    });
    let report = wdm_diagnostics(&a);
    assert!(report.starts_with(&saved));
    assert!(report.contains(tr!(WDM_CURRENT_SESSION)));
    assert!(report.contains(&local_format!(FMT_WDM_WAITS, 18, 0, 0, 0)));
    drop(live::detach(&mut a));
    assert_eq!(wdm_diagnostics(&a), saved);
}

#[test]
fn offline_tools_follow_enabled_tabs() {
    use Command::*;
    let mut a = App::new();
    a.prefs.network = false;
    a.prefs.looper = false;
    a.prefs.net2 = false;
    let actions = |a: &App| {
        entries(a)
            .into_iter()
            .map(|(cmd, _)| cmd)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        actions(&a),
        [WindowsSound, WindowsAudio, Separator, Test, Status]
    );
    a.prefs.net2 = true;
    assert_eq!(
        actions(&a),
        [
            WindowsSound,
            WindowsAudio,
            Separator,
            Rack(8),
            Separator,
            Test,
            Status
        ]
    );
}
