use super::*;
impl App {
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
                || self.saved.get(PROFILE_SIZE..) != Some(self.extra.as_slice())
        } else {
            self.saved != self.canonical(self.profile.bytes())
        }) || self
            .saved_session
            .is_some_and(|(id, n)| self.driver != Some(id) || self.channels != n)
    }
    // Commit the audio graph before publishing a new document or changing the recent list.
    pub(super) fn apply_document(&mut self, profile: &Profile, extra: &[u8]) -> Result<(), String> {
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
                .as_chunks::<SIZE>()
                .0
                .iter()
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
        let len = path.metadata().map_err(|e| e.to_string())?.len();
        if len != Preset::SIZE as u64
            && !asio_link_core::oas::Document::supports_length(len as usize)
        {
            return Err(asio_link_host::tr!(
                "Нужен профиль OAS или сессия ALP.",
                "Select an OAS profile or ALP session."
            )
            .into());
        }
        let b = std::fs::read(path).map_err(|e| e.to_string())?;
        let alp = b.len() == Preset::SIZE;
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
        let (main, extra) = bytes.split_at_mut(PROFILE_SIZE);
        let pair = extra
            .as_chunks_mut::<{ 2 * SIZE }>()
            .0
            .iter_mut()
            .find(|b| b[8] == rack)
            .unwrap();
        for b in main.as_chunks_mut::<SIZE>().0 {
            if matches!(b[8], 4 | 5) {
                let start = (b[8] - 4) as usize * SIZE;
                b[12..].swap_with_slice(&mut pair[start + 12..start + SIZE]);
            }
        }
    }
    pub(super) fn canonical(&self, main: &[u8]) -> Vec<u8> {
        let mut b = Vec::with_capacity(main.len() + self.extra.len());
        b.extend(main);
        b.extend(&self.extra);
        Self::swap_pair(&mut b, self.rack);
        b
    }
    pub(super) fn show_document(&mut self, mut b: Vec<u8>, rack: u8) {
        Self::swap_pair(&mut b, rack);
        self.extra = b.split_off(PROFILE_SIZE);
        self.profile = Profile::parse(b).unwrap();
        self.rack = rack;
        self.refresh()
    }
    pub fn has_pair(&self, rack: u8) -> bool {
        rack == 4
            || self
                .extra
                .as_chunks::<{ 2 * SIZE }>()
                .0
                .iter()
                .any(|p| p[8] == rack)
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
            let at = if rack == 6 { PROFILE_SIZE } else { bytes.len() };
            let mut pair = template.bytes()[3 * SIZE..].to_vec();
            for (i, b) in pair.as_chunks_mut::<SIZE>().0.iter_mut().enumerate() {
                b[8..12].copy_from_slice(&(rack as u32 + i as u32).to_le_bytes());
            }
            bytes.splice(at..at, pair);
        }
        self.show_document(bytes, rack);
        Ok(())
    }
}
