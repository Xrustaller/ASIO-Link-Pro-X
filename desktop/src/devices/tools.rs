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

fn entries(a: &App) -> Vec<(Command, String)> {
    use Command::*;
    let mut rows = Vec::new();
    if a.live.is_some() {
        rows.push((
            AsioPanel,
            tr!("Панель драйвера ASIO…", "ASIO control panel…").into(),
        ));
    }
    rows.push((WindowsSound, tr!("Звук Windows…", "Windows Sound…").into()));
    if let Some(l) = &a.live {
        rows.push((Separator, String::new()));
        rows.push((
            Clients,
            counted(tr!("Клиенты ASIO", "ASIO clients"), l.clients.len()),
        ));
        rows.push((
            Looper,
            if l.looping {
                tr!("Выключить LOOPER", "Disable LOOPER")
            } else {
                tr!("Включить LOOPER…", "Enable LOOPER…")
            }
            .into(),
        ));
        rows.push((
            Network2,
            if l.jobs[3].is_some() || l.jobs[4].is_some() {
                tr!("Остановить NETWORK 2", "Stop NETWORK 2")
            } else {
                tr!("Запустить NETWORK 2…", "Start NETWORK 2…")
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
                    tr!("Отключить автовосстановление ASIO", "Disable ASIO recovery")
                } else {
                    tr!("Включить автовосстановление ASIO…", "Enable ASIO recovery…")
                }
                .into(),
            ));
        }
        if l.wdm {
            rows.push((
                KeepOpen,
                counted(
                    tr!(
                        "Держать выходы WASAPI открытыми",
                        "Keep WASAPI outputs open"
                    ),
                    l.warm.len(),
                ),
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
                local_format!("Открыть {label}", "Show {label}")
            } else {
                local_format!("Добавить {label} в профиль", "Add {label} to profile")
            };
            rows.push((Rack(id), text));
        }
    }
    rows.push((Separator, String::new()));
    if a.live.is_none() {
        rows.push((Test, test_label(a.source)));
    }
    rows.push((Status, tr!("Состояние модулей…", "Module status…").into()));
    if a.live.as_ref().is_some_and(|l| l.wdm) {
        rows.push((
            Diagnostics,
            tr!("Диагностика WDM…", "WDM diagnostics…").into(),
        ));
    }
    rows
}

fn test_label(source: Option<usize>) -> String {
    let test = tr!("Проверка маршрутов", "Test routing");
    match source {
        Some(_) => format!("{test} ({})…", src_label(source)),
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
    a.live.as_mut().unwrap().wdm = original;
}

#[test]
fn offline_tools_follow_enabled_tabs() {
    use Command::*;
    let mut a = App::example();
    a.prefs.network = false;
    a.prefs.looper = false;
    a.prefs.net2 = false;
    let actions = |a: &App| {
        entries(a)
            .into_iter()
            .map(|(cmd, _)| cmd)
            .collect::<Vec<_>>()
    };
    assert_eq!(actions(&a), [WindowsSound, Separator, Test, Status]);
    a.prefs.net2 = true;
    assert_eq!(
        actions(&a),
        [WindowsSound, Separator, Rack(8), Separator, Test, Status]
    );
}
