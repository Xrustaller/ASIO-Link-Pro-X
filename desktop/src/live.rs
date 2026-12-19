use super::*;
use asio_link_core::oas::Profile;
use asio_link_host::{catalog::Preset, Activity, Error, ResetReason, Standalone};

enum Owner {
    Device(Box<Standalone>),
    #[cfg(test)]
    Mock(Box<asio_link_host::probe::Probe>),
}
pub struct Live {
    pub jobs: [Option<asio_link_host::media::Job>; 5],
    pub looping: bool,
    pub started: bool,
    pub tone: bool,
    pub through: bool,
    pub wave: Option<asio_link_host::warm::WaveTone>,
    pub warm: Vec<asio_link_host::warm::KeepOpen>,
    pub recover: bool,

    recovered: bool,
    pub primary: Option<asio_link_host::invite::Ticket>,
    pub clients: Vec<asio_link_host::invite::Ticket>,
    owner: Owner,
    policy: Option<asio_link_host::warm::PolicySession>,
    pub wdm: bool,
    pub initial_flags: [bool; 11],
    pub activity: Box<Activity>,
    pending: bool,
    pub rejected: bool,
}
impl Live {
    fn new(owner: Owner, wdm: bool) -> Self {
        Self {
            jobs: [None, None, None, None, None],
            looping: false,
            started: true,
            tone: false,
            through: false,
            wave: None,
            policy: None,
            warm: Vec::new(),
            recover: false,
            recovered: false,

            primary: None,
            clients: vec![],
            owner,
            wdm,
            initial_flags: tool::Prefs::default().flags(),
            activity: Box::default(),
            pending: false,
            rejected: false,
        }
    }
    pub fn stream(&self) -> &Standalone {
        match &self.owner {
            Owner::Device(s) => s,
            #[cfg(test)]
            Owner::Mock(p) => p.stream(),
        }
    }
    #[cfg(test)]
    pub fn simulated(p: Profile) -> Self {
        Self::new(
            Owner::Mock(Box::new(asio_link_host::probe::Probe::new(p).unwrap())),
            true,
        )
    }
    #[cfg(test)]
    pub fn pulse(&mut self, source: usize) -> [f32; 96] {
        let Owner::Mock(p) = &mut self.owner else {
            panic!()
        };
        p.measure(source).unwrap()
    }
    #[cfg(test)]
    pub fn mock(&mut self) -> &mut asio_link_host::probe::Probe {
        let Owner::Mock(p) = &mut self.owner else {
            panic!()
        };
        p
    }
    pub fn switch_profile(&mut self, profile: &Profile) -> Result<(), String> {
        for attempt in 0..=20 {
            let copy = Profile::parse(profile.bytes().to_vec()).unwrap();
            match self.stream().update(copy) {
                Ok(()) => {
                    self.pending = false;
                    self.rejected = false;
                    return Ok(());
                }
                Err(Error::Busy) if attempt < 20 => {
                    std::thread::sleep(std::time::Duration::from_millis(2))
                }
                Err(e) => {
                    return Err(asio_link_host::local_format!(
                        "Ошибка маршрутизации · {e:?}",
                        "Routing error · {e:?}"
                    ))
                }
            }
        }
        unreachable!()
    }
    pub fn apply(&mut self, profile: &Profile) {
        let result = self
            .stream()
            .update(Profile::parse(profile.bytes().to_vec()).unwrap());
        self.pending = matches!(result, Err(Error::Busy));
        self.rejected = result.is_err() && !self.pending;
    }
    pub fn tick(&mut self, profile: &Profile) -> bool {
        if self.pending {
            self.apply(profile)
        }
        match self.stream().poll() {
            Ok(a) => {
                *self.activity = a;
                !self.activity.reset
            }
            Err(Error::Busy) => true,
            Err(_) => false,
        }
    }
    pub fn can_recover(&self) -> bool {
        self.started
            && self.recover
            && !self.rejected
            && !self.pending
            && self.jobs.iter().all(Option::is_none)
            && !self.looping
            && self.primary.is_none()
            && self.clients.is_empty()
    }
    pub fn status(&self) -> String {
        if !self.started {
            return asio_link_host::local_format!(
                "ASIO готов · {} Гц · {} сэмплов",
                "ASIO ready · {} Hz · {} samples",
                self.stream().rate(),
                self.stream().frames()
            );
        }
        if self.tone || self.wave.is_some() {
            return asio_link_host::tr!("Тестовый тон включён", "Test tone on").into();
        }
        if self.warm.iter().any(|w| w.failed()) {
            return asio_link_host::tr!("Ошибка WASAPI", "WASAPI error").into();
        }
        if self.rejected {
            return asio_link_host::tr!(
                "Ошибка маршрутизации · проверьте задержки WDM",
                "Routing error · check WDM latency"
            )
            .into();
        }
        if self.pending {
            return asio_link_host::tr!("Применение маршрутов…", "Applying routes…").into();
        }
        let s = self.stream();
        if let Some((i, hz)) = self.activity.wdm.as_ref().and_then(|m| {
            m.mismatched_hz
                .iter()
                .enumerate()
                .find_map(|(i, hz)| hz.map(|v| (i, v)))
        }) {
            return asio_link_host::local_format!(
                "Несовпадение частот · WDM {:02} — {} Гц · ASIO — {} Гц",
                "Rate mismatch · WDM {:02} — {} Hz · ASIO — {} Hz",
                i + 1,
                hz,
                s.rate()
            );
        }
        let mut warm = String::new();
        if !self.warm.is_empty() {
            warm.push_str(&format!("  ·  WASAPI ×{}", self.warm.len()));
        }
        if self.recovered {
            warm.push_str(asio_link_host::tr!("  ·  восстановлено", "  ·  recovered"));
        }
        let delay = s
            .latency()
            .map(|[a, b]| {
                asio_link_host::local_format!(
                    "  ·  вход {:.1} / выход {:.1} мс",
                    "  ·  in {:.1} / out {:.1} ms",
                    a as f64 * 1000. / s.rate(),
                    b as f64 * 1000. / s.rate()
                )
            })
            .unwrap_or_default();
        asio_link_host::local_format!(
            "{} Гц  ·  {} сэмплов{}{warm}",
            "{} Hz  ·  {} samples{}{warm}",
            s.rate(),
            s.frames(),
            delay
        )
    }
}

const TIMER: usize = 71;
pub unsafe fn stop(win: HWND) {
    tray::set_running(win, false);
    let _ = KillTimer(Some(win), TIMER);
    // A driver can pump window messages during stop/release. Do not hold STATE.
    let live = app(|a| {
        a.switching = true;
        a.preview = None;
        a.live.take()
    });
    let mut issue = None;
    if let Some(mut live) = live {
        for i in 0..5 {
            if live.jobs[i].is_some() {
                if let Err(msg) = crate::devices::finish(&mut live, i) {
                    issue = Some(msg)
                }
            }
        }
        drop(live)
    }
    app(|a| {
        a.switching = false;
        a.measure()
    });
    if let Some(msg) = issue {
        alert(win, &msg)
    }
}
// A primary client can negotiate before createBuffers or after dispose.
// Do not stop a recording, another client, a test tone or network job.
#[inline(never)]
unsafe fn negotiate(win: HWND) -> bool {
    let request = app(|a| {
        if a.switching || a.daw.is_none() {
            return None;
        }
        let l = a.live.as_ref()?;
        let key = l.primary.as_ref()?.key;
        let allowed = l.started
            && !l.looping
            && l.jobs.iter().all(Option::is_none)
            && !l.tone
            && !l.through
            && l.wave.is_none()
            && l.clients.is_empty()
            && !l.rejected
            && !l.pending
            && a.driver.is_some();
        let change = l.stream().change_request(key, allowed)?;
        let prior = (l.stream().rate() as u32, l.stream().frames());
        let wdm = l.wdm;
        let id = a.driver?;
        a.switching = true;
        Some((
            Box::new(a.live.take().unwrap()),
            change,
            prior,
            wdm,
            id,
            a.channels,
            a.prefs.clone(),
        ))
    });
    let Some((mut old, wanted, prior, wdm, id, channels, prefs)) = request else {
        return false;
    };
    let warm = std::mem::take(&mut old.warm);
    let initial = old.initial_flags;
    drop(old);
    let build = |(hz, frames)| -> Result<Box<Live>, String> {
        let mut settings = prefs.clone();
        settings.hz = hz;
        settings.frames = frames;
        let profile = app(|a| Profile::parse(a.profile.bytes().to_vec()).unwrap());
        let mut l = open(
            win,
            Preset {
                id,
                channels,
                profile,
            },
            "ASIO",
            wdm,
            true,
            settings,
        )?;
        if l.stream().rate() != hz as f64 || l.stream().frames() != frames {
            return Err(
                asio_link_host::tr!("Формат ASIO недоступен", "ASIO format unavailable").into(),
            );
        }
        l.initial_flags = initial;
        app(|a| daw::attach(a, &mut l))?;
        Ok(Box::new(l))
    };
    let next = build(wanted).or_else(|_| build(prior));
    let running = next.is_ok();
    app(|a| {
        a.switching = false;
        match next {
            Ok(mut l) => {
                l.warm = warm;
                a.live = Some(*l);
            }
            Err(e) => a.note = e,
        }
    });
    if !running {
        let _ = KillTimer(Some(win), TIMER);
        daw::needs_setup(win);
        tray::set_running(win, false);
    }
    true
}
pub unsafe fn tick(win: HWND, id: usize) {
    if id != TIMER {
        return;
    }
    if negotiate(win) {
        return;
    }
    let event = app(|a| {
        let live = a.live.as_mut()?;
        if live.tick(&a.profile) {
            return None;
        }
        let reason = live.activity.reset_reason;
        Some((reason, reason.is_some() && live.can_recover()))
    });
    if let Some((reason, retry)) = event {
        let why = match reason {
            Some(ResetReason::Rate) => {
                asio_link_host::tr!("изменилась частота", "sample rate changed")
            }
            Some(ResetReason::Buffer) => {
                asio_link_host::tr!("изменился размер буфера", "buffer size changed")
            }
            Some(ResetReason::Driver) => {
                asio_link_host::tr!("драйвер запросил сброс", "driver requested a reset")
            }
            None => asio_link_host::tr!("ошибка опроса ASIO", "ASIO polling failed"),
        };
        if retry {
            reopen(win, why);
            tray::set_running(win, app(|a| a.live.as_ref().is_some_and(|l| l.started)));
        } else {
            stop(win);
            app(|a| {
                a.note =
                    asio_link_host::local_format!("ASIO остановлен · {why}", "ASIO stopped · {why}")
            });
        }
    }
    let _ = InvalidateRect(Some(win), None, false);
}
pub fn daw_running(a: &App) -> bool {
    a.daw.is_some() && a.live.as_ref().is_some_and(|l| l.started)
}
pub fn can_toggle(a: &App) -> bool {
    !a.switching && !daw_running(a)
}
pub unsafe fn toggle(win: HWND) {
    if !app(|a| can_toggle(a)) {
        return;
    }
    if app(|a| a.live.as_ref().is_some_and(|l| l.started)) {
        stop(win);
        return;
    }
    if app(|a| a.live.is_some()) {
        start_ready(win);
        return;
    }
    if tool::prepare_start(win) {
        launch(win, app(|a| a.prefs.wdm), true, false)
    }
}
pub unsafe fn start_ready(win: HWND) {
    let result = devices::control(|l| {
        match &mut l.owner {
            Owner::Device(s) => s.begin().map_err(|e| format!("{e:?}"))?,
            #[cfg(test)]
            Owner::Mock(_) => (),
        }
        l.started = true;
        app(|a| daw::attach(a, l))?;
        if let Some(p) = l.policy.as_mut() {
            p.commit()
        }
        Ok(())
    });
    if let Err(e) = result {
        stop(win);
        alert(win, &e)
    } else {
        tray::set_running(win, true);
    }
}
pub unsafe fn launch(win: HWND, wdm: bool, start: bool, automatic: bool) {
    if app(|a| a.live.is_some() || a.switching) {
        return;
    }
    let Some((id, name)) = app(|a| {
        a.drivers
            .iter()
            .find(|d| Some(d.id) == a.driver)
            .map(|d| (d.id, d.name.clone()))
    }) else {
        alert(
            win,
            asio_link_host::tr!("Выберите драйвер ASIO x64.", "Select an x64 ASIO driver."),
        );
        return;
    };
    let settings = app(|a| a.prefs.clone());
    let warning = format!(
        "{} {} · {name}?{}{}",
        if start {
            asio_link_host::tr!("Запустить", "Start")
        } else {
            asio_link_host::tr!("Подготовить", "Initialize")
        },
        if wdm { "ASIO + WDM" } else { "ASIO" },
        if wdm && settings.format {
            asio_link_host::tr!(
                "\nИзменится формат ASIOVADPRO.",
                "\nThe ASIOVADPRO format will change."
            )
        } else {
            ""
        },
        if wdm && settings.default_audio {
            asio_link_host::tr!(
                "\nЕсли оба устройства ASIOVADPRO 01 доступны, они станут основными до остановки ASIO.",
                "\nIf both ASIOVADPRO 01 devices are available, they will be the defaults until ASIO stops."
            )
        } else {
            ""
        }
    );
    if !automatic && wdm && (settings.format || settings.default_audio) && !confirm(win, &warning) {
        return;
    }
    let preset = app(|a| {
        a.show_pair(4).unwrap();
        a.switching = true;
        a.probe = None;
        a.levels = None;
        Preset {
            id,
            channels: a.channels,
            profile: Profile::parse(a.profile.bytes().to_vec()).unwrap(),
        }
    });
    let result = open(win, preset, &name, wdm, start, settings).and_then(|mut live| {
        if start {
            app(|a| daw::attach(a, &mut live))?;
        }
        Ok(live)
    });
    app(|a| a.switching = false);
    match result {
        Ok(live) => {
            app(|a| {
                a.note.clear();
                a.live = Some(live)
            });
            tray::set_running(win, start);
        }
        Err(e) => {
            let _ = KillTimer(Some(win), TIMER);
            app(|a| a.measure());
            if app(|a| a.daw.is_some()) {
                daw::needs_setup(win);
                let _ = ShowWindow(win, SW_SHOWNOACTIVATE);
            }
            alert(win, &e)
        }
    }
}

#[inline(never)]
unsafe fn open(
    win: HWND,
    preset: Preset,
    name: &str,
    wdm: bool,
    start: bool,
    settings: tool::Prefs,
) -> Result<Live, String> {
    let config = settings.config(preset.channels);
    let mut bridge = preset.activate().map_err(|e| {
        asio_link_host::local_format!(
            "Ошибка открытия {name} (0x{e:08X}).",
            "Could not open {name} (0x{e:08X})."
        )
    })?;
    if wdm {
        bridge.attach_vad().map_err(|e| {
            asio_link_host::local_format!(
                "Не удалось подключить ASIOVADPRO ({e:?}).",
                "Could not connect to ASIOVADPRO ({e:?})."
            )
        })?;
    }
    let mut stream = Standalone::prepare(bridge, win.0, config).map_err(|e| {
        asio_link_host::local_format!(
            "Ошибка подготовки {name} ({e:?}).",
            "Could not initialize {name} ({e:?})."
        )
    })?;
    let mut policy = if wdm {
        asio_link_host::warm::PolicySession::apply(
            stream.rate() as u32,
            stream.pcm_bits,
            settings.format,
            settings.default_audio,
        )
        .unwrap_or_else(|e| {
            eprintln!("ASIOVADPRO policy: {e}");
            None
        })
    } else {
        None
    };
    if start {
        stream.begin().map_err(|e| {
            asio_link_host::local_format!(
                "Ошибка запуска {name} ({e:?}).",
                "Could not start {name} ({e:?})."
            )
        })?;
    }

    if SetTimer(Some(win), TIMER, 80, None) == 0 {
        return Err(
            asio_link_host::tr!("Ошибка мониторинга ASIO.", "ASIO monitoring failed.").into(),
        );
    }
    if start {
        if let Some(p) = policy.as_mut() {
            p.commit()
        }
    }
    let mut l = Live::new(Owner::Device(Box::new(stream)), wdm);
    l.started = start;
    l.initial_flags = settings.flags();
    l.policy = policy;
    Ok(l)
}

// Recreate buffers on the controlling thread only. One attempt per user opt-in.
// Keep WASAPI streams alive across the gap, never re-open files or network clients.
unsafe fn reopen(win: HWND, why: &str) {
    let _ = KillTimer(Some(win), TIMER);
    let (old, profile, id, channels) = app(|a| {
        a.switching = true;
        (
            a.live.take().unwrap(),
            Profile::parse(a.profile.bytes().to_vec()).unwrap(),
            a.driver,
            a.channels,
        )
    });
    let Live {
        warm,
        owner,
        wdm,
        policy,
        ..
    } = old;
    let result = match owner {
        Owner::Device(device) => {
            drop(device);
            drop(policy);
            id.ok_or_else(|| {
                asio_link_host::tr!("Не выбран драйвер", "No driver selected").to_string()
            })
            .and_then(|id| {
                open(
                    win,
                    Preset {
                        id,
                        channels,
                        profile,
                    },
                    "ASIO",
                    wdm,
                    true,
                    app(|a| a.prefs.clone()),
                )
            })
        }
        #[cfg(test)]
        Owner::Mock(probe) => probe
            .reopen(profile)
            .map(|p| Live::new(Owner::Mock(Box::new(p)), wdm))
            .map_err(|e| format!("{e:?}")),
    };
    match result {
        Ok(mut next) => {
            next.warm = warm;
            next.recovered = true;
            app(|a| {
                a.live = Some(next);
                a.switching = false;
                a.note.clear();
            });
        }
        Err(e) => {
            drop(warm);
            app(|a| {
                a.switching = false;
                a.measure();
                a.note = asio_link_host::local_format!(
                    "ASIO остановлен · {why}. {e}",
                    "ASIO stopped · {why}. {e}"
                );
            });
        }
    }
}
