//! Safety enforcement (rp.md § Safety).
//!
//! Polls every configured ASCOM
//! `SafetyMonitor`, and on the overall safe → unsafe transition closes
//! the safety gate (the [`SafetyStatus`] the MCP dispatch reads to
//! refuse gated calls with `SafetyUnsafe`), cancels every in-flight
//! *gated* tool call, a capture of a frame that needs the sky among
//! them, through the in-flight registry (rp.md § Safety → In-Flight
//! Tool Calls — a slew aborts, an exposure aborts, both answer
//! `cancelled: safety`; an in-flight park, dark or panel flat
//! completes), aborts any exposure left without a body but a frame that
//! needs no sky, stops guiding (emitting `guide_stopped` with
//! `reason: "safety"`), parks the mount and closes every cover. On
//! unsafe → safe, opens the gate and nothing else: an orchestrator
//! resumes its own run.
//!
//! Readings are **fail-unsafe**: a monitor that is disconnected or
//! errors counts as unsafe, and conditions are safe only while *all*
//! monitors report safe. Every per-monitor change emits a
//! `safety_changed` event; the assumed baseline is safe, so a monitor
//! that starts out safe emits nothing at startup while one that starts
//! out unsafe announces itself.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ascom_alpaca::api::cover_calibrator::CoverStatus;
use jiff::Timestamp;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::equipment::EquipmentRegistry;
use crate::events::EventBus;
use crate::mcp::inflight::InFlight;
use crate::train_lease::{LeaseEnd, TrainLeases};

/// The safety state the gate and `get_safety_status` read (rp.md
/// § Safety → In-Flight Tool Calls). Written by the enforcer on every
/// poll; shared with `McpHandler` behind an `Arc`.
///
/// `overall` is the gate flag proper — an atomic, because the dispatch
/// reads it on every gated call. The per-monitor readings and the
/// `since` stamps sit behind a mutex that is never held across an
/// await.
pub struct SafetyStatus {
    overall: AtomicBool,
    inner: Mutex<StatusInner>,
}

struct StatusInner {
    /// When `overall` last changed (process start until it does).
    since: Timestamp,
    monitors: BTreeMap<String, MonitorReading>,
}

#[derive(Clone, Copy, Debug)]
struct MonitorReading {
    safe: bool,
    /// When this monitor's reading last changed (its first poll until
    /// it does).
    since: Timestamp,
}

/// A point-in-time copy of [`SafetyStatus`], for `get_safety_status`.
#[derive(Clone, Debug)]
pub struct SafetySnapshot {
    pub overall: bool,
    pub since: Timestamp,
    /// Every polled monitor, in id order.
    pub monitors: Vec<MonitorSnapshot>,
}

/// One monitor's last reading.
#[derive(Clone, Debug)]
pub struct MonitorSnapshot {
    pub id: String,
    pub safe: bool,
    pub since: Timestamp,
}

impl Default for SafetyStatus {
    /// Safe, no monitors polled yet — the assumed baseline (and what a
    /// deployment with no safety monitors reports forever).
    fn default() -> Self {
        Self {
            overall: AtomicBool::new(true),
            inner: Mutex::new(StatusInner {
                since: Timestamp::now(),
                monitors: BTreeMap::new(),
            }),
        }
    }
}

impl SafetyStatus {
    fn lock(&self) -> std::sync::MutexGuard<'_, StatusInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The gate flag: `false` while conditions are unsafe.
    #[must_use]
    pub fn is_safe(&self) -> bool {
        self.overall.load(Ordering::SeqCst)
    }

    /// Record one monitor's reading (a failed read is recorded as
    /// unsafe by the caller). The `since` stamp moves only when the
    /// reading changes.
    pub fn record_monitor(&self, id: &str, safe: bool) {
        let mut inner = self.lock();
        match inner.monitors.get_mut(id) {
            Some(reading) if reading.safe == safe => {}
            Some(reading) => {
                reading.safe = safe;
                reading.since = Timestamp::now();
            }
            None => {
                inner.monitors.insert(
                    id.to_owned(),
                    MonitorReading {
                        safe,
                        since: Timestamp::now(),
                    },
                );
            }
        }
    }

    /// Set the overall state (the gate). The `since` stamp moves only
    /// on a change.
    pub fn set_overall(&self, safe: bool) {
        let mut inner = self.lock();
        if self.overall.swap(safe, Ordering::SeqCst) != safe {
            inner.since = Timestamp::now();
        }
    }

    /// An unsafe monitor to name on a refusal — the first in id order
    /// when several are — or `None` when no polled monitor is unsafe.
    #[must_use]
    pub fn unsafe_monitor(&self) -> Option<String> {
        self.lock()
            .monitors
            .iter()
            .find(|(_, reading)| !reading.safe)
            .map(|(id, _)| id.clone())
    }

    /// A point-in-time copy for `get_safety_status`.
    #[must_use]
    pub fn snapshot(&self) -> SafetySnapshot {
        let inner = self.lock();
        SafetySnapshot {
            overall: self.is_safe(),
            since: inner.since,
            monitors: inner
                .monitors
                .iter()
                .map(|(id, reading)| MonitorSnapshot {
                    id: id.clone(),
                    safe: reading.safe,
                    since: reading.since,
                })
                .collect(),
        }
    }
}

/// One pollable safety source. A seam over the Alpaca device so the
/// polling loop is unit-testable with scripted probes.
pub trait SafetyProbe: Send + Sync {
    fn id(&self) -> &str;
    fn is_safe(&self) -> impl Future<Output = Result<bool, String>> + Send;
}

/// Production probe over a connected (or not) ASCOM Alpaca `SafetyMonitor`.
///
/// The device handle is looked up through the registry on every poll —
/// never cloned out at construction — so a session the reconnect
/// supervisor re-establishes (rp.md § Device Session Recovery) is
/// picked up by the very next poll.
pub struct AlpacaSafetyProbe {
    id: String,
    equipment: Arc<EquipmentRegistry>,
}

impl SafetyProbe for AlpacaSafetyProbe {
    fn id(&self) -> &str {
        &self.id
    }

    async fn is_safe(&self) -> Result<bool, String> {
        let device = self
            .equipment
            .find_safety_monitor(&self.id)
            .and_then(crate::equipment::SafetyMonitorEntry::device);
        let Some(device) = device else {
            return Err("safety monitor is not connected".to_string());
        };
        device.is_safe().await.map_err(|e| e.to_string())
    }
}

/// The `meridian-flip` safety source (rp.md § Meridian Flip Watch):
/// unsafe while a meridian flip is overdue or has failed. A reading of
/// the watch's state, not a device read, so it never fails.
pub struct MeridianFlipProbe {
    flip: Arc<crate::meridian_flip::MeridianFlip>,
}

impl SafetyProbe for MeridianFlipProbe {
    fn id(&self) -> &str {
        crate::config::MERIDIAN_FLIP_SAFETY_ID
    }

    fn is_safe(&self) -> impl Future<Output = Result<bool, String>> + Send {
        std::future::ready(Ok(!self.flip.is_unsafe()))
    }
}

/// Every safety source rp polls: a configured monitor, or the Meridian
/// Flip Watch's.
pub enum RigProbe {
    Monitor(AlpacaSafetyProbe),
    MeridianFlip(MeridianFlipProbe),
}

impl SafetyProbe for RigProbe {
    fn id(&self) -> &str {
        match self {
            Self::Monitor(probe) => probe.id(),
            Self::MeridianFlip(probe) => probe.id(),
        }
    }

    async fn is_safe(&self) -> Result<bool, String> {
        match self {
            Self::Monitor(probe) => probe.is_safe().await,
            Self::MeridianFlip(probe) => probe.is_safe().await,
        }
    }
}

/// The polling loop plus everything it drives on a transition.
pub struct SafetyEnforcer<P: SafetyProbe> {
    probes: Vec<P>,
    poll_interval: Duration,
    event_bus: Arc<EventBus>,
    /// The in-flight tool-call registry shared with `McpHandler`; the
    /// unsafe transition cancels its gated entries and in-flight captures.
    in_flight: Arc<InFlight>,
    /// The train leases shared with `McpHandler`; the unsafe transition
    /// ends every one, so none holds the gate in front of a recovery
    /// slew (rp.md § Train Lease).
    leases: Arc<TrainLeases>,
    equipment: Arc<EquipmentRegistry>,
    /// Guider-service client shared with `McpHandler`; the unsafe
    /// transition stops guiding through it. `None` when no
    /// `equipment.mount.guiding` is configured — the step is skipped.
    guider: Option<Arc<dyn rp_guider::GuiderClient>>,
    /// The safety state shared with `McpHandler`: the gate the MCP
    /// dispatch reads to refuse gated tools while conditions are
    /// unsafe, and what `get_safety_status` reports.
    status: Arc<SafetyStatus>,
}

/// Where the enforcer's safety sources come from: the registry's safety
/// monitors, and the Meridian Flip Watch's state while the watch runs.
pub struct SafetySources {
    pub equipment: Arc<EquipmentRegistry>,
    pub meridian_flip: Option<Arc<crate::meridian_flip::MeridianFlip>>,
}

impl SafetyEnforcer<RigProbe> {
    /// Build the enforcer over the registry's safety monitors and, when
    /// it runs, the Meridian Flip Watch's safety source. Returns `None`
    /// when there is neither — the loop never starts and every tool runs
    /// ungated.
    pub fn from_registry(
        sources: SafetySources,
        event_bus: Arc<EventBus>,
        in_flight: Arc<InFlight>,
        leases: Arc<TrainLeases>,
        status: Arc<SafetyStatus>,
        guider: Option<Arc<dyn rp_guider::GuiderClient>>,
        poll_interval: Duration,
    ) -> Option<Self> {
        let SafetySources {
            equipment,
            meridian_flip,
        } = sources;
        if equipment.safety_monitors.is_empty() && meridian_flip.is_none() {
            debug!(
                "no safety monitors configured and no meridian flip watch; safety polling disabled"
            );
            return None;
        }
        let probes = equipment
            .safety_monitors
            .iter()
            .map(|entry| {
                RigProbe::Monitor(AlpacaSafetyProbe {
                    id: entry.id.clone(),
                    equipment: equipment.clone(),
                })
            })
            .chain(meridian_flip.map(|flip| RigProbe::MeridianFlip(MeridianFlipProbe { flip })))
            .collect();
        Some(Self {
            probes,
            poll_interval,
            event_bus,
            in_flight,
            leases,
            equipment,
            guider,
            status,
        })
    }
}

impl<P: SafetyProbe> SafetyEnforcer<P> {
    /// Poll until cancelled (rp shutdown).
    pub async fn run(self, cancel: CancellationToken) {
        // Assumed-safe baselines: transitions are relative to these, so
        // a monitor that starts out safe is quiet and one that starts
        // out unsafe announces itself on the first poll. Poll before
        // sleeping: a monitor that is unsafe (or unreadable) at startup
        // must gate immediately, not after the first interval elapses.
        // (The production path in `BoundServer::start` runs this first
        // poll inline instead — before it serves the first request — and
        // continues via `run_from`.)
        let mut per_monitor: HashMap<String, bool> = HashMap::new();
        let overall = self.poll_once(&mut per_monitor, true).await;
        self.run_from(cancel, per_monitor, overall).await;
    }

    /// Continue polling from a known state — the per-monitor baselines
    /// and the overall reading an inline first poll produced. Sleeps
    /// before each pass (the first pass already happened).
    pub async fn run_from(
        self,
        cancel: CancellationToken,
        mut per_monitor: HashMap<String, bool>,
        mut overall: bool,
    ) {
        info!(
            monitors = self.probes.len(),
            interval = ?self.poll_interval,
            "safety monitoring started"
        );
        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    debug!("safety monitoring stopped");
                    return;
                }
                () = tokio::time::sleep(self.poll_interval) => {}
            }
            overall = self.poll_once(&mut per_monitor, overall).await;
        }
    }

    /// One polling pass: read every probe, emit per-monitor
    /// `safety_changed` events, and act when the overall state flips.
    /// Returns the new overall state.
    pub(crate) async fn poll_once(
        &self,
        per_monitor: &mut HashMap<String, bool>,
        prev_overall: bool,
    ) -> bool {
        let mut overall = true;
        for probe in &self.probes {
            let reading = match probe.is_safe().await {
                Ok(reading) => reading,
                Err(e) => {
                    warn!(monitor = probe.id(), error = %e,
                          "safety monitor read failed; treating as unsafe");
                    false
                }
            };
            overall &= reading;
            self.status.record_monitor(probe.id(), reading);
            if !reading {
                // Close the gate at the first unsafe reading, not after
                // the whole pass: a later probe that is slow to answer
                // (a hung device read runs to the Alpaca client's
                // timeout) must not keep gated tools dispatching while
                // an unsafe reading is already in hand. Idempotent when
                // already closed; the rest of the transition — cancel,
                // stop, park — runs after the pass, and only `on_safe`
                // ever opens the gate, after a pass every monitor read
                // safe.
                self.status.set_overall(false);
            }
            let prev = per_monitor
                .insert(probe.id().to_owned(), reading)
                .unwrap_or(true);
            if prev != reading {
                let new_state = if reading { "safe" } else { "unsafe" };
                debug!(monitor = probe.id(), new_state, "safety monitor transition");
                self.event_bus.emit(
                    "safety_changed",
                    serde_json::json!({
                        "monitor": probe.id(),
                        "new_state": new_state,
                    }),
                );
            }
        }
        if overall != prev_overall {
            if overall {
                self.on_safe();
            } else {
                self.on_unsafe().await;
            }
        }
        overall
    }

    /// Overall safe → unsafe: the gate is already closed (the poll pass
    /// closes it at the first unsafe reading; the store here is the
    /// idempotent backstop) so nothing gated gets in — the dispatch
    /// registers before it checks the gate, so a call racing the close
    /// is either refused there or swept below. Cancel the in-flight
    /// gated tool calls, the captures of frames that need the sky among
    /// them, and wait for them to acknowledge (a cancelled slew's abort
    /// must not land on the park below), then stop the hardware — abort
    /// any exposure left without a body, stop guiding, park the mount,
    /// close every cover, in that order (the mount must not move under a
    /// sky frame or an active guide loop, and the park is what a closing
    /// roof needs first). A dark, a bias or a panel flat in flight is
    /// neither cancelled nor aborted: the park cannot spoil it, and the
    /// cover close leaves the panel's light alone.
    async fn on_unsafe(&self) {
        warn!("conditions unsafe; cancelling in-flight work that needs the sky");
        self.status.set_overall(false);
        // End every train lease first, so none admits another call while
        // the sweep below runs, and each gives its gate permit back once
        // no capture under it that was not cancelled is in flight.
        self.leases.end_all(&LeaseEnd::Safety);
        let cancelled = self.in_flight.cancel_for_safety().await;
        if cancelled > 0 {
            info!(
                cancelled,
                "in-flight tool calls cancelled on unsafe transition"
            );
        }
        abort_exposures(&self.equipment).await;
        stop_guiding(self.guider.as_ref(), &self.event_bus).await;
        park_mount(&self.equipment).await;
        close_covers(&self.equipment).await;
    }

    /// Overall unsafe → safe: open the gate. Nothing else — rp keeps no
    /// record of who was driving and re-invokes nobody; the per-monitor
    /// `safety_changed` event is the signal an orchestrator resumes on
    /// (rp.md § Safety).
    fn on_safe(&self) {
        info!("conditions safe again; gated tools answer again");
        self.status.set_overall(true);
    }
}

/// Best-effort `AbortExposure` on every connected camera that is not
/// exposing a frame that needs no sky. The registry already cancelled
/// every capture of a frame that needs the sky (each aborted its own
/// exposure and answered `cancelled: safety`); this catches a camera
/// left exposing with no body to answer for it, since the park that
/// follows would ruin the frame either way and a camera left exposing
/// would keep going into the (unsafe) night.
///
/// A dark, a bias or a panel flat holds its camera's indoor slot for
/// its whole capture, and that camera is skipped. The abort holds the
/// slot itself while it is sent, so such a capture starting meanwhile
/// waits for the abort instead of starting into it.
async fn abort_exposures(equipment: &EquipmentRegistry) {
    for camera in &equipment.cameras {
        let Some(device) = camera.device() else {
            continue;
        };
        let Some(_indoor_slot) = camera.try_indoor_slot() else {
            debug!(camera = %camera.id, "exposing a frame that needs no sky; not aborted");
            continue;
        };
        match device.abort_exposure().await {
            Ok(()) => debug!(camera = %camera.id, "aborted in-progress exposure"),
            Err(e) => {
                // Usually just "no exposure in progress" — worth a debug
                // line, not an operator-facing warning.
                debug!(camera = %camera.id, error = %e, "abort_exposure failed");
            }
        }
    }
}

/// Upper bound on how long the unsafe transition waits for stop-guiding
/// to confirm before moving on to parking regardless. The guider's own
/// `stop_timeout` defaults to 10 s (guider.md § `POST
/// /api/v1/guiding/stop`), so this leaves margin for a normal confirmed
/// stop to land without letting a wedged guider (or a configured
/// `timeout` far longer than that) delay parking — the safety-critical
/// step — for the client's full HTTP timeout.
const SAFETY_STOP_GUIDING_TIMEOUT: Duration = Duration::from_secs(15);

/// Best-effort stop-guiding through the shared guider client — the
/// guide loop must not keep dragging the mount while conditions are
/// unsafe. Emits `guide_stopped` with `reason: "safety"` on a
/// confirmed stop; a failure (the guider down or refusing) or a stop
/// that doesn't confirm within [`SAFETY_STOP_GUIDING_TIMEOUT`] is logged
/// and swallowed so the park below still runs promptly.
async fn stop_guiding(guider: Option<&Arc<dyn rp_guider::GuiderClient>>, event_bus: &EventBus) {
    let Some(client) = guider else {
        return;
    };
    match tokio::time::timeout(SAFETY_STOP_GUIDING_TIMEOUT, client.stop_guiding()).await {
        Ok(Ok(_)) => {
            debug!("guiding stopped on unsafe transition");
            event_bus.emit(
                "guide_stopped",
                serde_json::json!({ "reason": "safety", "stop_reason": null }),
            );
        }
        Ok(Err(e)) => {
            debug!(error = %e, "stop_guiding failed during unsafe transition");
        }
        Err(_) => {
            debug!(
                timeout = ?SAFETY_STOP_GUIDING_TIMEOUT,
                "stop_guiding did not confirm in time during unsafe transition; proceeding to park"
            );
        }
    }
}

/// Best-effort park on the configured mount — fire-and-forget like
/// [`abort_exposures`]: the Alpaca `Park` is issued and logged, but
/// the enforcer does not block on `AtPark` (Sentinel's watchdog owns
/// escalation if the mount never gets there).
///
/// Every outcome reaches the log at the service's default level, since
/// this log is where an operator rules out a roof closed over an
/// unparked mount: the commanded park at `info!`, and each way the park
/// does not reach the mount at `warn!`.
///
/// A mount held out through `disconnect_device` hands out no handle, so
/// it is skipped: a workflow parks the mount before it holds it out
/// (rp.md § Power Switching). A mount with no device session is skipped
/// too.
async fn park_mount(equipment: &EquipmentRegistry) {
    let Some(mount) = &equipment.mount else {
        return;
    };
    let Some(device) = mount.device() else {
        if mount.session.is_held_out() {
            warn!(
                "the mount is held out of rp (disconnect_device), so the unsafe transition does \
                 not park it"
            );
        } else {
            warn!("the mount is not connected, so the unsafe transition does not park it");
        }
        return;
    };
    match device.park().await {
        Ok(()) => info!("mount park commanded on unsafe transition"),
        Err(e) => warn!(error = %e, "mount park failed during unsafe transition"),
    }
}

/// Best-effort close of every cover — fire-and-forget like
/// [`park_mount`]: the Alpaca `CloseCover` is issued and logged, but the
/// enforcer does not block on `CoverState` reading `Closed`. A closed
/// cover protects the optics whatever the roof does.
///
/// Every outcome reaches the log at the service's default level, since
/// this log is where an operator checks whether the optics were covered
/// when the roof closed: a commanded close, or a cover that already
/// reads `Closed`, at `info!`, and each way the close does not reach a
/// cover at `warn!`. A cover that already reads `Closed` gets no
/// `CloseCover`, so a flip-flat lit for a panel flat behind it is not
/// sent a move. A calibrator with no cover (`CoverState` `NotPresent`)
/// has nothing to close, and logs at `debug!`; one whose state cannot be
/// read gets the close anyway.
///
/// A calibrator held out through `disconnect_device` hands out no
/// handle, so it is skipped (rp.md § Power Switching), and so is one
/// with no device session. The calibrator's light is left alone, so a
/// panel flat in flight runs to its end.
async fn close_covers(equipment: &EquipmentRegistry) {
    for calibrator in &equipment.cover_calibrators {
        let id = &calibrator.id;
        let Some(device) = calibrator.device() else {
            if calibrator.session.is_held_out() {
                warn!(
                    calibrator = %id,
                    "the cover calibrator is held out of rp (disconnect_device), so the unsafe \
                     transition does not close its cover"
                );
            } else {
                warn!(
                    calibrator = %id,
                    "the cover calibrator is not connected, so the unsafe transition does not \
                     close its cover"
                );
            }
            continue;
        };
        match device.cover_state().await {
            Ok(CoverStatus::NotPresent) => {
                debug!(calibrator = %id, "the calibrator has no cover to close");
                continue;
            }
            Ok(CoverStatus::Closed) => {
                info!(calibrator = %id, "cover already closed on unsafe transition");
                continue;
            }
            Ok(_) => {}
            Err(e) => {
                debug!(calibrator = %id, error = %e, "cover state unreadable; closing the cover anyway");
            }
        }
        match device.close_cover().await {
            Ok(()) => info!(calibrator = %id, "cover close commanded on unsafe transition"),
            Err(e) => {
                warn!(calibrator = %id, error = %e, "cover close failed during unsafe transition");
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[allow(clippy::unreachable)]
mod tests {
    use std::sync::Mutex;

    use rmcp::model::RequestId;

    use super::*;
    use crate::equipment::CoverCalibratorEntry;
    use crate::mcp::gate::ToolClass;

    /// Probe whose readings are scripted: pops the front of the queue,
    /// repeating the last entry once drained.
    struct ScriptedProbe {
        id: String,
        readings: Mutex<Vec<Result<bool, String>>>,
    }

    impl ScriptedProbe {
        fn new(id: &str, readings: Vec<Result<bool, String>>) -> Self {
            Self {
                id: id.to_string(),
                readings: Mutex::new(readings),
            }
        }
    }

    impl SafetyProbe for ScriptedProbe {
        fn id(&self) -> &str {
            &self.id
        }

        async fn is_safe(&self) -> Result<bool, String> {
            let mut readings = self.readings.lock().unwrap();
            if readings.len() > 1 {
                readings.remove(0)
            } else {
                readings[0].clone()
            }
        }
    }

    fn empty_registry() -> Arc<EquipmentRegistry> {
        Arc::new(EquipmentRegistry {
            cameras: vec![],
            filter_wheels: vec![],
            cover_calibrators: vec![],
            focusers: vec![],
            safety_monitors: vec![],
            mount: None,
            ..Default::default()
        })
    }

    fn enforcer_with(probes: Vec<ScriptedProbe>) -> SafetyEnforcer<ScriptedProbe> {
        enforcer_over(probes)
    }

    fn enforcer_over<P: SafetyProbe>(probes: Vec<P>) -> SafetyEnforcer<P> {
        let event_bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        SafetyEnforcer {
            probes,
            poll_interval: Duration::from_millis(1),
            event_bus,
            in_flight: Arc::new(InFlight::default()),
            leases: Arc::new(TrainLeases::default()),
            equipment: empty_registry(),
            guider: None,
            status: Arc::new(SafetyStatus::default()),
        }
    }

    /// [`enforcer_with`] plus a mock guider client on the enforcer.
    fn enforcer_with_guider(
        probes: Vec<ScriptedProbe>,
        configure: impl FnOnce(&mut rp_guider::MockGuiderClient),
    ) -> SafetyEnforcer<ScriptedProbe> {
        let mut mock = rp_guider::MockGuiderClient::new();
        configure(&mut mock);
        let mut enforcer = enforcer_with(probes);
        enforcer.guider = Some(Arc::new(mock));
        enforcer
    }

    #[tokio::test]
    async fn quiet_when_monitors_start_out_safe() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(true)])]);
        let mut events = enforcer.event_bus.subscribe();
        let mut state = HashMap::new();

        let overall = enforcer.poll_once(&mut state, true).await;
        assert!(overall);
        assert!(enforcer.status.is_safe());
        assert!(
            events.try_recv().is_err(),
            "a safe first reading matches the assumed baseline; no event expected"
        );
        // The status still records the reading, for `get_safety_status`.
        let snapshot = enforcer.status.snapshot();
        assert!(snapshot.overall);
        assert_eq!(snapshot.monitors.len(), 1);
        assert_eq!(snapshot.monitors[0].id, "sm");
        assert!(snapshot.monitors[0].safe);
        assert_eq!(enforcer.status.unsafe_monitor(), None);
    }

    #[tokio::test]
    async fn unsafe_transition_gates_and_cancels_gated_tool_calls() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        let mut events = enforcer.event_bus.subscribe();

        // Four in-flight calls: the gated slew and a capture of a frame
        // that needs the sky (gated for its call) must be cancelled
        // with the safety reason, the ungated park and a dark (an
        // ungated capture) left alone.
        let parent = CancellationToken::new();
        let (slew_guard, slew) =
            enforcer
                .in_flight
                .register(&RequestId::Number(1), "slew", ToolClass::Gated, &parent);
        let (_park_guard, park) =
            enforcer
                .in_flight
                .register(&RequestId::Number(2), "park", ToolClass::Ungated, &parent);
        let (capture_guard, capture) = enforcer.in_flight.register(
            &RequestId::Number(3),
            "capture",
            ToolClass::Gated,
            &parent,
        );
        let (_dark_guard, dark) = enforcer.in_flight.register(
            &RequestId::Number(4),
            "capture",
            ToolClass::Ungated,
            &parent,
        );
        // The cancelled bodies acknowledge by returning (dropping
        // their guards).
        let slew_body = tokio::spawn(async move {
            slew.cancelled().await;
            let error = slew.error();
            drop(slew_guard);
            error
        });
        let capture_body = tokio::spawn(async move {
            capture.cancelled().await;
            let error = capture.error();
            drop(capture_guard);
            error
        });

        let mut state = HashMap::new();
        let overall = enforcer.poll_once(&mut state, true).await;

        assert!(!overall);
        assert!(!enforcer.status.is_safe(), "gate must close");
        assert_eq!(
            enforcer.status.unsafe_monitor().as_deref(),
            Some("sm"),
            "the refusal names the unsafe monitor"
        );
        assert_eq!(slew_body.await.unwrap(), "cancelled: safety");
        assert_eq!(capture_body.await.unwrap(), "cancelled: safety");
        assert!(!park.is_cancelled(), "the ungated park must keep running");
        assert!(!dark.is_cancelled(), "the dark must keep exposing");
        assert_eq!(
            enforcer.in_flight.len(),
            2,
            "only the park and the dark are still in flight"
        );

        // The safety transition is the only event.
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.event, "safety_changed");
        assert_eq!(changed.payload["monitor"], "sm");
        assert_eq!(changed.payload["new_state"], "unsafe");
    }

    /// A probe with a fixed reading that, when given a `release`,
    /// does not answer until it is notified — a device read that hangs
    /// to its timeout.
    struct HoldableProbe {
        id: String,
        reading: bool,
        release: Option<Arc<tokio::sync::Notify>>,
    }

    impl SafetyProbe for HoldableProbe {
        fn id(&self) -> &str {
            &self.id
        }

        async fn is_safe(&self) -> Result<bool, String> {
            if let Some(release) = &self.release {
                release.notified().await;
            }
            Ok(self.reading)
        }
    }

    /// The gate closes at the first unsafe reading of a pass, not after
    /// the pass: while the second probe is still hanging, gated tools
    /// are already refused.
    #[tokio::test]
    async fn the_gate_closes_at_the_first_unsafe_reading_before_a_slow_probe_answers() {
        let release = Arc::new(tokio::sync::Notify::new());
        let enforcer = enforcer_over(vec![
            HoldableProbe {
                id: "fast-unsafe".to_string(),
                reading: false,
                release: None,
            },
            HoldableProbe {
                id: "slow-safe".to_string(),
                reading: true,
                release: Some(release.clone()),
            },
        ]);
        let status = enforcer.status.clone();
        let pass = tokio::spawn(async move {
            let mut state = HashMap::new();
            enforcer.poll_once(&mut state, true).await
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while status.is_safe() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !status.is_safe(),
            "the gate must close before the slow probe answers"
        );
        assert_eq!(status.unsafe_monitor().as_deref(), Some("fast-unsafe"));
        assert!(
            !pass.is_finished(),
            "the pass must still be waiting on the slow probe"
        );

        release.notify_one();
        let overall = tokio::time::timeout(Duration::from_secs(5), pass)
            .await
            .expect("the pass must finish once the slow probe answers")
            .unwrap();
        assert!(!overall);
        assert!(!status.is_safe(), "the transition keeps the gate closed");
    }

    #[tokio::test]
    async fn read_errors_count_as_unsafe() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new(
            "sm",
            vec![Err("boom".to_string())],
        )]);
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        let overall = enforcer.poll_once(&mut state, true).await;

        assert!(!overall, "a failed read must be treated as unsafe");
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.payload["new_state"], "unsafe");
    }

    #[tokio::test]
    async fn safe_transition_lifts_the_gate_and_emits_only_safety_changed() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false), Ok(true)])]);
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        let overall = enforcer.poll_once(&mut state, true).await;
        assert!(!overall);
        assert!(!enforcer.status.is_safe(), "gate must close");

        let overall = enforcer.poll_once(&mut state, overall).await;
        assert!(overall);
        assert!(enforcer.status.is_safe(), "gate must lift");
        assert_eq!(enforcer.status.unsafe_monitor(), None);

        // Two transitions, two events — rp re-invokes nobody, so
        // nothing else is emitted or done on the safe side.
        assert_eq!(events.recv().await.unwrap().payload["new_state"], "unsafe");
        assert_eq!(events.recv().await.unwrap().payload["new_state"], "safe");
        assert!(
            events.try_recv().is_err(),
            "no further event on the safe transition"
        );
    }

    #[tokio::test]
    async fn any_unsafe_monitor_makes_the_overall_state_unsafe() {
        let enforcer = enforcer_with(vec![
            ScriptedProbe::new("one", vec![Ok(true)]),
            ScriptedProbe::new("two", vec![Ok(false)]),
        ]);
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        let overall = enforcer.poll_once(&mut state, true).await;

        assert!(!overall);
        // Only the flipping monitor emits.
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.payload["monitor"], "two");
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn unsafe_transition_stops_guiding_and_emits_the_safety_stop_event() {
        let enforcer =
            enforcer_with_guider(vec![ScriptedProbe::new("sm", vec![Ok(false)])], |mock| {
                mock.expect_stop_guiding()
                    .times(1)
                    .returning(|| Ok(rp_guider::GuiderState::Idle));
            });
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        let changed = events.recv().await.unwrap();
        assert_eq!(changed.event, "safety_changed");
        let stopped = events.recv().await.unwrap();
        assert_eq!(stopped.event, "guide_stopped");
        assert_eq!(stopped.payload["reason"], "safety");
        assert!(stopped.payload["stop_reason"].is_null());
    }

    /// A guider that cannot be stopped (the service is down) must not
    /// derail the rest of the unsafe handling — and must not pretend
    /// guiding stopped by emitting the event.
    #[tokio::test]
    async fn stop_guiding_failure_is_swallowed_without_an_event() {
        let enforcer =
            enforcer_with_guider(vec![ScriptedProbe::new("sm", vec![Ok(false)])], |mock| {
                mock.expect_stop_guiding().times(1).returning(|| {
                    Err(rp_guider::GuiderError::ServiceUnreachable(
                        "connection refused".to_string(),
                    ))
                });
            });
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(
            !enforcer.status.is_safe(),
            "gate must close regardless of the guider outcome"
        );
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.event, "safety_changed");
        assert!(
            events.try_recv().is_err(),
            "no guide_stopped event when the stop was not confirmed"
        );
    }

    /// No configured guider ⇒ the stop step is skipped silently (no
    /// event, no error) and the transition still gates.
    #[tokio::test]
    async fn unsafe_without_a_guider_skips_the_stop_step() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(!enforcer.status.is_safe());
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.event, "safety_changed");
        assert!(events.try_recv().is_err());
    }

    /// A `GuiderClient` whose `stop_guiding` never resolves — stands in
    /// for a wedged guider service to prove `stop_guiding`'s timeout
    /// wrapper actually engages instead of blocking the unsafe
    /// transition indefinitely.
    struct HangingGuiderClient;

    #[async_trait::async_trait]
    impl rp_guider::GuiderClient for HangingGuiderClient {
        async fn start_guiding(
            &self,
            _request: rp_guider::StartGuidingRequest,
        ) -> Result<rp_guider::SettledOutcome, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn stop_guiding(&self) -> Result<rp_guider::GuiderState, rp_guider::GuiderError> {
            std::future::pending().await
        }

        async fn pause_guiding(
            &self,
            _full: bool,
        ) -> Result<rp_guider::GuiderState, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn resume_guiding(&self) -> Result<rp_guider::GuiderState, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn dither(
            &self,
            _request: rp_guider::DitherRequest,
        ) -> Result<rp_guider::SettledOutcome, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn abort_dither(&self) -> Result<bool, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn guiding_stats(&self) -> Result<rp_guider::GuidingStats, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn guiding_metrics(
            &self,
        ) -> Result<rp_guider::GuidingMetrics, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn devices(&self) -> Result<rp_guider::GuiderDevices, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn clear_calibration(
            &self,
        ) -> Result<rp_guider::GuiderState, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }

        async fn reselect_star(&self) -> Result<rp_guider::GuiderState, rp_guider::GuiderError> {
            unreachable!("not exercised by this test")
        }
    }

    /// A guider service that never confirms the stop must not delay
    /// parking indefinitely — `SAFETY_STOP_GUIDING_TIMEOUT` bounds the
    /// wait, and no `guide_stopped` event fires since the stop was
    /// never confirmed. Paused time makes the 15 s bound resolve
    /// instantly instead of slowing down the test suite.
    #[tokio::test(start_paused = true)]
    async fn stop_guiding_gives_up_after_the_safety_timeout_when_the_service_is_wedged() {
        let mut enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        enforcer.guider = Some(Arc::new(HangingGuiderClient));
        let mut events = enforcer.event_bus.subscribe();

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(!enforcer.status.is_safe());
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.event, "safety_changed");
        assert!(
            events.try_recv().is_err(),
            "no guide_stopped event when the stop never confirmed"
        );
    }

    #[tokio::test]
    async fn unsafe_with_nothing_in_flight_still_gates() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        let mut state = HashMap::new();

        enforcer.poll_once(&mut state, true).await;

        assert!(!enforcer.status.is_safe());
        assert_eq!(enforcer.in_flight.len(), 0);
    }

    #[tokio::test]
    async fn unsafe_transition_ends_every_train_lease() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        let trains = crate::equipment::trains::TrainModel::default();
        let plan = crate::train_lease::LeasePlan {
            train_ids: vec!["main".into()],
            devices: vec![crate::train_lease::LeasedDevice {
                kind: crate::equipment::trains::TrainDeviceKind::Camera,
                id: "main-cam".into(),
            }],
            cameras: vec!["main-cam".into()],
            mount: false,
        };
        let terms = crate::train_lease::Terms {
            holder: "night".into(),
            idle: crate::train_lease::DEFAULT_IDLE,
        };
        let acquiring = enforcer.leases.reserve("a", plan, terms, &trains).unwrap();
        acquiring.lease().grant().unwrap();
        drop(acquiring);

        enforcer.poll_once(&mut HashMap::new(), true).await;

        let err = enforcer
            .leases
            .admit(
                Some("a"),
                crate::train_lease::Reach::Device {
                    kind: crate::train_lease::CAMERA,
                    id: "main-cam",
                },
                &trains,
            )
            .err()
            .unwrap();
        assert_eq!(err, "lease 'a' is not held: ended at the unsafe transition");
    }

    #[tokio::test]
    async fn run_stops_on_cancellation() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(true)])]);
        let cancel = CancellationToken::new();
        let task = tokio::spawn(enforcer.run(cancel.clone()));

        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("run() did not stop on cancellation")
            .unwrap();
    }

    /// The first poll happens immediately, not after the first interval:
    /// a monitor that is unsafe at startup must gate `/mcp` right away.
    /// The interval here is far longer than the wait, so a pass proves
    /// the gate closed on the immediate poll.
    #[tokio::test]
    async fn run_polls_immediately_at_startup() {
        let mut enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        enforcer.poll_interval = Duration::from_hours(1);
        let status = enforcer.status.clone();
        let cancel = CancellationToken::new();
        let task = tokio::spawn(enforcer.run(cancel.clone()));

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while status.is_safe() && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !status.is_safe(),
            "the gate never closed — the loop slept a full interval before its first poll"
        );
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("run() did not stop on cancellation")
            .unwrap();
    }

    /// An unsafe transition with nothing in flight must not wait for
    /// acknowledgements it will never get: the poll returns well inside
    /// `CANCEL_ACK_TIMEOUT`.
    #[tokio::test(start_paused = true)]
    async fn unsafe_transition_with_nothing_in_flight_does_not_wait() {
        let enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        let started = tokio::time::Instant::now();

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(enforcer.in_flight.is_empty());
        assert!(
            started.elapsed() < crate::mcp::inflight::CANCEL_ACK_TIMEOUT,
            "the transition waited on an empty registry"
        );
    }

    #[tokio::test]
    async fn from_registry_is_none_without_monitors() {
        let event_bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        let enforcer = SafetyEnforcer::from_registry(
            SafetySources {
                equipment: empty_registry(),
                meridian_flip: None,
            },
            event_bus,
            Arc::new(InFlight::default()),
            Arc::new(TrainLeases::default()),
            Arc::new(SafetyStatus::default()),
            None,
            Duration::from_secs(10),
        );
        assert!(enforcer.is_none());
    }

    fn meridian_flip_with_ack_timeout(
        ack_timeout: Duration,
    ) -> Arc<crate::meridian_flip::MeridianFlip> {
        Arc::new(crate::meridian_flip::MeridianFlip::new(
            &crate::config::MeridianFlipConfig {
                enabled: true,
                poll_interval: Duration::from_secs(1),
                ack_timeout,
            },
        ))
    }

    /// The Meridian Flip Watch alone runs the loop: a rig with a mount and
    /// no safety monitor still has a source that can park it.
    #[tokio::test]
    async fn from_registry_runs_the_meridian_flip_source_without_monitors() {
        let enforcer = SafetyEnforcer::from_registry(
            SafetySources {
                equipment: empty_registry(),
                meridian_flip: Some(meridian_flip_with_ack_timeout(Duration::from_secs(600))),
            },
            Arc::new(EventBus::from_config(&[], None).unwrap()),
            Arc::new(InFlight::default()),
            Arc::new(TrainLeases::default()),
            Arc::new(SafetyStatus::default()),
            None,
            Duration::from_secs(10),
        )
        .expect("the meridian flip source runs the loop");
        let ids: Vec<&str> = enforcer.probes.iter().map(SafetyProbe::id).collect();
        assert_eq!(ids, ["meridian-flip"]);
    }

    /// A failed flip reads unsafe under `meridian-flip`, and the unsafe
    /// transition names it.
    #[tokio::test]
    async fn a_failed_meridian_flip_reads_unsafe_and_closes_the_gate() {
        let flip = meridian_flip_with_ack_timeout(Duration::from_secs(600));
        let event_bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        let enforcer = SafetyEnforcer::from_registry(
            SafetySources {
                equipment: empty_registry(),
                meridian_flip: Some(flip.clone()),
            },
            event_bus.clone(),
            Arc::new(InFlight::default()),
            Arc::new(TrainLeases::default()),
            Arc::new(SafetyStatus::default()),
            None,
            Duration::from_secs(10),
        )
        .expect("the meridian flip source runs the loop");
        let mut events = event_bus.subscribe();
        let mut state = HashMap::new();
        assert!(enforcer.poll_once(&mut state, true).await);

        flip.finish("op-1", false);
        assert!(!enforcer.poll_once(&mut state, true).await);
        assert!(!enforcer.status.is_safe());
        assert_eq!(
            enforcer.status.unsafe_monitor().as_deref(),
            Some("meridian-flip")
        );
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.event, "safety_changed");
        assert_eq!(changed.payload["monitor"], "meridian-flip");
        assert_eq!(changed.payload["new_state"], "unsafe");
    }

    /// A registry whose mount is a stubbed Alpaca telescope that connects,
    /// the flag its `PUT park` sets, and the stub, which serves while held.
    async fn registry_with_a_parkable_mount() -> (
        Arc<EquipmentRegistry>,
        Arc<AtomicBool>,
        crate::equipment::test_support::AlpacaStub,
    ) {
        use axum::routing::{get, put};
        use axum::{Json, Router};

        let park_called = Arc::new(AtomicBool::new(false));
        let park_flag = park_called.clone();
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {
                                "DeviceName": "Telescope 0",
                                "DeviceType": "Telescope",
                                "DeviceNumber": 0,
                                "UniqueID": "test-scope-uid"
                            }
                        ],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/telescope/0/connected",
                put(|| async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) }),
            )
            .route(
                "/api/v1/telescope/0/park",
                put(move || {
                    let park_flag = park_flag.clone();
                    async move {
                        park_flag.store(true, Ordering::SeqCst);
                        Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""}))
                    }
                }),
            );
        let stub = crate::equipment::test_support::spawn_stub(app).await;

        let equipment_cfg = crate::config::EquipmentConfig {
            mount: Some(crate::config::MountConfig {
                alpaca_url: stub.url(),
                device_number: 0,
                unique_id: None,
                settle_after_slew: None,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            }),
            ..Default::default()
        };
        let equipment = Arc::new(EquipmentRegistry::new(&equipment_cfg, None).await);
        assert!(
            equipment
                .mount
                .as_ref()
                .is_some_and(crate::equipment::MountEntry::is_connected),
            "test setup: the stubbed mount must connect"
        );
        (equipment, park_called, stub)
    }

    /// The unsafe transition parks a connected mount: a registry with
    /// a real (stubbed-Alpaca) mount must receive `PUT park`.
    #[tokio::test]
    async fn unsafe_transition_parks_the_connected_mount() {
        let (equipment, park_called, _stub) = registry_with_a_parkable_mount().await;

        let mut enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        enforcer.equipment = equipment;

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(
            park_called.load(Ordering::SeqCst),
            "the unsafe transition must command Park on the connected mount"
        );
    }

    /// A mount held out through `disconnect_device` hands out no handle,
    /// so the unsafe transition does not park it (rp.md § Power
    /// Switching); the transition still gates.
    #[tokio::test]
    async fn unsafe_transition_skips_a_held_out_mount() {
        let (equipment, park_called, _stub) = registry_with_a_parkable_mount().await;
        equipment
            .mount
            .as_ref()
            .expect("test setup: the mount is configured")
            .session
            .hold_out();

        let mut enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        enforcer.equipment = equipment;

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(!enforcer.status.is_safe());
        assert!(
            !park_called.load(Ordering::SeqCst),
            "the unsafe transition must not park a held-out mount"
        );
    }

    /// A configured-but-unreachable mount is skipped without error —
    /// the transition still gates.
    #[tokio::test]
    async fn park_skips_a_disconnected_mount() {
        let equipment_cfg = crate::config::EquipmentConfig {
            mount: Some(crate::config::MountConfig {
                // Client construction fails instantly on a bad URL, so
                // the entry is disconnected without any retry delay.
                alpaca_url: "not-a-url".to_string(),
                device_number: 0,
                unique_id: None,
                settle_after_slew: None,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            }),
            ..Default::default()
        };
        let equipment = Arc::new(EquipmentRegistry::new(&equipment_cfg, None).await);

        let mut enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        enforcer.equipment = equipment;

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert!(!enforcer.status.is_safe());
    }

    /// How a stubbed cover calibrator answers the unsafe transition.
    #[derive(Clone, Copy)]
    struct StubCover {
        /// The `CoverState` it reads (0 `NotPresent` … 5 `Error`), or
        /// `None` for a read the device refuses.
        cover_state: Option<i32>,
        /// Whether it accepts `CloseCover`.
        closes: bool,
    }

    const OPEN_COVER: StubCover = StubCover {
        cover_state: Some(3),
        closes: true,
    };

    /// A stubbed Alpaca server with a telescope at device 0 and one cover
    /// calibrator per `covers` entry at device numbers 0, 1, …, and the
    /// log every accepted `PUT park` and `PUT closecover` appends to, in
    /// arrival order (`park`, `close 0`, …).
    async fn stub_with_covers(
        covers: &[StubCover],
    ) -> (
        crate::equipment::test_support::AlpacaStub,
        Arc<Mutex<Vec<String>>>,
    ) {
        use axum::routing::{get, put};
        use axum::{Json, Router};

        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let ok = || async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) };
        let mut listed = vec![serde_json::json!({
            "DeviceName": "Telescope 0",
            "DeviceType": "Telescope",
            "DeviceNumber": 0,
            "UniqueID": "test-scope-uid"
        })];
        let park_log = log.clone();
        let mut app = Router::new()
            .route("/api/v1/telescope/0/connected", put(ok))
            .route(
                "/api/v1/telescope/0/park",
                put(move || {
                    let log = park_log.clone();
                    async move {
                        log.lock().unwrap().push("park".to_string());
                        Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""}))
                    }
                }),
            );
        for (n, cover) in covers.iter().copied().enumerate() {
            listed.push(serde_json::json!({
                "DeviceName": format!("Cover {n}"),
                "DeviceType": "CoverCalibrator",
                "DeviceNumber": n,
                "UniqueID": format!("test-cover-{n}")
            }));
            let close_log = log.clone();
            app = app
                .route(&format!("/api/v1/covercalibrator/{n}/connected"), put(ok))
                .route(
                    &format!("/api/v1/covercalibrator/{n}/coverstate"),
                    get(move || async move {
                        Json(match cover.cover_state {
                            Some(state) => serde_json::json!({
                                "Value": state, "ErrorNumber": 0, "ErrorMessage": ""
                            }),
                            None => serde_json::json!({
                                "ErrorNumber": 1280, "ErrorMessage": "the cover state is unreadable"
                            }),
                        })
                    }),
                )
                .route(
                    &format!("/api/v1/covercalibrator/{n}/closecover"),
                    put(move || {
                        let log = close_log.clone();
                        async move {
                            if !cover.closes {
                                return Json(serde_json::json!({
                                    "ErrorNumber": 1035, "ErrorMessage": "the cover motor is jammed"
                                }));
                            }
                            log.lock().unwrap().push(format!("close {n}"));
                            Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""}))
                        }
                    }),
                );
        }
        let app = app.route(
            "/management/v1/configureddevices",
            get(move || {
                let listed = listed.clone();
                async move {
                    Json(serde_json::json!({
                        "Value": listed, "ErrorNumber": 0, "ErrorMessage": ""
                    }))
                }
            }),
        );
        (crate::equipment::test_support::spawn_stub(app).await, log)
    }

    /// A cover calibrator entry `id` at `url`, every optional field unset.
    fn cover_cfg(id: &str, url: &str, device_number: u32) -> crate::config::CoverCalibratorConfig {
        crate::config::CoverCalibratorConfig {
            id: id.to_string(),
            alpaca_url: url.to_string(),
            device_number,
            unique_id: None,
            poll_interval: Duration::from_secs(3),
            auth: None,
        }
    }

    /// A registry over [`stub_with_covers`]: one calibrator entry per
    /// stubbed cover, named `cover-0`, `cover-1`, …, and no mount.
    async fn registry_with_covers(
        covers: &[StubCover],
    ) -> (
        Arc<EquipmentRegistry>,
        Arc<Mutex<Vec<String>>>,
        crate::equipment::test_support::AlpacaStub,
    ) {
        let (stub, log) = stub_with_covers(covers).await;
        let equipment_cfg = crate::config::EquipmentConfig {
            cover_calibrators: (0..covers.len())
                .map(|n| {
                    cover_cfg(
                        &format!("cover-{n}"),
                        &stub.url(),
                        u32::try_from(n).unwrap(),
                    )
                })
                .collect(),
            ..Default::default()
        };
        let equipment = Arc::new(EquipmentRegistry::new(&equipment_cfg, None).await);
        assert!(
            equipment
                .cover_calibrators
                .iter()
                .all(CoverCalibratorEntry::is_connected),
            "test setup: every stubbed cover calibrator must connect"
        );
        (equipment, log, stub)
    }

    /// rp.md § `SafetyMonitor` Polling, step 6: the unsafe transition
    /// closes every cover, and closes them after it has parked the mount.
    #[tokio::test]
    async fn unsafe_transition_closes_every_cover_after_the_park() {
        let (stub, log) = stub_with_covers(&[OPEN_COVER, OPEN_COVER]).await;
        let equipment_cfg = crate::config::EquipmentConfig {
            mount: Some(crate::config::MountConfig {
                alpaca_url: stub.url(),
                device_number: 0,
                unique_id: None,
                settle_after_slew: None,
                slew_rate_arcsec_per_sec: crate::config::mount::SlewRateArcsecPerSec::default(),
                guiding: None,
                auth: None,
                power_cut_keeps_pose: None,
                meridian_flip: None,
            }),
            cover_calibrators: vec![
                cover_cfg("cover-0", &stub.url(), 0),
                cover_cfg("cover-1", &stub.url(), 1),
            ],
            ..Default::default()
        };
        let mut enforcer = enforcer_with(vec![ScriptedProbe::new("sm", vec![Ok(false)])]);
        enforcer.equipment = Arc::new(EquipmentRegistry::new(&equipment_cfg, None).await);

        let mut state = HashMap::new();
        enforcer.poll_once(&mut state, true).await;

        assert_eq!(*log.lock().unwrap(), vec!["park", "close 0", "close 1"]);
    }

    /// A calibrator with no cover (`CoverState` `NotPresent`) gets no
    /// `CloseCover`; the covers either side of it still close.
    #[tokio::test]
    async fn the_cover_close_skips_a_calibrator_with_no_cover() {
        let no_cover = StubCover {
            cover_state: Some(0),
            closes: true,
        };
        let (equipment, log, _stub) =
            registry_with_covers(&[OPEN_COVER, no_cover, OPEN_COVER]).await;

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 0", "close 2"]);
    }

    /// A cover that already reads `Closed` is sent no `CloseCover`, so a
    /// flip-flat lit for a panel flat is not sent a move; the open cover
    /// after it still closes.
    #[tokio::test]
    async fn the_cover_close_sends_nothing_to_a_cover_already_closed() {
        let closed = StubCover {
            cover_state: Some(1),
            closes: true,
        };
        let (equipment, log, _stub) = registry_with_covers(&[closed, OPEN_COVER]).await;

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 1"]);
    }

    /// A cover that reads anything but `NotPresent` or `Closed` is closed:
    /// one still moving (an open the transition's sweep cancelled), and
    /// one whose driver reads `Unknown` or `Error`.
    #[tokio::test]
    async fn the_cover_close_closes_a_moving_unknown_or_errored_cover() {
        let reading = |state| StubCover {
            cover_state: Some(state),
            closes: true,
        };
        let (equipment, log, _stub) =
            registry_with_covers(&[reading(2), reading(4), reading(5)]).await;

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 0", "close 1", "close 2"]);
    }

    /// A cover whose state cannot be read is closed anyway: only a read
    /// of `NotPresent` or `Closed` spares a calibrator.
    #[tokio::test]
    async fn the_cover_close_closes_a_cover_whose_state_cannot_be_read() {
        let unreadable = StubCover {
            cover_state: None,
            closes: true,
        };
        let (equipment, log, _stub) = registry_with_covers(&[unreadable]).await;

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 0"]);
    }

    /// A cover that refuses `CloseCover` does not keep the next one open.
    #[tokio::test]
    async fn a_cover_that_will_not_close_does_not_stop_the_next() {
        let jammed = StubCover {
            cover_state: Some(3),
            closes: false,
        };
        let (equipment, log, _stub) = registry_with_covers(&[jammed, OPEN_COVER]).await;

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 1"]);
    }

    /// A calibrator held out through `disconnect_device` hands out no
    /// handle, so its cover is not closed (rp.md § Power Switching); the
    /// next one's still is.
    #[tokio::test]
    async fn the_cover_close_skips_a_held_out_calibrator() {
        let (equipment, log, _stub) = registry_with_covers(&[OPEN_COVER, OPEN_COVER]).await;
        equipment.cover_calibrators[0].session.hold_out();

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 1"]);
    }

    /// A configured-but-unreachable calibrator is skipped, and the
    /// reachable one after it is closed.
    #[tokio::test]
    async fn the_cover_close_skips_a_disconnected_calibrator() {
        let (stub, log) = stub_with_covers(&[OPEN_COVER]).await;
        let equipment_cfg = crate::config::EquipmentConfig {
            cover_calibrators: vec![
                // Client construction fails instantly on a bad URL, so
                // the entry is disconnected without any retry delay.
                cover_cfg("never-connected", "not-a-url", 0),
                cover_cfg("cover-0", &stub.url(), 0),
            ],
            ..Default::default()
        };
        let equipment = EquipmentRegistry::new(&equipment_cfg, None).await;
        assert!(!equipment.cover_calibrators[0].is_connected());

        close_covers(&equipment).await;

        assert_eq!(*log.lock().unwrap(), vec!["close 0"]);
    }

    /// A camera entry `id` at `url`, every optional field unset.
    fn camera_cfg(id: &str, url: &str, device_number: u32) -> crate::config::CameraConfig {
        crate::config::CameraConfig {
            id: id.to_string(),
            name: id.to_string(),
            alpaca_url: url.to_string(),
            device_type: String::new(),
            device_number,
            unique_id: None,
            cooler_targets_c: Vec::new(),
            cooler_max_delta_c: None,
            dark_exposures: crate::config::DarkExposures::default(),
            gain: None,
            offset: None,
            readout_time_estimate: None,
            wedge_check: true,
            readout_modes: Vec::new(),
            sensor_width_px: None,
            sensor_height_px: None,
            pixel_size_x_um: None,
            pixel_size_y_um: None,
            max_bin_x: None,
            max_bin_y: None,
            auth: None,
        }
    }

    /// Build the enforcer from a real registry so the production
    /// [`AlpacaSafetyProbe`] is exercised (not the scripted test probe):
    /// a connected monitor reads through the Alpaca `issafe` endpoint,
    /// and a monitor whose connect failed reads as an error → unsafe.
    /// The registry also carries cameras so the unsafe transition's
    /// exposure abort covers all three arms: abort acknowledged, abort
    /// rejected (no exposure in progress), and camera not connected.
    #[tokio::test]
    async fn alpaca_probe_reads_issafe_and_unsafe_aborts_exposures() {
        use axum::routing::{get, put};
        use axum::{Json, Router};

        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {
                                "DeviceName": "Safety Monitor 0",
                                "DeviceType": "SafetyMonitor",
                                "DeviceNumber": 0,
                                "UniqueID": "test-sm-uid"
                            },
                            {
                                "DeviceName": "Camera 0",
                                "DeviceType": "Camera",
                                "DeviceNumber": 0,
                                "UniqueID": "test-cam-0"
                            },
                            {
                                "DeviceName": "Camera 1",
                                "DeviceType": "Camera",
                                "DeviceNumber": 1,
                                "UniqueID": "test-cam-1"
                            }
                        ],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/safetymonitor/0/connected",
                put(|| async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) }),
            )
            .route(
                "/api/v1/safetymonitor/0/issafe",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": true,
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/camera/0/connected",
                put(|| async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) }),
            )
            .route(
                "/api/v1/camera/1/connected",
                put(|| async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) }),
            )
            .route(
                "/api/v1/camera/0/abortexposure",
                put(|| async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) }),
            )
            .route(
                "/api/v1/camera/1/abortexposure",
                put(|| async {
                    Json(serde_json::json!({
                        "ErrorNumber": 1035,
                        "ErrorMessage": "no exposure in progress"
                    }))
                }),
            );
        let stub = crate::equipment::test_support::spawn_stub(app).await;

        let equipment_cfg = crate::config::EquipmentConfig {
            cameras: vec![
                camera_cfg("aborts-ok", &stub.url(), 0),
                camera_cfg("abort-rejected", &stub.url(), 1),
                // Client construction fails instantly on a bad URL, so
                // this entry is disconnected without any retry delay.
                camera_cfg("never-connected-cam", "not-a-url", 0),
            ],
            safety_monitors: vec![
                crate::config::SafetyMonitorConfig {
                    id: "reachable".to_string(),
                    alpaca_url: stub.url(),
                    device_number: 0,
                    unique_id: None,
                    auth: None,
                },
                crate::config::SafetyMonitorConfig {
                    id: "never-connected".to_string(),
                    alpaca_url: "not-a-url".to_string(),
                    device_number: 0,
                    unique_id: None,
                    auth: None,
                },
            ],
            ..Default::default()
        };
        let equipment = Arc::new(EquipmentRegistry::new(&equipment_cfg, None).await);
        let event_bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        let enforcer = SafetyEnforcer::from_registry(
            SafetySources {
                equipment,
                meridian_flip: None,
            },
            event_bus.clone(),
            Arc::new(InFlight::default()),
            Arc::new(TrainLeases::default()),
            Arc::new(SafetyStatus::default()),
            None,
            Duration::from_millis(1),
        )
        .expect("monitors are configured");
        let mut events = event_bus.subscribe();

        let mut state = HashMap::new();
        let overall = enforcer.poll_once(&mut state, true).await;

        // The reachable monitor reads safe; the disconnected one reads
        // as an error and counts unsafe — overall unsafe, and only the
        // disconnected monitor emits a transition. The unsafe handling
        // ran the exposure abort against all three cameras (asserted
        // implicitly: poll_once returned, no panic on any arm).
        assert!(!overall);
        assert!(!enforcer.status.is_safe());
        let changed = events.recv().await.unwrap();
        assert_eq!(changed.payload["monitor"], "never-connected");
        assert_eq!(changed.payload["new_state"], "unsafe");
    }

    /// rp.md § `SafetyMonitor` Polling, step 3: the exposure abort skips a
    /// camera whose indoor slot a dark, a bias or a panel flat holds,
    /// and holds the slot of every camera it aborts while the abort is
    /// out, so such a capture cannot start into it.
    #[tokio::test]
    async fn the_exposure_abort_spares_a_frame_that_needs_no_sky() {
        use axum::routing::{get, put};
        use axum::{Json, Router};

        let aborted = Arc::new(Mutex::new(Vec::<u32>::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let ok = || async { Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""})) };
        let indoor_abort = {
            let (aborted, entered, release) = (aborted.clone(), entered.clone(), release.clone());
            move || {
                let (aborted, entered, release) =
                    (aborted.clone(), entered.clone(), release.clone());
                async move {
                    aborted.lock().unwrap().push(0);
                    entered.notify_one();
                    release.notified().await;
                    Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""}))
                }
            }
        };
        let sky_abort = {
            let aborted = aborted.clone();
            move || {
                let aborted = aborted.clone();
                async move {
                    aborted.lock().unwrap().push(1);
                    Json(serde_json::json!({"ErrorNumber": 0, "ErrorMessage": ""}))
                }
            }
        };
        let app = Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(serde_json::json!({
                        "Value": [
                            {
                                "DeviceName": "Camera 0",
                                "DeviceType": "Camera",
                                "DeviceNumber": 0,
                                "UniqueID": "test-cam-0"
                            },
                            {
                                "DeviceName": "Camera 1",
                                "DeviceType": "Camera",
                                "DeviceNumber": 1,
                                "UniqueID": "test-cam-1"
                            }
                        ],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route("/api/v1/camera/0/connected", put(ok))
            .route("/api/v1/camera/1/connected", put(ok))
            .route("/api/v1/camera/0/abortexposure", put(indoor_abort))
            .route("/api/v1/camera/1/abortexposure", put(sky_abort));
        let stub = crate::equipment::test_support::spawn_stub(app).await;
        let equipment_cfg = crate::config::EquipmentConfig {
            cameras: vec![
                camera_cfg("dark-cam", &stub.url(), 0),
                camera_cfg("sky-cam", &stub.url(), 1),
            ],
            ..Default::default()
        };
        let equipment = Arc::new(EquipmentRegistry::new(&equipment_cfg, None).await);

        // A dark exposing on the first camera holds its indoor slot.
        let dark = equipment.cameras[0]
            .try_indoor_slot()
            .expect("nothing holds the indoor slot yet");
        abort_exposures(&equipment).await;
        assert_eq!(
            *aborted.lock().unwrap(),
            vec![1],
            "only the sky camera is aborted"
        );

        // The dark is done: the abort reaches both cameras, and holds the
        // first one's indoor slot until its abort is answered.
        drop(dark);
        let transition = tokio::spawn({
            let equipment = equipment.clone();
            async move { abort_exposures(&equipment).await }
        });
        entered.notified().await;
        assert!(
            equipment.cameras[0].try_indoor_slot().is_none(),
            "a dark could start into the abort"
        );
        release.notify_one();
        transition.await.unwrap();
        assert_eq!(*aborted.lock().unwrap(), vec![1, 0, 1]);
        assert!(equipment.cameras[0].try_indoor_slot().is_some());
    }
}
