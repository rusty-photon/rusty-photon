//! Camera-cooling controller (rp.md § Camera Cooling): the body of the
//! `start_cooldown` / `start_warmup` MCP tools.
//!
//! Each camera's `cooler_targets_c` lists the dark-library setpoint
//! ladder — the only temperatures rp ever regulates at.
//! [`CoolingController::start_cooldown`] runs one background **cooldown
//! pass** per ladder camera: adopt a cooler already regulating at a
//! ladder rung, else command the start rung — the lowest, or for a
//! camera with a `cooler_max_delta_c` the coldest rung the ambient
//! leaves plausibly reachable (the ambient preflight) — poll
//! `CCDTemperature`/`CoolerPower`, and either stabilize there (within
//! tolerance for a full plateau window, with power headroom) or detect
//! tonight's floor (a plateau above the rung, or the rung held only at
//! pegged power) and snap **up** to the lowest rung clearing the floor
//! by the regulation margin. When no rung qualifies the cooler is
//! switched off and the night proceeds uncooled. The chosen rung is held
//! until [`CoolingController::start_warmup`] ramps the setpoint up in
//! +5 °C steps and switches the cooler off. Both entry points are
//! idempotent, return at once, and are what the tools expose; rp never
//! calls them on its own initiative (no cooler actuation at startup or
//! on a safety transition — tenet 3). [`CoolingController::status`]
//! tells a workflow when a pass is over, and `do_capture` reads
//! [`CoolingController::rung_for`] to stamp each exposure document.

use std::collections::HashMap;
use std::fmt::Display;
use std::future::Future;
use std::iter::successors;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ascom_alpaca::api::Camera;
use serde::Serialize;
use tokio::task::JoinSet;
use tokio::time::error::Elapsed;
use tokio::time::{timeout_at, Instant, MissedTickBehavior};
use tracing::{debug, info, warn};

use crate::config::CoolingConfig;
use crate::equipment::camera::reportable_temperature;
use crate::equipment::trains::{TrainDeviceKind, TrainModel};
use crate::equipment::{EquipmentRegistry, FocuserEntry};
use crate::events::EventBus;
use crate::temperature_delta::TemperatureDelta;

/// How long the ambient preflight waits on its reads (rp.md § Ambient
/// preflight), the bound a frame's auxiliary reads share. The reads run
/// at once, so the preflight is over within it whatever the devices do.
const AMBIENT_READ_TIMEOUT: Duration = Duration::from_secs(3);

/// The ambient the preflight works from: the mean of the train probe's
/// and the weather's readings when both answered, the one that answered
/// otherwise, `None` when neither did.
const fn ambient_from(probe_c: Option<f64>, weather_c: Option<f64>) -> Option<f64> {
    match (probe_c, weather_c) {
        (Some(probe), Some(weather)) => Some(f64::midpoint(probe, weather)),
        (one, None) | (None, one) => one,
    }
}

/// The rung a pass starts at for `ambient_c` (rp.md § Ambient
/// preflight): the lowest rung of the ascending `ladder` at or above
/// ambient − `ambient_margin_c` − `max_delta_c` + `regulation_margin_c`,
/// held as a difference between the rung and the ambient at 0.001 °C.
/// `None` when no rung reaches that bound.
fn preflight_start(
    ladder: &[i32],
    ambient_c: f64,
    max_delta_c: f64,
    config: &CoolingConfig,
) -> Option<i32> {
    let bound = TemperatureDelta::of(
        config.regulation_margin_c - config.ambient_margin_c.value() - max_delta_c,
    );
    ladder
        .iter()
        .copied()
        .find(|rung| TemperatureDelta::between(f64::from(*rung), ambient_c) >= bound)
}

/// One bounded ambient read: the finite value it answered, or `None`
/// for a failed, unanswered or non-finite read.
fn ambient_reading<E: Display>(
    device_id: &str,
    what: &str,
    read: Result<Result<f64, E>, Elapsed>,
) -> Option<f64> {
    match read {
        Ok(Ok(value)) if value.is_finite() => Some(value),
        Ok(Ok(value)) => {
            debug!(
                device_id,
                what, value, "ambient read is not finite; left out"
            );
            None
        }
        Ok(Err(error)) => {
            debug!(device_id, what, %error, "ambient read failed; left out");
            None
        }
        Err(_elapsed) => {
            debug!(device_id, what, timeout = ?AMBIENT_READ_TIMEOUT, "ambient read did not answer; left out");
            None
        }
    }
}

/// The reading of the lowest-indexed read that answered one. The reads
/// run at once; the order is the one the preflight ranks them in
/// (optical order for probes, config order for weather devices).
async fn first_in_order(mut reads: JoinSet<(usize, Option<f64>)>) -> Option<f64> {
    let mut first: Option<(usize, f64)> = None;
    while let Some(joined) = reads.join_next().await {
        match joined {
            Ok((index, Some(value))) if first.is_none_or(|(at, _)| index < at) => {
                first = Some((index, value));
            }
            Ok(_) => {}
            Err(error) => debug!(%error, "ambient read task failed; left out"),
        }
    }
    first.map(|(_, value)| value)
}

/// Warm-up ramp step (rp.md § Camera Cooling): +5 °C per
/// `cooling.warmup_step_interval`, matching the ladder grid.
const WARMUP_STEP_C: f64 = 5.0;

/// Hundredths of a degree in one degree Celsius: the resolution of the
/// setpoints a warm-up ramp sends.
const WARMUP_SETPOINT_STEPS_PER_DEGREE: f64 = 100.0;

/// A warm-up setpoint rounded to 0.01 °C. The ramp starts wherever the
/// cooler stands, often off the grid, and the bare sum of such a start
/// and the step carries binary residue (−9.7 + 5 computes as
/// −4.699999999999999) that the device would otherwise be sent.
fn warmup_setpoint(celsius: f64) -> f64 {
    (celsius * WARMUP_SETPOINT_STEPS_PER_DEGREE).round() / WARMUP_SETPOINT_STEPS_PER_DEGREE
}

/// Where a temperature sits against a rung (rp.md § Temperature
/// comparisons): within the tolerance of it either side, warmer than
/// rung + tolerance, or colder than rung − tolerance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RungPosition {
    At,
    Above,
    Below,
}

/// The one classification behind the stabilized verdict, the floor
/// verdict and adoption, all three at the 0.001 °C resolution of
/// [`TemperatureDelta`]: a sample is exactly one of at, above or below
/// the rung, so no reading is left neither at it nor above it. A NaN
/// reading counts as below — neither at the rung nor a floor.
fn rung_position(temp: f64, rung: f64, tolerance_c: f64) -> RungPosition {
    let offset = TemperatureDelta::between(temp, rung);
    let tolerance = TemperatureDelta::of(tolerance_c);
    if offset > tolerance {
        RungPosition::Above
    } else if offset.abs() <= tolerance {
        RungPosition::At
    } else {
        RungPosition::Below
    }
}

/// Add `ambient_c` to a cooling event payload when the preflight read
/// one. `payload` is always a `json!({...})` object literal.
fn insert_ambient(payload: &mut serde_json::Value, ambient_c: Option<f64>) {
    let Some(ambient_c) = ambient_c else {
        return;
    };
    let map = payload.as_object_mut();
    debug_assert!(map.is_some(), "cooler payload must be a JSON object");
    if let Some(map) = map {
        map.insert("ambient_c".to_owned(), serde_json::json!(ambient_c));
    }
}

/// Which background task a camera's handle is running — what makes a
/// re-issued `start_cooldown` / `start_warmup` idempotent (a running
/// pass or ramp of the same kind is left to finish).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskKind {
    Cooldown,
    Warmup,
}

/// What rp is doing with a camera's cooler (rp.md § The cooler's state).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CoolingState {
    /// A cooldown pass is running: no rung is chosen yet.
    Cooling,
    /// A pass chose a rung, or adopted the one the cooler held.
    Holding,
    /// A warm-up ramp is running.
    Warming,
    /// The camera has a ladder and rp is not cooling it.
    Off,
    /// The camera has no ladder, so rp never touches its cooler.
    Unmanaged,
}

/// [`CoolingController::status`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CoolingStatus {
    pub state: CoolingState,
    /// The setpoint rp last commanded, °C: `None` before a pass's first
    /// command, and when rp is not driving the cooler.
    pub setpoint_c: Option<f64>,
}

/// Per-camera cooling state. `rung_c` is the dark-library rung the
/// controller currently commands (what `do_capture` records);
/// `commanded_c` is the raw setpoint last written to the device — they
/// diverge during warm-up, when the setpoint ramps off-grid and
/// `rung_c` is already cleared. `settled` is set once the stored task
/// has reached its outcome, just before it announces it, so the status
/// never lags an event; a task that ends without an outcome leaves it
/// unset.
#[derive(Default)]
struct CameraCooling {
    rung_c: Option<i32>,
    commanded_c: Option<f64>,
    task: Option<(TaskKind, tokio::task::JoinHandle<()>)>,
    settled: bool,
}

impl CameraCooling {
    /// The kind of task still running for the camera, if any.
    fn running(&self) -> Option<TaskKind> {
        self.task
            .as_ref()
            .and_then(|(kind, handle)| (!handle.is_finished()).then_some(*kind))
    }

    /// What rp is doing with the cooler of a camera that has a ladder. A
    /// task that ended without an outcome (a camera it skipped, a panic)
    /// neither reads as cooling for ever nor vouches for a rung.
    fn status(&self) -> CoolingStatus {
        let state = match self.running() {
            _ if self.settled && self.rung_c.is_some() => CoolingState::Holding,
            Some(TaskKind::Cooldown) if !self.settled => CoolingState::Cooling,
            Some(TaskKind::Warmup) if !self.settled => CoolingState::Warming,
            _ => CoolingState::Off,
        };
        CoolingStatus {
            state,
            setpoint_c: self
                .commanded_c
                .filter(|_| !matches!(state, CoolingState::Off)),
        }
    }

    /// Whether the caller runs in the stored task, or none is stored. An
    /// abort lands at a task's next await, so a superseded task may yet
    /// reach its own outcome, which is not its successor's.
    fn is_current(&self) -> bool {
        self.task
            .as_ref()
            .is_none_or(|(_, task)| tokio::task::try_id() == Some(task.id()))
    }

    /// Abort whatever task is stored (a finished one is a no-op).
    fn abort_task(&mut self) {
        if let Some((_, task)) = self.task.take() {
            task.abort();
        }
    }
}

/// Whether a camera's TEC is running.
///
/// `CoolerOn` true, or `CoolerPower` above 0; `None` when the driver
/// reports neither. The drive counts as well as `CoolerOn`, which a
/// driver can hold in its process alone (`qhy-camera` reads it false in
/// a process started while its TEC regulates on).
#[must_use]
pub fn cooler_running(cooler_on: Option<bool>, cooler_power_pct: Option<f64>) -> Option<bool> {
    if cooler_on.is_none() && cooler_power_pct.is_none() {
        return None;
    }
    Some(cooler_on == Some(true) || cooler_power_pct.is_some_and(|power| power > 0.0))
}

pub struct CoolingController {
    equipment: Arc<EquipmentRegistry>,
    event_bus: Arc<EventBus>,
    config: CoolingConfig,
    /// The focusers of each camera's optical train, in optical order:
    /// the probes the ambient preflight reads.
    train_focusers: HashMap<String, Vec<String>>,
    states: Mutex<HashMap<String, CameraCooling>>,
}

/// Sampling state for one cooldown pass: the rung currently commanded
/// and the plateau window of `(when, temperature, power)` samples
/// backing the stabilization and floor verdicts. Pure bookkeeping —
/// every device command stays in [`CoolingController::cooldown_pass`].
struct CooldownPhase<'a> {
    config: &'a CoolingConfig,
    /// The rung currently commanded, °C.
    target: i32,
    /// The floor measured by a plateau, carried into the
    /// `cooler_stabilized` payload after a snap-up. `None` when the
    /// start rung stabilized directly (no floor was measured).
    floor_c: Option<f64>,
    /// The ambient the pass started from, carried into the
    /// `cooler_stabilized` and `cooler_unreachable` payloads. `None`
    /// when the preflight read none.
    ambient_c: Option<f64>,
    /// When the current rung was commanded — samples must span the
    /// plateau window within one rung before any verdict, and the
    /// `max_cooldown` backstop runs from it, so a rung snapped up to
    /// gets its own backstop to settle within.
    phase_start: Instant,
    /// Samples of the current phase within the plateau window:
    /// (when, temperature, power).
    samples: Vec<(Instant, f64, Option<f64>)>,
}

impl<'a> CooldownPhase<'a> {
    const fn new(
        config: &'a CoolingConfig,
        target: i32,
        ambient_c: Option<f64>,
        now: Instant,
    ) -> Self {
        Self {
            config,
            target,
            floor_c: None,
            ambient_c,
            phase_start: now,
            samples: Vec::new(),
        }
    }

    /// Whether the current rung has run out its `max_cooldown`.
    fn timed_out(&self, now: Instant) -> bool {
        now.duration_since(self.phase_start) >= self.config.max_cooldown
    }

    /// Record a poll sample and drop samples older than the plateau
    /// window.
    fn record_sample(&mut self, now: Instant, temp: f64, power: Option<f64>) {
        self.samples.push((now, temp, power));
        self.samples
            .retain(|(t, _, _)| now.duration_since(*t) <= self.config.plateau_window);
    }

    /// Whether the current rung's samples span a full plateau window.
    fn window_spanned(&self, now: Instant) -> bool {
        now.duration_since(self.phase_start) >= self.config.plateau_window
            && self.samples.len() >= 2
    }

    /// The readable power samples in the window, oldest first.
    fn readable_powers(&self) -> impl Iterator<Item = f64> + '_ {
        self.samples.iter().filter_map(|(_, _, p)| *p)
    }

    /// The most recent readable power sample in the window.
    fn last_power(&self) -> Option<f64> {
        self.samples.iter().rev().find_map(|(_, _, p)| *p)
    }

    /// Where `temp` sits against the rung currently commanded.
    fn position(&self, temp: f64) -> RungPosition {
        rung_position(temp, f64::from(self.target), self.config.tolerance_c)
    }

    /// Stabilized verdict: a full window with every sample at the rung
    /// (within tolerance) and no sample above the power ceiling.
    fn stabilized(&self, now: Instant) -> bool {
        if !self.window_spanned(now) {
            return false;
        }
        let at_rung = self
            .samples
            .iter()
            .all(|(_, t, _)| self.position(*t) == RungPosition::At);
        // `all` on an empty iterator is true: with no readable power the
        // headroom criterion is disabled.
        let power_ok = self
            .readable_powers()
            .all(|p| p <= self.config.max_cooler_power_pct);
        at_rung && power_ok
    }

    /// Floor verdict: a plateau that sits above the rung, or holds it
    /// only at pegged power — or the backstop expiring — makes `temp`
    /// tonight's floor. Records it for the eventual `cooler_stabilized`
    /// payload. The window's movement is held against the threshold at
    /// 0.001 °C, so a window that moved exactly the threshold is no
    /// plateau.
    fn detect_floor(&mut self, now: Instant, temp: f64, timed_out: bool) -> Option<f64> {
        let plateaued = self.window_spanned(now) && {
            let (min, max) = self
                .samples
                .iter()
                .fold((f64::MAX, f64::MIN), |(lo, hi), (_, t, _)| {
                    (lo.min(*t), hi.max(*t))
                });
            TemperatureDelta::between(max, min)
                < TemperatureDelta::of(self.config.plateau_threshold_c)
        };
        let above_rung = self.position(temp) == RungPosition::Above;
        // Pegged needs at least one readable sample — peek keeps the
        // non-empty check and the all-pass in a single iterator walk,
        // block-scoped so the borrow ends before `floor_c` is written.
        let pegged = {
            let mut powers = self.readable_powers().peekable();
            powers.peek().is_some() && powers.all(|p| p > self.config.max_cooler_power_pct)
        };
        if (plateaued && (above_rung || pegged)) || timed_out {
            self.floor_c = Some(temp);
            Some(temp)
        } else {
            None
        }
    }

    /// The lowest rung clearing `floor` by the regulation margin, above
    /// the current one — selection only moves up. A rung exactly the
    /// margin above the floor, at 0.001 °C, clears it.
    fn snap_target(&self, ladder: &[i32], floor: f64) -> Option<i32> {
        let margin = TemperatureDelta::of(self.config.regulation_margin_c);
        ladder
            .iter()
            .copied()
            .find(|r| TemperatureDelta::between(f64::from(*r), floor) >= margin && *r > self.target)
    }

    /// Re-anchor the window on a newly commanded rung.
    fn advance(&mut self, next: i32, now: Instant) {
        self.target = next;
        self.samples.clear();
        self.phase_start = now;
    }
}

impl CoolingController {
    pub fn new(
        equipment: Arc<EquipmentRegistry>,
        event_bus: Arc<EventBus>,
        config: CoolingConfig,
    ) -> Self {
        Self {
            equipment,
            event_bus,
            config,
            train_focusers: HashMap::new(),
            states: Mutex::new(HashMap::new()),
        }
    }

    /// Record the focusers of each camera's optical train, whose probes
    /// the ambient preflight reads (rp.md § Ambient preflight).
    #[must_use]
    pub fn with_train_probes(mut self, trains: &TrainModel) -> Self {
        self.train_focusers = trains
            .trains()
            .iter()
            .filter_map(|train| {
                let camera_id = train.camera_id()?;
                let focusers = train
                    .ids_of_kind(TrainDeviceKind::Focuser)
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                Some((camera_id.to_owned(), focusers))
            })
            .collect();
        self
    }

    /// The dark-library rung currently commanded for a camera — `None`
    /// when rp is not cooling it (empty ladder, skipped, uncooled after
    /// `cooler_unreachable`, or warming up).
    pub fn rung_for(&self, camera_id: &str) -> Option<i32> {
        self.lock_states()
            .get(camera_id)
            .and_then(|entry| entry.rung_c)
    }

    /// The `get_cooling_status` tool (rp.md § The cooler's state): what
    /// rp is doing with the camera's cooler, from its own record. `None`
    /// for a camera rp does not know.
    pub fn status(&self, camera_id: &str) -> Option<CoolingStatus> {
        let camera = self.equipment.find_camera(camera_id)?;
        if camera.config.cooler_targets_c.is_empty() {
            return Some(CoolingStatus {
                state: CoolingState::Unmanaged,
                setpoint_c: None,
            });
        }
        Some(self.lock_states().get(camera_id).map_or(
            CoolingStatus {
                state: CoolingState::Off,
                setpoint_c: None,
            },
            CameraCooling::status,
        ))
    }

    /// The `start_cooldown` tool (rp.md § Camera Cooling → Selection):
    /// spawn one cooldown task per ladder camera and return the camera
    /// ids it is driving. Idempotent: a cooldown pass already running
    /// for a camera is left to finish, a warm-up ramp is cancelled and
    /// superseded, and the task itself adopts a cooler already
    /// regulating at a ladder rung (see [`Self::run_cooldown`]).
    pub fn start_cooldown(self: &Arc<Self>) -> Vec<String> {
        let mut driving = Vec::new();
        for (camera_id, ladder) in self.ladder_cameras() {
            driving.push(camera_id.clone());
            if self.running_task(&camera_id) == Some(TaskKind::Cooldown) {
                debug!(
                    camera_id,
                    "cooldown pass already running; leaving it to finish"
                );
                continue;
            }
            let ctrl = Arc::clone(self);
            let id = camera_id.clone();
            self.launch(&camera_id, TaskKind::Cooldown, async move {
                ctrl.run_cooldown(&id, &ladder).await;
            });
        }
        driving
    }

    /// The `start_warmup` tool (rp.md § Camera Cooling → Warm-up): ramp
    /// every camera rp is cooling warm, then switch its cooler off, and
    /// return the camera ids being warmed. A camera with a ladder whose
    /// cooler reads running ([`cooler_running`]) though rp holds no
    /// record of cooling it, as after an rp restart in the night or a
    /// driver restart that left `CoolerOn` reading false, is warmed too,
    /// from the setpoint its driver reports. Any other camera is
    /// untouched (and unlisted). Idempotent: a ramp already running is
    /// left to finish. rp never calls this on a safety transition — the
    /// cooler holds its rung through an interruption.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the guard covers exactly the collection loop and is dropped before any spawn; the block scope is already minimal"
    )]
    pub async fn start_warmup(self: &Arc<Self>) -> Vec<String> {
        // Collect under the lock, spawn after: a spawned warm-up task
        // re-locks `states` almost immediately (`set_commanded`), and
        // holding the guard across `tokio::spawn` would block a runtime
        // worker on the mutex until the loop finishes.
        let mut warming = Vec::new();
        let to_spawn: Vec<(String, f64)> = {
            let mut states = self.lock_states();
            let mut to_spawn = Vec::new();
            for (camera_id, entry) in states.iter_mut() {
                if entry.running() == Some(TaskKind::Warmup) {
                    debug!(camera_id, "warm-up already running; leaving it to finish");
                    warming.push(camera_id.clone());
                    continue;
                }
                entry.abort_task();
                let Some(from_c) = entry.commanded_c else {
                    continue;
                };
                // Frames captured during the ramp are off the grid —
                // stop recording a rung immediately.
                entry.rung_c = None;
                warming.push(camera_id.clone());
                to_spawn.push((camera_id.clone(), from_c));
            }
            to_spawn
        };
        // The ramps rp holds a record for start before any device is read
        // for the cameras it holds none for, so a camera whose reads hang
        // holds up no other camera's warm-up.
        for (camera_id, from_c) in to_spawn {
            self.spawn_warmup(&camera_id, from_c);
        }
        for (camera_id, _ladder) in self.ladder_cameras() {
            if warming.contains(&camera_id) {
                continue;
            }
            if let Some(from_c) = self.unrecorded_running_setpoint(&camera_id).await {
                self.spawn_warmup(&camera_id, from_c);
                warming.push(camera_id);
            }
        }
        warming
    }

    fn spawn_warmup(self: &Arc<Self>, camera_id: &str, from_c: f64) {
        let ctrl = Arc::clone(self);
        let id = camera_id.to_string();
        self.launch(camera_id, TaskKind::Warmup, async move {
            ctrl.run_warmup(&id, from_c).await;
        });
    }

    /// The setpoint to ramp a camera warm from when its cooler reads
    /// running though rp holds no record of cooling it:
    /// `SetCCDTemperature`, or `CCDTemperature` when the driver reports
    /// no setpoint. `None` when the cooler is not running, the camera is
    /// not connected, or neither reads a temperature a sensor can have
    /// ([`reportable_temperature`]): a ramp from NaN sends no setpoint
    /// and switches the cooler off at once, the thermal step the ramp
    /// exists to prevent.
    async fn unrecorded_running_setpoint(&self, camera_id: &str) -> Option<f64> {
        let cam = self.device(camera_id)?;
        let cooler_on = cam.cooler_on().await.ok();
        let cooler_power = cam.cooler_power().await.ok();
        if cooler_running(cooler_on, cooler_power) != Some(true) {
            return None;
        }
        let from_c = match reportable_temperature(cam.set_ccd_temperature().await) {
            Ok(setpoint) => setpoint,
            Err(e) => {
                debug!(camera_id, error = %e, "no setpoint to warm from; using the sensor temperature");
                match reportable_temperature(cam.ccd_temperature().await) {
                    Ok(temperature) => temperature,
                    Err(e) => {
                        warn!(camera_id, error = %e, "cooler running with no record and no temperature to warm from; leaving it");
                        return None;
                    }
                }
            }
        };
        debug!(
            camera_id,
            from_c, "cooler running with no record of rp's; warming it"
        );
        Some(from_c)
    }

    /// The ladder rung a cooler is already holding — `CoolerOn` true,
    /// `SetCCDTemperature` exactly on a ladder entry, `CCDTemperature`
    /// within `tolerance_c` of it and, when readable, `CoolerPower` at
    /// or below `max_cooler_power_pct` — or `None` when it is off,
    /// off-grid, unreadable, or **commanded but not there yet**, in
    /// which case a fresh pass decides. The last case is an rp restart
    /// mid-pass: the driver already shows the rung the pass started at,
    /// but adopting it would skip floor detection and could leave the
    /// camera pegged at an unreachable rung all night; the pass runs
    /// again, its preflight included, and selects properly. The camera
    /// driver, not rp, is the
    /// source of truth for cooler state: this is how a re-issued
    /// `start_cooldown` (after an rp restart, or on a workflow's
    /// resume) gets a settled rung back without re-selecting —
    /// re-selecting mid-night would split the night across dark
    /// libraries.
    async fn adoptable_rung(
        &self,
        camera_id: &str,
        cam: &Arc<dyn Camera>,
        ladder: &[i32],
    ) -> Option<i32> {
        if !cam.cooler_on().await.unwrap_or(false) {
            return None;
        }
        // GET SetCCDTemperature — the setpoint the driver is currently
        // regulating at.
        let setpoint = match reportable_temperature(cam.set_ccd_temperature().await) {
            Ok(setpoint) => setpoint,
            Err(e) => {
                debug!(camera_id, error = %e, "SetCCDTemperature read failed; nothing to adopt");
                return None;
            }
        };
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "cooler setpoints are tens of degrees; `as` saturates at the i32 rails and the ladder-membership check rejects anything absurd"
        )]
        let rung = setpoint.round() as i32;
        if (setpoint - f64::from(rung)).abs() >= 1e-6 || !ladder.contains(&rung) {
            return None;
        }
        // At the rung, not merely commanded to it: the same "at the
        // rung" and power-headroom criteria the pass's stabilized
        // verdict applies, on a single sample.
        let temp = match reportable_temperature(cam.ccd_temperature().await) {
            Ok(temp) => temp,
            Err(e) => {
                debug!(camera_id, error = %e, "CCDTemperature read failed; nothing to adopt");
                return None;
            }
        };
        if rung_position(temp, setpoint, self.config.tolerance_c) != RungPosition::At {
            debug!(
                camera_id,
                rung_c = rung,
                temp_c = temp,
                "cooler commanded to a configured rung but not there yet; running the pass"
            );
            return None;
        }
        if cam.can_get_cooler_power().await.unwrap_or(false) {
            if let Ok(power) = cam.cooler_power().await {
                if power > self.config.max_cooler_power_pct {
                    debug!(
                        camera_id,
                        rung_c = rung,
                        power_pct = power,
                        "cooler holds a configured rung only at pegged power; running the pass"
                    );
                    return None;
                }
            }
        }
        Some(rung)
    }

    /// One camera's `start_cooldown` task: adopt a cooler already
    /// regulating at a ladder rung (no command, no event), else run the
    /// cooldown pass.
    async fn run_cooldown(self: &Arc<Self>, camera_id: &str, ladder: &[i32]) {
        let Some(cam) = self.device(camera_id) else {
            warn!(
                camera_id,
                "cooler ladder configured but the camera is not connected; skipping cooling"
            );
            return;
        };
        if let Some(rung) = self.adoptable_rung(camera_id, &cam, ladder).await {
            // `debug!`, not `info!`: a document re-issues `start_cooldown`
            // on every start and resume, and adoption is the routine,
            // non-actionable outcome of that.
            debug!(
                camera_id,
                rung_c = rung,
                "cooler already regulating at a configured rung; adopting it without re-selecting"
            );
            self.set_rung(camera_id, rung);
            self.mark_settled(camera_id);
            return;
        }
        match cam.can_set_ccd_temperature().await {
            Ok(true) => {}
            Ok(false) => {
                warn!(camera_id,
                      "cooler ladder configured but the camera reports CanSetCCDTemperature = false; skipping cooling");
                return;
            }
            Err(e) => {
                warn!(camera_id, error = %e, "CanSetCCDTemperature read failed; skipping cooling");
                return;
            }
        }
        // No capability probe fallback here: power is a *criterion*,
        // not a requirement — an unreadable CoolerPower only disables
        // the headroom check.
        let power_readable = match cam.can_get_cooler_power().await {
            Ok(v) => v,
            Err(e) => {
                debug!(camera_id, error = %e,
                       "CanGetCoolerPower read failed; the power-headroom criterion is disabled");
                false
            }
        };
        self.cooldown_pass(camera_id, &cam, ladder, power_readable)
            .await;
    }

    /// The single cooldown pass (rp.md § Camera Cooling → Selection). Ends
    /// in exactly one of: stabilized at a rung (`cooler_stabilized`),
    /// uncooled (`cooler_unreachable`, cooler off), or an aborted command
    /// sequence (cooler off, no event).
    async fn cooldown_pass(
        self: &Arc<Self>,
        camera_id: &str,
        cam: &Arc<dyn Camera>,
        ladder: &[i32],
        power_readable: bool,
    ) {
        let Some((start, ambient_c)) = self.start_rung(camera_id, ladder).await else {
            return;
        };
        debug!(
            camera_id,
            target_c = start,
            ambient_c,
            "cooldown pass: commanding the start rung"
        );
        // Record the commanded intent BEFORE the first mutating call: a
        // `start_warmup` racing this task (it aborts it at any await
        // point) must find `commanded_c` set once the device may have
        // been touched, so the warm-up path always takes over an
        // in-flight cooldown instead of leaving the cooler commanded.
        self.set_commanded(camera_id, f64::from(start));
        if let Err(e) = cam.set_set_ccd_temperature(f64::from(start)).await {
            warn!(camera_id, error = %e, "SetCCDTemperature failed; skipping cooling");
            self.clear_state(camera_id);
            return;
        }
        if let Err(e) = cam.set_cooler_on(true).await {
            warn!(camera_id, error = %e, "CoolerOn(true) failed; skipping cooling");
            self.clear_state(camera_id);
            return;
        }
        self.set_rung(camera_id, start);

        let mut phase = CooldownPhase::new(&self.config, start, ambient_c, Instant::now());
        loop {
            tokio::time::sleep(self.config.poll_interval).await;
            let now = Instant::now();
            let timed_out = phase.timed_out(now);
            let temp = match reportable_temperature(cam.ccd_temperature().await) {
                Ok(t) => t,
                Err(e) => {
                    // Transient read failures skip a sample — but the
                    // backstop must still bound the rung: a camera whose
                    // temperature never reads can select nothing, and the
                    // cooler must not be left commanded indefinitely. A
                    // reading no sensor can have is no sample either: it
                    // says nothing of where the sensor stands, so it is
                    // neither the rung reached nor tonight's floor.
                    debug!(camera_id, error = %e, "CCDTemperature read failed; skipping this sample");
                    if timed_out {
                        warn!(camera_id,
                              "cooldown backstop expired without a readable CCDTemperature; switching the cooler off");
                        self.cooler_off_and_clear(camera_id, cam).await;
                        return;
                    }
                    continue;
                }
            };
            let power = if power_readable {
                cam.cooler_power().await.ok()
            } else {
                None
            };
            phase.record_sample(now, temp, power);
            debug!(camera_id, temp_c = temp, power_pct = ?power, target_c = phase.target, "cooldown poll");

            if phase.stabilized(now) {
                self.mark_settled(camera_id);
                self.emit_stabilized(camera_id, &phase);
                return;
            }
            if timed_out {
                debug!(
                    camera_id,
                    temp_c = temp,
                    "cooldown backstop expired; treating the current temperature as the floor"
                );
            }
            // Tonight's floor, when one is detected: snap up to the
            // lowest rung clearing it by the regulation margin —
            // selection only moves up.
            let Some(floor) = phase.detect_floor(now, temp, timed_out) else {
                continue;
            };
            if let Some(next_rung) = phase.snap_target(ladder, floor) {
                debug!(
                    camera_id,
                    floor_c = floor,
                    from_c = phase.target,
                    to_c = next_rung,
                    "floor detected; snapping up to the lowest rung above it"
                );
                if let Err(e) = cam.set_set_ccd_temperature(f64::from(next_rung)).await {
                    warn!(camera_id, error = %e,
                          "SetCCDTemperature failed mid-pass; switching the cooler off");
                    self.cooler_off_and_clear(camera_id, cam).await;
                    return;
                }
                self.set_rung(camera_id, next_rung);
                phase.advance(next_rung, now);
            } else {
                warn!(camera_id, floor_c = floor, warmest_target_c = ?ladder.last(),
                      "no dark-library rung reachable tonight; switching the cooler off — the night proceeds uncooled");
                self.cooler_off_and_clear(camera_id, cam).await;
                let mut payload = serde_json::json!({
                    "camera_id": camera_id,
                    "floor_c": floor,
                    "warmest_target_c": ladder.last(),
                });
                insert_ambient(&mut payload, phase.ambient_c);
                self.event_bus.emit("cooler_unreachable", payload);
                return;
            }
        }
    }

    /// The rung the pass starts at and the ambient it starts from (rp.md
    /// § Ambient preflight): the lowest rung and no ambient for a camera
    /// without a `cooler_max_delta_c` or without an ambient reading,
    /// else the lowest rung the reading leaves plausibly reachable — or
    /// the warmest, with a warning, when it leaves none. `None` for an
    /// empty ladder.
    async fn start_rung(&self, camera_id: &str, ladder: &[i32]) -> Option<(i32, Option<f64>)> {
        let (&lowest, &warmest) = (ladder.first()?, ladder.last()?);
        let Some(max_delta_c) = self
            .equipment
            .find_camera(camera_id)
            .and_then(|camera| camera.config.cooler_max_delta_c)
        else {
            return Some((lowest, None));
        };
        let now = Instant::now();
        let deadline = now.checked_add(AMBIENT_READ_TIMEOUT).unwrap_or(now);
        let (probe_c, weather_c) = tokio::join!(
            self.train_probe_c(camera_id, deadline),
            self.weather_c(deadline),
        );
        let Some(ambient_c) = ambient_from(probe_c, weather_c) else {
            warn!(
                camera_id,
                "cooler_max_delta_c is set but there is no ambient reading for the preflight; starting the pass at the lowest rung"
            );
            return Some((lowest, None));
        };
        if let Some(rung) = preflight_start(ladder, ambient_c, max_delta_c.value(), &self.config) {
            debug!(
                camera_id,
                ambient_c,
                probe_c,
                weather_c,
                start_c = rung,
                "ambient preflight picked the start rung"
            );
            return Some((rung, Some(ambient_c)));
        }
        warn!(
            camera_id,
            ambient_c,
            warmest_target_c = warmest,
            "no dark-library rung plausibly reachable at this ambient; starting the pass at the warmest rung"
        );
        Some((warmest, Some(ambient_c)))
    }

    /// The train probe's reading: `Temperature` of the focusers in the
    /// camera's optical train, read at once, the first finite reading in
    /// optical order. A focuser that is not connected is not read.
    async fn train_probe_c(&self, camera_id: &str, deadline: Instant) -> Option<f64> {
        let mut reads = JoinSet::new();
        let focuser_ids = self.train_focusers.get(camera_id).into_iter().flatten();
        for (index, focuser_id) in focuser_ids.enumerate() {
            let Some(device) = self
                .equipment
                .find_focuser(focuser_id)
                .filter(|entry| entry.is_connected())
                .and_then(FocuserEntry::device)
            else {
                debug!(
                    camera_id,
                    focuser_id = %focuser_id,
                    "train focuser not connected; its probe is not read"
                );
                continue;
            };
            let focuser_id = focuser_id.clone();
            reads.spawn(async move {
                let read = timeout_at(deadline, device.temperature()).await;
                (index, ambient_reading(&focuser_id, "temperature", read))
            });
        }
        first_in_order(reads).await
    }

    /// The weather's reading: `Temperature` of the observing-conditions
    /// devices, read at once, the first finite reading in config order
    /// that is not known to be stale — one whose device's
    /// `TimeSinceLastUpdate` answers more than `ambient_max_age`. An age
    /// that does not answer leaves the reading in use.
    async fn weather_c(&self, deadline: Instant) -> Option<f64> {
        let max_age_s = self.config.ambient_max_age.as_secs_f64();
        let mut reads = JoinSet::new();
        for (index, entry) in self.equipment.observing_conditions.iter().enumerate() {
            let Some(device) = entry.is_connected().then(|| entry.device()).flatten() else {
                debug!(observing_conditions_id = %entry.id, "observing conditions device not connected; not read");
                continue;
            };
            let id = entry.id.clone();
            reads.spawn(async move {
                let (temperature, age) = tokio::join!(
                    timeout_at(deadline, device.temperature()),
                    timeout_at(deadline, device.time_since_last_update(String::new())),
                );
                let reading = ambient_reading(&id, "temperature", temperature);
                let age_s = ambient_reading(&id, "time since last update", age);
                let stale = age_s.is_some_and(|age_s| age_s > max_age_s);
                if stale && reading.is_some() {
                    debug!(observing_conditions_id = %id, age_s, max_age_s,
                           "weather reading is stale; the preflight does not use it");
                }
                (index, reading.filter(|_| !stale))
            });
        }
        first_in_order(reads).await
    }

    /// Shared failure exit for the cooldown pass: best-effort
    /// `CoolerOn(false)`, then clear the camera's cooling state.
    async fn cooler_off_and_clear(&self, camera_id: &str, cam: &Arc<dyn Camera>) {
        if let Err(e) = cam.set_cooler_on(false).await {
            warn!(camera_id, error = %e, "CoolerOn(false) failed");
        }
        self.clear_state(camera_id);
    }

    /// Emit `cooler_stabilized` for a converged cooldown pass, with the
    /// measured floor and latest power reading when available.
    fn emit_stabilized(&self, camera_id: &str, phase: &CooldownPhase<'_>) {
        let power_pct = phase.last_power();
        info!(camera_id, target_c = phase.target, floor_c = ?phase.floor_c, power_pct = ?power_pct,
              ambient_c = ?phase.ambient_c,
              "cooler stabilized at a dark-library rung; holding it until start_warmup");
        let mut payload = serde_json::json!({
            "camera_id": camera_id,
            "target_c": phase.target,
        });
        // `payload` is a `json!({...})` object literal, so
        // `as_object_mut` always succeeds.
        let map = payload.as_object_mut();
        debug_assert!(map.is_some(), "cooler payload must be a JSON object");
        if let Some(map) = map {
            if let Some(f) = phase.floor_c {
                map.insert("floor_c".to_owned(), serde_json::json!(f));
            }
            if let Some(p) = power_pct {
                map.insert("power_pct".to_owned(), serde_json::json!(p));
            }
        }
        insert_ambient(&mut payload, phase.ambient_c);
        self.event_bus.emit("cooler_stabilized", payload);
    }

    /// Ramp the setpoint from `from_c` up to the warm target
    /// (`HeatSinkTemperature` when it reads a temperature a sensor can
    /// have, else the configured endpoint) in +5 °C steps, each sent
    /// rounded to 0.01 °C, then switch the cooler off.
    async fn run_warmup(self: &Arc<Self>, camera_id: &str, from_c: f64) {
        let Some(cam) = self.device(camera_id) else {
            debug!(camera_id, "camera not connected; cannot warm up");
            self.clear_state(camera_id);
            return;
        };
        let warm_target = reportable_temperature(cam.heat_sink_temperature().await)
            .unwrap_or(self.config.warm_target_c);
        info!(
            camera_id,
            from_c,
            target_c = warm_target,
            "ramping the cooler warm"
        );
        self.event_bus.emit(
            "cooler_warmup_started",
            serde_json::json!({
                "camera_id": camera_id,
                "from_c": from_c,
                "target_c": warm_target,
            }),
        );
        // Each rung adds +5 °C and clamps to `warm_target`; the clamp lands
        // the last rung exactly on the target, which ends the sequence.
        // Both endpoints are temperatures a sensor can have: a NaN on
        // either side would yield no rungs. Only the setpoint
        // sent is rounded: the sequence runs on the unrounded sums, so the
        // rounding cannot hold a rung short of the target. The ticker paces
        // the rungs on an absolute schedule, so late wakeups under load
        // don't stretch the ramp, and skips missed ticks rather than
        // bursting them; its period must be non-zero or `interval` panics.
        let rungs = successors(Some(from_c), |&prev| {
            (prev < warm_target).then(|| (prev + WARMUP_STEP_C).min(warm_target))
        });
        let mut ticker = tokio::time::interval(
            self.config
                .warmup_step_interval
                .max(Duration::from_millis(1)),
        );
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        ticker.tick().await;
        for setpoint in rungs.skip(1).map(warmup_setpoint) {
            debug!(camera_id, setpoint_c = setpoint, "warm-up step");
            if let Err(e) = cam.set_set_ccd_temperature(setpoint).await {
                warn!(camera_id, error = %e, "SetCCDTemperature failed during warm-up; switching the cooler off now");
                break;
            }
            self.set_commanded(camera_id, setpoint);
            ticker.tick().await;
        }
        if let Err(e) = cam.set_cooler_on(false).await {
            warn!(camera_id, error = %e, "CoolerOn(false) failed at the end of warm-up");
        }
        self.clear_state(camera_id);
        debug!(camera_id, "warm-up complete; cooler off");
        self.event_bus.emit(
            "cooler_warmup_complete",
            serde_json::json!({ "camera_id": camera_id }),
        );
    }

    /// Every configured camera with a non-empty ladder, ladder sorted
    /// ascending (grid membership and uniqueness were validated at
    /// config load).
    fn ladder_cameras(&self) -> Vec<(String, Vec<i32>)> {
        self.equipment
            .cameras
            .iter()
            .filter(|c| !c.config.cooler_targets_c.is_empty())
            .map(|c| {
                let mut ladder = c.config.cooler_targets_c.clone();
                ladder.sort_unstable();
                (c.id.clone(), ladder)
            })
            .collect()
    }

    fn device(&self, camera_id: &str) -> Option<Arc<dyn Camera>> {
        self.equipment
            .find_camera(camera_id)
            .and_then(crate::equipment::CameraEntry::device)
    }

    fn lock_states(&self) -> std::sync::MutexGuard<'_, HashMap<String, CameraCooling>> {
        self.states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The kind of task still running for the camera, if any.
    fn running_task(&self, camera_id: &str) -> Option<TaskKind> {
        self.lock_states()
            .get(camera_id)
            .and_then(CameraCooling::running)
    }

    /// Spawn the camera's next task in place of the stored one. It starts
    /// with no rung: an earlier task's says nothing of a cooler this one
    /// has yet to look at. The lock spans the spawn, so the task touches
    /// the camera's state only once its handle is stored there.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the map entry borrows the guard for the whole mutation; the scope is already minimal"
    )]
    fn launch(
        &self,
        camera_id: &str,
        kind: TaskKind,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let mut states = self.lock_states();
        let entry = states.entry(camera_id.to_string()).or_default();
        entry.abort_task();
        entry.rung_c = None;
        entry.settled = false;
        entry.task = Some((kind, tokio::spawn(work)));
    }

    /// The camera's task, the caller, has reached its outcome.
    fn mark_settled(&self, camera_id: &str) {
        if let Some(entry) = self
            .lock_states()
            .get_mut(camera_id)
            .filter(|entry| entry.is_current())
        {
            entry.settled = true;
        }
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "the map entry borrows the guard for the whole mutation; the scope is already minimal"
    )]
    fn set_rung(&self, camera_id: &str, rung: i32) {
        let mut states = self.lock_states();
        let entry = states.entry(camera_id.to_string()).or_default();
        entry.rung_c = Some(rung);
        entry.commanded_c = Some(f64::from(rung));
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "the map entry borrows the guard for the whole mutation; the scope is already minimal"
    )]
    fn set_commanded(&self, camera_id: &str, setpoint: f64) {
        let mut states = self.lock_states();
        let entry = states.entry(camera_id.to_string()).or_default();
        entry.commanded_c = Some(setpoint);
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "the map entry borrows the guard for the whole mutation; the scope is already minimal"
    )]
    fn clear_state(&self, camera_id: &str) {
        let mut states = self.lock_states();
        let entry = states.entry(camera_id.to_string()).or_default();
        if !entry.is_current() {
            return;
        }
        entry.rung_c = None;
        entry.commanded_c = None;
        entry.settled = true;
    }
}

/// Shared cooler-camera stub fixtures (`CoolerSim` + `CoolingController`
/// builders) used by this module's tests and the cooling tools' — same
/// pattern as [`crate::equipment::test_support`].
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    use std::collections::HashMap;
    use std::time::Duration;

    use axum::extract::{Form, State};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;

    /// Scriptable cooler model behind the stub Alpaca camera. The
    /// response to a setpoint is instantaneous — with the cooler on,
    /// the temperature sits at `max(setpoint, floor)` — because the
    /// controller's plateau logic only needs *time-stable* readings —
    /// the fast timing profile below keeps each pass to a few hundred
    /// milliseconds of real time (`start_paused` virtual time would
    /// fire the Alpaca connect timeout before real socket I/O
    /// completes). The trajectory shape itself is the simulator's job
    /// (BDD, `camera_cooling.feature`).
    pub struct CoolerSim {
        pub(crate) can_set: bool,
        pub(crate) can_get_power: bool,
        /// When false the stub answers every `CCDTemperature` read with
        /// an ASCOM error — a camera only the `max_cooldown` backstop can
        /// end a pass on.
        pub(crate) temp_readable: bool,
        /// `Some` makes `HeatSinkTemperature` readable (warm-up ramps to
        /// it); `None` answers `NOT_IMPLEMENTED` (fallback to config).
        pub(crate) heatsink_c: Option<f64>,
        /// Fail `SetCCDTemperature` writes once this many have
        /// succeeded (the mid-pass command-failure branch).
        pub(crate) fail_setpoint_after: Option<u32>,
        ambient_c: f64,
        /// The coldest temperature the model reaches with the cooler on
        /// (`max(setpoint, floor)`); raise it above a setpoint to model a
        /// rung the cooler was commanded to but cannot hold.
        pub(crate) floor_c: f64,
        pub(crate) setpoint_c: f64,
        pub(crate) cooler_on: bool,
        pub(crate) set_setpoint_calls: u32,
        /// Every `SetCCDTemperature` value written, in order.
        pub(crate) setpoints_written: Vec<f64>,
    }

    impl CoolerSim {
        pub(crate) fn new() -> Self {
            Self {
                can_set: true,
                can_get_power: true,
                temp_readable: true,
                heatsink_c: None,
                fail_setpoint_after: None,
                ambient_c: 10.0,
                floor_c: -30.0,
                setpoint_c: 0.0,
                cooler_on: false,
                set_setpoint_calls: 0,
                setpoints_written: Vec::new(),
            }
        }

        fn temperature(&self) -> f64 {
            if self.cooler_on {
                self.setpoint_c.max(self.floor_c)
            } else {
                self.ambient_c
            }
        }

        /// Linear power model: fraction of the achievable delta in
        /// use. A setpoint at (or below) the floor reads 100 %.
        fn power(&self) -> f64 {
            if !self.cooler_on {
                return 0.0;
            }
            ((self.ambient_c - self.temperature()) / (self.ambient_c - self.floor_c) * 100.0)
                .clamp(0.0, 100.0)
        }
    }

    pub type Sim = Arc<Mutex<CoolerSim>>;

    fn ok_value(value: serde_json::Value) -> Json<serde_json::Value> {
        Json(json!({ "Value": value, "ErrorNumber": 0, "ErrorMessage": "" }))
    }

    pub fn stub_router(sim: Sim) -> Router {
        Router::new()
            .route(
                "/management/v1/configureddevices",
                get(|| async {
                    Json(json!({
                        "Value": [{
                            "DeviceName": "Camera 0",
                            "DeviceType": "Camera",
                            "DeviceNumber": 0,
                            "UniqueID": "cooler-sim-uid"
                        }],
                        "ErrorNumber": 0,
                        "ErrorMessage": ""
                    }))
                }),
            )
            .route(
                "/api/v1/camera/0/connected",
                axum::routing::put(|| async {
                    Json(json!({ "ErrorNumber": 0, "ErrorMessage": "" }))
                }),
            )
            .route(
                "/api/v1/camera/0/cansetccdtemperature",
                get(|State(sim): State<Sim>| async move {
                    ok_value(json!(sim.lock().unwrap().can_set))
                }),
            )
            .route(
                "/api/v1/camera/0/cangetcoolerpower",
                get(|State(sim): State<Sim>| async move {
                    ok_value(json!(sim.lock().unwrap().can_get_power))
                }),
            )
            .route(
                "/api/v1/camera/0/ccdtemperature",
                get(|State(sim): State<Sim>| async move {
                    let sim = sim.lock().unwrap();
                    if sim.temp_readable {
                        ok_value(json!(sim.temperature()))
                    } else {
                        Json(json!({ "ErrorNumber": 1024, "ErrorMessage": "not implemented" }))
                    }
                }),
            )
            .route(
                "/api/v1/camera/0/coolerpower",
                get(|State(sim): State<Sim>| async move {
                    ok_value(json!(sim.lock().unwrap().power()))
                }),
            )
            .route(
                "/api/v1/camera/0/cooleron",
                get(|State(sim): State<Sim>| async move {
                    ok_value(json!(sim.lock().unwrap().cooler_on))
                })
                .put(
                    |State(sim): State<Sim>, Form(form): Form<HashMap<String, String>>| async move {
                        let on = form
                            .get("CoolerOn")
                            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                        sim.lock().unwrap().cooler_on = on;
                        Json(json!({ "ErrorNumber": 0, "ErrorMessage": "" }))
                    },
                ),
            )
            .route(
                "/api/v1/camera/0/setccdtemperature",
                get(|State(sim): State<Sim>| async move {
                    ok_value(json!(sim.lock().unwrap().setpoint_c))
                })
                .put(
                    |State(sim): State<Sim>, Form(form): Form<HashMap<String, String>>| async move {
                        let value: f64 = form
                            .get("SetCCDTemperature")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(f64::NAN);
                        let mut sim = sim.lock().unwrap();
                        if sim
                            .fail_setpoint_after
                            .is_some_and(|n| sim.set_setpoint_calls >= n)
                        {
                            return Json(
                                json!({ "ErrorNumber": 1035, "ErrorMessage": "simulated setpoint failure" }),
                            );
                        }
                        sim.setpoint_c = value;
                        sim.set_setpoint_calls += 1;
                        sim.setpoints_written.push(value);
                        Json(json!({ "ErrorNumber": 0, "ErrorMessage": "" }))
                    },
                ),
            )
            // HeatSinkTemperature answers NOT_IMPLEMENTED (0x400) unless
            // the sim sets `heatsink_c` — both warm-up target sources.
            .route(
                "/api/v1/camera/0/heatsinktemperature",
                get(|State(sim): State<Sim>| async move {
                    match sim.lock().unwrap().heatsink_c {
                        Some(t) => ok_value(json!(t)),
                        None => Json(
                            json!({ "ErrorNumber": 1024, "ErrorMessage": "not implemented" }),
                        ),
                    }
                }),
            )
            .with_state(sim)
    }

    /// Fast timing profile — every wait collapses under
    /// `start_paused` virtual time.
    pub fn fast_config() -> CoolingConfig {
        CoolingConfig {
            poll_interval: Duration::from_millis(50),
            plateau_window: Duration::from_millis(200),
            plateau_threshold_c: 0.5,
            tolerance_c: 1.0,
            max_cooler_power_pct: 90.0,
            regulation_margin_c: 3.0,
            max_cooldown: Duration::from_secs(10),
            ambient_margin_c: crate::config::cooling::AmbientMarginC::default(),
            ambient_max_age: Duration::from_mins(10),
            warmup_step_interval: Duration::from_millis(50),
            warm_target_c: 10.0,
        }
    }

    pub async fn controller_for(
        url: &str,
        ladder: &[i32],
    ) -> (
        Arc<CoolingController>,
        tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
    ) {
        controller_with_config(url, ladder, fast_config()).await
    }

    pub async fn controller_with_config(
        url: &str,
        ladder: &[i32],
        config: CoolingConfig,
    ) -> (
        Arc<CoolingController>,
        tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
    ) {
        let equipment_config: crate::config::EquipmentConfig = serde_json::from_value(json!({
            "cameras": [{
                "id": "main-cam",
                "alpaca_url": url,
                "cooler_targets_c": ladder,
            }]
        }))
        .unwrap();
        let registry = EquipmentRegistry::new(&equipment_config, None).await;
        assert!(
            registry.cameras[0].is_connected(),
            "stub camera must connect for the test to be meaningful"
        );
        let bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        let rx = bus.subscribe();
        let ctrl = Arc::new(CoolingController::new(Arc::new(registry), bus, config));
        (ctrl, rx)
    }

    pub fn drain(
        rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
    ) -> Vec<crate::events::EventEnvelope> {
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        events
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::equipment::test_support::spawn_stub;

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use ascom_alpaca::api::Device;
    use ascom_alpaca::{ASCOMError, ASCOMResult};
    use serde_json::json;

    /// The stored task handle for a camera, taken out so a test can
    /// await it deterministically.
    fn take_task(ctrl: &CoolingController, camera_id: &str) -> Option<tokio::task::JoinHandle<()>> {
        ctrl.lock_states()
            .get_mut(camera_id)
            .and_then(|entry| entry.task.take())
            .map(|(_, task)| task)
    }

    #[test]
    fn the_ambient_is_the_mean_of_both_readings_or_the_one_that_answered() {
        assert_eq!(ambient_from(Some(6.0), Some(14.0)), Some(10.0));
        assert_eq!(ambient_from(Some(6.0), None), Some(6.0));
        assert_eq!(ambient_from(None, Some(14.0)), Some(14.0));
        assert_eq!(ambient_from(None, None), None);
    }

    /// 10 − 2 − 30 + 3 = −19: the lowest rung at or above it.
    #[test]
    fn the_preflight_starts_at_the_lowest_rung_reaching_its_bound() {
        let config = fast_config();
        assert_eq!(
            preflight_start(&[-30, -20, -15, -10], 10.0, 30.0, &config),
            Some(-15)
        );
    }

    /// 18.7 − 2 − 34.7 + 3 computes as −15.000000000000004 in bare
    /// `f64`; held at 0.001 °C the bound is exactly −15 and the rung
    /// qualifies (rp.md § Temperature comparisons).
    #[test]
    fn a_rung_exactly_at_the_preflight_bound_qualifies() {
        let config = fast_config();
        assert_eq!(
            preflight_start(&[-20, -15, -10], 18.7, 34.7, &config),
            Some(-15)
        );
    }

    /// 40 − 2 − 30 + 3 = 11: above every rung.
    #[test]
    fn no_rung_reaching_the_bound_is_none() {
        let config = fast_config();
        assert_eq!(preflight_start(&[-30, -10, 5], 40.0, 30.0, &config), None);
    }

    /// A zero `ambient_margin_c` bounds at exactly ambient − ΔT +
    /// regulation margin: 10 − 0 − 30 + 3 = −17 leaves −20 out.
    #[test]
    fn the_ambient_margin_lowers_the_bound() {
        let mut config = fast_config();
        config.ambient_margin_c = crate::config::cooling::AmbientMarginC::try_new(0.0).unwrap();
        assert_eq!(preflight_start(&[-20, -15], 10.0, 30.0, &config), Some(-15));
        config.ambient_margin_c = crate::config::cooling::AmbientMarginC::try_new(3.0).unwrap();
        assert_eq!(preflight_start(&[-20, -15], 10.0, 30.0, &config), Some(-20));
    }

    /// The first reading in rank order wins, whichever answered first.
    #[tokio::test]
    async fn the_first_reading_in_order_wins_over_an_earlier_answer() {
        let mut reads = JoinSet::new();
        reads.spawn(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            (0, Some(6.0))
        });
        reads.spawn(async { (1, Some(14.0)) });
        reads.spawn(async { (2, None) });
        assert_eq!(first_in_order(reads).await, Some(6.0));
    }

    #[tokio::test]
    async fn a_missing_reading_falls_to_the_next_in_order() {
        let mut reads = JoinSet::new();
        reads.spawn(async { (0, None) });
        reads.spawn(async { (1, Some(14.0)) });
        assert_eq!(first_in_order(reads).await, Some(14.0));
        assert_eq!(first_in_order(JoinSet::new()).await, None);
    }

    #[tokio::test]
    async fn stabilizes_at_the_lowest_reachable_rung() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10, 5]).await;

        ctrl.run_cooldown("main-cam", &[-10, 5]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        {
            let sim = sim.lock().unwrap();
            assert!(sim.cooler_on, "cooler must be left on");
            assert_eq!(sim.setpoint_c, -10.0);
        }
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("cooler_stabilized must be emitted");
        assert_eq!(stabilized.payload["target_c"], json!(-10));
        assert_eq!(stabilized.payload["camera_id"], json!("main-cam"));
        assert!(
            stabilized.payload.get("floor_c").is_none(),
            "no floor was measured when the lowest rung stabilized directly"
        );
        assert_eq!(stabilized.payload["power_pct"], json!(50.0));
    }

    /// The rung is *held* (temperature at -30) but only at 100 % power —
    /// no regulation authority left, so -30 is tonight's floor and the
    /// controller snaps up to -10.
    #[tokio::test]
    async fn a_rung_held_only_at_pegged_power_snaps_up() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-30, -10]).await;

        ctrl.run_cooldown("main-cam", &[-30, -10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert_eq!(sim.lock().unwrap().setpoint_c, -10.0);
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("cooler_stabilized must be emitted");
        assert_eq!(stabilized.payload["target_c"], json!(-10));
        assert_eq!(stabilized.payload["floor_c"], json!(-30.0));
    }

    /// The trajectory plateaus at the floor while still warmer than the
    /// commanded rung — the temperature-plateau branch of floor
    /// detection (the setpoint is below what the cooler can reach).
    #[tokio::test]
    async fn a_plateau_above_the_rung_snaps_up() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-40, -10]).await;

        ctrl.run_cooldown("main-cam", &[-40, -10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("cooler_stabilized must be emitted");
        assert_eq!(stabilized.payload["floor_c"], json!(-30.0));
    }

    #[tokio::test]
    async fn no_reachable_rung_switches_the_cooler_off() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-30]).await;

        ctrl.run_cooldown("main-cam", &[-30]).await;

        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(
            !sim.lock().unwrap().cooler_on,
            "the cooler must be off — rp never regulates off-grid"
        );
        let events = drain(&mut rx);
        let unreachable = events
            .iter()
            .find(|e| e.event == "cooler_unreachable")
            .expect("cooler_unreachable must be emitted");
        assert_eq!(unreachable.payload["floor_c"], json!(-30.0));
        assert_eq!(unreachable.payload["warmest_target_c"], json!(-30));
        assert!(
            !events.iter().any(|e| e.event == "cooler_stabilized"),
            "an uncooled pass must not also claim stabilization"
        );
    }

    #[tokio::test]
    async fn a_camera_without_the_capability_is_skipped() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        sim.lock().unwrap().can_set = false;
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.run_cooldown("main-cam", &[-10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert_eq!(
            sim.lock().unwrap().set_setpoint_calls,
            0,
            "no cooler command may be issued to a camera that cannot cool"
        );
        assert!(drain(&mut rx).is_empty(), "skipping emits no events");
    }

    #[tokio::test]
    async fn an_empty_ladder_spawns_no_cooldown() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, _rx) = controller_for(&stub.url(), &[]).await;

        ctrl.start_cooldown();
        tokio::task::yield_now().await;

        assert!(
            ctrl.lock_states().is_empty(),
            "no per-camera state may be created for an empty ladder"
        );
        assert_eq!(sim.lock().unwrap().set_setpoint_calls, 0);
    }

    #[tokio::test]
    async fn warmup_ramps_in_five_degree_steps_and_switches_off() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;
        ctrl.run_cooldown("main-cam", &[-10]).await;
        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));

        ctrl.run_warmup("main-cam", -10.0).await;

        assert_eq!(ctrl.rung_for("main-cam"), None);
        {
            let sim = sim.lock().unwrap();
            assert!(!sim.cooler_on, "cooler must be off after the ramp");
            // HeatSinkTemperature is unimplemented on the stub, so the
            // ramp ends at warm_target_c: -10 → -5 → 0 → 5 → 10.
            assert_eq!(sim.setpoint_c, 10.0);
        }
        let events = drain(&mut rx);
        let started = events
            .iter()
            .find(|e| e.event == "cooler_warmup_started")
            .expect("cooler_warmup_started must be emitted");
        assert_eq!(started.payload["from_c"], json!(-10.0));
        assert_eq!(started.payload["target_c"], json!(10.0));
        assert!(
            events.iter().any(|e| e.event == "cooler_warmup_complete"),
            "cooler_warmup_complete must be emitted"
        );
    }

    /// A cooler the driver still holds at a configured rung (an rp
    /// restart, or a re-issued `start_cooldown`) — at the rung, with
    /// power headroom — is adopted without commanding the device: no
    /// re-selection, which would risk splitting the night across dark
    /// libraries.
    #[tokio::test]
    async fn run_cooldown_adopts_an_on_grid_setpoint_without_commanding() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -10.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10, 5]).await;

        ctrl.run_cooldown("main-cam", &[-10, 5]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert_eq!(
            sim.lock().unwrap().set_setpoint_calls,
            0,
            "re-adoption must not command the device"
        );
        assert!(
            !drain(&mut rx)
                .iter()
                .any(|e| e.event == "cooler_stabilized"),
            "re-adoption must not re-announce stabilization"
        );
    }

    /// A camera whose `CCDTemperature` never reads can select nothing —
    /// the `max_cooldown` backstop must still end the pass and switch
    /// the cooler off rather than leaving it commanded indefinitely.
    #[tokio::test]
    async fn unreadable_temperature_hits_the_backstop_and_switches_off() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        sim.lock().unwrap().temp_readable = false;
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let mut config = fast_config();
        config.max_cooldown = Duration::from_millis(200);
        let (ctrl, mut rx) = controller_with_config(&stub.url(), &[-10], config).await;

        ctrl.run_cooldown("main-cam", &[-10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(
            !sim.lock().unwrap().cooler_on,
            "the cooler must be switched off when the backstop expires without a reading"
        );
        assert!(
            drain(&mut rx).is_empty(),
            "no selection outcome can be announced without a temperature"
        );
    }

    /// The public entry points spawn (and supersede) the per-camera
    /// tasks. Drive a whole start → hold → warm-up cycle through them,
    /// awaiting each stored task handle for determinism.
    #[tokio::test]
    async fn spawned_cooldown_then_warmup_cycle_completes() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        assert_eq!(ctrl.start_cooldown(), vec!["main-cam".to_string()]);
        let task =
            take_task(&ctrl, "main-cam").expect("start_cooldown must store the camera's task");
        task.await.unwrap();
        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));

        assert_eq!(ctrl.start_warmup().await, vec!["main-cam".to_string()]);
        let task = take_task(&ctrl, "main-cam").expect("start_warmup must store the camera's task");
        task.await.unwrap();
        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(!sim.lock().unwrap().cooler_on);
        let events = drain(&mut rx);
        for expected in [
            "cooler_stabilized",
            "cooler_warmup_started",
            "cooler_warmup_complete",
        ] {
            assert!(
                events.iter().any(|e| e.event == expected),
                "missing {expected}: {:?}",
                events.iter().map(|e| &e.event).collect::<Vec<_>>()
            );
        }
    }

    /// Wait for the next event named `name`, passing the others over.
    async fn next_event(
        rx: &mut tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
        name: &str,
    ) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while rx.recv().await.unwrap().event != name {}
        })
        .await
        .unwrap_or_else(|_| panic!("no {name} event"));
    }

    const fn status_of(state: CoolingState, setpoint_c: Option<f64>) -> CoolingStatus {
        CoolingStatus { state, setpoint_c }
    }

    #[tokio::test]
    async fn the_status_follows_a_pass_and_a_ramp() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;
        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Off, None))
        );

        ctrl.start_cooldown();
        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Cooling, None)),
            "cooling from start_cooldown's answer on, before the first command"
        );
        next_event(&mut rx, "cooler_stabilized").await;
        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Holding, Some(-10.0))),
            "holding by the time the event is out"
        );

        ctrl.start_warmup().await;
        assert_eq!(
            ctrl.status("main-cam").unwrap().state,
            CoolingState::Warming
        );
        next_event(&mut rx, "cooler_warmup_complete").await;
        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Off, None))
        );
    }

    #[tokio::test]
    async fn the_status_reads_off_once_no_rung_is_reachable() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-30]).await;

        ctrl.start_cooldown();
        next_event(&mut rx, "cooler_unreachable").await;

        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Off, None))
        );
    }

    /// No event announces an adoption, so the status is where a caller
    /// reads it.
    #[tokio::test]
    async fn the_status_reads_holding_once_a_rung_is_adopted() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.setpoint_c = -10.0;
            sim.cooler_on = true;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.start_cooldown();
        assert_eq!(
            ctrl.status("main-cam").unwrap().state,
            CoolingState::Cooling
        );
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();

        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Holding, Some(-10.0)))
        );
        assert!(drain(&mut rx).is_empty(), "an adoption announces nothing");
    }

    /// The pass that held the rung vouches for it no more: what the
    /// camera does now is unknown, and a frame must not claim the rung.
    #[tokio::test]
    async fn a_skipped_camera_holds_no_rung_of_an_earlier_pass() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;
        ctrl.start_cooldown();
        next_event(&mut rx, "cooler_stabilized").await;
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = false;
            sim.can_set = false;
        }

        ctrl.start_cooldown();
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();

        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Off, None))
        );
        assert_eq!(ctrl.rung_for("main-cam"), None);
    }

    /// As a pass that panics after commanding its first rung.
    #[tokio::test]
    async fn a_task_that_ended_without_an_outcome_vouches_for_no_rung() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim)).await;
        let (ctrl, _rx) = controller_for(&stub.url(), &[-10]).await;
        let pass = Arc::clone(&ctrl);

        ctrl.launch("main-cam", TaskKind::Cooldown, async move {
            pass.set_rung("main-cam", -10);
        });
        while ctrl.running_task("main-cam").is_some() {
            tokio::task::yield_now().await;
        }

        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Off, None))
        );
    }

    /// A warm-up aborted past its last await still clears the state it
    /// was ending; the pass that superseded it goes on cooling.
    #[tokio::test]
    async fn a_superseded_task_settles_nothing_for_its_successor() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim)).await;
        let (ctrl, _rx) = controller_for(&stub.url(), &[-10]).await;
        ctrl.launch("main-cam", TaskKind::Cooldown, std::future::pending());
        ctrl.set_rung("main-cam", -10);

        let superseded = Arc::clone(&ctrl);
        tokio::spawn(async move {
            superseded.clear_state("main-cam");
            superseded.mark_settled("main-cam");
        })
        .await
        .unwrap();

        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Cooling, Some(-10.0)))
        );
    }

    #[tokio::test]
    async fn the_status_of_a_camera_without_a_ladder_is_unmanaged() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim)).await;
        let (ctrl, _rx) = controller_for(&stub.url(), &[]).await;

        ctrl.start_cooldown();

        assert_eq!(
            ctrl.status("main-cam"),
            Some(status_of(CoolingState::Unmanaged, None))
        );
        assert_eq!(ctrl.status("no-such-cam"), None);
    }

    /// `start_cooldown` (the spawn wrapper) adopts through a stored
    /// task, and `start_warmup` on a camera whose cooler is off with
    /// nothing commanded is a no-op that lists no camera.
    #[tokio::test]
    async fn spawned_cooldown_adopts_and_uncommanded_warmup_is_a_noop() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -10.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10, 5]).await;

        assert_eq!(ctrl.start_cooldown(), vec!["main-cam".to_string()]);
        let task =
            take_task(&ctrl, "main-cam").expect("start_cooldown must store the camera's task");
        task.await.unwrap();
        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert_eq!(
            sim.lock().unwrap().set_setpoint_calls,
            0,
            "adoption must not command the device"
        );

        // Clear the commanded state and switch the cooler off, to model
        // "nothing commanded, nothing running": warm-up must skip the
        // camera entirely.
        ctrl.clear_state("main-cam");
        sim.lock().unwrap().cooler_on = false;
        assert!(
            ctrl.start_warmup().await.is_empty(),
            "nothing commanded and the cooler off, nothing warming"
        );
        assert!(
            ctrl.lock_states()
                .get("main-cam")
                .and_then(|entry| entry.task.as_ref())
                .is_none(),
            "no warm-up task may be spawned for a camera with nothing commanded"
        );
        assert!(
            !drain(&mut rx)
                .iter()
                .any(|e| e.event.starts_with("cooler_warmup")),
            "no warm-up events for a camera with nothing commanded"
        );
    }

    /// A camera that never connected is skipped by both the cooldown
    /// and the warm-up paths (nothing to command).
    #[tokio::test]
    async fn a_disconnected_camera_is_skipped() {
        let equipment_config: crate::config::EquipmentConfig = serde_json::from_value(json!({
            "cameras": [{
                "id": "main-cam",
                "alpaca_url": "http://127.0.0.1:1",
                "cooler_targets_c": [-10],
            }]
        }))
        .unwrap();
        let registry = EquipmentRegistry::new(&equipment_config, None).await;
        let bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        let mut rx = bus.subscribe();
        let ctrl = Arc::new(CoolingController::new(
            Arc::new(registry),
            bus,
            fast_config(),
        ));

        ctrl.run_cooldown("main-cam", &[-10]).await;
        assert_eq!(ctrl.rung_for("main-cam"), None);

        ctrl.set_commanded("main-cam", -10.0);
        ctrl.run_warmup("main-cam", -10.0).await;
        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(drain(&mut rx).is_empty(), "a skipped camera emits nothing");
    }

    /// A failing initial `SetCCDTemperature` aborts the pass and clears
    /// the commanded state (nothing was established to warm up from).
    #[tokio::test]
    async fn a_failing_initial_setpoint_command_clears_state() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        sim.lock().unwrap().fail_setpoint_after = Some(0);
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.run_cooldown("main-cam", &[-10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(
            ctrl.lock_states()
                .get("main-cam")
                .and_then(|entry| entry.commanded_c)
                .is_none(),
            "a failed command sequence must not leave a commanded setpoint behind"
        );
        assert!(drain(&mut rx).is_empty());
    }

    /// A `SetCCDTemperature` failure at the snap-up point switches the
    /// cooler off instead of leaving it chasing the unreachable rung.
    #[tokio::test]
    async fn a_failing_snap_up_command_switches_the_cooler_off() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        sim.lock().unwrap().fail_setpoint_after = Some(1);
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-30, -10]).await;

        ctrl.run_cooldown("main-cam", &[-30, -10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(
            !sim.lock().unwrap().cooler_on,
            "the cooler must be off after a failed mid-pass command"
        );
        assert!(
            !drain(&mut rx)
                .iter()
                .any(|e| e.event == "cooler_stabilized"),
            "no stabilization may be announced after an aborted pass"
        );
    }

    /// With `CanGetCoolerPower == false` the power criterion is skipped:
    /// the rung stabilizes on temperature alone and the event carries no
    /// `power_pct`.
    #[tokio::test]
    async fn stabilizes_without_a_readable_cooler_power() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        sim.lock().unwrap().can_get_power = false;
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.run_cooldown("main-cam", &[-10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("cooler_stabilized must be emitted");
        assert!(
            stabilized.payload.get("power_pct").is_none(),
            "no power_pct without a readable CoolerPower: {}",
            stabilized.payload
        );
    }

    /// A readable `HeatSinkTemperature` is the warm-up endpoint (the
    /// configured fallback only applies when the read fails).
    #[tokio::test]
    async fn warmup_ramps_to_the_heat_sink_temperature_when_readable() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        sim.lock().unwrap().heatsink_c = Some(20.0);
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;
        ctrl.run_cooldown("main-cam", &[-10]).await;

        ctrl.run_warmup("main-cam", -10.0).await;

        assert_eq!(sim.lock().unwrap().setpoint_c, 20.0);
        let events = drain(&mut rx);
        let started = events
            .iter()
            .find(|e| e.event == "cooler_warmup_started")
            .expect("cooler_warmup_started must be emitted");
        assert_eq!(started.payload["target_c"], json!(20.0));
    }

    /// An rp restart mid-pass: the driver shows the lowest rung
    /// commanded, but the sensor has not reached it (the model's floor
    /// sits above the rung). Adopting would skip floor detection, so
    /// the pass runs instead — and snaps up past the floor, announcing
    /// the rung it actually selects.
    #[tokio::test]
    async fn a_commanded_but_unreached_rung_is_not_adopted() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -10.0;
            sim.floor_c = -5.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10, 5]).await;

        ctrl.run_cooldown("main-cam", &[-10, 5]).await;

        assert_eq!(
            ctrl.rung_for("main-cam"),
            Some(5),
            "the pass must detect the floor and snap up, not adopt -10"
        );
        assert!(
            sim.lock().unwrap().set_setpoint_calls > 0,
            "the pass re-commands the device"
        );
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("the selecting pass announces its rung");
        assert_eq!(stabilized.payload["target_c"], 5);
    }

    /// A rung the cooler holds only at pegged power is not adopted
    /// either: the pass runs and snaps up.
    #[tokio::test]
    async fn a_rung_held_at_pegged_power_is_not_adopted() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -30.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-30, -10]).await;

        ctrl.run_cooldown("main-cam", &[-30, -10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert!(
            drain(&mut rx)
                .iter()
                .any(|e| e.event == "cooler_stabilized"),
            "the selecting pass announces its rung"
        );
    }

    /// A cooler that is on but regulating off the ladder is not
    /// adopted: the pass re-selects from the lowest rung.
    #[tokio::test]
    async fn an_off_grid_setpoint_is_not_adopted() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -7.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.run_cooldown("main-cam", &[-10]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert_eq!(
            sim.lock().unwrap().setpoint_c,
            -10.0,
            "the pass must re-command the rung"
        );
        assert!(
            drain(&mut rx)
                .iter()
                .any(|e| e.event == "cooler_stabilized"),
            "a fresh pass announces its rung"
        );
    }

    /// A re-issued `start_cooldown` leaves a running pass alone: one
    /// task, one `cooler_stabilized`, and the second call still lists
    /// the camera it is driving.
    #[tokio::test]
    async fn a_second_start_cooldown_leaves_a_running_pass_alone() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        assert_eq!(ctrl.start_cooldown(), vec!["main-cam".to_string()]);
        assert_eq!(ctrl.running_task("main-cam"), Some(TaskKind::Cooldown));
        assert_eq!(ctrl.start_cooldown(), vec!["main-cam".to_string()]);
        let task =
            take_task(&ctrl, "main-cam").expect("the first pass's task must still be stored");
        task.await.unwrap();

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert_eq!(
            drain(&mut rx)
                .iter()
                .filter(|e| e.event == "cooler_stabilized")
                .count(),
            1,
            "the pass must run — and announce — exactly once"
        );
    }

    /// A `start_cooldown` after the pass has stabilized adopts the rung
    /// the driver still regulates at: no second pass, no second
    /// announcement, no device command.
    #[tokio::test]
    async fn a_start_cooldown_after_stabilization_adopts_silently() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.start_cooldown();
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();
        let commands = sim.lock().unwrap().set_setpoint_calls;
        assert_eq!(
            drain(&mut rx)
                .iter()
                .filter(|e| e.event == "cooler_stabilized")
                .count(),
            1
        );

        ctrl.start_cooldown();
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();

        assert_eq!(ctrl.rung_for("main-cam"), Some(-10));
        assert_eq!(
            sim.lock().unwrap().set_setpoint_calls,
            commands,
            "adoption commands nothing"
        );
        assert!(drain(&mut rx).is_empty(), "adoption announces nothing");
    }

    /// A camera with a ladder whose cooler is running though rp holds no
    /// record of cooling it (an rp restart in the night) is warmed from
    /// the setpoint its driver reports, and its cooler ends off.
    #[tokio::test]
    async fn an_unrecorded_running_cooler_is_warmed_from_its_setpoint() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -10.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10, 5]).await;
        assert_eq!(ctrl.rung_for("main-cam"), None, "rp holds no record yet");

        assert_eq!(ctrl.start_warmup().await, vec!["main-cam".to_string()]);
        take_task(&ctrl, "main-cam")
            .expect("start_warmup must store the camera's ramp")
            .await
            .unwrap();

        assert!(
            !sim.lock().unwrap().cooler_on,
            "the ramp ends with the cooler off"
        );
        let events = drain(&mut rx);
        let started = events
            .iter()
            .find(|e| e.event == "cooler_warmup_started")
            .unwrap_or_else(|| panic!("no cooler_warmup_started: {events:?}"));
        assert_eq!(
            started.payload["from_c"],
            serde_json::json!(-10.0),
            "{started:?}"
        );
        assert!(
            events.iter().any(|e| e.event == "cooler_warmup_complete"),
            "no cooler_warmup_complete: {events:?}"
        );
    }

    /// A re-issued `start_warmup` leaves a running ramp alone (one
    /// `cooler_warmup_started`) while still listing the camera.
    #[tokio::test]
    async fn a_second_start_warmup_leaves_a_running_ramp_alone() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[-10]).await;
        ctrl.start_cooldown();
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();

        assert_eq!(ctrl.start_warmup().await, vec!["main-cam".to_string()]);
        assert_eq!(ctrl.running_task("main-cam"), Some(TaskKind::Warmup));
        assert_eq!(ctrl.start_warmup().await, vec!["main-cam".to_string()]);
        take_task(&ctrl, "main-cam").unwrap().await.unwrap();

        assert_eq!(ctrl.rung_for("main-cam"), None);
        assert!(!sim.lock().unwrap().cooler_on);
        assert_eq!(
            drain(&mut rx)
                .iter()
                .filter(|e| e.event == "cooler_warmup_started")
                .count(),
            1,
            "the ramp must start exactly once"
        );
    }

    /// A camera with an empty ladder is neither driven nor listed.
    #[tokio::test]
    async fn start_cooldown_lists_only_ladder_cameras() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) = controller_for(&stub.url(), &[]).await;

        let started = ctrl.start_cooldown();
        assert!(started.is_empty(), "{started:?}");
        assert!(
            ctrl.lock_states().is_empty(),
            "no task for a ladder-less camera"
        );
        assert!(drain(&mut rx).is_empty());
    }

    // --- temperatures at exactly a threshold (rp.md § Temperature
    // comparisons) ----------------------------------------------------

    /// The fast profile with a 0.3 °C tolerance, and a backstop short
    /// enough that a pass which never decides ends quickly.
    fn tolerance_0_3_config() -> CoolingConfig {
        CoolingConfig {
            tolerance_c: 0.3,
            max_cooldown: Duration::from_secs(2),
            ..fast_config()
        }
    }

    /// A sim whose cooler bottoms out at `floor_c`, with no readable
    /// power, so only the temperature decides.
    fn sim_with_floor(floor_c: f64) -> Sim {
        let mut sim = CoolerSim::new();
        sim.floor_c = floor_c;
        sim.can_get_power = false;
        Arc::new(Mutex::new(sim))
    }

    /// A ZWO camera reads tenths of a degree: −19.7 against a −20 rung
    /// is exactly the 0.3 °C tolerance (0.3000000000000007 as a bare
    /// double), so it is at the rung, which stabilizes with no floor
    /// measured.
    #[tokio::test]
    async fn a_reading_at_exactly_the_tolerance_stabilizes_at_the_rung() {
        let sim = sim_with_floor(-19.7);
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) =
            controller_with_config(&stub.url(), &[-20, -15], tolerance_0_3_config()).await;

        ctrl.run_cooldown("main-cam", &[-20, -15]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-20));
        assert_eq!(sim.lock().unwrap().setpoints_written, vec![-20.0]);
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("cooler_stabilized must be emitted");
        assert_eq!(stabilized.payload["target_c"], json!(-20));
        assert!(
            stabilized.payload.get("floor_c").is_none(),
            "no floor was measured: {}",
            stabilized.payload
        );
    }

    /// A cooler found holding −20 at −19.7 — exactly the tolerance — is
    /// adopted as it stands, without a command.
    #[tokio::test]
    async fn a_cooler_holding_a_rung_at_exactly_the_tolerance_is_adopted() {
        let sim = sim_with_floor(-19.7);
        {
            let mut sim = sim.lock().unwrap();
            sim.cooler_on = true;
            sim.setpoint_c = -20.0;
        }
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, mut rx) =
            controller_with_config(&stub.url(), &[-20, -15], tolerance_0_3_config()).await;

        ctrl.run_cooldown("main-cam", &[-20, -15]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-20));
        assert_eq!(
            sim.lock().unwrap().set_setpoint_calls,
            0,
            "adoption must not command the device"
        );
        assert!(drain(&mut rx).is_empty(), "adoption emits no events");
    }

    /// The backstop runs from the rung being held, not from the start of
    /// the pass: after it snaps up, the next poll waits for the new rung
    /// to settle instead of taking that reading as another floor and
    /// climbing again, and the new rung is still bounded by its own
    /// `max_cooldown`.
    #[test]
    fn after_a_backstop_snap_the_new_rung_gets_its_own_backstop() {
        let config = fast_config();
        let ladder = [-20, -15, -10, -5];
        let start = Instant::now();
        let expiry = start + config.max_cooldown;
        let mut phase = CooldownPhase::new(&config, -20, None, start);
        phase.record_sample(expiry, -16.0, None);
        assert!(phase.timed_out(expiry));
        let floor = phase.detect_floor(expiry, -16.0, true).unwrap();
        let next = phase.snap_target(&ladder, floor).unwrap();
        assert_eq!(next, -10);
        phase.advance(next, expiry);

        let next_poll = expiry + config.poll_interval;
        assert!(
            !phase.timed_out(next_poll),
            "the backstop carried over to the rung just snapped up to"
        );
        phase.record_sample(next_poll, -10.0, None);
        assert_eq!(
            phase.detect_floor(next_poll, -10.0, phase.timed_out(next_poll)),
            None
        );
        assert!(phase.timed_out(expiry + config.max_cooldown));
    }

    /// A window from −7.7 to −8.2 has moved exactly the 0.5 °C plateau
    /// threshold (0.4999999999999991 as a bare double): the cooler is
    /// still descending, so it is no floor.
    #[test]
    fn a_window_that_moved_exactly_the_threshold_is_no_plateau() {
        let config = fast_config();
        let start = Instant::now();
        let end = start + config.plateau_window;
        let mut phase = CooldownPhase::new(&config, -10, None, start);
        phase.record_sample(start, -7.7, None);
        phase.record_sample(end, -8.2, None);

        assert_eq!(phase.detect_floor(end, -8.2, false), None);
    }

    /// With a 2.3 °C margin, −30 clears a −32.3 floor by exactly the
    /// margin (−32.3 + 2.3 is −29.999999999999996 as a bare double), so
    /// the pass snaps to −30, not past it to −25.
    #[tokio::test]
    async fn a_rung_exactly_the_margin_above_the_floor_is_chosen() {
        let sim = sim_with_floor(-32.3);
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let config = CoolingConfig {
            regulation_margin_c: 2.3,
            ..fast_config()
        };
        let (ctrl, mut rx) = controller_with_config(&stub.url(), &[-35, -30, -25], config).await;

        ctrl.run_cooldown("main-cam", &[-35, -30, -25]).await;

        assert_eq!(ctrl.rung_for("main-cam"), Some(-30));
        let events = drain(&mut rx);
        let stabilized = events
            .iter()
            .find(|e| e.event == "cooler_stabilized")
            .expect("cooler_stabilized must be emitted");
        assert_eq!(stabilized.payload["target_c"], json!(-30));
        assert_eq!(stabilized.payload["floor_c"], json!(-32.3));
    }

    /// A ramp from an off-grid −9.7 sends hundredths of a degree: −4.7,
    /// 0.3 and 5.3 rather than the bare sums −4.699999999999999,
    /// 0.3000000000000007 and 5.300000000000001, then the warm target.
    #[tokio::test]
    async fn a_warmup_from_off_the_grid_sends_setpoints_in_hundredths() {
        let sim: Sim = Arc::new(Mutex::new(CoolerSim::new()));
        let stub = spawn_stub(stub_router(sim.clone())).await;
        let (ctrl, _rx) = controller_for(&stub.url(), &[-10]).await;

        ctrl.run_warmup("main-cam", -9.7).await;

        assert_eq!(
            sim.lock().unwrap().setpoints_written,
            vec![-4.7, 0.3, 5.3, 10.0]
        );
    }

    // Readings no sensor can have. JSON has no NaN or infinity, so the
    // Alpaca stub cannot answer one as a success; `ReadingCamera` is an
    // in-process camera that can.

    /// Readings a driver can answer as a success that no sensor can
    /// have: not a number, infinite, or the −5005.8 °C a wedged
    /// QHY178M's SDK reported (qhy-camera.md K2).
    const READINGS_NO_SENSOR_CAN_HAVE: [f64; 4] =
        [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -5005.8];

    /// A camera whose cooler can be set, answering `CCDTemperature` with
    /// `reading` whatever its cooler does, `SetCCDTemperature` with
    /// `setpoint` (an unset value when `None`) and `HeatSinkTemperature`
    /// with `heat_sink` (not implemented when `None`).
    #[derive(Debug)]
    struct ReadingCamera {
        reading: f64,
        setpoint: Option<f64>,
        heat_sink: Option<f64>,
        cooler_on: AtomicBool,
        /// Every `SetCCDTemperature` value written, in order.
        setpoints_written: Mutex<Vec<f64>>,
    }

    impl ReadingCamera {
        fn new(reading: f64, setpoint: Option<f64>, cooler_on: bool) -> Self {
            Self {
                reading,
                setpoint,
                heat_sink: None,
                cooler_on: AtomicBool::new(cooler_on),
                setpoints_written: Mutex::new(Vec::new()),
            }
        }

        fn setpoints_written(&self) -> Vec<f64> {
            self.setpoints_written.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl Device for ReadingCamera {
        fn static_name(&self) -> &'static str {
            "reading-camera"
        }
        fn unique_id(&self) -> &'static str {
            "reading-camera-uid"
        }
        async fn connected(&self) -> ASCOMResult<bool> {
            Ok(true)
        }
        async fn set_connected(&self, _: bool) -> ASCOMResult<()> {
            Ok(())
        }
        async fn description(&self) -> ASCOMResult<String> {
            Ok("reading-camera".into())
        }
        async fn driver_info(&self) -> ASCOMResult<String> {
            Ok("reading-camera".into())
        }
        async fn driver_version(&self) -> ASCOMResult<String> {
            Ok("0.0".into())
        }
    }

    #[async_trait::async_trait]
    impl Camera for ReadingCamera {
        async fn can_set_ccd_temperature(&self) -> ASCOMResult<bool> {
            Ok(true)
        }
        async fn ccd_temperature(&self) -> ASCOMResult<f64> {
            Ok(self.reading)
        }
        async fn set_ccd_temperature(&self) -> ASCOMResult<f64> {
            self.setpoint.ok_or(ASCOMError::VALUE_NOT_SET)
        }
        async fn set_set_ccd_temperature(&self, setpoint: f64) -> ASCOMResult<()> {
            self.setpoints_written.lock().unwrap().push(setpoint);
            Ok(())
        }
        async fn cooler_on(&self) -> ASCOMResult<bool> {
            Ok(self.cooler_on.load(Ordering::SeqCst))
        }
        async fn set_cooler_on(&self, on: bool) -> ASCOMResult<()> {
            self.cooler_on.store(on, Ordering::SeqCst);
            Ok(())
        }
        async fn heat_sink_temperature(&self) -> ASCOMResult<f64> {
            self.heat_sink.ok_or(ASCOMError::NOT_IMPLEMENTED)
        }

        // The cooling controller reads none of the properties below.
        async fn exposure_max(&self) -> ASCOMResult<Duration> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn exposure_min(&self) -> ASCOMResult<Duration> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn exposure_resolution(&self) -> ASCOMResult<Duration> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn has_shutter(&self) -> ASCOMResult<bool> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn max_adu(&self) -> ASCOMResult<u32> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn pixel_size_x(&self) -> ASCOMResult<f64> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn pixel_size_y(&self) -> ASCOMResult<f64> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn start_x(&self) -> ASCOMResult<u32> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn set_start_x(&self, _: u32) -> ASCOMResult<()> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn start_y(&self) -> ASCOMResult<u32> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn set_start_y(&self, _: u32) -> ASCOMResult<()> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
        async fn start_exposure(&self, _: Duration, _: bool) -> ASCOMResult<()> {
            Err(ASCOMError::NOT_IMPLEMENTED)
        }
    }

    /// A controller over `cam` as `main-cam`, with `ladder` and the fast
    /// timing profile, its `max_cooldown` cut so a pass with no sample
    /// ends within a test.
    fn controller_over(
        cam: Arc<ReadingCamera>,
        ladder: &[i32],
    ) -> (
        Arc<CoolingController>,
        tokio::sync::broadcast::Receiver<crate::events::EventEnvelope>,
    ) {
        let config: crate::config::CameraConfig = serde_json::from_value(json!({
            "id": "main-cam",
            "alpaca_url": "http://localhost:1",
            "cooler_targets_c": ladder,
        }))
        .unwrap();
        let registry = EquipmentRegistry {
            cameras: vec![crate::equipment::CameraEntry::new(
                "main-cam".to_string(),
                config,
                crate::equipment::DeviceSession::connected_with(
                    cam,
                    crate::equipment::CameraInvariants::default(),
                ),
            )],
            ..Default::default()
        };
        let bus = Arc::new(EventBus::from_config(&[], None).unwrap());
        let rx = bus.subscribe();
        let mut cooling = fast_config();
        cooling.max_cooldown = Duration::from_millis(200);
        let ctrl = Arc::new(CoolingController::new(Arc::new(registry), bus, cooling));
        (ctrl, rx)
    }

    /// A cooler running with no record of rp's, no setpoint to report
    /// and a sensor answering a temperature no sensor can have is left
    /// as it is: a ramp from NaN would switch it off at once, and one
    /// from −5005.8 °C would drive it to full power first.
    #[tokio::test]
    async fn an_unrecorded_running_cooler_with_no_temperature_to_warm_from_is_left_running() {
        for reading in READINGS_NO_SENSOR_CAN_HAVE {
            let cam = Arc::new(ReadingCamera::new(reading, None, true));
            let (ctrl, mut rx) = controller_over(cam.clone(), &[-10, 5]);

            assert!(ctrl.start_warmup().await.is_empty(), "{reading}");

            assert_eq!(ctrl.running_task("main-cam"), None, "{reading}");
            assert!(cam.cooler_on.load(Ordering::SeqCst), "{reading}");
            assert_eq!(cam.setpoints_written(), Vec::<f64>::new(), "{reading}");
            assert!(drain(&mut rx).is_empty(), "{reading}");
        }
    }

    /// A setpoint no sensor can have is no setpoint: the ramp starts
    /// from the sensor temperature, as it does when the driver reports
    /// none.
    #[tokio::test]
    async fn an_unrecorded_running_cooler_reporting_a_setpoint_no_sensor_can_have_warms_from_its_sensor(
    ) {
        for setpoint in READINGS_NO_SENSOR_CAN_HAVE {
            let cam = Arc::new(ReadingCamera::new(-9.6, Some(setpoint), true));
            let (ctrl, mut rx) = controller_over(cam.clone(), &[-10, 5]);

            assert_eq!(
                ctrl.start_warmup().await,
                vec!["main-cam".to_string()],
                "{setpoint}"
            );
            take_task(&ctrl, "main-cam")
                .expect("start_warmup must store the camera's ramp")
                .await
                .unwrap();

            assert_eq!(
                cam.setpoints_written(),
                vec![-4.6, 0.4, 5.4, 10.0],
                "{setpoint}"
            );
            assert!(!cam.cooler_on.load(Ordering::SeqCst), "{setpoint}");
            let events = drain(&mut rx);
            let started = events
                .iter()
                .find(|e| e.event == "cooler_warmup_started")
                .unwrap_or_else(|| panic!("{setpoint}: no cooler_warmup_started: {events:?}"));
            assert_eq!(started.payload["from_c"], json!(-9.6), "{setpoint}");
        }
    }

    /// A heat sink answering a temperature no sensor can have is not
    /// the warm target: the ramp runs to `cooling.warm_target_c`.
    #[tokio::test]
    async fn a_warmup_past_a_heat_sink_no_sensor_can_have_ramps_to_the_configured_target() {
        for heat_sink in READINGS_NO_SENSOR_CAN_HAVE {
            let cam = Arc::new(ReadingCamera {
                heat_sink: Some(heat_sink),
                ..ReadingCamera::new(-10.0, Some(-10.0), true)
            });
            let (ctrl, mut rx) = controller_over(cam.clone(), &[-10, 5]);

            ctrl.run_warmup("main-cam", -10.0).await;

            assert_eq!(
                cam.setpoints_written(),
                vec![-5.0, 0.0, 5.0, 10.0],
                "{heat_sink}"
            );
            assert!(!cam.cooler_on.load(Ordering::SeqCst), "{heat_sink}");
            let events = drain(&mut rx);
            let started = events
                .iter()
                .find(|e| e.event == "cooler_warmup_started")
                .unwrap_or_else(|| panic!("{heat_sink}: no cooler_warmup_started: {events:?}"));
            assert_eq!(started.payload["target_c"], json!(10.0), "{heat_sink}");
        }
    }

    /// A cooldown pass takes no reading no sensor can have as a sample:
    /// nothing stabilizes and no floor is found, so the backstop
    /// switches the cooler off with no rung snapped to and no event,
    /// as for a temperature that does not read at all.
    #[tokio::test]
    async fn a_cooldown_pass_over_readings_no_sensor_can_have_hits_the_backstop_and_switches_off() {
        for reading in READINGS_NO_SENSOR_CAN_HAVE {
            let cam = Arc::new(ReadingCamera::new(reading, Some(0.0), false));
            let (ctrl, mut rx) = controller_over(cam.clone(), &[-10, 5]);

            ctrl.run_cooldown("main-cam", &[-10, 5]).await;

            assert_eq!(cam.setpoints_written(), vec![-10.0], "{reading}");
            assert!(!cam.cooler_on.load(Ordering::SeqCst), "{reading}");
            assert_eq!(ctrl.rung_for("main-cam"), None, "{reading}");
            assert!(drain(&mut rx).is_empty(), "{reading}");
        }
    }
}
