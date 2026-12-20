use std::time::Duration;
#[derive(Debug, Clone, Copy)]
pub struct Meter(pub [f32; 64]);
impl Default for Meter {
    fn default() -> Self {
        Self([0.; 64])
    }
}
impl Meter {
    pub(crate) fn record(&mut self, samples: &[f64], frames: usize) {
        for (peak, channel) in self.0.iter_mut().zip(samples.chunks_exact(frames)) {
            let value = channel.iter().fold(0.0_f64, |p, x| p.max(x.abs()));
            *peak = peak.max(value as f32);
        }
    }
}
pub(crate) fn active(samples: &[f64], frames: usize) -> u64 {
    samples
        .chunks_exact(frames)
        .take(64)
        .enumerate()
        .fold(0, |bits, (i, ch)| {
            bits | ((ch.iter().any(|&v| v != 0.) as u64) << i)
        })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// Durations in microseconds for the last callback, including graph contention.
    pub processing: u64,
    pub graph_wait: u64,
    pub wdm_read: u64,
    pub wdm_write: u64,
    pub output: u64,
    pub overruns: u64,
    pub clients: u64,
    pub max_processing: u64,
    pub max_clients: u64,
    pub missed: u64,
    pub overloads: u64,
}
impl Timing {
    pub(crate) fn begin(&mut self, graph_wait: Duration) {
        self.graph_wait = graph_wait.as_micros() as u64;
        self.wdm_read = 0;
        self.wdm_write = 0;
        self.clients = 0;
        self.output = 0;
    }
    pub(crate) fn finish(&mut self, elapsed: Duration, period: Duration) {
        self.processing = elapsed.as_micros() as u64;
        self.max_processing = self.max_processing.max(self.processing);
        if elapsed > period {
            self.overruns = self.overruns.saturating_add(1);
        }
    }
}
/// Activity since the last successful poll, including single-sample transients.
#[derive(Default, Debug)]
pub struct Activity {
    pub timing: Timing,
    pub wdm: Option<asio_link_core::wdm::Monitor>,
    pub rows: [u64; 8],
    pub peaks: [Meter; 8],
    pub aux_peaks: [Meter; 4],
    pub blocks: u64,
    pub reset: bool,
    pub reset_reason: Option<ResetReason>,
    pub daw_progress: Option<(u64, u64)>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetReason {
    Stalled,
    Wdm,
    Clock,
    Driver,
    Rate,
    Buffer,
}
