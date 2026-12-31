use super::*;
use crate::reset::LATENCY_NOTICE;
use std::sync::{MutexGuard, TryLockError};

const RESET_NOTICE: u32 = 1 << asio_message::RESET_REQUEST;
// A change often arrives immediately before bufferSwitch. Bound the time
// the owner thread gives that callback to release the graph.
const LATENCY_LOCK_BUDGET: Duration = Duration::from_micros(500);

unsafe extern "system" fn silent_client(_: i32, _: i32) {}

unsafe extern "system" fn standalone_message(
    selector: i32,
    value: i32,
    _: Ptr,
    _: *mut f64,
) -> i32 {
    use asio_message::*;
    match selector {
        SELECTOR_SUPPORTED => matches!(value, ENGINE_VERSION..=LATENCIES_CHANGED) as i32,
        ENGINE_VERSION => 2,
        RESET_REQUEST => 1,
        RESYNC_REQUEST => {
            NOTICES.fetch_or(1 << selector, Ordering::Release);
            1
        }
        LATENCIES_CHANGED => {
            reset::latency_changed();
            1
        }
        BUFFER_SIZE_CHANGE => {
            reset::request(selector);
            1
        }
        _ => 0,
    }
}

/// Keep the old control channel alive until the replacement invitation is visible.
/// The DAW can then re-create its driver immediately from the reset callback.
pub struct DawReset {
    peers: Vec<multi::Peer>,
    replacement_format: Option<(u32, u32)>,
}

impl DawReset {
    /// The primary has already acknowledged the reset. Wake its control
    /// thread only after the new invitation is readable, without a second reset.
    pub fn release_primary(&mut self) {
        self.peers.retain(|peer| !peer.primary);
    }

    /// A second hardware reset can retire an invitation before the DAW
    /// claims it. Keep the actual listener for the new format and retry.
    /// Secondary clients still belong to the most recent session.
    pub fn retain_active_primary(&mut self, previous: &mut Self) {
        let Some(pending) = self
            .peers
            .iter_mut()
            .find(|peer| peer.primary && peer.state() == multi::CLAIM_FREE)
        else {
            return;
        };
        if let Some(active) = previous
            .peers
            .iter_mut()
            .find(|peer| peer.primary && peer.state() == multi::CLAIM_ACTIVE)
        {
            std::mem::swap(pending, active);
        }
    }

    pub fn replacement(&mut self, hz: u32, frames: u32) {
        self.replacement_format = Some((hz, frames));
        for peer in &self.peers {
            peer.replaced(hz, frames)
        }
    }

    pub fn retry(&self) {
        for peer in &self.peers {
            if peer.primary && peer.state() == multi::CLAIM_ACTIVE {
                peer.notify(RESET_NOTICE);
            }
        }
    }

    pub fn to_input(&self, key: multi::Key) -> bool {
        self.peers
            .iter()
            .any(|peer| peer.key == key && peer.to_input)
    }
}

impl Drop for DawReset {
    fn drop(&mut self) {
        if self.replacement_format.is_some() {
            return;
        }
        for peer in &self.peers {
            peer.notify(RESET_NOTICE);
        }
    }
}

impl Client {
    // Called with GRAPH locked. A new block may have arrived after the UI timeout.
    fn poll_reset_reason(
        &mut self,
        stalled: bool,
        daw_progress: Option<(u64, u64)>,
        wdm_can_recover: bool,
    ) -> Option<ResetReason> {
        let reset = RESET.load(Ordering::Acquire);
        if let Some(endpoint) = &mut self.endpoint {
            // Consume the endpoint flag even if an ASIO reset is pending.
            if endpoint.bus.take_clock_reset() {
                if wdm_can_recover {
                    endpoint.bus.refresh_formats();
                } else if reset == 0 {
                    return Some(ResetReason::Clock);
                }
            }
        }

        // A driver request takes precedence over failures inferred by polling.
        match reset {
            0 => {}
            CLOCK_RESET => return Some(ResetReason::Clock),
            RATE_CHANGED => return Some(ResetReason::Rate),
            asio_message::BUFFER_SIZE_CHANGE => return Some(ResetReason::Buffer),
            _ => return Some(ResetReason::Driver),
        }

        // An unclaimed, closed or paused primary cannot advance the counter.
        let primary_idle = matches!(
            daw_progress,
            Some((
                multi::CLAIM_FREE | multi::CLAIM_RELEASED | multi::CLAIM_PAUSED,
                _
            ))
        );
        if stalled && !primary_idle {
            return Some(ResetReason::Stalled);
        }
        if !wdm_can_recover
            && self
                .endpoint
                .as_ref()
                .is_some_and(|endpoint| endpoint.bus.disconnected())
        {
            return Some(ResetReason::Wdm);
        }
        None
    }
}

impl Standalone {
    /// # Safety
    /// The bridge must own a fresh IASIO object on the calling thread.
    /// Keep COM and the parent window alive until drop. No driver rate changes.
    pub unsafe fn open(bridge: Bridge, window: Ptr) -> Result<Self> {
        Self::open_with(bridge, window, BufferUse::Mixer)
    }

    pub(crate) unsafe fn open_with(
        bridge: Bridge,
        window: Ptr,
        buffer_use: BufferUse,
    ) -> Result<Self> {
        let config = ToolConfig {
            inputs: bridge.count,
            outputs: bridge.count,
            ..Default::default()
        };
        let mut stream = Self::prepare_with(bridge, window, config, buffer_use)?;
        stream.begin()?;
        Ok(stream)
    }

    /// # Safety
    /// As for open. The caller must explicitly begin after configuration.
    pub unsafe fn prepare(bridge: Bridge, window: Ptr, config: ToolConfig) -> Result<Self> {
        Self::prepare_with(bridge, window, config, BufferUse::Mixer)
    }

    /// Keep a known layout even if WDM disappears during ASIO reconfiguration.
    pub fn wdm_restart(&self) -> Option<vad::WdmRestart> {
        Some(self.wdm_recovery.as_ref()?.borrow().restart())
    }

    /// # Safety
    /// Same requirements as prepare. The old stream must have been closed.
    pub unsafe fn prepare_restart(
        mut bridge: Bridge,
        window: Ptr,
        config: ToolConfig,
        restart: vad::WdmRestart,
    ) -> Result<Self> {
        if bridge.transport.is_some() {
            return Err(Error::InvalidConfig);
        }
        let was_online = restart.was_online;
        bridge.bind_link(restart.layout, restart.into_link());
        let mut stream = Self::prepare(bridge, window, config)?;
        let recovery = stream.wdm_recovery.as_mut().ok_or(Error::Init)?.get_mut();
        if was_online {
            recovery.resume_on_start();
        }
        Ok(stream)
    }

    unsafe fn prepare_with(
        bridge: Bridge,
        window: Ptr,
        config: ToolConfig,
        buffer_use: BufferUse,
    ) -> Result<Self> {
        if config.inputs.max(config.outputs) != bridge.count || bridge.count > MAX_ROUTED_CHANNELS {
            return Err(Error::InvalidConfig);
        }
        let driver = bridge.object;
        if IN_USE.load(Ordering::Acquire) {
            return Err(Error::Busy);
        }
        if call!(driver, asio_slot::INIT, i32, Ptr => window) == 0 {
            return Err(Error::Init);
        }
        let frames = bridge.configure_format(config)?;
        let plan = media::Plan::new(&bridge.settings.lock().map_err(|_| Error::Init)?.profile)?;
        let ports = media::Ports::new(plan, frames as usize, bridge.count)?;
        // Inputs precede outputs in the descriptor array. Both start at channel 0.
        let mut buffers: Vec<_> = (0..config.inputs + config.outputs)
            .map(|buffer_index| Buffer {
                input: (buffer_index < config.inputs) as i32,
                index: if buffer_index < config.inputs {
                    buffer_index
                } else {
                    buffer_index - config.inputs
                } as i32,
                halves: [null_mut(); 2],
            })
            .collect();
        let callbacks = ClientCallbacks {
            plain: Some(silent_client),
            timed: None,
            rate: None,
            message: Some(standalone_message),
        };
        bridge.create_buffers(&mut buffers, frames, callbacks, buffer_use)?;
        let session = (*bridge.session.get()).as_ref().ok_or(Error::Init)?;
        let rate = session.sample_rate();
        let physical = session.physical_channels();
        let pcm_bits;
        let meter_feed = Arc::new(meter_feed::Feed::default());
        let latency = bridge.device_latency();
        {
            let mut graph = GRAPH.lock().map_err(|_| Error::Init)?;
            let client = graph
                .as_mut()
                .and_then(|graph| graph.client.as_mut())
                .ok_or(Error::Init)?;
            pcm_bits = client
                .channels
                .iter()
                .map(|lane| match lane.codec.format {
                    Format::I16 => 16,
                    Format::I24 => 24,
                    _ if config.allow32 => 32,
                    _ => 24,
                })
                .max()
                .unwrap_or(24);
            if let Some(endpoint) = &mut client.endpoint {
                endpoint.bus.strict_clock = config.strict
            }
            client.period = Some(
                Duration::try_from_secs_f64(frames as f64 / rate)
                    .map_err(|_| Error::InvalidConfig)?,
            );
            client.ports = Some(ports);
            client.tool = Some(ToolSignal {
                config,
                rate,
                tone: false,
                through: false,
            });
            client.activity = Some(Box::default());
            client.meter_feed = Some(meter_feed.clone());
        }
        let wdm_recovery = match &bridge.transport {
            Some((layout, Transport::Native(link))) => {
                vad::Recovery::new(link, *layout, frames as usize, rate)
                    .map(std::cell::RefCell::new)
            }
            _ => None,
        };
        Ok(Self {
            meter_feed,
            wdm_recovery,
            windows_monitor: Default::default(),
            pcm_bits,
            bridge,
            buffers,
            rate,
            frames,
            physical,
            latency: std::cell::Cell::new(latency),
        })
    }

    pub fn begin(&mut self) -> Result<()> {
        if let Some(recovery) = &mut self.wdm_recovery {
            recovery.get_mut().begin();
        }
        unsafe { self.bridge.start() }
    }

    pub fn test_signal(&self, tone: bool, through: bool) -> Result<()> {
        let mut graph = GRAPH.lock().map_err(|_| Error::Init)?;
        let tool = graph
            .as_mut()
            .and_then(|graph| graph.client.as_mut())
            .and_then(|client| client.tool.as_mut())
            .ok_or(Error::Init)?;
        tool.tone = tone;
        tool.through = through;
        Ok(())
    }

    fn with_peer<T>(
        &self,
        key: multi::Key,
        action: impl FnOnce(&mut multi::Peer) -> Result<T>,
    ) -> Result<T> {
        let mut graph = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let peer = graph
            .as_mut()
            .and_then(|graph| graph.client.as_mut())
            .and_then(|client| client.peers.iter_mut().find(|peer| peer.key == key))
            .ok_or(Error::InvalidConfig)?;
        action(peer)
    }

    pub fn peer_input(&self, key: multi::Key, value: Option<bool>) -> Result<bool> {
        self.with_peer(key, |peer| {
            if peer.primary {
                return Err(Error::InvalidConfig);
            }
            if let Some(enabled) = value {
                peer.to_input = enabled;
            }
            Ok(peer.to_input)
        })
    }

    pub fn ask_driver(&self, key: multi::Key) -> Result<()> {
        self.with_peer(key, |peer| peer.ask_driver())
    }

    pub fn driver_reply(
        &self,
        key: multi::Key,
        expired: bool,
    ) -> Result<(multi::DriverReply, Option<DawReset>)> {
        let mut graph = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let client = graph
            .as_mut()
            .and_then(|graph| graph.client.as_mut())
            .ok_or(Error::Init)?;
        let peer = client
            .peers
            .iter()
            .find(|peer| peer.primary && peer.key == key)
            .ok_or(Error::Init)?;
        let reply = peer.driver_reply(expired);
        let held = (reply == multi::DriverReply::Released).then(|| DawReset {
            peers: std::mem::take(&mut client.peers),
            replacement_format: None,
        });
        Ok((reply, held))
    }

    pub fn request_daw_reset(&self, key: multi::Key) -> Result<()> {
        self.with_peer(key, |peer| {
            if !peer.primary || peer.state() != multi::CLAIM_ACTIVE {
                return Err(Error::Init);
            }
            peer.notify(1 << asio_message::RESET_REQUEST);
            Ok(())
        })
    }

    pub fn peer_status(&self, key: multi::Key) -> Option<u64> {
        let graph = GRAPH.try_lock().ok()?;
        Some(
            graph
                .as_ref()?
                .client
                .as_ref()?
                .peers
                .iter()
                .find(|peer| peer.key == key)?
                .state(),
        )
    }

    /// # Safety
    /// Call on the IASIO owner thread with no concurrent control calls.
    pub unsafe fn panel(&self) -> Result<()> {
        check(
            asio_slot::CONTROL_PANEL,
            call!(self.bridge.object, asio_slot::CONTROL_PANEL, i32),
        )
    }

    pub fn width(&self) -> usize {
        self.bridge.count
    }

    pub fn add_daw(&self, timeout_ms: u32) -> Result<multi::Key> {
        self.add_daw_configured(timeout_ms, false, false)
    }

    pub fn add_daw_configured(
        &self,
        timeout_ms: u32,
        auto_rate: bool,
        auto_size: bool,
    ) -> Result<multi::Key> {
        let caps = self.daw_capabilities(auto_rate, auto_size);
        self.bridge
            .join_peer(Some(timeout_ms), PeerRole::Primary(caps))
    }

    pub fn add_realtime_peer(&self) -> Result<multi::Key> {
        self.add_realtime_peer_routed(false)
    }

    /// Register an additional client with its initial HOST IN or output route.
    pub fn add_realtime_peer_routed(&self, to_input: bool) -> Result<multi::Key> {
        self.bridge.join_peer(None, PeerRole::Client { to_input })
    }

    pub fn add_realtime_daw(&self, auto_rate: bool, auto_size: bool) -> Result<multi::Key> {
        self.add_realtime_daw_with_retries(auto_rate, auto_size, 0, Duration::ZERO)
    }

    /// Owner thread only. Reuse device queries for this invitation, never
    /// across a restart, rate change or a new connection to the same driver.
    pub fn add_realtime_daw_with_retries(
        &self,
        auto_rate: bool,
        auto_size: bool,
        retries: u8,
        interval: Duration,
    ) -> Result<multi::Key> {
        let caps = self.daw_capabilities(auto_rate, auto_size);
        for _ in 0..retries {
            match self.bridge.join_peer(None, PeerRole::Primary(caps)) {
                Err(Error::Busy) => std::thread::sleep(interval),
                result => return result,
            }
        }
        self.bridge.join_peer(None, PeerRole::Primary(caps))
    }

    pub fn change_request(&self, key: multi::Key, allowed: bool) -> Option<(u32, i32)> {
        self.with_peer(key, |peer| Ok(peer.change(allowed)))
            .ok()
            .flatten()
    }

    pub fn add_peer(&self, timeout_ms: u32) -> Result<multi::Key> {
        self.bridge.add_peer(timeout_ms)
    }

    pub fn remove_peer(&self, key: multi::Key) -> Result<()> {
        self.bridge.remove_peer(key)
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn frames(&self) -> i32 {
        self.frames
    }

    pub fn physical(&self) -> [i32; 2] {
        self.physical
    }

    pub fn latency(&self) -> Option<[i32; 2]> {
        self.latency.get()
    }

    pub fn update(&self, profile: Profile) -> Result<()> {
        self.bridge.update_profile(profile)
    }

    /// Apply a UI edit without cloning the whole profile for delay changes
    /// or for retries while the audio thread is using the graph.
    pub fn update_from(&self, profile: &Profile) -> Result<()> {
        self.bridge.apply_profile(Cow::Borrowed(profile))
    }

    pub(crate) fn update_mix(
        &self,
        profile: &Profile,
        next: &mut Option<Box<crate::wasapi::Rack>>,
    ) -> Result<()> {
        self.bridge.apply_mix(Cow::Borrowed(profile), Some(next))
    }

    #[cfg(test)]
    pub(crate) fn check_borrowed_delays(&self, original: &Profile) {
        let address = self
            .bridge
            .settings
            .lock()
            .unwrap()
            .profile
            .bytes()
            .as_ptr();
        let mut edit = original.clone();
        edit.set_wdm_delay(2, 0, 7.).unwrap();
        edit.set_wdm_delay(3, 15, -3.25).unwrap();
        {
            let _guard = GRAPH.lock().unwrap();
            assert_eq!(self.update_from(&edit), Err(Error::Busy));
            let settings = self.bridge.settings.lock().unwrap();
            assert_eq!(settings.profile.bytes(), original.bytes());
        }
        self.update_from(&edit).unwrap();
        {
            let settings = self.bridge.settings.lock().unwrap();
            assert_eq!(settings.profile.bytes(), edit.bytes());
            assert_eq!(settings.profile.bytes().as_ptr(), address);
        }
        edit.set_wdm_delay(2, 0, f64::NAN).unwrap();
        assert_eq!(self.update_from(&edit), Err(Error::InvalidConfig));
        self.update_from(original).unwrap();
    }

    pub fn poll(&self) -> Result<Activity> {
        self.poll_inner(false, None).map(|(activity, _)| activity)
    }

    /// Drain just the accumulated meter rows. No driver calls, reset handling
    /// or notifications. Callers combining this with poll must merge the peaks.
    /// Channels are consumed independently. The counter tracks progress only.
    pub fn take_meter_peaks(&self) -> (u64, [Meter; 8], [Meter; 4]) {
        self.meter_feed.take()
    }

    /// Read callback progress without locking the graph or consuming peaks.
    pub fn completed_blocks(&self) -> u64 {
        self.meter_feed.blocks()
    }

    pub fn poll_for_restart(&self, stalled: Option<u64>) -> Result<(Activity, Option<DawReset>)> {
        self.poll_inner(true, stalled)
    }

    // getLatencies may re-enter ASIO callbacks. Always query before taking GRAPH.
    fn refresh_latency(&self) -> bool {
        let Some(latency) = self.bridge.device_latency() else {
            return false;
        };
        self.latency.set(Some(latency));
        true
    }

    // The window wake must not consume meters, advance recovery or steal a
    // pending resync from the normal service poll.
    pub(crate) fn forward_latency_change(&self) {
        if NOTICES.fetch_and(!LATENCY_NOTICE, Ordering::AcqRel) & LATENCY_NOTICE == 0 {
            return;
        }
        if !self.refresh_latency() {
            // Some drivers are still applying the change. Let the timer try
            // once more instead of advertising the last successful reading.
            NOTICES.fetch_or(LATENCY_NOTICE, Ordering::Release);
            return;
        }
        let Ok(guard) = Self::graph_for_notices(LATENCY_NOTICE) else {
            return;
        };
        if RESET.load(Ordering::Acquire) != 0 {
            return;
        }
        if let Some(client) = guard.as_ref().and_then(|graph| graph.client.as_ref()) {
            self.notify_peers(&client.peers, LATENCY_NOTICE);
        }
    }

    fn graph_for_notices(notices: u32) -> Result<MutexGuard<'static, Option<Graph>>> {
        let mut guard = GRAPH.try_lock();
        if notices & LATENCY_NOTICE != 0 && matches!(guard, Err(TryLockError::WouldBlock)) {
            let deadline = Instant::now() + LATENCY_LOCK_BUDGET;
            while matches!(guard, Err(TryLockError::WouldBlock)) && Instant::now() < deadline {
                std::thread::yield_now();
                guard = GRAPH.try_lock();
            }
        }
        guard.map_err(|_| {
            NOTICES.fetch_or(notices, Ordering::Release);
            Error::Busy
        })
    }

    fn notify_peers(&self, peers: &[multi::Peer], bits: u32) {
        if bits == 0 {
            return;
        }
        let latency = if bits & LATENCY_NOTICE != 0 {
            self.latency.get()
        } else {
            None
        };
        for peer in peers {
            // Publish both values before waking a DAW that may query immediately.
            if let Some([input, output]) = latency {
                peer.latency(input, output);
            }
            peer.notify(bits);
        }
    }

    fn poll_inner(
        &self,
        defer_reset: bool,
        stalled_at: Option<u64>,
    ) -> Result<(Activity, Option<DawReset>)> {
        let mut recovery = self
            .wdm_recovery
            .as_ref()
            .map(std::cell::RefCell::try_borrow_mut)
            .transpose()
            .map_err(|_| Error::Busy)?;
        if let Some(recovery) = &mut recovery {
            recovery.collect();
        }
        let mut notices = NOTICES.swap(0, Ordering::AcqRel);
        if notices & LATENCY_NOTICE != 0 && !self.refresh_latency() {
            notices &= !LATENCY_NOTICE;
        }
        let mut guard = Self::graph_for_notices(notices)?;
        let graph = guard.as_mut().ok_or(Error::Init)?;
        let client = graph.client.as_mut().ok_or(Error::Init)?;
        let timing = client.timing;
        let daw_progress = client
            .peers
            .iter()
            .find(|peer| peer.primary)
            .map(|peer| (peer.state(), peer.completed()));
        let blocks = graph.processed;
        let reset_reason =
            client.poll_reset_reason(stalled_at == Some(blocks), daw_progress, recovery.is_some());
        if reset_reason.is_none() && blocks != 0 {
            if let (Some(recovery), Some(endpoint)) = (&mut recovery, &mut client.endpoint) {
                recovery.update(&mut endpoint.bus, blocks, Instant::now());
            }
        }
        let wdm = client
            .endpoint
            .as_ref()
            .map(|endpoint| endpoint.bus.monitor());
        let wdm_waits = match &recovery {
            Some(recovery) => Some(recovery.waits()),
            None => client
                .endpoint
                .as_ref()
                .and_then(|endpoint| match &endpoint.send {
                    Transport::Native(link) => link.waits(),
                    Transport::Callback(_) => None,
                }),
        };
        let deferred = if defer_reset && reset_reason.is_some() && !client.peers.is_empty() {
            // Keep the entire peer list quiet until the replacement is visible.
            Some(DawReset {
                peers: std::mem::take(&mut client.peers),
                replacement_format: None,
            })
        } else {
            if reset_reason.is_some() {
                notices |= RESET_NOTICE;
            }
            self.notify_peers(&client.peers, notices);
            None
        };
        // Keep the peaks and completed-block counter on the same boundary.
        // The UI can build its masks while the next block is being rendered.
        let (_, rows, aux_peaks) = self.meter_feed.take();
        // Probe at most one stalled or paused secondary per service poll.
        // Acquire the named event only after the audio graph is unlocked.
        let check = multi::Peer::owner_check_due(&mut client.peers, Instant::now());
        drop(guard);
        let wdm_recovery = recovery.as_mut().map(|recovery| {
            recovery.launch();
            recovery.status
        });
        if let Some(key) = check {
            if let Ok(owner) = multi::ClientOwner::acquire(key) {
                let _ = self.with_peer(key, |peer| {
                    owner.disconnect_if_abandoned(peer);
                    Ok(())
                });
            }
        }
        Ok((
            Activity {
                timing,
                wdm,
                wdm_waits,
                wdm_recovery,
                rows: rows.each_ref().map(Meter::active_channels),
                peaks: rows,
                aux_peaks,
                blocks,
                reset: reset_reason.is_some(),
                reset_reason,
                daw_progress,
            },
            deferred,
        ))
    }
}
