//! The engine's outward-facing seams: the tool-call client, the clock, and
//! the event intake.
//!
//! All three are injectable so the interpreter is testable without `rp`:
//! unit tests drive the tree with a scripted [`ToolClient`], a mock
//! [`Clock`], and a hand-fed [`EventIntake`] (design:
//! `docs/services/session-runner.md` § Testing Strategy). The real
//! implementations are the `rmcp`-based MCP client, [`SystemClock`], and
//! the SSE client in `crate::events`.

use std::future::Future;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Map, Value};
use tokio::sync::mpsc;

/// A failed tool call, as the engine distinguishes them — the three-way
/// posture of the design's § Safety Behavior.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ToolCallError {
    /// The tool ran and failed (a healthy `rp` answered with the MCP
    /// `is_error` flag, or with a malformed result). Retryable via the
    /// instruction's `retry` policy; catchable by `try`.
    #[error("{0}")]
    Failed(String),
    /// `rp` cancelled the call for safety or refused it while conditions
    /// are unsafe. Never retried and never caught: the engine pauses the
    /// run — unwinds without `finally` blocks — until conditions are
    /// safe again.
    #[error("rp stopped the call for safety: {0}")]
    SafetyStopped(String),
    /// The request itself failed — transport loss or a protocol error:
    /// `rp` is unreachable or unhealthy. Never retried in place and
    /// never caught: the engine pauses the run for an `rp` outage.
    #[error("rp unavailable: {0}")]
    Unavailable(String),
    /// The run's train lease ended for good: an operator released it by
    /// its handle, or it could not be taken again (design § The run's
    /// lease). Never retried and never caught: the run ends `failed`
    /// with this error once its `finally` blocks have run best-effort.
    #[error("{0}")]
    LeaseEnded(String),
}

/// The engine's view of `rp`'s MCP server.
pub trait ToolClient {
    /// Call `tool` with the given JSON-object arguments and return its
    /// structured result.
    fn call(
        &self,
        tool: &str,
        args: Map<String, Value>,
    ) -> impl Future<Output = Result<Value, ToolCallError>> + Send;

    /// The unsafe transitions `rp` has told of by refusing the run's
    /// train lease as ended at the transition (design § Safety Behavior):
    /// a count beyond the one the pass starts from tells a run of a
    /// transition whose `safety_changed` event it missed, and wakes its
    /// `wait`. `None` for a client that carries no lease and learns of
    /// none this way.
    fn unsafe_transitions(&self) -> Option<UnsafeTransitions> {
        None
    }
}

/// The unsafe transitions `rp` tells of through the run's train lease.
pub struct UnsafeTransitions {
    /// How many `rp` has told of, as the count grows.
    pub told: tokio::sync::watch::Receiver<u64>,
    /// How many it had told of before the pass began: the transitions
    /// beyond them are the pass's to answer, those told of before it
    /// are not.
    pub before_the_pass: u64,
}

/// The engine clock — one seam for the engine's time needs, so engine
/// tests are deterministic and instant.
///
/// It covers "what time is it" (the expression context's `now`, read by
/// `seconds_until()`), "pause" (`wait` durations, poll intervals, retry
/// backoff), and "how long did that take" (the monotonic reading that
/// measures `wait` timeout budgets).
pub trait Clock {
    fn now(&self) -> Timestamp;
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
    /// A monotonic reading for measuring elapsed waits. Only differences
    /// are meaningful; the reference point is arbitrary but fixed for the
    /// clock's lifetime. Monotonic by contract: a wall-clock adjustment
    /// (NTP step) must not move it (design § `wait`).
    fn monotonic(&self) -> Duration;
}

/// The production clock: `jiff::Timestamp::now` + `tokio::time::sleep` +
/// `std::time::Instant` against a process-lifetime epoch.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }

    fn monotonic(&self) -> Duration {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed()
    }
}

/// One event as the engine consumes it: the envelope's event-type name
/// plus its `payload` (which becomes the `event.*` namespace in trigger
/// scopes).
///
/// Produced by the SSE client (`crate::events`) and, for the synthetic
/// `correction_requested` source, by the engine itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineEvent {
    pub event: String,
    pub payload: Value,
}

/// The engine's intake of `rp` events, running from before the first
/// instruction so nothing emitted mid-session is missed.
///
/// Events received while an instruction runs stay buffered until the
/// engine next looks.
///
/// A closed or absent stream is not an error — [`EventIntake::next`]
/// simply never resolves, so an `until_event` wait runs to its timeout
/// and event triggers never fire (poll triggers keep running), matching
/// the design's stance that events can always be missed across an outage.
#[derive(Debug)]
pub struct EventIntake {
    /// `None` once the sending side is gone (or for
    /// [`EventIntake::disconnected`]) — nothing will ever arrive.
    rx: Option<mpsc::Receiver<EngineEvent>>,
}

impl EventIntake {
    #[must_use]
    pub const fn new(rx: mpsc::Receiver<EngineEvent>) -> Self {
        Self { rx: Some(rx) }
    }

    /// An intake with no stream behind it: nothing ever arrives.
    #[must_use]
    pub const fn disconnected() -> Self {
        Self { rx: None }
    }

    /// The next buffered event, without waiting; `None` when the buffer
    /// is empty (or the stream is gone).
    pub(crate) fn try_next(&mut self) -> Option<EngineEvent> {
        use tokio::sync::mpsc::error::TryRecvError;
        match self.rx.as_mut()?.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.rx = None;
                None
            }
        }
    }

    /// Wait for the next event. Resolves **only** when an event arrives:
    /// on a closed stream it pends forever, so callers select this
    /// against a sleep without needing a closed-stream branch.
    pub(crate) async fn next(&mut self) -> EngineEvent {
        if let Some(rx) = self.rx.as_mut() {
            if let Some(event) = rx.recv().await {
                return event;
            }
            self.rx = None;
        }
        std::future::pending().await
    }
}
