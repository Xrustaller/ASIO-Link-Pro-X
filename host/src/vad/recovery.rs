//! The service timer owns recovery. The audio thread keeps the same Link
//! throughout the ASIO session and sees an empty connection during repair.
use super::{
    Connection, Fault, LegacyDeviceLayout, Link, Opener, RecoveryStatus, Result, TransferWaits,
};
use asio_link_core::wdm::Bus;
use std::{
    sync::{Arc, Weak},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(5);

enum Phase {
    Online,
    ResumeOnStart,
    Scheduled(Option<Connection>),
    Opening(JoinHandle<Result<Connection>>),
    RetryAt(Instant),
    Ready(Connection),
    // A successful START alone does not guarantee that PCM can travel.
    Checking { installed_at: u64 },
}

pub(crate) struct Recovery {
    // The session and graph may still hold the Link during ASIO shutdown.
    // A worker's authority to attach ends with the recovery owner.
    lifetime: Arc<()>,
    link: Arc<Link>,
    open: Opener,
    layout: LegacyDeviceLayout,
    frames: usize,
    rate: f64,
    phase: Phase,
    retry_delay: Duration,
    previous_waits: TransferWaits,
    pub(crate) status: RecoveryStatus,
}

impl TransferWaits {
    fn combined(self, other: Self) -> Self {
        Self {
            pending: self.pending.saturating_add(other.pending),
            timeouts: self.timeouts.saturating_add(other.timeouts),
            cancel_requests: self.cancel_requests.saturating_add(other.cancel_requests),
            retired: self.retired.saturating_add(other.retired),
            max_submit_us: self.max_submit_us.max(other.max_submit_us),
            slow_transfers: self.slow_transfers.saturating_add(other.slow_transfers),
            guarded: other.guarded,
        }
    }
}

impl Recovery {
    pub(crate) fn new(
        link: &Arc<Link>,
        layout: LegacyDeviceLayout,
        frames: usize,
        rate: f64,
    ) -> Option<Self> {
        let open = link.opener.clone()?;
        let offline = link.connection.lock().ok()?.is_none();
        Some(Self {
            lifetime: Arc::new(()),
            open,
            link: link.clone(),
            layout,
            frames,
            rate,
            phase: if offline {
                Phase::RetryAt(Instant::now())
            } else {
                Phase::Online
            },
            retry_delay: FIRST_RETRY,
            previous_waits: TransferWaits::default(),
            status: RecoveryStatus {
                offline,
                reconnecting: offline,
                ..Default::default()
            },
        })
    }

    pub(crate) fn restart(&self) -> super::WdmRestart {
        super::WdmRestart {
            layout: self.layout,
            open: self.open.clone(),
            was_online: !self.status.reconnecting,
        }
    }

    pub(crate) fn resume_on_start(&mut self) {
        self.phase = Phase::ResumeOnStart;
    }

    // For an ordinary ASIO format change, keep WDM available from block one.
    // The port can disappear before the outage threshold or during START.
    // Only a replacement session may fall back to ASIO alone in that case.
    pub(crate) fn begin(&mut self) {
        if !matches!(self.phase, Phase::ResumeOnStart) {
            return;
        }
        let session = Arc::downgrade(&self.lifetime);
        match reopen(&session, &self.open, self.layout, self.frames, self.rate) {
            Ok(connection) => {
                let mut slot = self
                    .link
                    .connection
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                debug_assert!(slot.is_none());
                *slot = Some(connection);
                self.status = RecoveryStatus::default();
                self.phase = Phase::Online;
            }
            Err(error) => self.retry(error, Instant::now()),
        }
    }

    pub(crate) fn waits(&self) -> TransferWaits {
        self.previous_waits
            .combined(self.link.waits().unwrap_or_default())
    }

    // Join only finished workers, outside GRAPH. If the graph is busy the
    // prepared port stays here until the next successful service poll.
    pub(crate) fn collect(&mut self) {
        if !matches!(&self.phase, Phase::Opening(task) if task.is_finished()) {
            return;
        }
        let Phase::Opening(task) = std::mem::replace(&mut self.phase, Phase::Online) else {
            unreachable!()
        };
        match task.join().unwrap_or(Err(Fault::Busy)) {
            Ok(connection) => self.phase = Phase::Ready(connection),
            Err(error) => self.retry(error, Instant::now()),
        }
    }

    fn retry(&mut self, error: Fault, now: Instant) {
        self.status.last_error = Some(error);
        self.phase = Phase::RetryAt(now + self.retry_delay);
        self.retry_delay = (2 * self.retry_delay).min(MAX_RETRY);
    }

    // The graph lock makes the port change and the bus format reset atomic.
    // Never open, close or call a driver here.
    pub(crate) fn update(&mut self, bus: &mut Bus, blocks: u64, now: Instant) {
        match self.phase {
            Phase::Ready(_) => {
                let Ok(mut slot) = self.link.connection.try_lock() else {
                    return;
                };
                debug_assert!(slot.is_none());
                let checking = Phase::Checking {
                    installed_at: blocks,
                };
                let Phase::Ready(connection) = std::mem::replace(&mut self.phase, checking) else {
                    unreachable!()
                };
                bus.reset_transport();
                *slot = Some(connection);
                self.status.offline = false;
            }
            Phase::Checking { installed_at }
                if blocks != installed_at && !bus.has_transfer_errors() =>
            {
                self.status.reconnecting = false;
                self.status.recovered = self.status.recovered.saturating_add(1);
                self.status.last_error = None;
                self.retry_delay = FIRST_RETRY;
                self.phase = Phase::Online;
            }
            Phase::Online | Phase::Checking { .. } if bus.disconnected() => {
                let Ok(mut slot) = self.link.connection.try_lock() else {
                    return;
                };
                if let Some(old) = slot.take() {
                    self.previous_waits = self.previous_waits.combined(old.port.waits());
                    self.status.reconnecting = true;
                    self.status.offline = true;
                    self.phase = Phase::Scheduled(Some(old));
                }
            }
            Phase::RetryAt(deadline) if now >= deadline => self.phase = Phase::Scheduled(None),
            _ => {}
        }
    }

    // Run after releasing GRAPH, including on a failed thread launch.
    pub(crate) fn launch(&mut self) {
        let Phase::Scheduled(old) = &mut self.phase else {
            return;
        };
        let old = old.take();
        let session = Arc::downgrade(&self.lifetime);
        let open = self.open.clone();
        let (layout, frames, rate) = (self.layout, self.frames, self.rate);
        self.status.attempts = self.status.attempts.saturating_add(1);
        let task = thread::Builder::new()
            .name("WDM reconnect".into())
            .spawn(move || {
                // ASIOVADPRO accepts one owner. Release it before rediscovery.
                drop(old);
                reopen(&session, &open, layout, frames, rate)
            });
        match task {
            Ok(task) => self.phase = Phase::Opening(task),
            Err(error) => self.retry(error.into(), Instant::now()),
        }
    }
}

fn reopen(
    session: &Weak<()>,
    open: &Opener,
    layout: LegacyDeviceLayout,
    frames: usize,
    rate: f64,
) -> Result<Connection> {
    // A retired session cannot claim a device on behalf of its replacement.
    // The worker never owns the link, graph, DAW or any ASIO driver pointer.
    let active = || {
        (session.strong_count() != 0)
            .then_some(())
            .ok_or(Fault::Busy)
    };
    active()?;
    let (found, port) = open(rate as u32, frames)?;
    if found != layout {
        return Err(Fault::Layout);
    }
    active()?;
    let mut connection = Connection::attach(port)?;
    connection.prepare(frames, rate)?;
    active()?;
    connection.start()?;
    Ok(connection)
}
