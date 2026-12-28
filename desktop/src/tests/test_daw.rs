//! One client_com.py process and its ready/acknowledge handshake.
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

pub(super) struct TestDaw {
    child: Child,
    marker: PathBuf,
    mode: String,
    deadline: Instant,
}

impl TestDaw {
    pub fn start(exe: &Path, mode: &str) -> Self {
        let marker =
            std::env::temp_dir().join(format!("{:?}.ready", windows::core::GUID::new().unwrap()));
        let child = Command::new(exe)
            .args(["-B", "tests/client_com.py", mode])
            .arg(&marker)
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
            .spawn()
            .unwrap();
        // All phases share the original deadline, including the first marker.
        let timeout = if mode == "negotiate" {
            Duration::from_secs(8)
        } else {
            Duration::from_secs(16)
        };
        let mut client = Self {
            child,
            marker,
            mode: mode.into(),
            deadline: Instant::now() + timeout,
        };
        client.wait_marker(5);
        client
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn ready(&self) -> bool {
        self.marker.try_exists().unwrap()
    }

    pub fn acknowledge(&self) {
        fs::remove_file(&self.marker).unwrap();
    }

    pub fn wait_marker(&mut self, poll_ms: u64) {
        while !self.ready() {
            self.check_running("ready marker");
            thread::sleep(Duration::from_millis(poll_ms));
        }
    }

    pub fn next_marker(&mut self) {
        self.acknowledge();
        self.wait_marker(2);
    }

    pub fn check_deadline(&self, phase: &str) {
        assert!(
            Instant::now() < self.deadline,
            "{}: timeout during {phase}",
            self.mode
        );
    }

    pub fn check_running(&mut self, phase: &str) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("{}: client exited during {phase}: {status}", self.mode);
        }
        self.check_deadline(phase);
    }

    pub fn wait_until(&mut self, phase: &str, poll_ms: u64, mut ready: impl FnMut() -> bool) {
        while !ready() {
            self.check_running(phase);
            thread::sleep(Duration::from_millis(poll_ms));
        }
    }

    pub fn finish(&mut self) {
        self.finish_with(2, || {});
    }

    pub fn finish_with(&mut self, poll_ms: u64, mut pump: impl FnMut()) {
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{}: client failed: {status}", self.mode);
                return;
            }
            self.check_deadline("client shutdown");
            pump();
            thread::sleep(Duration::from_millis(poll_ms));
        }
    }
}

impl Drop for TestDaw {
    fn drop(&mut self) {
        // An assertion can unwind at any stage, even before the initial marker.
        if !matches!(self.child.try_wait(), Ok(Some(_))) && self.child.kill().is_ok() {
            let _ = self.child.wait();
        }
        let _ = fs::remove_file(&self.marker);
        let _ = fs::remove_file(self.marker.with_extension("ready.pending"));
    }
}
