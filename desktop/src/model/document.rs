use super::*;

#[test]
#[ignore = "isolated saved profile comparison benchmark"]
fn measure_saved_profile() {
    use std::{hint::black_box, time::Instant};
    let mut mixer = App::new();
    mixer.show_pair(LOOPER_TAB).unwrap();
    mixer.show_pair(NETWORK2_TAB).unwrap();
    mixer.saved = mixer.encode(false).unwrap();
    for rack in [NETWORK_TAB, LOOPER_TAB, NETWORK2_TAB] {
        mixer.show_pair(rack).unwrap();
        assert!(!mixer.dirty());
        let mut times = [0; 7];
        for time in &mut times {
            let start = Instant::now();
            for _ in 0..512 {
                black_box(black_box(&mixer).dirty());
            }
            *time = start.elapsed().as_nanos() / 512;
        }
        times.sort_unstable();
        println!("saved-{rack} {} ns/check", times[3]);
    }
}

#[test]
fn saved_comparison_matches_disk_order_for_every_record() {
    let mut mixer = App::new();
    mixer.prefs.looper = true;
    mixer.prefs.net2 = true;
    mixer.show_pair(LOOPER_TAB).unwrap();
    mixer.show_pair(NETWORK2_TAB).unwrap();
    let mut disk = mixer.encode(false).unwrap();
    // The five base records can occur in any order. Give every payload
    // a distinct byte so that swapped NETWORK and LOOPER are observable.
    disk.as_chunks_mut::<SIZE>().0.swap(0, 4);
    for (index, record) in disk.as_chunks_mut::<SIZE>().0.iter_mut().enumerate() {
        record[SIZE - 1] = index as u8;
    }
    mixer.restore_tool(&disk);
    for rack in [NETWORK_TAB, LOOPER_TAB, NETWORK2_TAB, NETWORK_TAB] {
        mixer.show_pair(rack).unwrap();
        assert!(mixer.encode(false).unwrap() == disk);
        assert!(!mixer.dirty());
        for start in (0..disk.len()).step_by(SIZE) {
            for byte in [GROUP_ID, GROUP_GAIN, SIZE - 1] {
                mixer.saved[start + byte] ^= 1;
                assert!(
                    mixer.dirty(),
                    "rack {rack}, record {}, byte {byte}",
                    start / SIZE
                );
                mixer.saved[start + byte] ^= 1;
            }
        }
    }
}

#[test]
fn concurrent_saves_cannot_both_replace_the_same_profile_revision() {
    use std::{fs, sync::Barrier, thread};
    for extension in ["oas", "alp"] {
        let path = std::env::temp_dir().join(format!("{:?}.{extension}", GUID::new().unwrap()));
        let mut mixer = App::new();
        mixer.driver = Some(GUID::new().unwrap());
        mixer.save_copy(&path).unwrap();
        let revision = fs::read(&path).unwrap();
        let barrier = Barrier::new(4);
        let outcomes = thread::scope(|scope| {
            let save = |delay| {
                let mut editor = App::new();
                editor.load(&path).unwrap();
                editor.parameter(MIX_OUT, Some(0), delay);
                barrier.wait();
                let result = editor.save_current();
                (delay, result.is_ok(), editor.dirty())
            };
            let jobs = [10., 11., 12., 13.].map(|delay| scope.spawn(move || save(delay)));
            jobs.map(|job| job.join().unwrap())
        });
        let bytes = fs::read(&path).unwrap();
        mixer.load(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert!(bytes != revision);
        assert_eq!(
            outcomes.iter().filter(|outcome| outcome.1).count(),
            1,
            "{extension} {outcomes:?}"
        );
        for (delay, saved, dirty) in outcomes {
            assert_eq!(saved, delay == mixer.delay(MIX_OUT, 0));
            assert_ne!(saved, dirty);
        }
    }
}

#[test]
fn legacy_hardware_migration_preserves_files_and_disconnected_outputs() {
    use std::fs;
    for extension in ["oas", "alp"] {
        let path = std::env::temp_dir().join(format!("{:?}.{extension}", GUID::new().unwrap()));
        let backup = path.with_extension(format!("{extension}.bak"));
        let mut mixer = App::with_profile(Profile::empty(), None);
        mixer.driver = Some(GUID::new().unwrap());
        mixer.save_copy(&path).unwrap();
        let mut original = fs::read(&path).unwrap();
        if extension == "alp" {
            original[8..ALP_CHANNEL_COUNT_OFFSET].make_ascii_lowercase();
            fs::write(&path, &original).unwrap();
        }
        mixer.load(&path).unwrap();
        assert_eq!(mixer.available_routes().count(), 2);
        assert!(mixer
            .available_routes()
            .all(|route| route.group == DRIVER_OUT
                && route.bank == 1
                && route.row == route.column));
        assert!(!mixer.dirty());
        mixer.map(DRIVER_OUT, 1, true);
        assert!(mixer.dirty());
        mixer.undo();
        assert!(!mixer.dirty());
        assert_eq!(mixer.encode(extension == "alp").unwrap(), original);
        assert!(!backup.exists());
        mixer.map(DRIVER_OUT, 1, true);
        mixer.save_current().unwrap();
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert!(fs::read(&path).unwrap().starts_with(&original));
        mixer.load(&path).unwrap();
        assert!(mixer.routes.is_empty());
        mixer.begin(Pin(HOST_OUT, 15), None, (0, 0));
        mixer.drop_at(Some(Pin(DRIVER_OUT, 0)));
        mixer.edit(128);
        if extension == "oas" {
            mixer.show_pair(NETWORK2_TAB).unwrap();
            mixer.show_pair(LOOPER_TAB).unwrap();
            mixer.map(AUX_IN, 0, false);
        }
        mixer.save_current().unwrap();
        assert!(!mixer.dirty());
        let encoded = fs::read(&path).unwrap();
        mixer.load(&path).unwrap();
        assert_eq!(mixer.encode(extension == "alp").unwrap(), encoded);
        assert_eq!(
            mixer.routes,
            [Route {
                group: DRIVER_OUT,
                bank: 1,
                row: 0,
                column: 15,
                level: 128
            }]
        );
        if extension == "oas" {
            assert!(mixer.has_pair(LOOPER_TAB) && mixer.has_pair(NETWORK2_TAB));
            mixer.show_pair(LOOPER_TAB).unwrap();
            assert_eq!(mixer.encode(false).unwrap(), encoded);
            assert!(!mixer.dirty());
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
        self.rack = NETWORK_TAB;
        self.preview = None;
        self.undo.clear();
        self.source = None;
        self.refresh();
    }

    pub fn restore_tool(&mut self, bytes: &[u8]) {
        self.show_document(bytes.to_vec(), NETWORK_TAB);
        self.sync_tabs();
        self.saved = bytes.to_vec();
    }

    pub fn label(&self) -> String {
        self.path
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or(asio_link_host::tr!(NO_PROFILE).into())
    }

    pub fn profile_matches_driver(&self) -> bool {
        self.saved_session
            .is_none_or(|session| self.driver == Some(session.id))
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
        self.saved_session.is_some_and(|session| {
            // DAW startup clears the recent ALP driver before asking for a device.
            // Only a concrete replacement changes the driver in that session.
            let picking_driver = self.daw.is_some() && self.driver.is_none();
            self.channels != session.channels
                || (!picking_driver && self.driver != Some(session.id))
        }) || self.windows != self.saved_windows
            || !self.matches_saved()
    }

    fn matches_saved(&self) -> bool {
        let main = self.profile.bytes();
        if self.saved.len() != main.len() + self.extra.len() {
            return false;
        }
        let (original, outputs) = main.split_at(PROFILE_SIZE);
        if self.rack == NETWORK_TAB {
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
            if record[..GROUP_GAIN] != disk[..GROUP_GAIN] {
                return false;
            }
            *payload = &record[GROUP_GAIN..];
        }
        for (main_index, extra_index) in Self::rack_swaps(original, &self.extra, self.rack) {
            payloads.swap(main_index, extra_index);
        }
        saved
            .zip(payloads)
            .all(|(disk, payload)| &disk[GROUP_GAIN..] == payload)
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
        let Some(live) = &self.live else {
            return Ok(());
        };
        if (live.looping
            || live.jobs[crate::live::NETWORK2_IN_JOB..]
                .iter()
                .any(Option::is_some))
            && extra != self.extra
        {
            return Err(asio_link_host::tr!(STOP_LOOPER_AND_NETWORK_2_BEFORE_CHANGING).into());
        }
        // Job 0 records FLAC. Network receive and send occupy jobs 1 and 2.
        for (job_index, group) in [
            (crate::live::NETWORK_IN_JOB, AUX_IN),
            (crate::live::NETWORK_OUT_JOB, AUX_OUT),
        ] {
            if live.jobs[job_index].is_none() {
                continue;
            }
            let base = self.block(group);
            let block = profile
                .bytes()
                .as_chunks::<SIZE>()
                .0
                .iter()
                .find(|record| record[GROUP_ID] == group as u8)
                .unwrap();
            if self.profile.bytes()[base + METADATA..base + SIZE] != block[METADATA..] {
                return Err(asio_link_host::tr!(DISCONNECT_THE_NETWORK_STREAM_FIRST).into());
            }
        }
        Ok(())
    }

    pub fn load(&mut self, path: &Path) -> Result<(), String> {
        let file_len = path.metadata().map_err(|error| error.to_string())?.len();
        if !Preset::supports_length(file_len as usize)
            && !asio_link_core::oas::Document::supports_length(file_len as usize)
        {
            return Err(asio_link_host::tr!(SELECT_AN_OAS_PROFILE_OR_ALP_SESSION).into());
        }
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        let windows =
            crate::windows_store::load(path, &bytes).map_err(|error| error.to_string())?;
        let alp = Preset::supports_length(bytes.len());
        let (profile, session) = if alp {
            let preset = Preset::parse(&bytes)
                .map_err(|_| asio_link_host::tr!(INVALID_ALP_SESSION_HEADER))?;
            if self.live.is_some() {
                if self.driver != Some(preset.id) || self.channels != preset.channels {
                    return Err(asio_link_host::tr!(STOP_ASIO_TO_CHANGE_DRIVERS_OR_CHANNELS).into());
                }
                self.apply_mix(&preset.profile, &[], &windows)?;
            } else {
                self.apply_windows(&windows)?;
                self.driver = Some(preset.id);
                self.channels = preset.channels;
                self.prefs.inputs = preset.channels;
                self.prefs.outputs = preset.channels;
            }
            self.extra.clear();
            (
                preset.profile,
                Some(SavedSession {
                    id: preset.id,
                    channels: preset.channels,
                    header: bytes[..ALP_HEADER_BYTES].try_into().unwrap(),
                }),
            )
        } else {
            let document = asio_link_core::oas::Document::parse(bytes)
                .map_err(|_| asio_link_host::tr!(INVALID_OAS_PROFILE_STRUCTURE))?;
            self.apply_mix(&document.main, &document.extra, &windows)?;
            self.extra = document.extra;
            (document.main, None)
        };
        self.saved_session = session;
        self.saved_windows = windows.clone();
        self.windows = windows;
        self.rack = NETWORK_TAB;
        self.saved = self.canonical(profile.bytes());
        self.profile = profile;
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
        let mut data = Vec::with_capacity(ALP_HEADER_BYTES + self.profile.bytes().len());
        if let Some(saved) = self.saved_session.filter(|session| session.id == id) {
            data.extend_from_slice(&saved.header[..ALP_CHANNEL_COUNT_OFFSET]);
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
        let extension = path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if extension != "oas" && extension != "alp" {
            return Err(asio_link_host::tr!(CHOOSE_OAS_OR_ALP).into());
        }
        let data = if empty {
            if extension != "oas" {
                return Err(asio_link_host::tr!(USE_THE_OAS_EXTENSION).into());
            }
            empty_profile().bytes().to_vec()
        } else {
            self.encode(extension == "alp")?
        };
        let blank = WindowsAudio::default();
        crate::profiles::create_with(path, &data, || {
            crate::windows_store::save(path, &data, if empty { &blank } else { &self.windows })
        })
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                asio_link_host::tr!(FILE_ALREADY_EXISTS).to_string()
            } else {
                error.to_string()
            }
        })?;
        if empty {
            self.clear_document();
        }
        self.remember_write(data, extension == "alp");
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
            .map_err(|error| error.to_string())?;
        let mut disk = Vec::with_capacity(data.len());
        current
            .read_to_end(&mut disk)
            .map_err(|error| error.to_string())?;
        let unchanged = if let Some(session) = self.saved_session {
            disk.strip_prefix(&session.header[..]) == Some(self.saved.as_slice())
        } else {
            disk == self.saved
        };
        if !unchanged
            || crate::windows_store::load(path, &disk).map_err(|error| error.to_string())?
                != self.saved_windows
        {
            return Err(asio_link_host::tr!(FILE_CHANGED_ON_DISK_SAVE_A_COPY).into());
        }
        // All legacy documents have an odd number of records. The versioned
        // output record makes it even, including ALP's profile after its header.
        if !self.profile.legacy_outputs() && !(self.saved.len() / SIZE).is_multiple_of(2) {
            crate::profiles::backup_legacy(path, &disk).map_err(|error| error.to_string())?;
        }
        crate::windows_store::replace(path, &disk, &data, &self.windows)
            .map_err(|error| error.to_string())?;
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
                header: data[..ALP_HEADER_BYTES].try_into().unwrap(),
            };
            data.drain(..ALP_HEADER_BYTES);
            session
        });
        self.saved = data;
    }

    // Expose one auxiliary pair through the same two editable slots as
    // NETWORK. Swap only the payload, retaining original OAS ordering and IDs.
    fn rack_swaps(main: &[u8], extra: &[u8], rack: u8) -> [(usize, usize); 2] {
        let pair_index = extra
            .as_chunks::<{ 2 * SIZE }>()
            .0
            .iter()
            .position(|record| record[GROUP_ID] == rack)
            .expect("active auxiliary rack");
        [AUX_IN as u8, AUX_OUT as u8].map(|group| {
            let main_index = main
                .as_chunks::<SIZE>()
                .0
                .iter()
                .position(|record| record[GROUP_ID] == group)
                .expect("validated network rack");
            (
                main_index,
                PROFILE_SIZE / SIZE + pair_index * 2 + usize::from(group - AUX_IN as u8),
            )
        })
    }

    fn swap_pair(bytes: &mut [u8], rack: u8) {
        if rack == NETWORK_TAB {
            return;
        }
        let (main, extra) = bytes.split_at(PROFILE_SIZE);
        for (main_index, extra_index) in Self::rack_swaps(main, extra, rack) {
            let (before, after) = bytes.split_at_mut(extra_index * SIZE);
            before[main_index * SIZE + GROUP_GAIN..(main_index + 1) * SIZE]
                .swap_with_slice(&mut after[GROUP_GAIN..SIZE]);
        }
    }

    pub(super) fn canonical(&self, main: &[u8]) -> Vec<u8> {
        let mut bytes = asio_link_core::oas::Document::compose(main, &self.extra);
        Self::swap_pair(&mut bytes, self.rack);
        bytes
    }

    pub(super) fn show_document(&mut self, mut bytes: Vec<u8>, rack: u8) {
        Self::swap_pair(&mut bytes, rack);
        let document =
            asio_link_core::oas::Document::parse(bytes).expect("validated document snapshot");
        self.extra = document.extra;
        self.profile = document.main;
        self.rack = rack;
        self.refresh()
    }

    pub fn has_pair(&self, rack: u8) -> bool {
        rack == NETWORK_TAB
            || self
                .extra
                .as_chunks::<{ 2 * SIZE }>()
                .0
                .iter()
                .any(|pair| pair[GROUP_ID] == rack)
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
        self.show_oas_pair(NETWORK_TAB).expect("base NETWORK pair");
    }

    fn show_oas_pair(&mut self, rack: u8) -> Result<(), String> {
        if self.live.is_some()
            && matches!(rack, NETWORK_TAB | LOOPER_TAB | NETWORK2_TAB)
            && self.has_pair(rack)
        {
            self.preview = (rack != NETWORK_TAB).then_some(rack);
            return Ok(());
        }
        if self.live.is_some() || !matches!(rack, NETWORK_TAB | LOOPER_TAB | NETWORK2_TAB) {
            return Err(asio_link_host::tr!(STOP_THE_SESSION_BEFORE_SWITCHING_GROUPS).into());
        }
        if self.rack == rack {
            return Ok(());
        }
        let mut bytes = self.canonical(self.profile.bytes());
        if !self.has_pair(rack) {
            if rack == LOOPER_TAB && self.has_pair(5) {
                return Err(asio_link_host::tr!(LOOPER_UNAVAILABLE_DUPLICATE_GROUP_5).into());
            }
            self.push_undo(bytes.clone());
            let template = empty_profile();
            let insert_at = if rack == LOOPER_TAB {
                PROFILE_SIZE
            } else {
                PROFILE_SIZE + self.extra.len()
            };
            // Only the last two records of a fresh profile are a network pair.
            let mut pair = template.bytes()[PROFILE_SIZE - 2 * SIZE..PROFILE_SIZE].to_vec();
            for (direction, record) in pair.as_chunks_mut::<SIZE>().0.iter_mut().enumerate() {
                record[GROUP_ID..GROUP_GAIN]
                    .copy_from_slice(&(rack as u32 + direction as u32).to_le_bytes());
            }
            bytes.splice(insert_at..insert_at, pair);
        }
        self.show_document(bytes, rack);
        Ok(())
    }
}
