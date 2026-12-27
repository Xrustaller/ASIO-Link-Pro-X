use super::*;

#[test]
#[ignore = "isolated saved profile comparison benchmark"]
fn measure_saved_profile() {
    use std::{hint::black_box, time::Instant};
    let mut a = App::new();
    a.show_pair(6).unwrap();
    a.show_pair(8).unwrap();
    a.saved = a.encode(false).unwrap();
    for rack in [4, 6, 8] {
        a.show_pair(rack).unwrap();
        assert!(!a.dirty());
        let mut times = [0; 7];
        for time in &mut times {
            let start = Instant::now();
            for _ in 0..512 {
                black_box(black_box(&a).dirty());
            }
            *time = start.elapsed().as_nanos() / 512;
        }
        times.sort_unstable();
        println!("saved-{rack} {} ns/check", times[3]);
    }
}

#[test]
fn saved_comparison_matches_disk_order_for_every_record() {
    let mut a = App::new();
    a.prefs.looper = true;
    a.prefs.net2 = true;
    a.show_pair(6).unwrap();
    a.show_pair(8).unwrap();
    let mut disk = a.encode(false).unwrap();
    // The five base records can occur in any order. Give every payload
    // a distinct byte so that swapped NETWORK and LOOPER are observable.
    disk.as_chunks_mut::<SIZE>().0.swap(0, 4);
    for (i, record) in disk.as_chunks_mut::<SIZE>().0.iter_mut().enumerate() {
        record[SIZE - 1] = i as u8;
    }
    a.restore_tool(&disk);
    for rack in [4, 6, 8, 4] {
        a.show_pair(rack).unwrap();
        assert!(a.encode(false).unwrap() == disk);
        assert!(!a.dirty());
        for start in (0..disk.len()).step_by(SIZE) {
            for byte in [8, 12, SIZE - 1] {
                a.saved[start + byte] ^= 1;
                assert!(
                    a.dirty(),
                    "rack {rack}, record {}, byte {byte}",
                    start / SIZE
                );
                a.saved[start + byte] ^= 1;
            }
        }
    }
}

#[test]
fn concurrent_saves_cannot_both_replace_the_same_profile_revision() {
    use std::{fs, sync::Barrier, thread};
    for extension in ["oas", "alp"] {
        let path = std::env::temp_dir().join(format!("{:?}.{extension}", GUID::new().unwrap()));
        let mut a = App::new();
        a.driver = Some(GUID::new().unwrap());
        a.save_copy(&path).unwrap();
        let revision = fs::read(&path).unwrap();
        let barrier = Barrier::new(4);
        let outcomes = thread::scope(|scope| {
            let save = |delay| {
                let mut editor = App::new();
                editor.load(&path).unwrap();
                editor.parameter(3, Some(0), delay);
                barrier.wait();
                let result = editor.save_current();
                (delay, result.is_ok(), editor.dirty())
            };
            let jobs = [10., 11., 12., 13.].map(|delay| scope.spawn(move || save(delay)));
            jobs.map(|job| job.join().unwrap())
        });
        let bytes = fs::read(&path).unwrap();
        a.load(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert!(bytes != revision);
        assert_eq!(
            outcomes.iter().filter(|o| o.1).count(),
            1,
            "{extension} {outcomes:?}"
        );
        for (delay, saved, dirty) in outcomes {
            assert_eq!(saved, delay == a.delay(3, 0));
            assert_ne!(saved, dirty);
        }
    }
}

#[test]
fn legacy_hardware_migration_preserves_files_and_disconnected_outputs() {
    use std::fs;
    for ext in ["oas", "alp"] {
        let path = std::env::temp_dir().join(format!("{:?}.{ext}", GUID::new().unwrap()));
        let backup = path.with_extension(format!("{ext}.bak"));
        let mut a = App::with_profile(Profile::empty(), None);
        a.driver = Some(GUID::new().unwrap());
        a.save_copy(&path).unwrap();
        let mut original = fs::read(&path).unwrap();
        if ext == "alp" {
            original[8..44].make_ascii_lowercase();
            fs::write(&path, &original).unwrap();
        }
        a.load(&path).unwrap();
        assert_eq!(a.available_routes().count(), 2);
        assert!(a
            .available_routes()
            .all(|r| r.group == DRIVER_OUT && r.bank == 1 && r.row == r.column));
        assert!(!a.dirty());
        a.map(DRIVER_OUT, 1, true);
        assert!(a.dirty());
        a.undo();
        assert!(!a.dirty());
        assert_eq!(a.encode(ext == "alp").unwrap(), original);
        assert!(!backup.exists());
        a.map(DRIVER_OUT, 1, true);
        a.save_current().unwrap();
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert!(fs::read(&path).unwrap().starts_with(&original));
        a.load(&path).unwrap();
        assert!(a.routes.is_empty());
        a.begin(Pin(7, 15), None, (0, 0));
        a.drop_at(Some(Pin(DRIVER_OUT, 0)));
        a.edit(128);
        if ext == "oas" {
            a.show_pair(8).unwrap();
            a.show_pair(6).unwrap();
            a.map(4, 0, false);
        }
        a.save_current().unwrap();
        assert!(!a.dirty());
        let encoded = fs::read(&path).unwrap();
        a.load(&path).unwrap();
        assert_eq!(a.encode(ext == "alp").unwrap(), encoded);
        assert_eq!(
            a.routes,
            [Route {
                group: DRIVER_OUT,
                bank: 1,
                row: 0,
                column: 15,
                level: 128
            }]
        );
        if ext == "oas" {
            assert!(a.has_pair(6) && a.has_pair(8));
            a.show_pair(6).unwrap();
            assert_eq!(a.encode(false).unwrap(), encoded);
            assert!(!a.dirty());
        }
        assert_eq!(fs::read(&backup).unwrap(), original);
        fs::remove_file(backup).unwrap();
        fs::remove_file(path).unwrap();
    }
}

impl App {
    pub fn clear_document(&mut self) {
        self.windows_tab = false;
        self.windows_names.invalidate();
        self.windows = WindowsAudio::default();
        self.saved_windows = WindowsAudio::default();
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
            .unwrap_or(asio_link_host::tr!(NO_PROFILE).into())
    }
    pub fn profile_matches_driver(&self) -> bool {
        self.saved_session.is_none_or(|s| self.driver == Some(s.id))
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
        self.saved_session.is_some_and(|s| {
            // DAW startup clears the recent ALP driver before asking for a device.
            // Only a concrete replacement changes the driver in that session.
            let picking_driver = self.daw.is_some() && self.driver.is_none();
            self.channels != s.channels || (!picking_driver && self.driver != Some(s.id))
        }) || self.windows != self.saved_windows
            || !self.matches_saved()
    }

    fn matches_saved(&self) -> bool {
        let main = self.profile.bytes();
        if self.saved.len() != main.len() + self.extra.len() {
            return false;
        }
        let (original, outputs) = main.split_at(PROFILE_SIZE);
        if self.rack == 4 {
            return self.saved.starts_with(original)
                && self.saved[PROFILE_SIZE..].starts_with(&self.extra)
                && self.saved.ends_with(outputs);
        }

        // Compare the disk order without materializing a second document on
        // every repaint. Headers stay in place even for reordered legacy racks.
        let mut payloads = [&[][..]; asio_link_core::oas::MAX_DOCUMENT_SIZE / SIZE];
        let saved = self.saved.as_chunks::<SIZE>().0.iter();
        let records = [original, &self.extra, outputs]
            .into_iter()
            .flat_map(|bytes| bytes.as_chunks::<SIZE>().0.iter());
        for ((payload, record), disk) in payloads.iter_mut().zip(records).zip(saved.clone()) {
            if record[..12] != disk[..12] {
                return false;
            }
            *payload = &record[12..];
        }
        for (i, j) in Self::rack_swaps(original, &self.extra, self.rack) {
            payloads.swap(i, j);
        }
        saved
            .zip(payloads)
            .all(|(disk, payload)| &disk[12..] == payload)
    }
    // Commit the audio graph before publishing a new document or changing the recent list.
    pub(super) fn apply_document(&mut self, profile: &Profile, extra: &[u8]) -> Result<(), String> {
        self.check_document(profile, extra)?;
        if let Some(live) = &mut self.live {
            live.switch_profile(profile)?;
        }
        Ok(())
    }
    pub(super) fn check_document(&self, profile: &Profile, extra: &[u8]) -> Result<(), String> {
        let Some(l) = &self.live else { return Ok(()) };
        if (l.looping || l.jobs[3..].iter().any(Option::is_some)) && extra != self.extra {
            return Err(asio_link_host::tr!(STOP_LOOPER_AND_NETWORK_2_BEFORE_CHANGING).into());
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
                return Err(asio_link_host::tr!(DISCONNECT_THE_NETWORK_STREAM_FIRST).into());
            }
        }
        Ok(())
    }
    pub fn load(&mut self, path: &Path) -> Result<(), String> {
        let len = path.metadata().map_err(|e| e.to_string())?.len();
        if !Preset::supports_length(len as usize)
            && !asio_link_core::oas::Document::supports_length(len as usize)
        {
            return Err(asio_link_host::tr!(SELECT_AN_OAS_PROFILE_OR_ALP_SESSION).into());
        }
        let b = std::fs::read(path).map_err(|e| e.to_string())?;
        let windows = crate::windows_store::load(path, &b).map_err(|e| e.to_string())?;
        let alp = Preset::supports_length(b.len());
        let (p, session) = if alp {
            let s =
                Preset::parse(&b).map_err(|_| asio_link_host::tr!(INVALID_ALP_SESSION_HEADER))?;
            if self.live.is_some() {
                if self.driver != Some(s.id) || self.channels != s.channels {
                    return Err(asio_link_host::tr!(STOP_ASIO_TO_CHANGE_DRIVERS_OR_CHANNELS).into());
                }
                self.apply_mix(&s.profile, &[], &windows)?;
            } else {
                self.apply_windows(&windows)?;
                self.driver = Some(s.id);
                self.channels = s.channels;
                self.prefs.inputs = s.channels;
                self.prefs.outputs = s.channels;
            }
            self.extra.clear();
            (
                s.profile,
                Some(SavedSession {
                    id: s.id,
                    channels: s.channels,
                    header: b[..48].try_into().unwrap(),
                }),
            )
        } else {
            let doc = asio_link_core::oas::Document::parse(b)
                .map_err(|_| asio_link_host::tr!(INVALID_OAS_PROFILE_STRUCTURE))?;
            self.apply_mix(&doc.main, &doc.extra, &windows)?;
            self.extra = doc.extra;
            (doc.main, None)
        };
        self.saved_session = session;
        self.saved_windows = windows.clone();
        self.windows = windows;
        self.rack = 4;
        self.saved = self.canonical(p.bytes());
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
        if !alp {
            return Ok(self.canonical(self.profile.bytes()));
        }
        if !self.extra.is_empty() {
            return Err(asio_link_host::tr!(ADDITIONAL_GROUPS_REQUIRE_OAS).into());
        }
        let id = self
            .driver
            .ok_or(asio_link_host::tr!(SELECT_AN_ASIO_DRIVER_FOR_THE_ALP))?;
        let mut data = Vec::with_capacity(48 + self.profile.bytes().len());
        if let Some(saved) = self.saved_session.filter(|s| s.id == id) {
            data.extend_from_slice(&saved.header[..44]);
        } else {
            data.extend_from_slice(b"ALPX64\x01\0");
            data.extend(format!("{id:?}").bytes());
        }
        data.extend((self.channels as u32).to_le_bytes());
        data.extend_from_slice(self.profile.bytes());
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
            return Err(asio_link_host::tr!(CHOOSE_OAS_OR_ALP).into());
        }
        let data = if empty {
            if ext != "oas" {
                return Err(asio_link_host::tr!(USE_THE_OAS_EXTENSION).into());
            }
            empty_profile().bytes().to_vec()
        } else {
            self.encode(ext == "alp")?
        };
        let blank = WindowsAudio::default();
        crate::profiles::create_with(path, &data, || {
            crate::windows_store::save(path, &data, if empty { &blank } else { &self.windows })
        })
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                asio_link_host::tr!(FILE_ALREADY_EXISTS).to_string()
            } else {
                e.to_string()
            }
        })?;
        if empty {
            self.clear_document();
        }
        self.remember_write(data, ext == "alp");
        self.path = Some(path.into());
        self.note.clear();
        Ok(())
    }
    pub fn save_current(&mut self) -> Result<(), String> {
        use std::{io::Read, os::windows::fs::OpenOptionsExt};

        let path = self
            .path
            .as_ref()
            .ok_or(asio_link_host::tr!(SELECT_A_PROFILE))?;
        let data = self.encode(self.saved_session.is_some())?;
        // Keep a single writer on the revision being compared until the
        // atomic rename. Readers and the replacement itself must still work.
        let mut current = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(1 | 4) // FILE_SHARE_READ | FILE_SHARE_DELETE
            .open(path)
            .map_err(|e| e.to_string())?;
        let mut disk = Vec::with_capacity(data.len());
        current.read_to_end(&mut disk).map_err(|e| e.to_string())?;
        let unchanged = if let Some(s) = self.saved_session {
            disk.strip_prefix(&s.header[..]) == Some(self.saved.as_slice())
        } else {
            disk == self.saved
        };
        if !unchanged
            || crate::windows_store::load(path, &disk).map_err(|e| e.to_string())?
                != self.saved_windows
        {
            return Err(asio_link_host::tr!(FILE_CHANGED_ON_DISK_SAVE_A_COPY).into());
        }
        // All legacy documents have an odd number of records. The versioned
        // output record makes it even, including ALP's profile after its header.
        if !self.profile.legacy_outputs() && !(self.saved.len() / SIZE).is_multiple_of(2) {
            crate::profiles::backup_legacy(path, &disk).map_err(|e| e.to_string())?;
        }
        crate::windows_store::replace(path, &disk, &data, &self.windows)
            .map_err(|e| e.to_string())?;
        drop(current);
        self.remember_write(data, self.saved_session.is_some());
        self.note.clear();
        Ok(())
    }

    // Retain exactly what was written, including the original GUID spelling.
    fn remember_write(&mut self, mut data: Vec<u8>, alp: bool) {
        self.saved_windows = self.windows.clone();
        self.saved_session = alp.then(|| {
            let session = SavedSession {
                id: self.driver.expect("encoded ALP requires a driver"),
                channels: self.channels,
                header: data[..48].try_into().unwrap(),
            };
            data.drain(..48);
            session
        });
        self.saved = data;
    }

    // Expose one auxiliary pair through the same two editable slots as
    // NETWORK. Swap only the payload, retaining original OAS ordering and IDs.
    fn rack_swaps(main: &[u8], extra: &[u8], rack: u8) -> [(usize, usize); 2] {
        let pair = extra
            .as_chunks::<{ 2 * SIZE }>()
            .0
            .iter()
            .position(|b| b[8] == rack)
            .expect("active auxiliary rack");
        [4, 5].map(|group| {
            let i = main
                .as_chunks::<SIZE>()
                .0
                .iter()
                .position(|b| b[8] == group)
                .expect("validated network rack");
            (i, PROFILE_SIZE / SIZE + pair * 2 + usize::from(group - 4))
        })
    }

    fn swap_pair(bytes: &mut [u8], rack: u8) {
        if rack == 4 {
            return;
        }
        let (main, extra) = bytes.split_at(PROFILE_SIZE);
        for (i, j) in Self::rack_swaps(main, extra, rack) {
            let (before, after) = bytes.split_at_mut(j * SIZE);
            before[i * SIZE + 12..(i + 1) * SIZE].swap_with_slice(&mut after[12..SIZE]);
        }
    }
    pub(super) fn canonical(&self, main: &[u8]) -> Vec<u8> {
        let mut b = asio_link_core::oas::Document::compose(main, &self.extra);
        Self::swap_pair(&mut b, self.rack);
        b
    }
    pub(super) fn show_document(&mut self, mut b: Vec<u8>, rack: u8) {
        Self::swap_pair(&mut b, rack);
        let doc = asio_link_core::oas::Document::parse(b).expect("validated document snapshot");
        self.extra = doc.extra;
        self.profile = doc.main;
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
        if rack == WINDOWS_TAB {
            if !self.has_windows() {
                return Err(asio_link_host::tr!(WINDOWS_NO_DEVICES).into());
            }
            self.finish_turn(true);
            self.preview = None;
        } else {
            self.show_oas_pair(rack)?;
        }
        self.windows_tab = rack == WINDOWS_TAB;
        self.hover = None;
        self.hover_pin = None;
        self.selected = None;
        self.drag = None;
        self.note.clear();
        Ok(())
    }
    // Starting ASIO always requires the canonical NETWORK records, even
    // while the user is looking at the separate Windows device tab.
    pub(crate) fn prepare_main_pair(&mut self) {
        self.show_oas_pair(4).expect("base NETWORK pair");
    }
    fn show_oas_pair(&mut self, rack: u8) -> Result<(), String> {
        if self.live.is_some() && matches!(rack, 4 | 6 | 8) && self.has_pair(rack) {
            self.preview = (rack != 4).then_some(rack);
            return Ok(());
        }
        if self.live.is_some() || !matches!(rack, 4 | 6 | 8) {
            return Err(asio_link_host::tr!(STOP_THE_SESSION_BEFORE_SWITCHING_GROUPS).into());
        }
        if self.rack == rack {
            return Ok(());
        }
        let mut bytes = self.canonical(self.profile.bytes());
        if !self.has_pair(rack) {
            if rack == 6 && self.has_pair(5) {
                return Err(asio_link_host::tr!(LOOPER_UNAVAILABLE_DUPLICATE_GROUP_5).into());
            }
            self.push_undo(bytes.clone());
            let template = empty_profile();
            let at = if rack == 6 {
                PROFILE_SIZE
            } else {
                PROFILE_SIZE + self.extra.len()
            };
            let mut pair = template.bytes()[3 * SIZE..PROFILE_SIZE].to_vec();
            for (i, b) in pair.as_chunks_mut::<SIZE>().0.iter_mut().enumerate() {
                b[8..12].copy_from_slice(&(rack as u32 + i as u32).to_le_bytes());
            }
            bytes.splice(at..at, pair);
        }
        self.show_document(bytes, rack);
        Ok(())
    }
}
