use asio_link_core::oas::{Profile, Route};
use asio_link_host::{
    catalog::{drivers, Entry, Preset},
    probe::Probe,
};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use windows::core::GUID;
const UNDO_LIMIT: usize = 20;
pub const SIZE: usize = 0x8128;
pub const ROWS: [u32; 7] = [2, 1, 6, 7, 3, 4, 5];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin(pub u32, pub u8);
impl Pin {
    pub fn bus(self) -> bool {
        self.0 == 6 || self.0 == 7
    }
}
pub fn ends(r: Route) -> [Pin; 2] {
    [Pin(r.group, r.row), Pin(6 + r.bank as u32, r.column)]
}
#[derive(Clone, Copy)]
pub struct Drag {
    pub origin: Pin,
    pub cable: Option<Route>,
    pub wire: bool,
    pub xy: (i32, i32),
}
#[derive(Clone, Copy)]
pub struct Knob {
    pub group: u32,
    pub pair: Option<usize>,
    pub y: i32,
    pub initial: f64,
}
pub struct App {
    pub daw: Option<crate::daw::Session>,
    pub knob: Option<Knob>,
    pub prefs: crate::tool::Prefs,
    pub profile: Profile,
    pub routes: Vec<Route>,
    pub selected: Option<Route>,
    pub drag: Option<Drag>,
    // Live previews never swap the network pair used by the audio engine.
    pub preview: Option<u8>,
    pub other_routes: Vec<(u8, Route)>,
    pub drivers: Vec<Entry>,
    pub driver: Option<GUID>,
    pub channels: usize,
    pub source: Option<usize>,
    pub levels: Option<[f32; 96]>,
    pub loop_signal: u64,
    pub(crate) probe: Option<Probe>,
    pub live: Option<crate::live::Live>,
    pub finalizing: Option<crate::devices::Finalizing>,
    /// A failed stream stays marked until the next successful open. Value includes WDM.
    pub failed_stream: Option<bool>,
    pub switching: bool,
    pub flow: bool,
    pub hover: Option<crate::view::Action>,
    pub pressed_reset: Option<crate::view::Action>,
    pub hover_bus: Option<Pin>,
    pub endpoints: crate::endpoint_names::Hover,
    wdm_width: u8,
    pub path: Option<PathBuf>,
    pub profiles: crate::profiles::Library,
    saved: Vec<u8>,
    extra: Vec<u8>,
    pub rack: u8,
    saved_session: Option<(GUID, usize)>,
    pub undo: VecDeque<(u8, Vec<u8>)>,
    pub note: String,
}
pub(crate) fn empty_profile() -> Profile {
    let mut b = vec![0; SIZE * 5];
    for (i, s) in b.chunks_exact_mut(SIZE).enumerate() {
        for (f, n) in s
            .chunks_exact_mut(4)
            .zip([0x404a7f, SIZE as u32, i as u32 + 1, 256])
        {
            f.copy_from_slice(&n.to_le_bytes())
        }
        s[16..0x8010].fill(255);
        if i == 2 {
            for d in s[0x80a8..].chunks_exact_mut(8) {
                d.copy_from_slice(&25f64.to_le_bytes())
            }
        }
        if i >= 3 {
            s[0x8012..0x801b].copy_from_slice(b"127.0.0.1");
            s[0x8094..0x8098].copy_from_slice(&16u32.to_le_bytes());
            s[0x8098..0x809c].copy_from_slice(&44100u32.to_le_bytes())
        }
    }
    Profile::parse(b).unwrap()
}
#[cfg(test)]
fn demo() -> Profile {
    let mut p = empty_profile();
    let mut link = |group, bank, row, column| {
        p.set(Route {
            group,
            bank,
            row,
            column,
            level: 256,
        })
        .unwrap()
    };
    for i in 0..32 {
        if i < 2 {
            link(1, 0, i, i);
            link(2, 1, i, i)
        } else {
            link(2, 0, i, i)
        }
        if i != 14 && i != 15 {
            link(3, 1, i, if (2..14).contains(&i) { i + 2 } else { i })
        }
    }
    p
}
impl App {
    pub fn new() -> Self {
        Self::with_profile(empty_profile(), None)
    }
    #[cfg(test)]
    pub fn example() -> Self {
        Self::with_profile(demo(), Some(32))
    }
    fn with_profile(profile: Profile, source: Option<usize>) -> Self {
        let mut a = Self {
            daw: None,
            prefs: Default::default(),
            saved: profile.bytes().to_vec(),
            extra: Vec::new(),
            rack: 4,
            saved_session: None,
            profile,
            routes: vec![],
            selected: None,
            drag: None,
            knob: None,
            preview: None,
            other_routes: vec![],
            drivers: drivers().unwrap_or_default(),
            driver: None,
            channels: 32,
            source,
            levels: None,
            loop_signal: 0,
            probe: None,
            live: None,
            finalizing: None,
            failed_stream: None,
            switching: false,
            flow: true,
            hover: None,
            pressed_reset: None,
            hover_bus: None,
            endpoints: Default::default(),
            wdm_width: asio_link_host::vad::configured_layout().map_or(2, |v| v.settings().1 as u8),
            path: None,
            profiles: Default::default(),
            undo: VecDeque::new(),
            note: String::new(),
        };
        a.refresh();
        a
    }
    pub fn clear_document(&mut self) {
        self.path = None;
        self.saved_session = None;
        self.profile = empty_profile();
        self.saved = self.profile.bytes().to_vec();
        self.extra.clear();
        self.rack = 4;
        self.preview = None;
        self.undo.clear();
        self.source = None;
        self.refresh();
    }
    pub fn restore_tool(&mut self, bytes: &[u8]) {
        self.show_document(bytes.to_vec(), 4);
        self.sync_tabs();
        self.saved = bytes.to_vec();
    }
    pub fn label(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(asio_link_host::tr!("Без профиля", "No profile").into())
    }
    pub fn profile_matches_driver(&self) -> bool {
        self.saved_session
            .is_none_or(|(id, _)| self.driver == Some(id))
    }
    pub fn host_snapshot(&self) -> Result<Vec<u8>, String> {
        // An on-disk profile must be compared to its last saved revision on restart.
        if self.path.is_some() {
            Ok(self.saved.clone())
        } else {
            self.encode(false)
        }
    }
    pub fn dirty(&self) -> bool {
        (if self.rack == 4 {
            !self.saved.starts_with(self.profile.bytes())
                || self.saved.get(5 * SIZE..) != Some(self.extra.as_slice())
        } else {
            self.saved != self.canonical(self.profile.bytes())
        }) || self
            .saved_session
            .is_some_and(|(id, n)| self.driver != Some(id) || self.channels != n)
    }
    // Commit the audio graph before publishing a new document or changing the recent list.
    fn apply_document(&mut self, profile: &Profile, extra: &[u8]) -> Result<(), String> {
        let Some(l) = &self.live else { return Ok(()) };
        if (l.looping || l.jobs[3..].iter().any(Option::is_some)) && extra != self.extra {
            return Err(asio_link_host::tr!(
                "Остановите LOOPER и NETWORK 2 перед сменой их маршрутов.",
                "Stop LOOPER and NETWORK 2 before changing their routes."
            )
            .into());
        }
        for g in [4, 5] {
            if l.jobs[(g - 3) as usize].is_none() {
                continue;
            }
            let base = self.block(g);
            let block = profile
                .bytes()
                .chunks_exact(SIZE)
                .find(|b| b[8] == g as u8)
                .unwrap();
            if self.profile.bytes()[base + 0x8010..base + SIZE] != block[0x8010..] {
                return Err(asio_link_host::tr!(
                    "Сначала отключите сетевое соединение.",
                    "Disconnect the network stream first."
                )
                .into());
            }
        }
        self.live.as_mut().unwrap().switch_profile(profile)
    }
    pub fn load(&mut self, path: &Path) -> Result<(), String> {
        if !matches!(
            path.metadata().map_err(|e| e.to_string())?.len(),
            165320 | 165368 | 231448 | 297576
        ) {
            return Err(asio_link_host::tr!(
                "Нужен профиль OAS или сессия ALP.",
                "Select an OAS profile or ALP session."
            )
            .into());
        }
        let b = std::fs::read(path).map_err(|e| e.to_string())?;
        let alp = b.len() == 165368;
        let p = if alp {
            let s = Preset::parse(&b).map_err(|_| {
                asio_link_host::tr!(
                    "Повреждён заголовок сессии ALP.",
                    "Invalid ALP session header."
                )
            })?;
            if self.live.is_some() {
                if self.driver != Some(s.id) || self.channels != s.channels {
                    return Err(asio_link_host::tr!(
                        "Для смены драйвера или каналов остановите ASIO.",
                        "Stop ASIO to change drivers or channels."
                    )
                    .into());
                }
                self.apply_document(&s.profile, &[])?;
            } else {
                self.driver = Some(s.id);
                self.channels = s.channels;
                self.prefs.inputs = s.channels;
                self.prefs.outputs = s.channels;
            }
            self.extra.clear();
            s.profile
        } else {
            let doc = asio_link_core::oas::Document::parse(b).map_err(|_| {
                asio_link_host::tr!(
                    "Неверная структура профиля OAS.",
                    "Invalid OAS profile structure."
                )
            })?;
            self.apply_document(&doc.main, &doc.extra)?;
            self.extra = doc.extra;
            doc.main
        };
        self.saved_session = if !alp {
            None
        } else {
            self.driver.map(|id| (id, self.channels))
        };
        self.rack = 4;
        self.saved = p.bytes().to_vec();
        self.saved.extend(&self.extra);
        self.profile = p;
        self.path = Some(path.into());
        self.undo.clear();
        self.preview = None;
        self.refresh_controls();
        self.sync_tabs();
        if self.live.is_none() {
            self.measure();
        }
        Ok(())
    }
    pub fn encode(&self, alp: bool) -> Result<Vec<u8>, String> {
        let mut data = vec![];
        if alp {
            if !self.extra.is_empty() {
                return Err(asio_link_host::tr!(
                    "Для дополнительных групп нужен OAS.",
                    "Additional groups require OAS."
                )
                .into());
            }
            let id = self.driver.ok_or(asio_link_host::tr!(
                "Выберите ASIO-драйвер для сессии ALP.",
                "Select an ASIO driver for the ALP session."
            ))?;
            data.extend_from_slice(b"ALPX64\x01\0");
            data.extend(format!("{id:?}").bytes());
            data.extend((self.channels as u32).to_le_bytes());
        }
        data.extend(self.canonical(self.profile.bytes()));
        Ok(data)
    }
    pub fn save_copy(&mut self, path: &Path) -> Result<(), String> {
        self.write_new(path, false)
    }
    pub fn create_profile(&mut self, path: &Path) -> Result<(), String> {
        self.write_new(path, true)
    }
    fn write_new(&mut self, path: &Path, empty: bool) -> Result<(), String> {
        let ext = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if ext != "oas" && ext != "alp" {
            return Err(asio_link_host::tr!(
                "Выберите расширение .OAS или .ALP.",
                "Choose .OAS or .ALP."
            )
            .into());
        }
        let data = if empty {
            if ext != "oas" {
                return Err(asio_link_host::tr!(
                    "Укажите расширение .OAS.",
                    "Use the .OAS extension."
                )
                .into());
            }
            empty_profile().bytes().to_vec()
        } else {
            self.encode(ext == "alp")?
        };
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    asio_link_host::tr!("Файл уже существует.", "File already exists.").to_string()
                } else {
                    e.to_string()
                }
            })?;
        f.write_all(&data)
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        if empty {
            self.clear_document();
        }
        self.saved_session = if ext == "alp" {
            self.driver.map(|id| (id, self.channels))
        } else {
            None
        };
        self.saved = self.canonical(self.profile.bytes());
        self.path = Some(path.into());
        self.note.clear();
        Ok(())
    }
    pub fn save_current(&mut self) -> Result<(), String> {
        let path = self.path.as_ref().ok_or(asio_link_host::tr!(
            "Выберите профиль.",
            "Select a profile."
        ))?;
        let data = self.encode(self.saved_session.is_some())?;
        let disk = std::fs::read(path).map_err(|e| e.to_string())?;
        let unchanged = if let Some((id, n)) = self.saved_session {
            Preset::parse(&disk)
                .is_ok_and(|s| s.id == id && s.channels == n && s.profile.bytes() == self.saved)
        } else {
            disk == self.saved
        };
        if !unchanged {
            return Err(asio_link_host::tr!(
                "Файл изменён. Сохраните копию.",
                "File changed on disk. Save a copy."
            )
            .into());
        }
        crate::profiles::replace(path, &data).map_err(|e| e.to_string())?;
        if self.saved_session.is_some() {
            self.saved_session = self.driver.map(|id| (id, self.channels));
        }
        self.saved = self.canonical(self.profile.bytes());
        self.note.clear();
        Ok(())
    }
    // Expose one auxiliary pair through the same two editable slots as
    // NETWORK. Swap only the payload, retaining original OAS ordering and IDs.
    fn swap_pair(bytes: &mut [u8], rack: u8) {
        if rack == 4 {
            return;
        }
        let (main, extra) = bytes.split_at_mut(5 * SIZE);
        let pair = extra
            .chunks_exact_mut(2 * SIZE)
            .find(|b| b[8] == rack)
            .unwrap();
        for b in main.chunks_exact_mut(SIZE) {
            if matches!(b[8], 4 | 5) {
                let start = (b[8] - 4) as usize * SIZE;
                b[12..].swap_with_slice(&mut pair[start + 12..start + SIZE]);
            }
        }
    }
    fn canonical(&self, main: &[u8]) -> Vec<u8> {
        let mut b = Vec::with_capacity(main.len() + self.extra.len());
        b.extend(main);
        b.extend(&self.extra);
        Self::swap_pair(&mut b, self.rack);
        b
    }
    fn show_document(&mut self, mut b: Vec<u8>, rack: u8) {
        Self::swap_pair(&mut b, rack);
        self.extra = b.split_off(5 * SIZE);
        self.profile = Profile::parse(b).unwrap();
        self.rack = rack;
        self.refresh()
    }
    pub fn has_pair(&self, rack: u8) -> bool {
        rack == 4 || self.extra.chunks_exact(2 * SIZE).any(|p| p[8] == rack)
    }
    pub fn show_pair(&mut self, rack: u8) -> Result<(), String> {
        if self.live.is_some() && matches!(rack, 4 | 6 | 8) && self.has_pair(rack) {
            self.preview = (rack != 4).then_some(rack);
            self.hover_bus = None;
            self.selected = None;
            self.drag = None;
            self.note.clear();
            return Ok(());
        }
        if self.live.is_some() || !matches!(rack, 4 | 6 | 8) {
            return Err(asio_link_host::tr!(
                "Остановите сессию перед сменой группы.",
                "Stop the session before switching groups."
            )
            .into());
        }
        if self.rack == rack {
            return Ok(());
        }
        let mut bytes = self.canonical(self.profile.bytes());
        if !self.has_pair(rack) {
            if rack == 6 && self.has_pair(5) {
                return Err(asio_link_host::tr!(
                    "LOOPER недоступен · дубликат группы 5.",
                    "LOOPER unavailable · duplicate group 5."
                )
                .into());
            }
            self.push_undo(bytes.clone());
            let template = empty_profile();
            let at = if rack == 6 { 5 * SIZE } else { bytes.len() };
            let mut pair = template.bytes()[3 * SIZE..].to_vec();
            for (i, b) in pair.chunks_exact_mut(SIZE).enumerate() {
                b[8..12].copy_from_slice(&(rack as u32 + i as u32).to_le_bytes());
            }
            bytes.splice(at..at, pair);
        }
        self.show_document(bytes, rack);
        Ok(())
    }
    pub fn block(&self, g: u32) -> usize {
        self.profile
            .bytes()
            .chunks_exact(SIZE)
            .position(|s| s[8] == g as u8)
            .unwrap()
            * SIZE
    }
    fn delay_offset(&self, g: u32, pair: usize) -> usize {
        self.block(g) + if g == 4 { 0x80a0 } else { 0x80a8 + 8 * pair }
    }
    pub fn delay(&self, g: u32, pair: usize) -> f64 {
        let i = self.delay_offset(g, pair);
        f64::from_le_bytes(self.profile.bytes()[i..i + 8].try_into().unwrap())
    }
    pub fn tab_visible(&self, id: u8) -> bool {
        self.prefs.tabs().any(|(tab, _)| tab == id)
    }
    pub fn sync_tabs(&mut self) {
        if self.tab_visible(self.tab()) {
            return;
        }
        // Never create a rack just because its tab became visible.
        let next = self
            .prefs
            .tabs()
            .map(|(id, _)| id)
            .find(|&id| self.has_pair(id))
            .unwrap_or(4);
        self.drag = None;
        self.knob = None;
        self.selected = None;
        self.hover_bus = None;
        if self.tab() != next {
            let note = std::mem::take(&mut self.note);
            let _ = self.show_pair(next);
            self.note = note;
        }
    }
    pub fn tab(&self) -> u8 {
        self.preview.unwrap_or(self.rack)
    }
    pub fn tab_routes(&self) -> impl Iterator<Item = (u8, Route)> + '_ {
        self.routes
            .iter()
            .filter(|r| matches!(r.group, 4 | 5))
            .map(|&r| (self.rack, r))
            .chain(self.other_routes.iter().copied())
    }
    pub fn wdm_width(&self) -> u8 {
        self.live
            .as_ref()
            .and_then(|l| l.activity.wdm.as_ref())
            .map_or(self.wdm_width, |m| if m.devices == 4 { 8 } else { 2 })
    }
    pub fn count(&self, g: u32) -> u8 {
        let cfg = self.prefs.config(self.channels);
        match g {
            1 => self
                .live
                .as_ref()
                .map_or(2, |s| s.stream().physical()[0].clamp(0, 64) as u8),
            6 => cfg.inputs as u8,
            7 => cfg.outputs as u8,
            4 | 5 if self.tab() == 6 => self.channels as u8,
            4 | 5 => 16,
            _ => 32, // Both WDM layouts expose 32 pins.
        }
    }
    pub fn measure(&mut self) {
        self.loop_signal = 0;
        self.levels = None;
        self.note.clear();
        if let Some(live) = &mut self.live {
            live.apply(&self.profile);
            return;
        }
        let Some(src) = self.source else {
            self.probe = None;
            return;
        };
        let profile = Profile::parse(self.profile.bytes().to_vec()).unwrap();
        let ok = if let Some(probe) = &self.probe {
            probe.update(profile).is_ok()
        } else {
            self.probe = Probe::new(profile).ok();
            self.probe.is_some()
        };
        if ok {
            let probe = self.probe.as_mut().unwrap();
            self.levels = if self.rack == 6 {
                // Always start with empty feedback and advance exactly one return.
                let result = (|| -> Result<[f32; 96], asio_link_host::Error> {
                    probe.stream().looper(Some(&self.profile))?;
                    let mut first = probe.measure(src)?;
                    self.loop_signal = probe.stream().looper_signal();
                    let delayed = probe.silence()?;
                    for (to, x) in first.iter_mut().zip(delayed) {
                        if x.abs() > to.abs() {
                            *to = x
                        }
                    }
                    Ok(first)
                })();
                let _ = probe.stream().looper(None);
                result.ok()
            } else {
                probe.measure(src).ok()
            }
        }
        if self.levels.is_none() {
            self.note = asio_link_host::tr!(
                "Ошибка теста · проверьте задержки WDM",
                "Test failed · check WDM latency"
            )
            .into()
        }
    }
    fn refresh_controls(&mut self) {
        self.note.clear();
        self.drag = None;
        self.knob = None;
        self.selected = None;
        self.hover_bus = None;
        self.routes = self.profile.routes().collect();
        if self.preview.is_some_and(|id| !self.has_pair(id)) {
            self.preview = None;
        }
        self.other_routes.clear();
        for pair in self.extra.chunks_exact(2 * SIZE) {
            if !matches!(pair[8], 6 | 8) {
                continue;
            }
            let id = if pair[8] == self.rack { 4 } else { pair[8] };
            self.other_routes
                .extend(Profile::block_routes(pair).map(|mut r| {
                    r.group = 4 + r.group % 2;
                    (id, r)
                }));
        }
    }
    pub fn refresh(&mut self) {
        self.refresh_controls();
        self.measure()
    }
    pub fn toggle_sync(&mut self) {
        let old = self.profile.bytes().to_vec();
        let mut b = old.clone();
        let offset = self.block(4) + 0x8011;
        b[offset] = u8::from(b[offset] == 0);
        self.profile = Profile::parse(b).unwrap();
        self.commit(old)
    }
    pub fn network(&mut self, g: u32, addr: &str, rate: u32, bits: u16, delay: f64) {
        let old = self.profile.bytes().to_vec();
        let mut b = old.clone();
        let o = self.block(g);
        b[o + 0x8012..o + 0x8092].fill(0);
        b[o + 0x8012..o + 0x8012 + addr.len()].copy_from_slice(addr.as_bytes());
        if g == 5 {
            b[o + 0x8094..o + 0x8098].copy_from_slice(&(bits as u32).to_le_bytes());
            b[o + 0x8098..o + 0x809c].copy_from_slice(&rate.to_le_bytes());
        } else {
            b[o + 0x80a0..o + 0x80a8].copy_from_slice(&delay.to_le_bytes())
        }
        self.profile = Profile::parse(b).unwrap();
        self.commit(old)
    }
    fn push_undo(&mut self, snapshot: Vec<u8>) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.pop_front();
        }
        self.undo.push_back((self.rack, snapshot));
    }
    fn commit(&mut self, old: Vec<u8>) {
        if old != self.profile.bytes() {
            self.push_undo(self.canonical(&old));
            self.refresh()
        }
    }
    pub fn undo(&mut self) {
        if self.live.is_none() {
            if let Some((rack, bytes)) = self.undo.pop_back() {
                self.show_document(bytes, rack);
                self.sync_tabs();
            }
            return;
        }
        // Undo snapshots use canonical rack order. Keep the current document
        // and history intact until the running graph accepts the replacement.
        let Some((_, bytes)) = self.undo.back() else {
            return;
        };
        let Ok(doc) = asio_link_core::oas::Document::parse(bytes.clone()) else {
            self.note = asio_link_host::tr!(
                "Неверная структура профиля OAS.",
                "Invalid OAS profile structure."
            )
            .into();
            return;
        };
        if let Err(message) = self.apply_document(&doc.main, &doc.extra) {
            self.note = message;
            return;
        }
        self.undo.pop_back();
        self.profile = doc.main;
        self.extra = doc.extra;
        self.rack = 4;
        self.refresh_controls();
        self.sync_tabs();
    }
    pub fn reset_delay(&mut self, group: u32, pair: usize) {
        let k = Knob {
            group,
            pair: Some(pair),
            initial: self.delay(group, pair),
            y: 0,
        };
        self.knob = Some(k);
        self.write_knob(k, if group == 2 { 0. } else { 25. });
        self.finish_turn(false);
    }
    pub fn turn(&mut self, y: i32) -> bool {
        let Some(k) = self.knob else { return false };
        let steps = (y - k.y) / 3;
        let value = if steps == 0 {
            k.initial
        } else if k.pair.is_some() {
            let limit = if k.group == 4 { 250. } else { 50. };
            (k.initial + f64::from(steps)).clamp(-limit, limit)
        } else {
            // The original rack control traverses 0..256 in 100 linear steps.
            (k.initial - f64::from(steps) * 256. / 100.)
                .clamp(0., 256.)
                .trunc()
        };
        if self.knob_value(k).to_bits() == value.to_bits() {
            return false;
        }
        self.write_knob(k, value);
        true
    }
    fn knob_value(&self, k: Knob) -> f64 {
        match k.pair {
            Some(pair) => self.delay(k.group, pair),
            None => self.profile.group_level(k.group).unwrap() as f64,
        }
    }
    fn knob_bytes(&self, k: Knob, value: f64) -> Vec<u8> {
        let mut b = self.profile.bytes().to_vec();
        let base = self.block(k.group);
        if let Some(pair) = k.pair {
            let pos = self.delay_offset(k.group, pair);
            b[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
        } else {
            b[base + 12..base + 16].copy_from_slice(&(value as i32).to_le_bytes());
        }
        b
    }
    fn write_knob(&mut self, k: Knob, value: f64) {
        self.profile = Profile::parse(self.knob_bytes(k, value)).unwrap();
        if k.group != 4 || k.pair.is_none() {
            self.measure();
        }
    }
    pub fn finish_turn(&mut self, cancel: bool) {
        let Some(k) = self.knob.take() else { return };
        if self.knob_value(k).to_bits() == k.initial.to_bits() {
            return;
        }
        if cancel {
            self.write_knob(k, k.initial);
            return;
        }
        if k.group == 4 && k.pair.is_some() {
            let delay = self.knob_value(k);
            if let Some(l) = self.live.as_mut().filter(|l| l.jobs[1].is_some()) {
                if let Err(e) = l.network_delay(delay) {
                    self.write_knob(k, k.initial);
                    self.note = e.to_string();
                    return;
                }
            }
        }
        let old = self.knob_bytes(k, k.initial);
        self.push_undo(self.canonical(&old));
    }
    pub fn parameter(&mut self, g: u32, pair: Option<usize>, value: f64) {
        let old = self.profile.bytes().to_vec();
        let mut b = old.clone();
        let o = self.block(g);
        if let Some(pair) = pair {
            for i in 0..16 {
                if i == pair || pair == 16 {
                    let p = o + 0x80a8 + 8 * i;
                    b[p..p + 8].copy_from_slice(&value.to_le_bytes())
                }
            }
        } else {
            b[o + 12..o + 16].copy_from_slice(&(value as i32).to_le_bytes())
        }
        self.profile = Profile::parse(b).unwrap();
        self.commit(old)
    }
    pub fn edit(&mut self, level: i32) {
        if let Some(mut r) = self.selected {
            let old = self.profile.bytes().to_vec();
            r.level = level;
            self.profile.set(r).unwrap();
            self.commit(old);
            self.selected = (level >= 0).then_some(r)
        }
    }
    pub fn map(&mut self, g: u32, k: u8, clear: bool) {
        let old = self.profile.bytes().to_vec();
        if clear {
            for &r in &self.routes {
                if r.group == g && r.bank == k {
                    self.profile.set(Route { level: -1, ..r }).unwrap()
                }
            }
        } else {
            for i in 0..self.count(g).min(self.count(6 + k as u32)) {
                if !self
                    .routes
                    .iter()
                    .any(|r| r.group == g && r.bank == k && r.row == i && r.column == i)
                {
                    self.profile
                        .set(Route {
                            group: g,
                            bank: k,
                            row: i,
                            column: i,
                            level: 256,
                        })
                        .unwrap()
                }
            }
        }
        self.commit(old)
    }
    pub fn begin(&mut self, origin: Pin, wire: Option<Route>, xy: (i32, i32)) {
        let mut candidates = self
            .routes
            .iter()
            .copied()
            .filter(|r| ends(*r).contains(&origin));
        let first = candidates.next();
        let cable = wire
            .or(self.selected.filter(|r| ends(*r).contains(&origin)))
            .or(if candidates.next().is_none() {
                first
            } else {
                None
            });
        self.selected = cable;
        self.drag = Some(Drag {
            origin,
            cable,
            wire: wire.is_some(),
            xy,
        });
        self.note.clear();
    }
    pub fn drop_at(&mut self, pin: Option<Pin>) {
        let (Some(d), Some(to)) = (self.drag.take(), pin) else {
            return;
        };
        if to == d.origin {
            return;
        }
        let same = to.bus() == d.origin.bus();
        if !same && d.wire {
            return;
        }
        let mut r = if same {
            let Some(mut r) = d.cable else {
                self.note = asio_link_host::tr!("Выберите связь.", "Select a connection.").into();
                return;
            };
            if to.bus() {
                r.bank = (to.0 - 6) as u8;
                r.column = to.1
            } else {
                r.group = to.0;
                r.row = to.1
            }
            r
        } else {
            let (a, b) = if to.bus() {
                (d.origin, to)
            } else {
                (to, d.origin)
            };
            Route {
                group: a.0,
                row: a.1,
                bank: (b.0 - 6) as u8,
                column: b.1,
                level: 256,
            }
        };
        if let Some(&existing) = self.routes.iter().find(|x| ends(**x) == ends(r)) {
            self.selected = Some(existing);
            self.note =
                asio_link_host::tr!("Такая связь уже есть", "Connection already exists").into();
            return;
        }
        let old = self.profile.bytes().to_vec();
        if same {
            let from = d.cable.unwrap();
            self.profile.set(Route { level: -1, ..from }).unwrap();
            r.level = from.level
        }
        self.profile.set(r).unwrap();
        self.commit(old);
        self.selected = Some(r)
    }
}
