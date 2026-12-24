use super::*;
unsafe extern "system" fn silent_client(_: i32, _: i32) {}
unsafe extern "system" fn standalone_message(
    selector: i32,
    value: i32,
    _: Ptr,
    _: *mut f64,
) -> i32 {
    match selector {
        1 => matches!(value, 2..=6) as i32,
        2 => 2,
        3 => 1,
        5 | 6 => {
            NOTICES.fetch_or(1 << selector, Ordering::Release);
            1
        }
        4 => {
            RESET.store(4, Ordering::Release);
            1
        }
        _ => 0,
    }
}
/// Keep the old control channel alive until the replacement invitation is visible.
/// The DAW can then re-create its driver immediately from the reset callback.
pub struct DawReset(Vec<multi::Peer>, Option<(u32, u32)>);
impl DawReset {
    /// The primary has already acknowledged the reset. Wake its control
    /// thread only after the new invitation is readable, without a second reset.
    pub fn release_primary(&mut self) {
        self.0.retain(|p| !p.primary);
    }
    pub fn replacement(&mut self, hz: u32, frames: u32) {
        self.1 = Some((hz, frames));
        for p in &self.0 {
            p.replaced(hz, frames)
        }
    }
    pub fn retry(&self) {
        for p in &self.0 {
            if p.primary && p.state() == 1 {
                p.notify(1 << 3);
            }
        }
    }
    pub fn to_input(&self, key: multi::Key) -> bool {
        self.0.iter().any(|p| p.key == key && p.to_input)
    }
}
impl Drop for DawReset {
    fn drop(&mut self) {
        for p in &self.0 {
            if self.1.is_none() {
                p.notify(1 << 3)
            }
        }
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
    unsafe fn prepare_with(
        bridge: Bridge,
        window: Ptr,
        config: ToolConfig,
        buffer_use: BufferUse,
    ) -> Result<Self> {
        if config.inputs.max(config.outputs) != bridge.count || bridge.count > 64 {
            return Err(Error::InvalidConfig);
        }
        let p = bridge.object;
        if IN_USE.load(Ordering::Acquire) {
            return Err(Error::Busy);
        }
        if call!(p,3,i32,Ptr=>window) == 0 {
            return Err(Error::Init);
        }
        let mut current = 0.;
        check(13, call!(p,13,i32,*mut f64=>&mut current))?;
        let requested = config.hz as f64;
        if requested > 0. && requested != current {
            check(12, call!(p,12,i32,f64=>requested))?;
            check(14, call!(p,14,i32,f64=>requested))?;
            check(13, call!(p,13,i32,*mut f64=>&mut current))?;
            if current != requested {
                return Err(Error::InvalidConfig);
            }
        }
        let (mut min, mut max, mut frames, mut step) = (0, 0, 0, 0);
        check(
            11,
            call!(p,11,i32,*mut i32=>&mut min,*mut i32=>&mut max,*mut i32=>&mut frames,*mut i32=>&mut step),
        )?;
        frames = config.buffer(min, max, frames, step, current)?;
        let plan = media::Plan::new(&bridge.settings.lock().map_err(|_| Error::Init)?.profile)?;
        let ports = media::Ports::new(plan, frames as usize, bridge.count)?;
        let mut buffers: Vec<_> = (0..config.inputs + config.outputs)
            .map(|i| Buffer {
                input: (i < config.inputs) as i32,
                index: if i < config.inputs {
                    i
                } else {
                    i - config.inputs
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
        let (mut input, mut output) = (0, 0);
        let latency = (call!(p,10,i32,*mut i32=>&mut input,*mut i32=>&mut output) == 0)
            .then_some([input, output]);
        {
            let mut graph = GRAPH.lock().map_err(|_| Error::Init)?;
            let client = graph
                .as_mut()
                .and_then(|g| g.client.as_mut())
                .ok_or(Error::Init)?;
            pcm_bits = client
                .channels
                .iter()
                .map(|l| match l.codec.format {
                    Format::I16 => 16,
                    Format::I24 => 24,
                    _ if config.allow32 => 32,
                    _ => 24,
                })
                .max()
                .unwrap_or(24);
            if let Some(e) = &mut client.endpoint {
                e.bus.strict_clock = config.strict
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
        Ok(Self {
            meter_feed,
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
        unsafe { self.bridge.start() }
    }
    pub fn test_signal(&self, tone: bool, through: bool) -> Result<()> {
        let mut graph = GRAPH.lock().map_err(|_| Error::Init)?;
        let tool = graph
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .and_then(|c| c.tool.as_mut())
            .ok_or(Error::Init)?;
        tool.tone = tone;
        tool.through = through;
        Ok(())
    }
    fn with_peer<T>(
        &self,
        key: multi::Key,
        f: impl FnOnce(&mut multi::Peer) -> Result<T>,
    ) -> Result<T> {
        let mut graph = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let peer = graph
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .and_then(|c| c.peers.iter_mut().find(|p| p.key == key))
            .ok_or(Error::InvalidConfig)?;
        f(peer)
    }
    pub fn peer_input(&self, key: multi::Key, value: Option<bool>) -> Result<bool> {
        self.with_peer(key, |p| {
            if p.primary {
                return Err(Error::InvalidConfig);
            }
            if let Some(on) = value {
                p.to_input = on;
            }
            Ok(p.to_input)
        })
    }
    pub fn ask_driver(&self, key: multi::Key) -> Result<()> {
        self.with_peer(key, |p| p.ask_driver())
    }
    pub fn driver_reply(
        &self,
        key: multi::Key,
        expired: bool,
    ) -> Result<(multi::DriverReply, Option<DawReset>)> {
        let mut graph = GRAPH.try_lock().map_err(|_| Error::Busy)?;
        let client = graph
            .as_mut()
            .and_then(|g| g.client.as_mut())
            .ok_or(Error::Init)?;
        let peer = client
            .peers
            .iter()
            .find(|p| p.primary && p.key == key)
            .ok_or(Error::Init)?;
        let reply = peer.driver_reply(expired);
        let held = (reply == multi::DriverReply::Released)
            .then(|| DawReset(std::mem::take(&mut client.peers), None));
        Ok((reply, held))
    }
    pub fn request_daw_reset(&self, key: multi::Key) -> Result<()> {
        self.with_peer(key, |p| {
            if !p.primary || p.state() != 1 {
                return Err(Error::Init);
            }
            p.notify(1 << 3);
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
                .find(|p| p.key == key)?
                .state(),
        )
    }
    /// # Safety
    /// Call on the IASIO owner thread with no concurrent control calls.
    pub unsafe fn panel(&self) -> Result<()> {
        check(21, call!(self.bridge.object, 21, i32))
    }
    pub fn width(&self) -> usize {
        self.bridge.count
    }
    pub fn add_daw(&self, timeout: u32) -> Result<multi::Key> {
        self.add_daw_configured(timeout, false, false)
    }
    pub fn add_daw_configured(
        &self,
        timeout: u32,
        auto_rate: bool,
        auto_size: bool,
    ) -> Result<multi::Key> {
        let caps = self.daw_capabilities(auto_rate, auto_size);
        self.bridge
            .join_peer(Some(timeout), PeerRole::Primary(caps))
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

    fn daw_capabilities(&self, auto_rate: bool, auto_size: bool) -> multi::Capabilities {
        let [min, max, step] = if auto_size {
            let (mut min, mut max, mut preferred, mut step) = (0, 0, 0, 0);
            let p = self.bridge.object;
            if unsafe {
                call!(p,11,i32,*mut i32=>&mut min,*mut i32=>&mut max,*mut i32=>&mut preferred,*mut i32=>&mut step)
            } == 0
                && min > 0
                && max >= min
            {
                [min, max, step]
            } else {
                [self.frames, self.frames, 0]
            }
        } else {
            [self.frames, self.frames, 0]
        };
        let mut rates = 0;
        if auto_rate {
            for (i, &rate) in multi::RATES.iter().enumerate() {
                if unsafe { call!(self.bridge.object,12,i32,f64=>rate as f64) } == 0 {
                    rates |= 1 << i
                }
            }
        }
        multi::Capabilities {
            min,
            max,
            step,
            rates,
        }
    }
    pub fn change_request(&self, key: multi::Key, allowed: bool) -> Option<(u32, i32)> {
        self.with_peer(key, |p| Ok(p.change(allowed)))
            .ok()
            .flatten()
    }
    pub fn add_peer(&self, timeout: u32) -> Result<multi::Key> {
        self.bridge.add_peer(timeout)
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
    pub fn update(&self, p: Profile) -> Result<()> {
        self.bridge.update_profile(p)
    }
    /// Apply a UI edit without cloning the whole profile for delay changes
    /// or for retries while the audio thread is using the graph.
    pub fn update_from(&self, profile: &Profile) -> Result<()> {
        self.bridge.apply_profile(Cow::Borrowed(profile))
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
    fn poll_inner(
        &self,
        defer: bool,
        stalled: Option<u64>,
    ) -> Result<(Activity, Option<DawReset>)> {
        // Driver methods may re-enter ASIO callbacks. Query before taking GRAPH.
        let notices = NOTICES.swap(0, Ordering::AcqRel);
        if notices & (1 << 6) != 0 {
            let (mut li, mut lo) = (0, 0);
            let p = self.bridge.object;
            if unsafe { call!(p,10,i32,*mut i32=>&mut li,*mut i32=>&mut lo) } == 0 {
                self.latency.set(Some([li, lo]));
            }
        }
        let mut guard = GRAPH.try_lock().map_err(|_| {
            NOTICES.fetch_or(notices, Ordering::Release);
            Error::Busy
        })?;
        let g = guard.as_mut().ok_or(Error::Init)?;
        let client = g.client.as_mut().ok_or(Error::Init)?;
        let timing = client.timing;
        let wdm = client.endpoint.as_ref().map(|e| e.bus.monitor());
        let wdm_waits = client.endpoint.as_ref().and_then(|e| match &e.send {
            Transport::Native(link) => link.waits(),
            Transport::Callback(_) => None,
        });
        let daw_progress = client
            .peers
            .iter()
            .find(|p| p.primary)
            .map(|p| (p.state(), p.completed()));
        let mut reset = RESET.load(Ordering::Acquire);
        if client
            .endpoint
            .as_mut()
            .is_some_and(|e| e.bus.take_clock_reset())
            && reset == 0
        {
            reset = CLOCK_RESET;
        }
        // Recheck the counter under GRAPH. A block may have arrived after the UI timeout.
        let fault = if stalled == Some(g.processed) && !matches!(daw_progress, Some((0 | 2 | 3, _)))
        {
            Some(ResetReason::Stalled)
        } else if client
            .endpoint
            .as_ref()
            .is_some_and(|e| e.bus.disconnected())
        {
            Some(ResetReason::Wdm)
        } else {
            None
        };
        let deferred = if defer && (reset != 0 || fault.is_some()) && !client.peers.is_empty() {
            Some(DawReset(std::mem::take(&mut client.peers), None))
        } else {
            None
        };
        let bits = notices
            | if reset != 0 || fault.is_some() {
                1 << 3
            } else {
                0
            };
        if bits != 0 {
            for peer in &client.peers {
                if notices & (1 << 6) != 0 {
                    if let Some([li, lo]) = self.latency.get() {
                        peer.latency(li, lo)
                    }
                }
                peer.notify(bits);
            }
        }
        // Keep the peaks and completed-block counter on the same boundary.
        // The UI can build its masks while the next block is being rendered.
        let blocks = g.processed;
        let (_, rows, aux_peaks) = self.meter_feed.take();
        drop(guard);
        let reset_reason = match reset {
            0 => fault,
            CLOCK_RESET => Some(ResetReason::Clock),
            RATE_CHANGED => Some(ResetReason::Rate),
            4 => Some(ResetReason::Buffer),
            _ => Some(ResetReason::Driver),
        };
        Ok((
            Activity {
                timing,
                wdm,
                wdm_waits,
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
