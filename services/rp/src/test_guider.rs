//! A fake guider for the handler's tests: it answers a stats read in
//! the state its field holds, and a devices read as its field says, and
//! counts the stats reads.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use rp_guider::{
    DitherRequest, GuiderClient, GuiderDevices, GuiderError, GuiderState, GuidingMetrics,
    GuidingStats, SettledOutcome, StartGuidingRequest,
};

/// How the fake answers a stats read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stats {
    In(GuiderState),
    Unreachable,
}

#[derive(Debug)]
pub struct FakeGuider {
    pub stats: Mutex<Stats>,
    /// What `devices` reports; the read fails with none.
    pub devices: Mutex<Option<GuiderDevices>>,
    stats_reads: AtomicUsize,
}

impl Default for FakeGuider {
    fn default() -> Self {
        Self {
            stats: Mutex::new(Stats::In(GuiderState::Idle)),
            devices: Mutex::new(None),
            stats_reads: AtomicUsize::new(0),
        }
    }
}

impl FakeGuider {
    /// How many stats reads have arrived.
    pub fn stats_reads(&self) -> usize {
        self.stats_reads.load(Ordering::SeqCst)
    }
}

fn unscripted<T>(what: &str) -> Result<T, GuiderError> {
    Err(GuiderError::Internal(format!(
        "the fake guider answers no {what}"
    )))
}

#[async_trait::async_trait]
impl GuiderClient for FakeGuider {
    async fn start_guiding(&self, _: StartGuidingRequest) -> Result<SettledOutcome, GuiderError> {
        unscripted("start")
    }
    async fn stop_guiding(&self) -> Result<GuiderState, GuiderError> {
        unscripted("stop")
    }
    async fn pause_guiding(&self, _: bool) -> Result<GuiderState, GuiderError> {
        unscripted("pause")
    }
    async fn resume_guiding(&self) -> Result<GuiderState, GuiderError> {
        unscripted("resume")
    }
    async fn dither(&self, _: DitherRequest) -> Result<SettledOutcome, GuiderError> {
        unscripted("dither")
    }
    async fn abort_dither(&self) -> Result<bool, GuiderError> {
        unscripted("dither abort")
    }
    async fn guiding_stats(&self) -> Result<GuidingStats, GuiderError> {
        self.stats_reads.fetch_add(1, Ordering::SeqCst);
        let stats = *self.stats.lock().unwrap();
        match stats {
            Stats::In(state) => Ok(GuidingStats::in_state(state)),
            Stats::Unreachable => Err(GuiderError::ServiceUnreachable(
                "connection refused".to_string(),
            )),
        }
    }
    async fn guiding_metrics(&self) -> Result<GuidingMetrics, GuiderError> {
        unscripted("metrics read")
    }
    async fn devices(&self) -> Result<GuiderDevices, GuiderError> {
        let devices = self.devices.lock().unwrap().clone();
        devices.map_or_else(|| unscripted("devices read"), Ok)
    }
    async fn clear_calibration(&self) -> Result<GuiderState, GuiderError> {
        unscripted("calibration clear")
    }
    async fn reselect_star(&self) -> Result<GuiderState, GuiderError> {
        unscripted("star re-selection")
    }
}
