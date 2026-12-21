//! The focus workflow (docs/services/focus-model.md § Tools).
//!
//! Train resolution, the `focus_train` body with its prediction, sweep,
//! guiding handshake and put-back, the shared-focuser walk, and the
//! read and write tools over the store.
//!
//! Everything here talks to `rp` through [`FocusRig`], a trait the real
//! [`crate::mcp_client::McpClient`] implements and `mockall` mocks in
//! the unit tests. A tool body gets a [`Rig`] pair: the `active` rig,
//! whose calls the caller's cancellation reaches, and the `cleanup`
//! rig, whose calls it cannot — the put-back and the guiding resume run
//! on the latter.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::{Config, MinFitRSquared, TrainConfig};
use crate::error::{FocusModelError, Result};
use crate::lease;
use crate::prediction::{predict, Bounds, Prediction};
use crate::sizing::{plan_sweep, Optics, SweepPlan};
use crate::store::{
    now_rfc3339, FocusRecord, FocusRun, FocusStore, LastGood, OpticsIdentity, RunOutcome,
    RunSummary, TrainFacts,
};
use crate::sweep::{
    check_grid, grid_length, run_sweep, Confirmation, ConfirmationRejection, CurvePoint, Direction,
    FailedAttempt, FitOutcome, ListedStar, Measurement, Reference, ReferenceFrame, ReferenceStar,
    ShortAttempt, ShortFallback, ShortFocus, SweepFailure, SweepMethod, SweepOps, SweepOutcome,
    SweepParams,
};

// ---------------------------------------------------------------------------
// What the workflow needs from rp
// ---------------------------------------------------------------------------

/// The members and optics of a train as `get_train_info` reports them.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TrainInfo {
    #[serde(default)]
    pub camera_id: Option<String>,
    #[serde(default)]
    pub filter_wheel_id: Option<String>,
    /// The wheel's configured names in position order; `None` without
    /// a sole wheel.
    #[serde(default)]
    pub filters: Option<Vec<String>>,
    /// Each filter's configured wavelength, or null.
    #[serde(default)]
    pub filter_wavelengths_nm: Option<BTreeMap<String, Option<f64>>>,
    /// The focuser the train's own sweep moves; `None` without one.
    #[serde(default)]
    pub terminal_focuser_id: Option<String>,
    /// The other trains the terminal focuser is a member of.
    #[serde(default)]
    pub terminal_focuser_shared_with: Vec<String>,
    /// `"imaging"` or `"guiding"`.
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub optics: Optics,
}

/// The focuser's backlash block as `rp` reports it.
#[derive(Debug, Clone, Deserialize)]
pub struct Backlash {
    /// `"in"` or `"out"`: the direction every move arrives from.
    pub approach: String,
}

/// What `get_focuser_position` reports: where the focuser is and the
/// travel a move is held to.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FocuserPosition {
    pub position: i32,
    #[serde(default)]
    pub min_position: Option<i32>,
    #[serde(default)]
    pub max_position: Option<i32>,
    #[serde(default)]
    pub backlash: Option<Backlash>,
}

impl FocuserPosition {
    /// The travel a prediction and a grid must land inside.
    #[must_use]
    pub const fn bounds(&self) -> Bounds {
        Bounds {
            min: self.min_position,
            max: self.max_position,
        }
    }

    /// The walk order: the approach direction, ascending by default.
    #[must_use]
    pub fn direction(&self) -> Direction {
        match self.backlash.as_ref().map(|b| b.approach.as_str()) {
            Some("in") => Direction::Descending,
            _ => Direction::Ascending,
        }
    }
}

/// One step of `rp`'s `get_refocus_plan`: a capture sweep of
/// `focuser_id` through `run_train_id`'s camera.
///
/// The sweep resolves its run train's camera itself, so a step `rp`
/// names no camera for is swept like any other, and a `metric` field a
/// plan still carries is not read.
#[derive(Debug, Clone, Deserialize)]
pub struct PlanStep {
    pub focuser_id: String,
    pub run_train_id: String,
    #[serde(default)]
    pub camera_id: Option<String>,
}

/// The refocus sequence `rp` derives for a train.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RefocusPlan {
    #[serde(default)]
    pub guide_coupled: bool,
    #[serde(default)]
    pub steps: Vec<PlanStep>,
}

/// Result of the `capture` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct CaptureResult {
    pub document_id: String,
}

/// What `measure_stars` reports for one frame.
#[derive(Debug, Clone, Deserialize)]
pub struct StarMeasurement {
    /// The frame's aggregate HFR: the median aperture HFR of its
    /// brightest stars, or of the listed stars it measured.
    #[serde(default)]
    pub hfr: Option<f64>,
    pub star_count: u32,
    /// Its stars, brightest first; for a list, one per listed star in
    /// the order given, each where it was seen.
    #[serde(default)]
    pub stars: Vec<MeasuredStar>,
}

/// One star of a `measure_stars` result.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct MeasuredStar {
    pub x: f64,
    pub y: f64,
    pub radius: f64,
    /// `None` for a listed star that was not measured.
    #[serde(default)]
    pub hfr: Option<f64>,
}

impl MeasuredStar {
    const fn listed(self) -> ListedStar {
        ListedStar {
            x: self.x,
            y: self.y,
            radius: self.radius,
        }
    }
}

/// The target a run re-centres after a sweep through the guide camera:
/// the arguments of `rp`'s `center_on_target` (focus-model.md
/// § Guiding).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Center {
    /// The train whose camera `center_on_target` plate-solves through.
    pub train_id: String,
    /// Right ascension in decimal hours.
    pub ra: f64,
    /// Declination in decimal degrees.
    pub dec: f64,
    /// Per-iteration exposure, a humantime duration.
    pub duration: String,
    /// Convergence threshold in arcseconds.
    pub tolerance_arcsec: f64,
    /// Cap on the number of iterations.
    pub max_attempts: u32,
}

/// The `rp` tools the workflow drives, behind a trait so the bodies can
/// be tested against a mock rig.
///
/// A move, a filter change, a capture and the guiding calls carry the
/// run's train lease (`lease_id`); a put-back sends one again with
/// `None` once the lease has ended (focus-model.md § The run's lease).
#[async_trait]
#[cfg_attr(test, mockall::automock)]
pub trait FocusRig: Send + Sync {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo>;
    async fn get_refocus_plan(&self, train_id: &str) -> Result<RefocusPlan>;
    async fn get_focuser_position(&self, focuser_id: &str) -> Result<FocuserPosition>;
    /// `None` when the focuser implements no probe.
    async fn get_focuser_temperature(&self, focuser_id: &str) -> Result<Option<f64>>;
    async fn move_focuser(
        &self,
        focuser_id: &str,
        position: i32,
        lease_id: Option<String>,
    ) -> Result<i32>;
    /// The filter now in the path; `None` when the wheel reports none.
    async fn get_filter(&self, filter_wheel_id: &str) -> Result<Option<String>>;
    async fn set_filter(
        &self,
        filter_wheel_id: &str,
        filter: &str,
        lease_id: Option<String>,
    ) -> Result<()>;
    async fn capture(
        &self,
        train_id: &str,
        duration: Duration,
        lease_id: Option<String>,
    ) -> Result<CaptureResult>;
    /// Detects the frame's stars, or with `stars` measures those where
    /// they were last seen.
    async fn measure_stars(
        &self,
        document_id: &str,
        min_area: usize,
        max_area: usize,
        threshold_sigma: Option<f64>,
        stars: Option<Vec<ListedStar>>,
    ) -> Result<StarMeasurement>;
    /// Whether the guider reports an active loop; a failed read is an
    /// error the caller turns into a skipped handshake.
    async fn guiding_active(&self) -> Result<bool>;
    /// The guider's state as `get_guiding_stats` reports it; `None` when
    /// `rp` has no guider configured.
    async fn guider_state(&self) -> Result<Option<String>>;
    async fn pause_guiding(&self, lease_id: Option<String>) -> Result<()>;
    async fn resume_guiding(&self, lease_id: Option<String>) -> Result<()>;
    /// Stop the guider's run or loop; answers once its exposure has
    /// ended.
    async fn stop_guiding(&self, lease_id: Option<String>) -> Result<()>;
    /// Start guiding with the guider's own defaults; answers once it
    /// has settled.
    async fn start_guiding(&self, lease_id: Option<String>) -> Result<()>;
    /// `rp`'s `center_on_target` on `center`; its result.
    async fn center_on_target(
        &self,
        center: &Center,
        lease_id: Option<String>,
    ) -> Result<serde_json::Value>;
    /// Take `rp`'s train lease on `train_ids` under `lease_id`, claiming
    /// the mount; answers once it is granted.
    async fn acquire_train_lease(&self, lease_id: &str, train_ids: Vec<String>) -> Result<()>;
    /// Release the train lease `lease_id`; whether `rp` held it.
    async fn release_train_lease(&self, lease_id: &str) -> Result<bool>;
    /// Whether the caller has cancelled, checked between calls.
    fn is_cancelled(&self) -> bool;
}

/// Where a tool body reports progress.
#[async_trait]
pub trait Progress: Send + Sync {
    async fn tick(&self, progress: f64, total: Option<f64>, message: String);
}

/// A [`Progress`] that drops every tick.
pub struct NoProgress;

#[async_trait]
impl Progress for NoProgress {
    async fn tick(&self, _progress: f64, _total: Option<f64>, _message: String) {}
}

/// The two views of one connection a tool body works with: `active`,
/// whose calls the caller's cancellation reaches, and `cleanup`, whose
/// calls it cannot.
#[derive(Clone, Copy)]
pub struct Rig<'a> {
    pub active: &'a dyn FocusRig,
    pub cleanup: &'a dyn FocusRig,
}

// ---------------------------------------------------------------------------
// Parameters and outcomes
// ---------------------------------------------------------------------------

/// `focus_train` arguments.
#[derive(Debug, Clone, Default)]
pub struct FocusTrainParams {
    pub train_id: String,
    pub filter: Option<String>,
    /// The target re-centred after a sweep through the guide camera.
    pub center: Option<Center>,
    /// The caller's train lease; `None` takes one of the run's own.
    pub lease_id: Option<String>,
}

/// One completed sweep of a walk, as the result reports it.
#[derive(Debug, Clone, Serialize)]
pub struct StepOutcome {
    pub focuser_id: String,
    pub run_train_id: String,
    pub camera_id: String,
    pub position: i32,
    pub hfr: f64,
    pub best_position: i32,
    pub best_hfr: f64,
    pub confirmed: bool,
    pub samples_used: usize,
}

/// What the store did with a run.
#[derive(Debug, Clone, Serialize)]
pub struct Recorded {
    pub last_good_updated: bool,
    pub runs: usize,
    /// Why the run was not written, on the rare call that focused and
    /// then could not say so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The `focus_train` result.
#[derive(Debug, Clone, Serialize)]
pub struct FocusTrainOutcome {
    pub train_id: String,
    pub filter: Option<String>,
    pub prediction: Prediction,
    pub sweep: SweepPlan,
    /// `short` when the short focus held, `sweep` otherwise.
    pub method: SweepMethod,
    /// The short focus the run tried; `None` when it tried none.
    pub short: Option<ShortAttempt>,
    pub position: i32,
    pub hfr: f64,
    pub best_position: i32,
    pub best_hfr: f64,
    pub confirmed: bool,
    pub fit_r_squared: f64,
    pub samples_used: usize,
    pub attempts: u32,
    pub wing_slope: Option<f64>,
    /// The attempts that failed to fit before the one that produced
    /// this result.
    pub attempts_log: Vec<FailedAttempt>,
    /// The reference frame of the attempt that produced this result.
    pub reference: Reference,
    pub confirmation: Confirmation,
    pub curve_points: Vec<CurvePoint>,
    pub temperature_c: Option<f64>,
    pub guiding_paused: bool,
    /// Whether the call stopped guiding and started it again.
    pub guiding_stopped: bool,
    /// `center_on_target`'s result when the call re-centred.
    pub recentred: Option<serde_json::Value>,
    pub recorded: Recorded,
    pub model: String,
    /// One entry per completed sweep of the walk, in run order.
    pub steps: Vec<StepOutcome>,
    /// The camera this sweep measured through; the walk names it on
    /// the step.
    #[serde(skip)]
    pub camera_id: String,
}

/// The `get_sweep_plan` result.
#[derive(Debug, Clone, Serialize)]
pub struct SweepPlanView {
    pub train_id: String,
    pub filter: Option<String>,
    #[serde(flatten)]
    pub plan: SweepPlan,
    pub optics: Optics,
    /// The most recent run's wing slope, in pixels per 100 steps.
    pub measured_slope: Option<f64>,
    /// The train's override block, or null.
    pub configured: Option<ConfiguredSweep>,
}

/// A train's configured sweep overrides.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ConfiguredSweep {
    pub step_size: Option<i32>,
    pub half_width: Option<i32>,
}

/// The `get_focus_model` result: the model, never the history.
#[derive(Debug, Clone, Serialize)]
pub struct ModelView {
    pub train_id: String,
    pub model: String,
    pub stale: Vec<String>,
    pub focuser_id: Option<String>,
    pub camera_id: Option<String>,
    pub filters: Option<Vec<String>>,
    /// The optics the record's measurements were taken through; null
    /// on a record written before the store kept them.
    pub optics: Option<OpticsIdentity>,
    /// The focuser the record's temperatures came from; null for the
    /// train's own terminal focuser.
    pub temperature_sensor: Option<String>,
    pub reference_filter: Option<String>,
    pub offsets: BTreeMap<String, i32>,
    pub temperature_coefficient: Option<f64>,
    pub coefficient_runs: Option<usize>,
    pub coefficient_span_c: Option<f64>,
    /// The offsets the coefficient was fitted with; a write that
    /// moves one of them drops the coefficient.
    pub coefficient_offsets: BTreeMap<String, i32>,
    /// The cut-off the coefficient was fitted from; null when it was
    /// fitted over every run.
    pub coefficient_since: Option<String>,
    pub last_good: Vec<LastGood>,
    pub runs_recorded: usize,
    /// The most recent run without its samples: this tool answers with
    /// the model, never with history.
    pub last_run: Option<RunSummary>,
    pub updated_at: Option<String>,
}

/// The `get_focus_runs` result.
#[derive(Debug, Clone, Serialize)]
pub struct RunsView {
    pub train_id: String,
    pub filter: Option<String>,
    pub total: usize,
    pub runs: Vec<FocusRun>,
}

/// The `reset_focus_model` result.
#[derive(Debug, Clone, Serialize)]
pub struct ResetView {
    pub train_id: String,
    pub dropped: Vec<String>,
    pub kept: Vec<String>,
    /// The identity fields the reset took over from the live train,
    /// empty when the record already described it.
    pub adopted: Vec<String>,
    pub model: ModelView,
}

// ---------------------------------------------------------------------------
// Train resolution
// ---------------------------------------------------------------------------

/// A train as the workflow sees it.
#[derive(Debug, Clone)]
pub struct TrainContext {
    pub train_id: String,
    pub camera_id: String,
    pub focuser_id: String,
    pub filter_wheel_id: Option<String>,
    pub filters: Option<Vec<String>>,
    pub wavelengths: BTreeMap<String, Option<f64>>,
    pub optics: Optics,
    /// Whether this is the guiding train.
    pub guiding: bool,
    /// The other trains the terminal focuser is a member of.
    pub focuser_shared_with: Vec<String>,
    /// The focuser the train's config names as its temperature sensor;
    /// `None` reads the train's own terminal focuser.
    pub temperature_sensor: Option<String>,
}

impl TrainContext {
    /// The identity a record for this train is valid at.
    #[must_use]
    pub fn facts(&self) -> TrainFacts {
        TrainFacts {
            focuser_id: Some(self.focuser_id.clone()),
            camera_id: Some(self.camera_id.clone()),
            filters: self.filters.clone(),
            optics: self.optics_identity(),
            temperature_sensor: self.temperature_sensor.clone(),
        }
    }

    /// Every optical fact the sizing reads, as `rp` reports it now.
    #[must_use]
    pub fn optics_identity(&self) -> OpticsIdentity {
        OpticsIdentity {
            focal_length_mm: self.optics.focal_length_mm,
            aperture_mm: self.optics.aperture_mm,
            obstruction_mm: self.optics.obstruction_mm,
            microns_per_step: self.optics.microns_per_step,
            pixel_size_um: self.optics.pixel_size_um,
            filter_wavelengths_nm: self.wavelengths.clone(),
        }
    }

    /// One filter's configured wavelength.
    #[must_use]
    pub fn wavelength_of(&self, filter: Option<&str>) -> Option<f64> {
        self.wavelengths.get(filter?).copied().flatten()
    }

    /// Refuse an offsets procedure on a guiding train whose terminal
    /// focuser another train also has. That train is an imaging train,
    /// since `rp` allows one guiding train, and its sweep focuses the
    /// guide path: the guide path has no focus or offsets of its own
    /// (focus-model.md § Sweeps through the guide camera).
    ///
    /// # Errors
    ///
    /// Returns [`FocusModelError::Workflow`] naming the other trains.
    pub fn check_borrowed_focuser(&self) -> Result<()> {
        if !self.guiding || self.focuser_shared_with.is_empty() {
            return Ok(());
        }
        let names = self
            .focuser_shared_with
            .iter()
            .map(|id| format!("'{id}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let (trains, sweep) = if self.focuser_shared_with.len() == 1 {
            ("train", "whose sweep focuses it")
        } else {
            ("trains", "whose sweeps focus it")
        };
        Err(FocusModelError::Workflow(format!(
            "guiding train '{}' has no focuser of its own: its terminal focuser '{}' is in \
             {trains} {names}, {sweep}",
            self.train_id, self.focuser_id
        )))
    }

    /// Check a requested filter against the wheel.
    ///
    /// # Errors
    ///
    /// Returns [`FocusModelError::Workflow`] when the train has no
    /// wheel, or the wheel does not have that filter.
    pub fn check_filter(&self, filter: &str) -> Result<()> {
        let Some(wheel) = &self.filter_wheel_id else {
            return Err(FocusModelError::Workflow(format!(
                "train '{}' has no filter wheel; do not pass filter",
                self.train_id
            )));
        };
        let names = self.filters.clone().unwrap_or_default();
        if names.iter().any(|name| name == filter) {
            return Ok(());
        }
        Err(FocusModelError::Workflow(format!(
            "filter '{filter}' is not on train '{}' (wheel '{wheel}' has: {})",
            self.train_id,
            names.join(", ")
        )))
    }
}

/// Resolve `train_id` through `rp`, with the temperature sensor its
/// config names.
///
/// # Errors
///
/// Returns [`FocusModelError::Workflow`] if the train has no terminal
/// focuser or no camera, and the `rp` error for an unknown train.
pub async fn resolve_train(
    rig: &dyn FocusRig,
    config: &Config,
    train_id: &str,
) -> Result<TrainContext> {
    let info = rig.get_train_info(train_id).await?;
    let focuser_id = info.terminal_focuser_id.ok_or_else(|| {
        FocusModelError::Workflow(format!("train '{train_id}' has no terminal focuser"))
    })?;
    let camera_id = info
        .camera_id
        .ok_or_else(|| FocusModelError::Workflow(format!("train '{train_id}' has no camera")))?;
    Ok(TrainContext {
        train_id: train_id.to_owned(),
        camera_id,
        focuser_id,
        filter_wheel_id: info.filter_wheel_id,
        filters: info.filters,
        wavelengths: info.filter_wavelengths_nm.unwrap_or_default(),
        optics: info.optics,
        guiding: info.purpose.as_deref() == Some("guiding"),
        focuser_shared_with: info.terminal_focuser_shared_with,
        temperature_sensor: config
            .trains
            .get(train_id)
            .and_then(|train| train.temperature_sensor.as_ref())
            .map(|sensor| sensor.as_str().to_owned()),
    })
}

/// How a record reads against the train right now.
pub(crate) fn model_label(record: Option<&FocusRecord>, stale: &[String]) -> String {
    match record {
        None => "empty".to_owned(),
        Some(_) if stale.is_empty() => "fresh".to_owned(),
        Some(_) => format!("stale: {}", stale.join("; ")),
    }
}

/// The record for a train and how it reads: `None` when the store has
/// none, and the stale fields when the identity moved on.
async fn load_record(
    store: &FocusStore,
    ctx: &TrainContext,
) -> Result<(Option<FocusRecord>, Vec<String>)> {
    let record = store.get(&ctx.train_id).await?;
    let stale = stale_fields(record.as_ref(), ctx);
    Ok((record, stale))
}

// ---------------------------------------------------------------------------
// The sweep adapter
// ---------------------------------------------------------------------------

/// One grid point's frames, folded into the sample the fit consumes.
struct RigSweep<'a> {
    rig: &'a dyn FocusRig,
    train_id: String,
    focuser_id: String,
    /// The training run's train lease, which every move and capture
    /// runs under.
    lease_id: Option<String>,
    train: TrainConfig,
    progress: &'a dyn Progress,
    frames: Mutex<f64>,
    total: f64,
}

/// The median of a sorted-by-value list, the lower of the two middles
/// on an even count.
fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    values.get(lower_middle(values.len())).copied()
}

fn median_u32(mut values: Vec<u32>) -> u32 {
    values.sort_unstable();
    values.get(lower_middle(values.len())).copied().unwrap_or(0)
}

/// The index of the lower of the two middles, for an even count.
pub(crate) const fn lower_middle(len: usize) -> usize {
    len.saturating_sub(1) / 2
}

#[async_trait]
impl SweepOps for RigSweep<'_> {
    async fn move_focuser(&self, position: i32) -> std::result::Result<i32, FocusModelError> {
        self.rig
            .move_focuser(&self.focuser_id, position, self.lease_id.clone())
            .await
    }

    async fn reference(&self) -> std::result::Result<ReferenceFrame, FocusModelError> {
        let frame = self
            .rig
            .capture(&self.train_id, self.train.duration, self.lease_id.clone())
            .await?;
        let measured = self
            .rig
            .measure_stars(
                &frame.document_id,
                self.train.min_area,
                self.train.max_area,
                self.train.threshold_sigma,
                None,
            )
            .await?;
        let stars = measured
            .stars
            .iter()
            .filter_map(|star| {
                star.hfr
                    .filter(|hfr| hfr.is_finite())
                    .map(|hfr| ReferenceStar {
                        x: star.x,
                        y: star.y,
                        radius: star.radius,
                        hfr,
                    })
            })
            .collect();
        Ok(ReferenceFrame {
            document_id: frame.document_id,
            stars,
        })
    }

    async fn measure(
        &self,
        list: &mut Vec<ListedStar>,
    ) -> std::result::Result<Measurement, FocusModelError> {
        let mut hfrs = Vec::new();
        let mut counts = Vec::new();
        let mut document_id = String::new();
        for _ in 0..self.train.frames_per_step.get() {
            let frame = self
                .rig
                .capture(&self.train_id, self.train.duration, self.lease_id.clone())
                .await?;
            // An empty list has nothing to measure; the frame is kept
            // all the same, so the record shows what the position saw.
            // A frame that measured no star enters neither the point's
            // HFR nor its count, so a clouded frame does not make a
            // point that measured sparse.
            if !list.is_empty() {
                let measured = self
                    .rig
                    .measure_stars(
                        &frame.document_id,
                        self.train.min_area,
                        self.train.max_area,
                        self.train.threshold_sigma,
                        Some(list.clone()),
                    )
                    .await?;
                if let Some(hfr) = measured.hfr.filter(|hfr| hfr.is_finite()) {
                    hfrs.push(hfr);
                    counts.push(measured.star_count);
                }
                // Each star where this frame saw it, or where it was last
                // seen when this frame did not measure it.
                if measured.stars.len() == list.len() {
                    *list = measured.stars.iter().map(|star| star.listed()).collect();
                }
            }
            document_id = frame.document_id;
        }
        Ok(Measurement {
            hfr: median(hfrs),
            star_count: median_u32(counts),
            document_id,
        })
    }

    fn check_cancelled(&self) -> std::result::Result<(), FocusModelError> {
        if self.rig.is_cancelled() {
            return Err(FocusModelError::Cancelled(
                "the caller cancelled the focus run".to_owned(),
            ));
        }
        Ok(())
    }

    async fn tick(&self, position: i32, measurement: &Measurement) {
        let done = {
            let mut frames = self
                .frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *frames += 1.0;
            *frames
        };
        let hfr = measurement
            .hfr
            .map_or_else(|| "no stars".to_owned(), |hfr| format!("HFR {hfr:.2}"));
        self.progress
            .tick(
                done,
                Some(self.total),
                format!("position {position}: {hfr}"),
            )
            .await;
    }

    async fn tick_reference(&self, position: i32, listed: usize) {
        let done = {
            let mut frames = self
                .frames
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *frames += 1.0;
            *frames
        };
        self.progress
            .tick(
                done,
                Some(self.total),
                format!("position {position}: reference frame, {listed} stars listed"),
            )
            .await;
    }
}

// ---------------------------------------------------------------------------
// focus_train
// ---------------------------------------------------------------------------

/// What the body needs to put back if the sweep does not succeed.
struct Guard {
    focuser_id: String,
    started_at: i32,
    guiding_paused: bool,
    /// The run's train lease, which the put-back runs under while `rp`
    /// still holds it.
    lease_id: String,
}

impl Guard {
    /// Move the focuser back and resume guiding, on the cleanup rig.
    /// Nothing here fails the call: a failed put-back is named in the
    /// error the caller already has.
    async fn put_back(&self, rig: &dyn FocusRig) -> (Option<String>, Outstanding) {
        let mut note = None;
        let mut outstanding = Outstanding::default();
        match self.restore(rig).await {
            Ok(()) => debug!(
                focuser_id = %self.focuser_id,
                position = self.started_at,
                "focuser restored to the position the call started at"
            ),
            Err(e) => {
                warn!(error = %e, "could not restore the starting position");
                note = Some(format!(
                    "the focuser could not be restored to {}: {}",
                    self.started_at,
                    e.tool_message()
                ));
            }
        }
        if self.guiding_paused {
            if let Err(e) = resume_under(rig, Some(&self.lease_id)).await {
                warn!(error = %e, "could not resume guiding after the failed sweep");
                outstanding.guiding_paused = true;
                note = Some(note.map_or_else(
                    || format!("{GUIDING_NOT_RESUMED}: {e}"),
                    |first| format!("{first}; {GUIDING_NOT_RESUMED}: {e}"),
                ));
            }
        }
        (note, outstanding)
    }
}

impl Guard {
    /// Move back to where the call found the focuser, and read it back
    /// to be sure.
    ///
    /// The read is not ceremony: the sweep's own move is often still in
    /// flight when a cancellation ends the walk, and a move `rp`
    /// abandoned part way can carry the focuser on after the put-back
    /// has landed. One more move settles it, and a focuser still
    /// somewhere else is named rather than assumed home.
    async fn restore(&self, rig: &dyn FocusRig) -> Result<()> {
        for attempt in 0..2 {
            put_back_move(rig, &self.focuser_id, self.started_at, Some(&self.lease_id)).await?;
            let seen = rig.get_focuser_position(&self.focuser_id).await?.position;
            if seen == self.started_at {
                return Ok(());
            }
            debug!(
                focuser_id = %self.focuser_id,
                seen,
                wanted = self.started_at,
                attempt,
                "the focuser did not settle where the call started; moving back again"
            );
        }
        Err(FocusModelError::Workflow(format!(
            "the focuser did not settle at {}",
            self.started_at
        )))
    }
}

/// A put-back's move, under the run's lease, and sent again without it
/// once `rp` no longer holds the lease, but not after an operator's
/// force release ([`lease::put_back_under`]).
pub(crate) async fn put_back_move(
    rig: &dyn FocusRig,
    focuser_id: &str,
    position: i32,
    lease_id: Option<&str>,
) -> Result<i32> {
    lease::put_back_under(lease_id, "the focuser's put-back", |lease_id| {
        rig.move_focuser(focuser_id, position, lease_id)
    })
    .await
}

/// A resume of the guiding a run paused, under the run's lease, and
/// sent again without it once `rp` no longer holds the lease, but not
/// after an operator's force release ([`lease::put_back_under`]).
pub(crate) async fn resume_under(rig: &dyn FocusRig, lease_id: Option<&str>) -> Result<()> {
    lease::put_back_under(lease_id, "the guiding resume", |lease_id| {
        rig.resume_guiding(lease_id)
    })
    .await
}

/// The state a sweep starts from: where the focuser is, how warm, and
/// what it may not leave.
struct StartState {
    position: FocuserPosition,
    temperature_c: Option<f64>,
    filter: Option<String>,
}

/// Read the focuser and the wheel before anything moves.
async fn read_start(rig: &dyn FocusRig, ctx: &TrainContext) -> Result<StartState> {
    let position = rig.get_focuser_position(&ctx.focuser_id).await?;
    let temperature_c = read_temperature(rig, ctx).await?;
    let filter = match &ctx.filter_wheel_id {
        Some(wheel) => rig.get_filter(wheel).await?,
        None => None,
    };
    Ok(StartState {
        position,
        temperature_c,
        filter,
    })
}

/// The train's temperature, from the one probe every reading of it
/// comes from (focus-model.md § The temperature source): the train's
/// own focuser, or the stand-in its config names where that focuser
/// has none.
///
/// The temperature is an optional term of the prediction, so a probe
/// that is missing, or that just hiccupped, is a sweep without a
/// temperature correction, not a failed call. A failed read of the
/// train's own focuser is no reading at all: it cannot tell a focuser
/// without a probe from one with a probe, and only the first may stand
/// a sensor in.
///
/// # Errors
///
/// A cancellation, and [`FocusModelError::Workflow`] for a stand-in
/// named on a train whose own focuser reports a temperature: a session
/// refocuses on that focuser's readings, and a stand-in would put its
/// baseline on another sensor.
async fn read_temperature(rig: &dyn FocusRig, ctx: &TrainContext) -> Result<Option<f64>> {
    let own = match rig.get_focuser_temperature(&ctx.focuser_id).await {
        Ok(reading) => reading,
        Err(e) if e.is_cancelled() => return Err(e),
        Err(e) => {
            debug!(error = %e, "the focuser reported no temperature; predicting without it");
            return Ok(None);
        }
    };
    let Some(sensor) = &ctx.temperature_sensor else {
        return Ok(own);
    };
    if let Some(reading) = own {
        return Err(FocusModelError::Workflow(format!(
            "train '{train}' names temperature_sensor '{sensor}', but its own focuser \
             '{focuser}' reports a temperature ({reading:.1} °C): a session refocuses on that \
             focuser's readings, so a stand-in would put its baseline on another sensor; remove \
             trains.{train}.temperature_sensor from focus-model.json",
            train = ctx.train_id,
            focuser = ctx.focuser_id,
        )));
    }
    match rig.get_focuser_temperature(sensor).await {
        Ok(reading) => {
            debug!(
                temperature_sensor = %sensor,
                temperature_c = ?reading,
                "the train's focuser has no probe; read the stand-in"
            );
            Ok(reading)
        }
        Err(e) if e.is_cancelled() => Err(e),
        Err(e) if names_unknown_focuser(&e, sensor) => Err(FocusModelError::Workflow(format!(
            "train '{train}' names temperature_sensor '{sensor}', which rp does not know \
                 ({message}); name a focuser in rp's config, or remove \
                 trains.{train}.temperature_sensor from focus-model.json",
            train = ctx.train_id,
            message = e.tool_message(),
        ))),
        Err(e) => {
            warn!(
                error = %e,
                temperature_sensor = %sensor,
                "the stand-in reported no temperature; predicting without it"
            );
            Ok(None)
        }
    }
}

/// Refuse a stand-in temperature sensor a sweep would refuse, before a
/// write takes it into the record's identity: a record that carries
/// one would read fresh while every sweep refuses, and go stale again
/// once the config is put right. Reads the probes only when the train
/// names a stand-in.
async fn check_temperature_sensor(rig: &dyn FocusRig, ctx: &TrainContext) -> Result<()> {
    if ctx.temperature_sensor.is_some() {
        read_temperature(rig, ctx).await?;
    }
    Ok(())
}

/// Whether `rp` refused a call because it knows no focuser `focuser_id`
/// (rp.md § Built-in Tools names the phrase). A stand-in that names
/// one is a mistyped config, which would otherwise read as a missing
/// probe on every sweep.
fn names_unknown_focuser(error: &FocusModelError, focuser_id: &str) -> bool {
    matches!(error, FocusModelError::ToolCall(message)
        if message.contains(&format!("focuser not found: {focuser_id}")))
}

/// Pause guide corrections when the focuser is guide-coupled and the
/// guider reports an active loop.
///
/// The coupling is read first, and a plan that cannot be read fails
/// the call: it is the only thing that says whether the guiding train
/// shares this focuser, and sweeping one it does share while
/// corrections run is what the handshake exists to prevent. A failed
/// guider read is the documented skip; a failed plan read is not.
async fn pause_for_sweep(rig: &dyn FocusRig, ctx: &TrainContext, lease_id: &str) -> Result<bool> {
    let plan = rig.get_refocus_plan(&ctx.train_id).await?;
    pause_if_coupled(rig, plan.guide_coupled, lease_id).await
}

/// The handshake itself, for a coupling the caller has already read.
/// The pause carries the run's lease, which it keeps alive.
async fn pause_if_coupled(rig: &dyn FocusRig, guide_coupled: bool, lease_id: &str) -> Result<bool> {
    if !guide_coupled {
        return Ok(false);
    }
    match rig.guiding_active().await {
        Ok(true) => {}
        Ok(false) => {
            debug!("the guider reports no active loop; skipping the handshake");
            return Ok(false);
        }
        // The caller giving up is not a guider that could not be
        // read: it ends the call here rather than moving anything.
        Err(e) if e.is_cancelled() => return Err(e),
        Err(e) => {
            warn!(error = %e, "the guider stats could not be read; skipping the handshake");
            return Ok(false);
        }
    }
    rig.pause_guiding(Some(lease_id.to_owned())).await?;
    Ok(true)
}

/// The sweep parameters for one train, from its config and the plan.
fn sweep_params(train: &TrainConfig, plan: &SweepPlan, start: &FocuserPosition) -> SweepParams {
    SweepParams {
        step_size: plan.step_size,
        half_width: plan.half_width,
        min_fit_points: train.min_fit_points.get(),
        min_fit_r_squared: train.min_fit_r_squared.map(MinFitRSquared::get),
        confirmation_tolerance: train.confirmation_tolerance.get(),
        max_attempts: train.max_attempts.get(),
        direction: start.direction(),
        min_position: start.min_position,
        max_position: start.max_position,
        short: None,
    }
}

/// The smallest prediction move worth making: half a critical focus
/// zone when the optics know one, the configured floor otherwise.
///
/// The half zone is rounded up: a move of whole steps is shorter than
/// half a zone exactly when it is shorter than that half rounded up,
/// so the prediction's `<` against it skips every move inside the zone
/// and none outside. The zone is worked to a millionth of a step
/// ([`crate::sizing`]), so no floating-point residue rounds it up a
/// step further.
fn min_prediction_move(config: &Config, plan: &SweepPlan) -> i32 {
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "`f64` to `i32` has no total spelling; `as` saturates at the rails and the max below lifts a zero or NaN to the configured floor"
    )]
    let half_cfz = plan
        .cfz_steps
        .map_or(0, |steps| (steps / 2.0).ceil() as i32);
    half_cfz.max(config.min_prediction_move.get())
}

/// The record a run is written into: the held one, or a fresh record
/// when the identity moved on. Either way it leaves carrying the
/// train's optics, the held record's filled in where it lacked them.
pub(crate) fn record_for_write(
    record: Option<FocusRecord>,
    stale: &[String],
    ctx: &TrainContext,
) -> (FocusRecord, bool) {
    let (mut record, was_reset) = match record {
        Some(record) if stale.is_empty() => (record, false),
        Some(_) | None => (
            FocusRecord {
                temperature_sensor: ctx.temperature_sensor.clone(),
                ..FocusRecord::new(
                    &ctx.train_id,
                    Some(&ctx.focuser_id),
                    Some(&ctx.camera_id),
                    ctx.filters.clone(),
                )
            },
            !stale.is_empty(),
        ),
    };
    record.fill_in_optics(&ctx.optics_identity());
    (record, was_reset)
}

/// Append `run` to the train's record and report what the store did.
///
/// The record is re-read inside the store's write lock rather than
/// reused from the one the call loaded before its sweep: minutes pass
/// between the two, and another call's run must not be overwritten.
async fn record_run(
    store: &FocusStore,
    config: &Config,
    ctx: &TrainContext,
    run: FocusRun,
) -> Result<(Recorded, String)> {
    log_run_ended(&ctx.train_id, &run);
    let last_good_updated = run.last_good().is_some();
    let kept = config.runs_kept.get();
    let (record, model) = store
        .update(&ctx.train_id, move |held| {
            let was_empty = held.is_none();
            let stale = stale_fields(held.as_ref(), ctx);
            let (mut record, was_reset) = record_for_write(held, &stale, ctx);
            record.push_run(run, kept);
            let model = if was_empty {
                "empty".to_owned()
            } else if was_reset {
                format!("reset: {}", stale.join("; "))
            } else if stale.is_empty() {
                "fresh".to_owned()
            } else {
                format!("stale: {}", stale.join("; "))
            };
            Ok::<_, FocusModelError>((record, model))
        })
        .await?;
    Ok((
        Recorded {
            last_good_updated,
            runs: record.runs.len(),
            error: None,
        },
        model,
    ))
}

/// The `info` line every run leaves as it is recorded, whatever ended
/// it: how, where it left the focuser, and what the confirmation frame
/// said — the closing pair to the `focusing` line, for a log kept at
/// `info`.
fn log_run_ended(train_id: &str, run: &FocusRun) {
    let outcome = run.outcome.as_str();
    let confirmation = run.confirmation.as_ref();
    let confirmation_position = confirmation.map(|frame| frame.position);
    let confirmation_hfr = confirmation.and_then(|frame| frame.hfr);
    let confirmation_stars = confirmation.map(|frame| frame.star_count);
    let verdict = confirmation.map(|frame| {
        frame
            .rejected
            .map_or("accepted", ConfirmationRejection::as_str)
    });
    let fallback = run
        .short
        .as_ref()
        .and_then(|short| short.fallback)
        .map(ShortFallback::as_str);
    info!(
        train_id,
        filter = ?run.filter,
        outcome,
        method = run.method.as_str(),
        short_fallback = ?fallback,
        position = ?run.position,
        hfr = ?run.hfr,
        best_position = ?run.best_position,
        fit_r_squared = ?run.fit_r_squared,
        attempts = ?run.attempts,
        confirmation_position = ?confirmation_position,
        confirmation_hfr = ?confirmation_hfr,
        confirmation_stars = ?confirmation_stars,
        confirmation = ?verdict,
        error = ?run.error,
        "focus run ended"
    );
}

/// How a held record reads against the live train, as messages.
pub(crate) fn stale_fields(record: Option<&FocusRecord>, ctx: &TrainContext) -> Vec<String> {
    record.map_or_else(Vec::new, |record| {
        record
            .stale_fields(&ctx.facts())
            .iter()
            .map(ToString::to_string)
            .collect()
    })
}

/// The sweep's filter: the argument when given, else what the wheel
/// reports now.
fn sweep_filter(
    ctx: &TrainContext,
    params: &FocusTrainParams,
    start: &StartState,
) -> Result<Option<String>> {
    match &params.filter {
        Some(filter) => {
            ctx.check_filter(filter)?;
            Ok(Some(filter.clone()))
        }
        None => Ok(start.filter.clone()),
    }
}

/// The services one focus call reads, writes and puts back through.
#[derive(Clone, Copy)]
pub(crate) struct Session<'a> {
    pub(crate) rig: Rig<'a>,
    pub(crate) store: &'a FocusStore,
    pub(crate) config: &'a Config,
}

/// Who owns the guiding handshake around a sweep.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Guiding<'a> {
    /// This call pauses before its own first move and resumes after
    /// its last one.
    Own,
    /// A walk's: its first sweep pauses before its first move, and the
    /// walk holds that pause across every step and resumes it after
    /// the last.
    Walk(&'a WalkPause),
}

/// A walk's guiding pause, taken by its first sweep (focus-model.md
/// § Guiding).
#[derive(Debug, Default)]
pub(crate) struct WalkPause {
    /// Whether a step of the walk moves a focuser the guiding train
    /// shares.
    coupled: bool,
    state: Mutex<PauseState>,
}

#[derive(Debug, Default, Clone, Copy)]
struct PauseState {
    /// The handshake has run.
    asked: bool,
    /// It paused the guider.
    paused: bool,
}

impl WalkPause {
    fn new(coupled: bool) -> Self {
        Self {
            coupled,
            state: Mutex::new(PauseState::default()),
        }
    }

    fn read(&self) -> PauseState {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the walk paused the guider.
    fn paused(&self) -> bool {
        self.read().paused
    }

    /// Pause before the walk's first move, once: later sweeps find the
    /// pause the first one took.
    async fn take(&self, rig: &dyn FocusRig, lease_id: &str) -> Result<bool> {
        let state = self.read();
        if state.asked {
            return Ok(state.paused);
        }
        let paused = pause_if_coupled(rig, self.coupled, lease_id).await?;
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = PauseState {
            asked: true,
            paused,
        };
        Ok(paused)
    }
}

/// What a sweep could not undo before it returned.
///
/// Every exit of a sweep resumes the guiding it paused; this says
/// when none of them could, so a caller running several sweeps knows
/// a pause is outstanding without reading the failure's prose for a
/// phrase.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Outstanding {
    /// Guiding is still paused: this sweep paused it and every
    /// attempt to resume failed.
    pub(crate) guiding_paused: bool,
}

/// One train's sweep: prepare, approach, walk, record. Every exit past
/// the preparation puts the focuser back and writes the run, whether
/// the sweep fitted, the rig failed or the caller cancelled.
pub(crate) async fn focus_one(
    session: Session<'_>,
    params: &FocusTrainParams,
    progress: &dyn Progress,
    (guiding, lease_id, stop): (Guiding<'_>, &str, Option<&GuideStop>),
    outstanding: &mut Outstanding,
    short: Short,
) -> Result<FocusTrainOutcome> {
    let prepared = prepare(session.rig.active, session.store, session.config, params).await?;
    // The run exists before the handshake: a guider that will not
    // pause, a focuser that refuses the predicted start and a sweep
    // that fails to fit are all failed runs, and the history is where
    // the morning after reads them.
    let run_base = FocusRun::new(
        now_rfc3339(),
        prepared.filter.clone(),
        RunOutcome::Error,
        prepared.plan.step_size,
        prepared.plan.half_width,
        prepared.plan.source,
    );
    // A focuser parked outside its configured travel cannot be put
    // back where the call found it — `rp` would refuse the move — so
    // the call is refused before it starts rather than after.
    if let Err(e) = within_travel(&prepared.start.position) {
        return Err(refuse(session, &prepared, run_base, e).await);
    }
    // And the grid itself, around the centre the sweep will use: a
    // grid too wide or clamped too small is an error before any
    // motion, which it would not be if `run_sweep` found out after
    // the move to the predicted start.
    let mut params = sweep_params(&prepared.train, &prepared.plan, &prepared.start.position);
    if short == Short::Try && prepared.prediction.start.is_some() {
        params.short = Some(ShortFocus::for_half_width(
            params.half_width,
            prepared.plan.predicted_slope,
        ));
    }
    if let Err(failure) = check_grid(planned_centre(&prepared), params) {
        let e = FocusModelError::Sweep(failure.to_string());
        return Err(refuse(session, &prepared, run_base, e).await);
    }
    // The walk or the procedure this sweep is one of holds the lease.
    sweep_prepared(
        session,
        prepared,
        run_base,
        Under {
            params,
            guiding,
            lease_id,
            stop,
        },
        progress,
        outstanding,
    )
    .await
}

/// Whether a sweep tries the short focus at a predicted start first:
/// `focus_train`'s steps do, `determine_filter_offsets`' sweeps never
/// (focus-model.md § The short focus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Short {
    Try,
    Never,
}

/// What a prepared sweep runs under: its grid, who owns the guiding
/// handshake, and the run's train lease.
#[derive(Clone, Copy)]
struct Under<'a> {
    params: SweepParams,
    guiding: Guiding<'a>,
    lease_id: &'a str,
    /// Set on a sweep through the guide camera: the guider is stopped
    /// before its first move.
    stop: Option<&'a GuideStop>,
}

/// The sweep after its refusals and its lease: the handshake, the
/// approach, the walk, and the put-back and record on every exit.
async fn sweep_prepared(
    session: Session<'_>,
    prepared: Prepared,
    run_base: FocusRun,
    under: Under<'_>,
    progress: &dyn Progress,
    outstanding: &mut Outstanding,
) -> Result<FocusTrainOutcome> {
    let Under {
        params,
        guiding,
        lease_id,
        stop,
    } = under;
    // A sweep through the guide camera stops the guider after its
    // refusals and before its first move: nothing has moved yet, so a
    // read or a stop that fails leaves only the attempt to record.
    if let Some(stop) = stop {
        if let Err(e) = stop.stop_guider(session.rig.active, lease_id).await {
            return Err(refuse(session, &prepared, run_base, e).await);
        }
    }
    let guiding_paused = match guiding {
        Guiding::Own => match pause_for_sweep(session.rig.active, &prepared.ctx, lease_id).await {
            Ok(paused) => paused,
            // Nothing has moved and nothing was paused, so there is
            // nothing to put back — only the attempt to record.
            Err(e) => return Err(refuse(session, &prepared, run_base, e).await),
        },
        Guiding::Walk(pause) => match pause.take(session.rig.active, lease_id).await {
            Ok(paused) => paused,
            Err(e) => return Err(refuse(session, &prepared, run_base, e).await),
        },
    };
    let guard = Guard {
        focuser_id: prepared.ctx.focuser_id.clone(),
        started_at: prepared.start.position.position,
        guiding_paused: guiding_paused && matches!(guiding, Guiding::Own),
        lease_id: lease_id.to_owned(),
    };

    let centre = match approach(session.rig, &prepared, lease_id).await {
        Ok(centre) => centre,
        Err(e) => return Err(abandon(session, &guard, &prepared, run_base, e, outstanding).await),
    };

    let sweeper = RigSweep {
        rig: session.rig.active,
        train_id: prepared.ctx.train_id.clone(),
        focuser_id: prepared.ctx.focuser_id.clone(),
        lease_id: Some(lease_id.to_owned()),
        train: prepared.train.clone(),
        progress,
        frames: Mutex::new(0.0),
        // The grid this sweep will actually walk, bounds included,
        // the reference frame before it and the confirmation frame
        // after it — or, when it tries the short focus, that focus's
        // reference frame, two wings and confirmation. A retry walks
        // another grid, and a short focus that gives way walks its, and
        // both push progress past the total, which is what a repeated
        // sweep looks like from outside.
        total: if params.short.is_some() {
            4.0
        } else {
            f64::from(grid_length(centre, params).saturating_add(2))
        },
    };
    match run_sweep(&sweeper, centre, params).await {
        Ok(outcome) => {
            let finished = finish_success(session, &guard, prepared, run_base, &outcome).await;
            // The one exit with no put-back: a sweep that focused and
            // then could not resume fails on that resume and nothing
            // else, so its error is the pause it left behind.
            outstanding.guiding_paused |= finished.is_err() && guard.guiding_paused;
            finished
        }
        Err(failure) => {
            let mut run = run_base;
            run.temperature_c = prepared.start.temperature_c;
            run.prediction = Some(prepared.prediction.clone());
            let error = failure_error(&failure, &mut run, &prepared.prediction);
            Err(put_back_and_record(session, &guard, &prepared.ctx, run, error, outstanding).await)
        }
    }
}

/// The trains a run's own lease names: its train, and every other
/// train its terminal focuser is a member of, the guiding train among
/// them when the run may pause guiding (focus-model.md § The run's
/// lease).
pub(crate) fn run_trains(ctx: &TrainContext) -> Vec<String> {
    let mut trains = vec![ctx.train_id.clone()];
    for train_id in &ctx.focuser_shared_with {
        if !trains.contains(train_id) {
            trains.push(train_id.clone());
        }
    }
    trains
}

/// Take a train lease of the run's own on `train_ids`, claiming the
/// mount, under a fresh id.
///
/// An acquire that fails is released all the same: one the caller gave
/// up on may have been granted after it stopped waiting.
pub(crate) async fn take_lease(rig: Rig<'_>, train_ids: Vec<String>) -> Result<String> {
    let lease_id = lease::fresh_id();
    debug!(lease_id = %lease_id, trains = ?train_ids, "taking the run's train lease");
    if let Err(e) = rig.active.acquire_train_lease(&lease_id, train_ids).await {
        release_lease(rig.cleanup, &lease_id).await;
        return Err(e);
    }
    Ok(lease_id)
}

/// Release a lease of the run's own, on the cleanup rig. A release
/// that fails is logged, not raised: the lease ends on its own one idle
/// window after its last call.
pub(crate) async fn release_lease(rig: &dyn FocusRig, lease_id: &str) {
    match rig.release_train_lease(lease_id).await {
        Ok(released) => debug!(lease_id, released, "released the train lease"),
        Err(e) => warn!(
            lease_id,
            error = %e,
            "could not release the train lease; it ends one idle window after its last call"
        ),
    }
}

/// Where the sweep will be centred: the prediction when there is one
/// worth moving to, otherwise where the focuser already is.
const fn planned_centre(prepared: &Prepared) -> i32 {
    match (prepared.prediction.moved, prepared.prediction.start) {
        (true, Some(start)) => start,
        _ => prepared.start.position.position,
    }
}

/// Whether the put-back could reach the position the call started at.
///
/// A bound tightened under a focuser that is already past it makes the
/// starting position unreachable: the sweep's grid clamps into range,
/// and the move back does not.
pub(crate) fn within_travel(position: &FocuserPosition) -> Result<()> {
    if position.bounds().contains(position.position) {
        return Ok(());
    }
    Err(FocusModelError::Workflow(format!(
        "the focuser is at {}, outside its configured travel {}; nothing was moved",
        position.position,
        position.bounds().describe()
    )))
}

/// Move to the predicted start and put the requested filter in the
/// path: everything between the reads and the walk.
async fn approach(rig: Rig<'_>, prepared: &Prepared, lease_id: &str) -> Result<i32> {
    let ctx = &prepared.ctx;
    let centre = match (prepared.prediction.moved, prepared.prediction.start) {
        (true, Some(start)) => {
            rig.active
                .move_focuser(&ctx.focuser_id, start, Some(lease_id.to_owned()))
                .await?
        }
        _ => prepared.start.position.position,
    };
    if let (Some(wheel), Some(name)) = (&ctx.filter_wheel_id, prepared.filter.as_deref()) {
        if prepared.start.filter.as_deref() != Some(name) {
            rig.active
                .set_filter(wheel, name, Some(lease_id.to_owned()))
                .await?;
        }
    }
    Ok(centre)
}

/// A sweep that produced a position: resume guiding, record the run,
/// answer. A resume that fails is the caller's error, but the run is
/// recorded first — the focus happened and the model learns from it.
async fn finish_success(
    session: Session<'_>,
    guard: &Guard,
    prepared: Prepared,
    run_base: FocusRun,
    outcome: &SweepOutcome,
) -> Result<FocusTrainOutcome> {
    let mut run = run_base.with_outcome(outcome);
    run.temperature_c = prepared.start.temperature_c;
    run.prediction = Some(prepared.prediction.clone());
    let resumed = resume_after(session.rig, guard, outcome.position).await;
    if let Err(e) = &resumed {
        run.error = Some(e.tool_message());
    }
    let recorded = record_run(session.store, session.config, &prepared.ctx, run).await;
    // The guider outranks the store: corrections left paused is what
    // the caller has to act on tonight, a write that failed is what
    // the log is for.
    if let Err(resume) = resumed {
        if let Err(e) = recorded {
            warn!(train_id = %prepared.ctx.train_id, error = %e, "the run could not be recorded either");
        }
        return Err(resume);
    }
    let (recorded, model) = recorded_or_not(recorded, &prepared.ctx.train_id);
    Ok(succeeded(
        Completed {
            ctx: prepared.ctx,
            filter: prepared.filter,
            prediction: prepared.prediction,
            plan: prepared.plan,
            temperature_c: prepared.start.temperature_c,
            guiding_paused: guard.guiding_paused,
        },
        outcome,
        recorded,
        model,
    ))
}

/// What a successful call reports when the store could not take its
/// run: the focus stands — the focuser is at it — and the record does
/// not. Failing the call over this would have `rp` emit `focus_failed`
/// for a train that is in focus, and a document retry a sweep that
/// worked.
fn recorded_or_not(written: Result<(Recorded, String)>, train_id: &str) -> (Recorded, String) {
    match written {
        Ok(both) => both,
        Err(e) => {
            warn!(
                train_id,
                error = %e,
                "the run could not be recorded; the focus itself stands"
            );
            (
                Recorded {
                    last_good_updated: false,
                    runs: 0,
                    error: Some(e.tool_message()),
                },
                "unrecorded".to_owned(),
            )
        }
    }
}

/// Resume the guiding this call paused, on the cleanup rig: a
/// cancellation arriving after the last frame must not cancel the
/// resume with it.
async fn resume_after(rig: Rig<'_>, guard: &Guard, position: i32) -> Result<()> {
    if !guard.guiding_paused {
        return Ok(());
    }
    // A rig left with corrections paused is a rig-state failure, the
    // same class as a put-back that did not land: anything that would
    // drive it again must stop rather than sweep through it. The
    // variant sets the class and not the text: `tool_message` returns
    // a `ToolCall`'s message bare, as it does a `Workflow`'s.
    resume_under(rig.cleanup, Some(&guard.lease_id))
        .await
        .map_err(|e| {
            FocusModelError::ToolCall(format!(
                "the sweep finished at {position} but {GUIDING_NOT_RESUMED}: {}",
                e.tool_message()
            ))
        })
}

/// A call that failed before the sweep: mark the run, put back, record.
async fn abandon(
    session: Session<'_>,
    guard: &Guard,
    prepared: &Prepared,
    run: FocusRun,
    error: FocusModelError,
    outstanding: &mut Outstanding,
) -> FocusModelError {
    let run = mark_failed(run, &error, prepared);
    put_back_and_record(session, guard, &prepared.ctx, run, error, outstanding).await
}

/// A call that failed before anything moved: nothing to put back, but
/// the attempt still belongs in the history.
async fn refuse(
    session: Session<'_>,
    prepared: &Prepared,
    run: FocusRun,
    error: FocusModelError,
) -> FocusModelError {
    let run = mark_failed(run, &error, prepared);
    let note = record_failure(session, &prepared.ctx, run).await;
    append_store_note(error, note)
}

/// Stamp a failure onto the run the call will be remembered by.
fn mark_failed(mut run: FocusRun, error: &FocusModelError, prepared: &Prepared) -> FocusRun {
    run.outcome = if error.is_cancelled() {
        RunOutcome::Cancelled
    } else {
        RunOutcome::Error
    };
    run.error = Some(error.tool_message());
    run.temperature_c = prepared.start.temperature_c;
    run.prediction = Some(prepared.prediction.clone());
    run
}

/// The marker a guiding resume that did not land carries into the
/// error the caller reads. A sweep that focused and then could not
/// resume takes the one exit with no put-back to undo its pause, so
/// this is what tells a caller running several sweeps that a pause is
/// still outstanding.
pub(crate) const GUIDING_NOT_RESUMED: &str = "guiding could not be resumed";

/// The marker a run the store refused carries into the error the
/// caller reads, so a caller running several sweeps can count the
/// sweeps missing from the history without parsing the rest of it.
pub(crate) const RUN_NOT_RECORDED: &str = "the run could not be recorded";

/// Write a failed run and say whether it landed. The caller is
/// already holding the failure it needs to read, so a store that
/// cannot take the run is named after that failure rather than
/// substituted for it — and named at all, because a run missing from
/// the history is what the morning after cannot see.
async fn record_failure(session: Session<'_>, ctx: &TrainContext, run: FocusRun) -> Option<String> {
    match record_run(session.store, session.config, ctx, run).await {
        Ok(_) => None,
        Err(e) => {
            warn!(train_id = %ctx.train_id, error = %e, "the failed run could not be recorded");
            Some(format!("{RUN_NOT_RECORDED}: {}", e.tool_message()))
        }
    }
}

/// Name a run the store would not take beside the failure that is
/// already on its way out, keeping that failure's kind: a store that
/// refused a write says nothing about the rig.
pub(crate) fn append_store_note(error: FocusModelError, note: Option<String>) -> FocusModelError {
    let Some(note) = note else { return error };
    match error {
        FocusModelError::Cancelled(reason) => {
            FocusModelError::Cancelled(format!("{reason}; {note}"))
        }
        FocusModelError::ToolCall(message) => {
            FocusModelError::ToolCall(format!("{message}; {note}"))
        }
        FocusModelError::Sweep(message) => FocusModelError::Sweep(format!("{message}; {note}")),
        other => FocusModelError::Workflow(format!("{}; {note}", other.tool_message())),
    }
}

/// Put the focuser back, record the failed run and hand the failure to
/// the caller. A store that cannot take the run is logged, never
/// substituted for the failure the caller is waiting to read.
async fn put_back_and_record(
    session: Session<'_>,
    guard: &Guard,
    ctx: &TrainContext,
    run: FocusRun,
    error: FocusModelError,
    outstanding: &mut Outstanding,
) -> FocusModelError {
    let (note, left) = guard.put_back(session.rig.cleanup).await;
    outstanding.guiding_paused |= left.guiding_paused;
    let store_note = record_failure(session, ctx, run).await;
    append_note(append_store_note(error, store_note), note)
}

/// What the call resolved before anything moved.
struct Prepared {
    ctx: TrainContext,
    start: StartState,
    filter: Option<String>,
    train: TrainConfig,
    plan: SweepPlan,
    prediction: Prediction,
}

/// Resolve the train, read the rig, load the record, size the sweep
/// and predict its start. Reads only: nothing here moves.
async fn prepare(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    params: &FocusTrainParams,
) -> Result<Prepared> {
    let ctx = resolve_train(rig, config, &params.train_id).await?;
    let start = read_start(rig, &ctx).await?;
    let filter = sweep_filter(&ctx, params, &start)?;
    let (record, stale) = load_record(store, &ctx).await?;
    let usable = record.as_ref().filter(|_| stale.is_empty());

    let train = config.train(&ctx.train_id);
    let plan = plan_sweep(
        &ctx.train_id,
        &ctx.optics,
        &train,
        &config.sweep,
        ctx.wavelength_of(filter.as_deref()),
        usable
            .and_then(|record| record.last_good_for(filter.as_deref()))
            .map(|entry| entry.hfr),
    )?;
    let prediction = predict(
        usable,
        filter.as_deref(),
        start.position.position,
        start.temperature_c,
        start.position.bounds(),
        min_prediction_move(config, &plan),
    );

    info!(
        train_id = %ctx.train_id,
        focuser_id = %ctx.focuser_id,
        filter = ?filter,
        step_size = plan.step_size,
        half_width = plan.half_width,
        source = ?plan.source,
        predicted_start = ?prediction.start,
        "focusing"
    );

    Ok(Prepared {
        ctx,
        start,
        filter,
        train,
        plan,
        prediction,
    })
}

/// What the call knew before the sweep, carried into its result.
struct Completed {
    ctx: TrainContext,
    filter: Option<String>,
    prediction: Prediction,
    plan: SweepPlan,
    temperature_c: Option<f64>,
    guiding_paused: bool,
}

/// The result of a sweep that produced a position.
fn succeeded(
    call: Completed,
    outcome: &SweepOutcome,
    recorded: Recorded,
    model: String,
) -> FocusTrainOutcome {
    FocusTrainOutcome {
        train_id: call.ctx.train_id,
        filter: call.filter,
        prediction: call.prediction,
        sweep: call.plan,
        method: outcome.method(),
        short: outcome.short.clone(),
        position: outcome.position,
        hfr: outcome.hfr,
        best_position: outcome.best_position,
        best_hfr: outcome.best_hfr,
        confirmed: outcome.confirmed,
        fit_r_squared: outcome.fit_r_squared,
        samples_used: outcome.samples_used,
        attempts: outcome.attempts,
        wing_slope: outcome.wing_slope,
        attempts_log: outcome.attempts_log.clone(),
        reference: outcome.reference.clone(),
        confirmation: outcome.confirmation.clone(),
        curve_points: outcome.curve_points.clone(),
        temperature_c: call.temperature_c,
        guiding_paused: call.guiding_paused,
        guiding_stopped: false,
        recentred: None,
        recorded,
        model,
        steps: Vec::new(),
        camera_id: call.ctx.camera_id,
    }
}

/// Fold the sweep's failure into the run being recorded and the error
/// the caller sees.
fn failure_error(
    failure: &SweepFailure,
    run: &mut FocusRun,
    prediction: &Prediction,
) -> FocusModelError {
    match failure {
        SweepFailure::Fit {
            error,
            attempts,
            attempts_log,
            reference,
            curve_points,
            short,
        } => {
            run.short = short.as_deref().cloned();
            run.outcome = match error.outcome() {
                FitOutcome::MonotonicCurve => RunOutcome::MonotonicCurve,
                FitOutcome::NotEnoughStars => RunOutcome::NotEnoughStars,
                FitOutcome::PoorFit => RunOutcome::PoorFit,
            };
            run.fit_r_squared = error.fit_r_squared();
            run.attempts = Some(*attempts);
            run.attempts_log.clone_from(attempts_log);
            run.reference.clone_from(reference);
            run.curve_points.clone_from(curve_points);
            let log = serde_json::to_string(attempts_log).unwrap_or_else(|_| "[]".to_owned());
            let points = serde_json::to_string(curve_points).unwrap_or_else(|_| "[]".to_owned());
            let prediction_json =
                serde_json::to_string(prediction).unwrap_or_else(|_| "null".to_owned());
            run.error = Some(error.to_string());
            // `curve_points` stays the last field the sweep writes: a
            // consumer reads one JSON array from the start of what
            // follows it, since a put-back or record note may come after.
            FocusModelError::Sweep(format!(
                "{error}; attempts: {attempts}; attempts_log: {log}; \
                 prediction: {prediction_json}; curve_points: {points}"
            ))
        }
        SweepFailure::Grid(message) => {
            run.outcome = RunOutcome::Error;
            run.error = Some(message.clone());
            FocusModelError::Sweep(message.clone())
        }
        SweepFailure::Rig {
            error,
            attempts_log,
            reference,
            fit,
            curve_points,
            short,
        } => {
            run.short = short.as_deref().cloned();
            run.outcome = if error.is_cancelled() {
                RunOutcome::Cancelled
            } else {
                RunOutcome::Error
            };
            run.error = Some(error.tool_message());
            run.attempts_log.clone_from(attempts_log);
            run.reference.clone_from(reference);
            if let Some(fit) = fit.as_deref() {
                run.best_position = Some(fit.best_position);
                run.best_hfr = Some(fit.best_hfr);
                run.fit_r_squared = Some(fit.fit_r_squared);
                run.samples_used = Some(fit.samples_used);
                run.attempts = Some(fit.attempts);
                run.wing_slope = fit.wing_slope;
                run.confirmation.clone_from(&fit.confirmation);
            }
            run.curve_points.clone_from(curve_points);
            // The kind survives the fold: a caller running several
            // sweeps tells a cancellation and a failed device from a
            // fit that did not hold. The text is the same either way.
            match &**error {
                FocusModelError::Cancelled(reason) => FocusModelError::Cancelled(reason.clone()),
                other => FocusModelError::ToolCall(other.tool_message()),
            }
        }
    }
}

/// Name a failed put-back, or a resume that did not land, beside the
/// error that caused it.
pub(crate) fn append_note(error: FocusModelError, note: Option<String>) -> FocusModelError {
    let Some(note) = note else { return error };
    // The note says the rig was left where the call did not mean to
    // leave it: a put-back that did not land, or corrections still
    // paused. For anything that would drive the rig again that is a
    // device failure whatever ended the call, so the kind says so
    // unless the caller cancelled. The text is the same either way —
    // `tool_message` reads a tool-call failure and a workflow error
    // alike — so no caller sees a different message for it.
    match error {
        FocusModelError::Cancelled(reason) => {
            FocusModelError::Cancelled(format!("{reason}; {note}"))
        }
        other => FocusModelError::ToolCall(format!("{}; {note}", other.tool_message())),
    }
}

// ---------------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------------

/// Walk `rp`'s refocus plan for the train: a full capture sweep per
/// step, each of that step's focuser through its run train's camera
/// (focus-model.md § `focus_train`).
///
/// One guiding pause covers every step through an imaging camera — the
/// steps move the same shared focuser, and resuming between them would
/// let corrections run into the next sweep. Before the first step
/// through the guide camera the walk stops whatever the guider runs on
/// it, which releases that pause; after the walk it re-centres the
/// target and starts guiding again when it stopped a run.
///
/// # Errors
///
/// Returns the plan's own error, a [`FocusModelError::Workflow`] for a
/// plan with no step or with a step this provider cannot sweep, and the
/// first failing step's error with that step's focuser put back; the
/// steps before it completed and are left where they focused. A
/// re-centre or a start of guiding that fails is named after it.
pub async fn focus_train(
    rig: Rig<'_>,
    store: &FocusStore,
    config: &Config,
    params: &FocusTrainParams,
    progress: &dyn Progress,
) -> Result<FocusTrainOutcome> {
    let session = Session { rig, store, config };
    let plan = rig.active.get_refocus_plan(&params.train_id).await?;
    if plan.steps.is_empty() {
        return Err(no_step(&params.train_id));
    }
    let walk = check_steps(rig.active, &params.train_id, &plan).await?;
    check_walk_filter(&params.train_id, params.filter.as_deref(), &walk)?;
    // One lease for the whole walk, taken once the refusals that need
    // no device are behind it.
    let own = match params.lease_id {
        Some(_) => None,
        None => Some(take_lease(rig, walk.lease_trains(&params.train_id, &plan, params)).await?),
    };
    let lease_id = params
        .lease_id
        .as_deref()
        .or(own.as_deref())
        .unwrap_or_default();
    let walked = walk_under(session, &plan, &walk, params, progress, lease_id).await;
    if let Some(own) = &own {
        release_lease(rig.cleanup, own).await;
    }
    walked
}

/// What the walk read about each step's run train before anything
/// moved.
struct Walk {
    /// Per step, in run order: whether its run train is the guiding
    /// train, so its sweep runs through the guide camera.
    guide: Vec<bool>,
    /// Per step: whether its run train has a filter wheel.
    wheel: Vec<bool>,
    /// The other trains each step's focuser is a member of.
    shared_with: Vec<String>,
}

impl Walk {
    /// The trains a lease of the walk's own names: the train asked for,
    /// every step's run train, the guiding train whenever the walk may
    /// pause or stop guiding, and the train `center` names
    /// (focus-model.md § The run's lease).
    fn lease_trains(
        &self,
        train_id: &str,
        plan: &RefocusPlan,
        params: &FocusTrainParams,
    ) -> Vec<String> {
        let mut trains = vec![train_id.to_owned()];
        let mut add = |id: &str| {
            if !trains.iter().any(|t| t == id) {
                trains.push(id.to_owned());
            }
        };
        for step in &plan.steps {
            add(&step.run_train_id);
        }
        // A coupled walk pauses the guiding train's corrections, and the
        // guiding train is among the trains its shared focuser is in.
        if plan.guide_coupled {
            for id in &self.shared_with {
                add(id);
            }
        }
        if let Some(center) = &params.center {
            add(&center.train_id);
        }
        trains
    }
}

/// The walk under its lease: the pause, the steps, the resume or the
/// re-centre and the start.
async fn walk_under(
    session: Session<'_>,
    plan: &RefocusPlan,
    walk: &Walk,
    params: &FocusTrainParams,
    progress: &dyn Progress,
    lease_id: &str,
) -> Result<FocusTrainOutcome> {
    let rig = session.rig;
    let stop = GuideStop::default();
    let pause = WalkPause::new(plan.guide_coupled);

    let walked = walk_plan(
        session,
        plan,
        walk,
        params,
        progress,
        (&pause, &stop, lease_id),
    )
    .await;
    let walked_paused = pause.paused();
    // A stop released the pause: nothing is left to resume.
    let paused = walked_paused && !stop.stopped();
    let resumed = release_guiding(rig, paused, lease_id).await;
    let walked = match resumed {
        Ok(()) => walked,
        Err(resume) => match walked {
            Ok(_) => Err(resume),
            Err(e) => Err(append_note(e, Some(resume.tool_message()))),
        },
    };
    let restarted = restart_guiding(rig, &stop, params.center.as_ref(), lease_id, walked).await;
    let ((steps, mut outcome), restart) = restarted?;
    outcome.train_id.clone_from(&params.train_id);
    outcome.guiding_paused = walked_paused;
    outcome.guiding_stopped = restart.started;
    outcome.recentred = restart.recentred;
    outcome.steps = steps;
    Ok(outcome)
}

/// Run the plan's steps in order under the walk's guiding pause.
async fn walk_plan(
    session: Session<'_>,
    plan: &RefocusPlan,
    walk: &Walk,
    params: &FocusTrainParams,
    progress: &dyn Progress,
    (pause, stop, lease_id): (&WalkPause, &GuideStop, &str),
) -> Result<(Vec<StepOutcome>, FocusTrainOutcome)> {
    let progress = WalkProgress::new(progress);
    let mut steps = Vec::new();
    // The result's fields are those of the step run in an imaging
    // train when the walk has one, otherwise of its only step.
    let mut imaging: Option<FocusTrainOutcome> = None;
    let mut other: Option<FocusTrainOutcome> = None;
    for (index, step) in plan.steps.iter().enumerate() {
        let guide = walk.guide.get(index).copied().unwrap_or(false);
        let wheel = walk.wheel.get(index).copied().unwrap_or(false);
        let step_params = FocusTrainParams {
            train_id: step.run_train_id.clone(),
            filter: params.filter.clone().filter(|_| wheel),
            center: None,
            lease_id: None,
        };
        // The walk holds the pause and the lease, and resumes the pause
        // after the last step, so a step never has one of its own to
        // leave behind. A step through the guide camera stops the
        // guider after its own refusals.
        let outcome = focus_one(
            session,
            &step_params,
            &progress,
            (Guiding::Walk(pause), lease_id, guide.then_some(stop)),
            &mut Outstanding::default(),
            Short::Try,
        )
        .await?;
        progress.next_step();
        steps.push(StepOutcome {
            focuser_id: step.focuser_id.clone(),
            run_train_id: step.run_train_id.clone(),
            camera_id: outcome.camera_id.clone(),
            position: outcome.position,
            hfr: outcome.hfr,
            best_position: outcome.best_position,
            best_hfr: outcome.best_hfr,
            confirmed: outcome.confirmed,
            samples_used: outcome.samples_used,
        });
        if guide {
            other.get_or_insert(outcome);
        } else {
            imaging.get_or_insert(outcome);
        }
    }
    let outcome = imaging.or(other).ok_or_else(|| no_step(&params.train_id))?;
    Ok((steps, outcome))
}

/// Resume the walk's guiding pause, once, on the cleanup rig, after
/// the walk.
async fn release_guiding(rig: Rig<'_>, paused: bool, lease_id: &str) -> Result<()> {
    if !paused {
        return Ok(());
    }
    resume_under(rig.cleanup, Some(lease_id))
        .await
        .map_err(|e| {
            FocusModelError::ToolCall(format!(
                "{GUIDING_NOT_RESUMED} after the walk: {}",
                e.tool_message()
            ))
        })
}

/// Refuse a plan with a step a sweep cannot measure, before anything
/// pauses or moves, and read what the walk needs of each step's run
/// train. A sweep moves its train's terminal focuser and records on
/// that train. No config `rp` loads plans such a step, since an imaging
/// train holds one focuser and only the guiding train's own terminal
/// focuser runs in the guiding train; the check keeps the walk from
/// moving a focuser it cannot measure should a plan hold one.
async fn check_steps(rig: &dyn FocusRig, train_id: &str, plan: &RefocusPlan) -> Result<Walk> {
    let mut walk = Walk {
        guide: Vec::with_capacity(plan.steps.len()),
        wheel: Vec::with_capacity(plan.steps.len()),
        shared_with: Vec::new(),
    };
    for step in &plan.steps {
        let info = rig.get_train_info(&step.run_train_id).await?;
        let terminal = info.terminal_focuser_id.as_deref();
        if terminal != Some(step.focuser_id.as_str()) {
            return Err(FocusModelError::Workflow(format!(
                "train '{train_id}' has a plan step this provider cannot sweep: focuser '{}' \
                 in train '{}', whose sweep moves '{}'",
                step.focuser_id,
                step.run_train_id,
                terminal.unwrap_or("no focuser")
            )));
        }
        walk.guide.push(info.purpose.as_deref() == Some("guiding"));
        walk.wheel.push(info.filter_wheel_id.is_some());
        for id in info.terminal_focuser_shared_with {
            if !walk.shared_with.contains(&id) {
                walk.shared_with.push(id);
            }
        }
    }
    Ok(walk)
}

/// Refuse a `filter` no step of the walk sweeps through a wheel with:
/// it would be dropped from every step.
fn check_walk_filter(train_id: &str, filter: Option<&str>, walk: &Walk) -> Result<()> {
    if filter.is_some() && !walk.wheel.iter().any(|wheel| *wheel) {
        return Err(FocusModelError::Workflow(format!(
            "train '{train_id}' has no filter wheel; do not pass filter"
        )));
    }
    Ok(())
}

/// A plan with no step to sweep.
fn no_step(train_id: &str) -> FocusModelError {
    FocusModelError::Workflow(format!("train '{train_id}' has no capture step to focus"))
}

/// The progress of a walk: every step's ticks counted on from where the
/// steps before it ended, so `progress` never restarts and each step
/// raises `total` by its own (focus-model.md § `focus_train`).
struct WalkProgress<'a> {
    inner: &'a dyn Progress,
    counts: Mutex<WalkCounts>,
}

#[derive(Default)]
struct WalkCounts {
    /// Where the steps before this one ended.
    base_progress: f64,
    base_total: f64,
    /// This step's last tick.
    progress: f64,
    total: f64,
}

impl<'a> WalkProgress<'a> {
    fn new(inner: &'a dyn Progress) -> Self {
        Self {
            inner,
            counts: Mutex::new(WalkCounts::default()),
        }
    }

    fn counts(&self) -> std::sync::MutexGuard<'_, WalkCounts> {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The step has ended: the next one counts on from it.
    fn next_step(&self) {
        let mut counts = self.counts();
        counts.base_progress += counts.progress;
        counts.base_total += counts.total;
        counts.progress = 0.0;
        counts.total = 0.0;
    }
}

#[async_trait]
impl Progress for WalkProgress<'_> {
    async fn tick(&self, progress: f64, total: Option<f64>, message: String) {
        let (progress, total) = {
            let mut counts = self.counts();
            counts.progress = progress;
            if let Some(total) = total {
                counts.total = total;
            }
            (
                counts.base_progress + progress,
                total.map(|total| counts.base_total + total),
            )
        };
        self.inner.tick(progress, total, message).await;
    }
}

// ---------------------------------------------------------------------------
// Guiding around a sweep through the guide camera
// ---------------------------------------------------------------------------

/// The guider states of a run (guider.md § States): a stop of one of
/// these is followed by a new start.
const RUN_STATES: [&str; 4] = ["guiding", "paused", "star_lost", "calibrating"];

/// What a run did to the guider before its first sweep through the
/// guide camera: shared by every sweep of a walk or a procedure, so the
/// first one stops it and the rest find it stopped.
#[derive(Debug, Default)]
pub(crate) struct GuideStop {
    state: Mutex<StopState>,
}

#[derive(Debug, Default, Clone, Copy)]
struct StopState {
    /// The guider has been read, and stopped when it ran anything.
    checked: bool,
    /// The run stopped the guider.
    stopped: bool,
    /// What it stopped was a run, so guiding starts again afterwards.
    restart: bool,
}

impl GuideStop {
    fn read(&self) -> StopState {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self, state: StopState) {
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
    }

    /// Whether the run stopped the guider.
    pub(crate) fn stopped(&self) -> bool {
        self.read().stopped
    }

    /// Stop whatever the guider runs on the guide camera, once: read
    /// its state and stop it in any state but `idle`. A guider `rp` has
    /// not configured is left alone.
    ///
    /// # Errors
    ///
    /// A stats read that fails — nothing else would keep the sweep's
    /// frames off a camera the guider may be exposing on — or the
    /// stop's own error.
    pub(crate) async fn stop_guider(&self, rig: &dyn FocusRig, lease_id: &str) -> Result<()> {
        if self.read().checked {
            return Ok(());
        }
        let state = rig.guider_state().await?;
        let mut done = StopState {
            checked: true,
            ..StopState::default()
        };
        match state.as_deref() {
            None => debug!("rp has no guider configured; nothing to stop"),
            Some("idle") => debug!("the guider is idle; nothing to stop"),
            Some(state) => {
                debug!(
                    state,
                    "stopping the guider before a sweep through the guide camera"
                );
                rig.stop_guiding(Some(lease_id.to_owned())).await?;
                done.stopped = true;
                done.restart = RUN_STATES.contains(&state);
            }
        }
        self.write(done);
        Ok(())
    }
}

/// What the run did after it: the start of guiding and the re-centre.
#[derive(Debug, Default)]
pub(crate) struct Restarted {
    /// Guiding was stopped and started again.
    pub(crate) started: bool,
    /// `center_on_target`'s result.
    pub(crate) recentred: Option<serde_json::Value>,
}

/// Re-centre the target and start guiding again after a run that
/// stopped a guide run, on a run that focused and on one that failed,
/// under the run's lease (focus-model.md § Guiding).
///
/// A cancelled run, and one whose lease has ended, does neither. A
/// re-centre that fails leaves guiding stopped. Either failure is named
/// after the run's own error, or is the error of a run that succeeded.
pub(crate) async fn restart_guiding<T>(
    rig: Rig<'_>,
    stop: &GuideStop,
    center: Option<&Center>,
    lease_id: &str,
    run: Result<T>,
) -> Result<(T, Restarted)> {
    let ended = match &run {
        Ok(_) => false,
        Err(e) => e.is_cancelled() || lease::is_not_held(e, lease_id),
    };
    if !stop.read().restart || ended || rig.active.is_cancelled() {
        return run.map(|done| (done, Restarted::default()));
    }
    let mut restarted = Restarted::default();
    let mut failed: Option<FocusModelError> = None;
    if let Some(center) = center {
        debug!(train_id = %center.train_id, "re-centring the target");
        match rig
            .active
            .center_on_target(center, Some(lease_id.to_owned()))
            .await
        {
            Ok(result) => restarted.recentred = Some(result),
            Err(e) if e.is_cancelled() => failed = Some(e),
            Err(e) => {
                failed = Some(FocusModelError::ToolCall(format!(
                    "the target could not be re-centred after the sweep through the guide \
                     camera: {}; guiding was left stopped",
                    e.tool_message()
                )));
            }
        }
    }
    if failed.is_none() {
        debug!("starting guiding again");
        match rig.active.start_guiding(Some(lease_id.to_owned())).await {
            Ok(()) => restarted.started = true,
            Err(e) if e.is_cancelled() => failed = Some(e),
            Err(e) => {
                failed = Some(FocusModelError::ToolCall(format!(
                    "guiding was stopped for the sweep through the guide camera and did not \
                     start again: {}",
                    e.tool_message()
                )));
            }
        }
    }
    match (run, failed) {
        (Ok(done), None) => Ok((done, restarted)),
        (Ok(_), Some(failed)) | (Err(_), Some(failed @ FocusModelError::Cancelled(_))) => {
            Err(failed)
        }
        (Err(e), None) => Err(e),
        (Err(e), Some(failed)) => Err(append_note(e, Some(failed.tool_message()))),
    }
}

// ---------------------------------------------------------------------------
// The reads and the store writes
// ---------------------------------------------------------------------------

/// The `get_sweep_plan` body: the sweep a `focus_train` would run.
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], the filter
/// errors of [`TrainContext::check_filter`], the refusal of a preview
/// whose wheel cannot be read, and the sizing error of a train with
/// incomplete optics and no configured sweep.
pub async fn get_sweep_plan(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    train_id: &str,
    filter: Option<&str>,
) -> Result<SweepPlanView> {
    let ctx = resolve_train(rig, config, train_id).await?;
    // The sweep `focus_train` would run: with no argument it sweeps
    // the filter in the path, so the preview reads the wheel too.
    let filter = match filter {
        Some(filter) => {
            ctx.check_filter(filter)?;
            Some(filter.to_owned())
        }
        None => match &ctx.filter_wheel_id {
            Some(wheel) => rig
                .get_filter(wheel)
                .await
                .map_err(|e| unreadable_wheel(&ctx.train_id, wheel, e))?,
            None => None,
        },
    };
    let filter = filter.as_deref();
    let (record, stale) = load_record(store, &ctx).await?;
    let usable = record.as_ref().filter(|_| stale.is_empty());
    let train = config.train(train_id);
    let plan = plan_sweep(
        train_id,
        &ctx.optics,
        &train,
        &config.sweep,
        ctx.wavelength_of(filter),
        usable
            .and_then(|record| record.last_good_for(filter))
            .map(|entry| entry.hfr),
    )?;
    // A short focus records no wing slope, so the newest run that has
    // one: a sweep's.
    let measured_slope = usable.and_then(|record| {
        record
            .recent_runs(usize::MAX, filter)
            .into_iter()
            .find_map(|run| run.wing_slope)
    });
    Ok(SweepPlanView {
        train_id: ctx.train_id.clone(),
        filter: filter.map(str::to_owned),
        plan,
        optics: ctx.optics,
        measured_slope,
        configured: configured_sweep(&train),
    })
}

/// The refusal of a preview whose wheel cannot be read. The filter in
/// the path is unknown, and a plan for any other filter would not say
/// so; a named filter is planned without reading the wheel, so the
/// refusal points at the argument. A cancellation stays one.
fn unreadable_wheel(train_id: &str, wheel: &str, err: FocusModelError) -> FocusModelError {
    if err.is_cancelled() {
        return err;
    }
    FocusModelError::Workflow(format!(
        "train '{train_id}' cannot preview the filter in the path: wheel '{wheel}' could not be \
         read ({}); pass filter to preview a named filter without reading the wheel",
        err.tool_message()
    ))
}

/// A train's overrides, or null when it sets neither.
fn configured_sweep(train: &TrainConfig) -> Option<ConfiguredSweep> {
    let step_size = train.step_size.map(crate::config::Steps::get);
    let half_width = train.half_width.map(crate::config::Steps::get);
    if step_size.is_none() && half_width.is_none() {
        return None;
    }
    Some(ConfiguredSweep {
        step_size,
        half_width,
    })
}

/// The model view of a record, judged against the live train.
fn model_view(train_id: &str, record: Option<&FocusRecord>, stale: Vec<String>) -> ModelView {
    let model = model_label(record, &stale);
    let Some(record) = record else {
        return ModelView {
            train_id: train_id.to_owned(),
            model,
            stale,
            focuser_id: None,
            camera_id: None,
            filters: None,
            optics: None,
            temperature_sensor: None,
            reference_filter: None,
            offsets: BTreeMap::new(),
            temperature_coefficient: None,
            coefficient_runs: None,
            coefficient_span_c: None,
            coefficient_offsets: BTreeMap::new(),
            coefficient_since: None,
            last_good: Vec::new(),
            runs_recorded: 0,
            last_run: None,
            updated_at: None,
        };
    };
    ModelView {
        train_id: train_id.to_owned(),
        model,
        stale,
        focuser_id: record.focuser_id.clone(),
        camera_id: record.camera_id.clone(),
        filters: record.filters.clone(),
        optics: record.optics.clone(),
        temperature_sensor: record.temperature_sensor.clone(),
        reference_filter: record.reference_filter.clone(),
        offsets: record.offsets.clone(),
        temperature_coefficient: record.temperature_coefficient,
        coefficient_runs: record.coefficient_runs,
        coefficient_span_c: record.coefficient_span_c,
        coefficient_offsets: record.coefficient_offsets.clone(),
        coefficient_since: record.coefficient_since.clone(),
        last_good: record.last_good.clone(),
        runs_recorded: record.runs.len(),
        last_run: record.runs.last().map(RunSummary::from),
        updated_at: Some(record.updated_at.clone()),
    }
}

/// The `get_focus_model` body.
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`] and the store's.
pub async fn get_focus_model(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    train_id: &str,
) -> Result<ModelView> {
    let ctx = resolve_train(rig, config, train_id).await?;
    let (record, stale) = load_record(store, &ctx).await?;
    Ok(model_view(train_id, record.as_ref(), stale))
}

/// The `get_focus_runs` body.
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], a
/// [`FocusModelError::Workflow`] for a `limit` of 0, and the store's.
pub async fn get_focus_runs(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    train_id: &str,
    limit: usize,
    filter: Option<&str>,
) -> Result<RunsView> {
    if limit == 0 {
        return Err(FocusModelError::Workflow(
            "limit must be at least 1".to_owned(),
        ));
    }
    let ctx = resolve_train(rig, config, train_id).await?;
    let record = store.get(train_id).await?;
    // A filter the wheel no longer holds is still a filter the history
    // has runs for, and reading them back is the point of this tool
    // after a wheel change; only a name neither side knows is refused.
    if let Some(filter) = filter {
        if !recorded_filter(record.as_ref(), filter) {
            ctx.check_filter(filter)?;
        }
    }
    let (total, runs) = record.as_ref().map_or((0, Vec::new()), |record| {
        (
            record.run_count(filter),
            record
                .recent_runs(limit, filter)
                .into_iter()
                .cloned()
                .collect(),
        )
    });
    Ok(RunsView {
        train_id: train_id.to_owned(),
        filter: filter.map(str::to_owned),
        total,
        runs,
    })
}

/// Whether the record knows a filter name, as one of the wheel's at
/// write time or as the filter of a run it holds.
fn recorded_filter(record: Option<&FocusRecord>, filter: &str) -> bool {
    record.is_some_and(|record| {
        record
            .filters
            .as_ref()
            .is_some_and(|names| names.iter().any(|name| name == filter))
            || record
                .runs
                .iter()
                .any(|run| run.filter.as_deref() == Some(filter))
    })
}

/// The `set_focus_offsets` body: hand-entered offsets, validated
/// against the wheel.
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], the filter
/// errors of [`TrainContext::check_filter`], the refusals of a stand-in
/// temperature sensor a sweep would refuse, and the store's.
pub async fn set_focus_offsets(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    train_id: &str,
    reference: &str,
    offsets: BTreeMap<String, i32>,
) -> Result<ModelView> {
    let ctx = resolve_train(rig, config, train_id).await?;
    ctx.check_filter(reference)?;
    for name in offsets.keys() {
        ctx.check_filter(name)?;
    }
    check_temperature_sensor(rig, &ctx).await?;
    let (record, ()) = store
        .update(train_id, move |held| {
            let stale = stale_fields(held.as_ref(), &ctx);
            let (mut record, _) = record_for_write(held, &stale, &ctx);
            record.set_offsets(Some(reference), offsets);
            Ok::<_, FocusModelError>((record, ()))
        })
        .await?;
    Ok(model_view(train_id, Some(&record), Vec::new()))
}

/// The `reset_focus_model` body: forget the measurements, keep the
/// offsets.
///
/// The reset also adopts the train as it stands now — that is what a
/// re-seated focuser or a swapped camera needs — and reports every
/// identity field it took over, so an operator sees that the offsets
/// it kept were measured on the old one.
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], the refusals of
/// a stand-in temperature sensor a sweep would refuse, a
/// [`FocusModelError::Workflow`] for a train with no record, and the
/// store's.
pub async fn reset_focus_model(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    train_id: &str,
) -> Result<ResetView> {
    let ctx = resolve_train(rig, config, train_id).await?;
    check_temperature_sensor(rig, &ctx).await?;
    let (record, adopted) = store
        .update(train_id, move |held| {
            let mut record = held.ok_or_else(|| {
                FocusModelError::Workflow(format!("train '{train_id}' has no focus model"))
            })?;
            let adopted = stale_fields(Some(&record), &ctx);
            record.reset_measurements();
            record.focuser_id = Some(ctx.focuser_id.clone());
            record.camera_id = Some(ctx.camera_id.clone());
            record.filters.clone_from(&ctx.filters);
            // As they stand, not filled in: a value the old record knew
            // and the train does not report yet (a swapped camera that
            // has not connected) described the old rig, and kept it would
            // go stale against the new one and take the offsets with it.
            record.optics = Some(ctx.optics_identity());
            record
                .temperature_sensor
                .clone_from(&ctx.temperature_sensor);
            Ok::<_, FocusModelError>((record, adopted))
        })
        .await?;
    Ok(ResetView {
        train_id: train_id.to_owned(),
        dropped: vec![
            "runs".to_owned(),
            "last_good".to_owned(),
            "temperature_coefficient".to_owned(),
        ],
        kept: vec!["reference_filter".to_owned(), "offsets".to_owned()],
        adopted,
        model: model_view(train_id, Some(&record), Vec::new()),
    })
}

/// What `rp`'s `measure_stars` answers, for the mocks: a frame whose
/// stars all measure `hfr` (`None`: a starless frame). Detecting
/// (`stars` absent), it lists `count` stars; measuring a list, it
/// measures every listed star where it was listed.
#[cfg(test)]
pub(crate) fn rp_frame(
    hfr: Option<f64>,
    count: u32,
    stars: Option<Vec<ListedStar>>,
) -> StarMeasurement {
    let measured = |x: f64, y: f64, radius: f64| MeasuredStar { x, y, radius, hfr };
    let stars: Vec<MeasuredStar> = match stars {
        None if hfr.is_some() => (0..count)
            .map(|i| measured(f64::from(i) * 20.0, 50.0, 3.0))
            .collect(),
        None => Vec::new(),
        Some(list) => list.iter().map(|l| measured(l.x, l.y, l.radius)).collect(),
    };
    let measured_count = stars.iter().filter(|star| star.hfr.is_some()).count();
    StarMeasurement {
        hfr,
        star_count: u32::try_from(measured_count).unwrap_or(u32::MAX),
        stars,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::store::LastGood;

    /// A train the sweep can be configured for without any optics: the
    /// config block sets both sweep numbers.
    const CONFIGURED: &str = r#"{
        "mcp_server_url": "http://127.0.0.1:1/mcp",
        "trains": {
            "main": {
                "duration": "10ms", "step_size": 10, "half_width": 40,
                "min_fit_points": 3, "max_attempts": 1
            }
        }
    }"#;

    fn config(json: &str) -> Config {
        crate::config::parse_config(json, "test").unwrap()
    }

    fn train_info(wheel: bool, focuser: bool, camera: bool) -> TrainInfo {
        TrainInfo {
            camera_id: camera.then(|| "main-cam".to_owned()),
            filter_wheel_id: wheel.then(|| "main-fw".to_owned()),
            filters: wheel.then(|| vec!["Luminance".to_owned(), "Ha".to_owned()]),
            filter_wavelengths_nm: wheel.then(|| {
                [
                    ("Luminance".to_owned(), None),
                    ("Ha".to_owned(), Some(656.0)),
                ]
                .into()
            }),
            terminal_focuser_id: focuser.then(|| "main-focuser".to_owned()),
            terminal_focuser_shared_with: Vec::new(),
            purpose: None,
            optics: Optics::default(),
        }
    }

    fn wheel_filters() -> Vec<String> {
        vec!["Luminance".to_owned(), "Ha".to_owned()]
    }

    /// Where the mock rig's focuser is, shared by the move and measure
    /// expectations so a scripted curve can answer for the position.
    #[derive(Clone)]
    struct Position(Arc<Mutex<i32>>);

    impl Position {
        fn new(at: i32) -> Self {
            Self(Arc::new(Mutex::new(at)))
        }

        fn get(&self) -> i32 {
            *self.0.lock().unwrap()
        }

        fn set(&self, to: i32) {
            *self.0.lock().unwrap() = to;
        }
    }

    /// A rig that resolves the reference train and answers the reads a
    /// sweep starts with, its focuser uncoupled from any guiding train.
    /// The caller adds the sweep's own answers.
    fn rig(position: &Position) -> MockFocusRig {
        rig_with_plan(position, RefocusPlan::default())
    }

    /// The same rig, answering `get_refocus_plan` with `plan`.
    fn rig_with_plan(position: &Position, mut plan: RefocusPlan) -> MockFocusRig {
        // Every call walks the plan: a plan the test gives no steps is
        // the reference train's own focuser.
        if plan.steps.is_empty() {
            plan.steps = vec![PlanStep {
                focuser_id: "main-focuser".to_owned(),
                run_train_id: "main".to_owned(),
                camera_id: Some("main-cam".to_owned()),
            }];
        }
        let mut rig = MockFocusRig::new();
        rig.expect_get_refocus_plan().returning(move |_| {
            let plan = plan.clone();
            Box::pin(async move { Ok(plan) })
        });
        base_rig(rig, position)
    }

    /// A rig whose refocus plan `rp` cannot answer.
    fn rig_without_a_plan(position: &Position) -> MockFocusRig {
        let mut rig = MockFocusRig::new();
        rig.expect_get_refocus_plan().returning(|_| {
            Box::pin(async { Err(FocusModelError::ToolCall("rp cannot answer".to_owned())) })
        });
        base_rig(rig, position)
    }

    /// The reads every rig answers. `mockall` takes the first matching
    /// expectation, so a test that pre-registers one of these on the
    /// mock it passes in keeps its own answer.
    fn base_rig(mut rig: MockFocusRig, position: &Position) -> MockFocusRig {
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(true, true, true)) }));
        let at = position.clone();
        rig.expect_get_focuser_position().returning(move |_| {
            let position = at.get();
            Box::pin(async move {
                Ok(FocuserPosition {
                    position,
                    ..FocuserPosition::default()
                })
            })
        });
        rig.expect_get_focuser_temperature()
            .returning(|_| Box::pin(async { Ok(Some(11.0)) }));
        rig.expect_get_filter()
            .returning(|_| Box::pin(async { Ok(Some("Luminance".to_owned())) }));
        rig.expect_is_cancelled().returning(|| false);
        let at = position.clone();
        rig.expect_move_focuser().returning(move |_, to, _| {
            at.set(to);
            Box::pin(async move { Ok(to) })
        });
        rig.expect_capture().returning(|_, _, _| {
            Box::pin(async {
                Ok(CaptureResult {
                    document_id: "doc".to_owned(),
                })
            })
        });
        // Every run takes a train lease of its own.
        rig.expect_acquire_train_lease()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        rig
    }

    /// A cleanup rig that expects nothing but the release of the run's
    /// own lease.
    fn releasing_rig() -> MockFocusRig {
        releases(MockFocusRig::new())
    }

    /// `rig`, answering the release of the run's own lease.
    fn releases(mut rig: MockFocusRig) -> MockFocusRig {
        rig.expect_release_train_lease()
            .returning(|_| Box::pin(async { Ok(true) }));
        rig
    }

    /// Measure a clean V centred on `vertex`.
    fn measures_a_v(rig: &mut MockFocusRig, position: &Position, vertex: i32) {
        let at = position.clone();
        rig.expect_measure_stars()
            .returning(move |_, _, _, _, stars| {
                let dx = f64::from(at.get() - vertex);
                let hfr = (dx / 10.0).hypot(1.0);
                Box::pin(async move { Ok(rp_frame(Some(hfr), 100, stars)) })
            });
    }

    /// Measure a clean V centred on `vertex` whose confirmation frame —
    /// the eleventh, after the reference frame and nine samples — comes
    /// back at 9 px.
    fn measures_a_v_but_not_the_confirmation(
        rig: &mut MockFocusRig,
        position: &Position,
        vertex: i32,
    ) {
        let at = position.clone();
        let frames = Arc::new(Mutex::new(0_u32));
        rig.expect_measure_stars()
            .returning(move |_, _, _, _, stars| {
                let frame = {
                    let mut frames = frames.lock().unwrap();
                    *frames += 1;
                    *frames
                };
                let dx = f64::from(at.get() - vertex);
                let hfr = if frame == 11 {
                    9.0
                } else {
                    (dx / 10.0).hypot(1.0)
                };
                Box::pin(async move { Ok(rp_frame(Some(hfr), 100, stars)) })
            });
    }

    /// The confirmation frame [`measures_a_v_but_not_the_confirmation`]
    /// takes at a vertex of 25 010.
    fn rejected_at_the_vertex() -> Confirmation {
        Confirmation {
            position: 25_010,
            document_id: "doc".to_owned(),
            hfr: Some(9.0),
            star_count: 100,
            accepted: false,
            rejected: Some(ConfirmationRejection::Worse),
        }
    }

    /// Measure starless frames, as the simulator does.
    fn measures_nothing(rig: &mut MockFocusRig) {
        rig.expect_measure_stars()
            .returning(|_, _, _, _, stars| Box::pin(async move { Ok(rp_frame(None, 0, stars)) }));
    }

    /// A cleanup rig that expects the put-back to `restore_to` and
    /// answers the read-back that confirms it.
    fn cleanup_rig(position: &Position, restore_to: i32) -> MockFocusRig {
        let mut rig = MockFocusRig::new();
        let at = position.clone();
        rig.expect_move_focuser()
            .withf(move |_, to, _| *to == restore_to)
            .times(1)
            .returning(move |_, to, _| {
                at.set(to);
                Box::pin(async move { Ok(to) })
            });
        let at = position.clone();
        rig.expect_get_focuser_position().returning(move |_| {
            let position = at.get();
            Box::pin(async move {
                Ok(FocuserPosition {
                    position,
                    ..FocuserPosition::default()
                })
            })
        });
        releases(rig)
    }

    fn params(filter: Option<&str>) -> FocusTrainParams {
        FocusTrainParams {
            train_id: "main".to_owned(),
            filter: filter.map(str::to_owned),
            center: None,
            lease_id: None,
        }
    }

    // --- resolution -----------------------------------------------------

    #[tokio::test]
    async fn a_train_without_a_focuser_or_a_camera_is_named() {
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(true, false, true)) }));
        let err = resolve_train(&rig, &config(CONFIGURED), "main")
            .await
            .unwrap_err();
        assert_eq!(err.tool_message(), "train 'main' has no terminal focuser");

        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(true, true, false)) }));
        let err = resolve_train(&rig, &config(CONFIGURED), "main")
            .await
            .unwrap_err();
        assert_eq!(err.tool_message(), "train 'main' has no camera");
    }

    #[tokio::test]
    async fn a_filter_is_checked_against_the_wheel() {
        let position = Position::new(25_000);
        let rig = rig(&position);
        let ctx = resolve_train(&rig, &config(CONFIGURED), "main")
            .await
            .unwrap();
        ctx.check_filter("Ha").unwrap();
        let err = ctx.check_filter("OIII").unwrap_err();
        assert_eq!(
            err.tool_message(),
            "filter 'OIII' is not on train 'main' (wheel 'main-fw' has: Luminance, Ha)"
        );

        let mut bare = MockFocusRig::new();
        bare.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(false, true, true)) }));
        let ctx = resolve_train(&bare, &config(CONFIGURED), "main")
            .await
            .unwrap();
        let err = ctx.check_filter("Ha").unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' has no filter wheel; do not pass filter"
        );
    }

    // --- focus_train ----------------------------------------------------

    #[tokio::test]
    async fn a_confirmed_sweep_is_recorded_as_the_filters_last_good_focus() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert!(outcome.confirmed, "{outcome:?}");
        assert_eq!(outcome.position, 25_010);
        assert_eq!(outcome.best_position, 25_010);
        assert_eq!(outcome.filter.as_deref(), Some("Luminance"));
        assert_eq!(outcome.sweep.source, crate::sizing::SweepSource::Configured);
        assert_eq!(outcome.model, "empty", "no record before this run");
        assert!(outcome.recorded.last_good_updated);
        assert_eq!(outcome.recorded.runs, 1);
        assert!(!outcome.guiding_paused);
        assert_eq!(
            outcome.prediction.start, None,
            "an empty record predicts nothing"
        );

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(
            record.last_good_for(Some("Luminance")).unwrap().position,
            25_010
        );
        assert_eq!(record.runs[0].outcome, RunOutcome::Confirmed);
        assert_eq!(record.runs[0].curve_points.len(), 9);
        assert_eq!(record.runs[0].temperature_c, Some(11.0));
        let confirmation = record.runs[0].confirmation.as_ref().unwrap();
        assert!(confirmation.accepted, "{confirmation:?}");
        assert_eq!(confirmation.position, 25_010);
    }

    /// A fallback's own HFR is the lowest sample's, so the frame that
    /// was rejected, and why, is on the record beside it.
    #[tokio::test]
    async fn a_fallback_is_recorded_with_the_confirmation_it_rejected() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v_but_not_the_confirmation(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert!(!outcome.confirmed, "{outcome:?}");
        let record = store.get("main").await.unwrap().unwrap();
        let run = &record.runs[0];
        assert_eq!(run.outcome, RunOutcome::Fallback);
        assert_eq!(run.hfr, Some(1.0), "the lowest sample's, fallen back to");
        assert_eq!(run.confirmation, Some(rejected_at_the_vertex()));
    }

    /// A device that fails on the fallback move ends the run, and the
    /// frame that sent it there stays on the record.
    #[tokio::test]
    async fn a_failure_after_the_confirmation_frame_keeps_it_on_the_record() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = MockFocusRig::new();
        let moves = Arc::new(Mutex::new(0_u32));
        let at = position.clone();
        // Registered before `base_rig`'s, so this answer wins: nine
        // grid moves and the move to the vertex land, the fallback
        // move does not.
        active.expect_move_focuser().returning(move |_, to, _| {
            let made = {
                let mut moves = moves.lock().unwrap();
                *moves += 1;
                *moves
            };
            if made <= 10 {
                at.set(to);
            }
            Box::pin(async move {
                if made <= 10 {
                    Ok(to)
                } else {
                    Err(FocusModelError::ToolCall("the focuser jammed".to_owned()))
                }
            })
        });
        active
            .expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let mut active = base_rig(active, &position);
        measures_a_v_but_not_the_confirmation(&mut active, &position, 25_010);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();

        assert!(err.tool_message().contains("jammed"), "{err}");
        let record = store.get("main").await.unwrap().unwrap();
        let run = &record.runs[0];
        assert_eq!(run.outcome, RunOutcome::Error);
        assert_eq!(run.confirmation, Some(rejected_at_the_vertex()));
        assert_eq!(
            run.best_position,
            Some(25_010),
            "the vertex the frame was taken to confirm"
        );
        assert!(run.fit_r_squared.is_some(), "{run:?}");
        assert_eq!(run.samples_used, Some(9));
        assert_eq!(run.attempts, Some(1));
        assert_eq!(run.position, None, "the focuser was put back");
    }

    /// The reference frame is detected, and each later frame measures
    /// the stars where the frame before it saw them.
    #[tokio::test]
    async fn each_frame_measures_the_list_where_the_frame_before_saw_it() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        let at = position.clone();
        let passed: Arc<Mutex<Vec<Option<Vec<ListedStar>>>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&passed);
        // Every frame sees each star one pixel to the right of where it
        // was listed: a sweep drifting along the rows.
        active
            .expect_measure_stars()
            .returning(move |_, _, _, _, stars| {
                seen.lock().unwrap().push(stars.clone());
                let hfr = (f64::from(at.get() - 25_010) / 10.0).hypot(1.0);
                let drifted = stars.map(|list| {
                    list.iter()
                        .map(|l| ListedStar { x: l.x + 1.0, ..*l })
                        .collect()
                });
                Box::pin(async move { Ok(rp_frame(Some(hfr), 3, drifted)) })
            });
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.reference.listed, 3);
        let passed = passed.lock().unwrap();
        assert_eq!(
            passed.len(),
            11,
            "the reference, nine samples, the confirmation"
        );
        assert_eq!(passed[0], None, "the reference frame detects");
        let xs = |call: usize| -> Vec<f64> {
            passed[call].as_ref().unwrap().iter().map(|l| l.x).collect()
        };
        assert_eq!(xs(1), [0.0, 20.0, 40.0], "the reference frame's stars");
        assert_eq!(xs(2), [1.0, 21.0, 41.0], "where the first sample saw them");
        assert_eq!(
            xs(10),
            [9.0, 29.0, 49.0],
            "the confirmation, after nine samples"
        );
    }

    /// With two frames a point, every second frame clouded: a point's
    /// count is its measuring frame's, so no point reads sparse.
    #[tokio::test]
    async fn a_clouded_frame_leaves_its_points_count_to_the_frames_that_measured() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        let at = position.clone();
        let listed_frames = Arc::new(Mutex::new(0_u32));
        active
            .expect_measure_stars()
            .returning(move |_, _, _, _, stars| {
                let clouded = stars.is_some() && {
                    let mut frames = listed_frames.lock().unwrap();
                    *frames += 1;
                    *frames % 2 == 1
                };
                let hfr = (!clouded).then(|| (f64::from(at.get() - 25_010) / 10.0).hypot(1.0));
                Box::pin(async move { Ok(rp_frame(hfr, 100, stars)) })
            });
        let cleanup = releasing_rig();
        let two_frames = config(&CONFIGURED.replace(
            r#""max_attempts": 1"#,
            r#""max_attempts": 1, "frames_per_step": 2"#,
        ));

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &two_frames,
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.samples_used, 9);
        for point in &outcome.curve_points {
            assert_eq!(point.star_count, 100, "{point:?}");
            assert_eq!(point.rejected, None, "{point:?}");
        }
    }

    #[tokio::test]
    async fn a_run_onto_a_matching_record_reports_it_fresh() {
        let store = FocusStore::in_memory();
        store
            .put(FocusRecord::new(
                "main",
                Some("main-focuser"),
                Some("main-cam"),
                Some(wheel_filters()),
            ))
            .await
            .unwrap();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.model, "fresh");
        assert_eq!(outcome.recorded.runs, 1);
    }

    #[tokio::test]
    async fn a_remembered_focus_moves_the_focuser_before_the_sweep() {
        let store = FocusStore::in_memory();
        let mut seeded = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        seeded.set_last_good(LastGood {
            filter: Some("Luminance".to_owned()),
            position: 25_100,
            temperature_c: Some(11.0),
            hfr: 1.0,
            at: "2026-09-10T20:00:00Z".to_owned(),
        });
        store.put(seeded).await.unwrap();

        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v(&mut active, &position, 25_100);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.prediction.start, Some(25_100));
        assert!(outcome.prediction.moved);
        assert_eq!(outcome.prediction.terms.last_good, Some(25_100));
        assert_eq!(
            outcome.prediction.missing,
            ["temperature_coefficient"],
            "no coefficient is recorded yet"
        );
        assert_eq!(outcome.position, 25_100);
    }

    #[tokio::test]
    async fn a_failed_sweep_puts_the_focuser_back_and_records_the_failure() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_nothing(&mut active);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();

        let message = err.tool_message();
        assert!(message.contains("not enough stars"), "{message}");
        assert!(message.contains("attempts: 1"), "{message}");
        assert!(message.contains("curve_points"), "{message}");
        assert!(message.contains("prediction"), "{message}");
        assert_eq!(
            position.get(),
            25_000,
            "the focuser is back where it started"
        );

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].outcome, RunOutcome::NotEnoughStars);
        assert_eq!(record.runs[0].curve_points.len(), 9);
        assert!(record.last_good.is_empty(), "a failure teaches no position");
    }

    /// The error carries the attempts log ahead of the samples, which
    /// stay the last field the sweep writes, and the recorded run keeps
    /// the same log.
    #[tokio::test]
    async fn a_failed_sweep_records_why_each_attempt_failed() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_nothing(&mut active);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();

        let message = err.tool_message();
        let (head, tail) = message.split_once("; curve_points: ").unwrap();
        // The samples open the tail; a put-back or record note may
        // follow them, so read one value rather than the whole tail.
        let points: serde_json::Value = serde_json::Deserializer::from_str(tail)
            .into_iter()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(points.as_array().map(Vec::len), Some(9), "{message}");
        let (_, log) = head.split_once("; attempts_log: ").unwrap();
        let (log, _) = log.split_once("; prediction: ").unwrap();
        let log: Vec<FailedAttempt> = serde_json::from_str(log).unwrap();

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].attempts_log, log);
        let [only] = log.as_slice() else {
            panic!("one attempt, one entry: {log:?}");
        };
        assert_eq!(only.outcome, FitOutcome::NotEnoughStars);
        assert_eq!(only.centre, 25_000);
        assert_eq!(only.points, 9);
        assert_eq!(only.starless, 9);
        assert_eq!(only.retry, crate::sweep::Retry::NoAttemptsLeft);
    }

    /// A sweep that walks one wing of a V far off its grid fits a vertex
    /// outside its samples: recorded as a monotonic curve, with the
    /// focuser put back.
    #[tokio::test]
    async fn a_monotonic_sweep_is_recorded_as_a_monotonic_curve() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v(&mut active, &position, 24_000);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();

        assert!(err.tool_message().contains("monotonic curve"), "{err}");
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].outcome, RunOutcome::MonotonicCurve);
        assert_eq!(
            record.runs[0]
                .attempts_log
                .iter()
                .map(|attempt| attempt.outcome)
                .collect::<Vec<_>>(),
            [FitOutcome::MonotonicCurve]
        );
    }

    /// A V with every other frame 20 % high: a fit with its centre among
    /// the samples and an R² short of 1.
    fn measures_a_ragged_v(rig: &mut MockFocusRig, position: &Position, vertex: i32) {
        let at = position.clone();
        rig.expect_measure_stars()
            .returning(move |_, _, _, _, stars| {
                let position = at.get();
                let hfr = (f64::from(position - vertex) / 10.0).hypot(1.0);
                let hfr = if (position / 10) % 2 == 0 {
                    hfr * 1.2
                } else {
                    hfr
                };
                Box::pin(async move { Ok(rp_frame(Some(hfr), 100, stars)) })
            });
    }

    /// A fit below the train's `min_fit_r_squared` is recorded as
    /// `poor_fit` with the R² it was refused on, and the focuser is put
    /// back.
    #[tokio::test]
    async fn a_poor_fit_is_recorded_with_the_r_squared_it_was_refused_on() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_ragged_v(&mut active, &position, 25_000);
        let cleanup = cleanup_rig(&position, 25_000);
        let strict = config(&CONFIGURED.replace(
            r#""max_attempts": 1"#,
            r#""max_attempts": 1, "min_fit_r_squared": 0.99"#,
        ));

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &strict,
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();

        let message = err.tool_message();
        assert!(
            message.starts_with("poor fit: fit_r_squared 0.9"),
            "{message}"
        );
        assert!(
            message.contains("below min_fit_r_squared 0.99"),
            "{message}"
        );
        assert_eq!(position.get(), 25_000, "put back");
        let run = &store.get("main").await.unwrap().unwrap().runs[0];
        assert_eq!(run.outcome, RunOutcome::PoorFit);
        let r_squared = run.fit_r_squared.unwrap();
        assert!(r_squared < 0.99, "{r_squared}");
        assert_eq!(run.best_position, None);
        assert_eq!(
            run.attempts_log
                .iter()
                .map(|attempt| attempt.outcome)
                .collect::<Vec<_>>(),
            [FitOutcome::PoorFit]
        );
        assert_eq!(run.curve_points.len(), 9);
    }

    /// `CONFIGURED`, allowed a second sweep.
    fn two_attempts() -> Config {
        config(&CONFIGURED.replace(r#""max_attempts": 1"#, r#""max_attempts": 2"#))
    }

    /// A rig whose first reference frame sees no stars, so the first
    /// walk measures nothing, and whose next measures a clean V centred
    /// on `vertex`.
    fn starless_then_a_v(rig: &mut MockFocusRig, position: &Position, vertex: i32) {
        let at = position.clone();
        let frames = Arc::new(Mutex::new(0_u32));
        rig.expect_measure_stars()
            .returning(move |_, _, _, _, stars| {
                let frame = {
                    let mut frames = frames.lock().unwrap();
                    *frames += 1;
                    *frames
                };
                let dx = f64::from(at.get() - vertex);
                let hfr = (frame > 1).then(|| (dx / 10.0).hypot(1.0));
                Box::pin(async move { Ok(rp_frame(hfr, 100, stars)) })
            });
    }

    #[tokio::test]
    async fn a_sweep_that_fits_on_its_retry_reports_and_records_the_failed_attempt() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        starless_then_a_v(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &two_attempts(),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.attempts, 2);
        let [only] = outcome.attempts_log.as_slice() else {
            panic!("one failed attempt: {:?}", outcome.attempts_log);
        };
        assert_eq!(only.retry, crate::sweep::Retry::SameGrid);
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].attempts_log, outcome.attempts_log);
    }

    /// A device that fails on the retry stops the run; the attempt that
    /// failed to fit before it stays on the record.
    #[tokio::test]
    async fn a_rig_failure_on_the_retry_records_the_attempt_before_it() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = MockFocusRig::new();
        let captures = Arc::new(Mutex::new(0_u32));
        // Registered before `base_rig`'s, so this answer wins: the first
        // attempt's reference frame and nine samples, the retry's
        // reference frame and one sample, then the camera stops.
        active.expect_capture().returning(move |_, _, _| {
            let capture = {
                let mut captures = captures.lock().unwrap();
                *captures += 1;
                *captures
            };
            Box::pin(async move {
                if capture <= 12 {
                    Ok(CaptureResult {
                        document_id: "doc".to_owned(),
                    })
                } else {
                    Err(FocusModelError::ToolCall("the camera stopped".to_owned()))
                }
            })
        });
        active
            .expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let mut active = base_rig(active, &position);
        measures_nothing(&mut active);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &two_attempts(),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();

        assert!(err.tool_message().contains("the camera stopped"), "{err}");
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].outcome, RunOutcome::Error);
        let [only] = record.runs[0].attempts_log.as_slice() else {
            panic!(
                "the attempt before the failure: {:?}",
                record.runs[0].attempts_log
            );
        };
        assert_eq!(only.retry, crate::sweep::Retry::SameGrid);
        assert_eq!(record.runs[0].curve_points.len(), 10, "nine, then one");
        assert_eq!(
            record.runs[0].reference.as_ref().map(|r| r.listed),
            Some(0),
            "the retry's reference frame, which listed no stars, is on the record"
        );
    }

    #[tokio::test]
    async fn a_cancelled_sweep_puts_the_focuser_back_and_records_the_cancellation() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = MockFocusRig::new();
        active
            .expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(true, true, true)) }));
        active
            .expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        active.expect_get_focuser_position().returning(|_| {
            Box::pin(async {
                Ok(FocuserPosition {
                    position: 25_000,
                    ..FocuserPosition::default()
                })
            })
        });
        active
            .expect_get_focuser_temperature()
            .returning(|_| Box::pin(async { Ok(None) }));
        active
            .expect_get_filter()
            .returning(|_| Box::pin(async { Ok(Some("Luminance".to_owned())) }));
        // The caller goes away before the first move.
        active.expect_is_cancelled().returning(|| true);
        active.expect_move_focuser().times(0);
        active
            .expect_acquire_train_lease()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let mut cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("cancelled"), "{err}");

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].outcome, RunOutcome::Cancelled);
        cleanup.checkpoint();
    }

    #[tokio::test]
    async fn a_named_filter_moves_the_wheel_and_names_the_run() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v(&mut active, &position, 25_010);
        active
            .expect_set_filter()
            .withf(|wheel, filter, _| wheel == "main-fw" && filter == "Ha")
            .times(1)
            .returning(|_, _, _| Box::pin(async { Ok(()) }));
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(Some("Ha")),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.filter.as_deref(), Some("Ha"));
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.runs[0].filter.as_deref(), Some("Ha"));
        active.checkpoint();
    }

    #[tokio::test]
    async fn a_stale_record_predicts_nothing_and_the_run_resets_it() {
        let store = FocusStore::in_memory();
        let mut seeded = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("retired-cam"),
            Some(wheel_filters()),
        );
        seeded.set_last_good(LastGood {
            filter: Some("Luminance".to_owned()),
            position: 25_100,
            temperature_c: Some(11.0),
            hfr: 1.0,
            at: "2026-09-10T20:00:00Z".to_owned(),
        });
        store.put(seeded).await.unwrap();

        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_a_v(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.prediction.start, None);
        assert_eq!(
            outcome.model,
            "reset: camera_id changed from retired-cam to main-cam"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.camera_id.as_deref(), Some("main-cam"));
        assert_eq!(
            record.runs.len(),
            1,
            "the reset record holds this run alone"
        );
    }

    // --- guiding --------------------------------------------------------

    #[tokio::test]
    async fn a_guide_coupled_sweep_pauses_and_resumes_around_the_walk() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_with_plan(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: Vec::new(),
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active
            .expect_guiding_active()
            .returning(|| Box::pin(async { Ok(true) }));
        active
            .expect_pause_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_resume_guiding().times(0);
        let mut cleanup = releasing_rig();
        cleanup
            .expect_resume_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();
        assert!(outcome.guiding_paused);
        active.checkpoint();
        cleanup.checkpoint();
    }

    #[tokio::test]
    async fn the_handshake_is_skipped_when_the_guider_is_idle_or_unreachable() {
        for (label, reachable) in [("idle", true), ("unreachable", false)] {
            let store = FocusStore::in_memory();
            let position = Position::new(25_000);
            let mut active = rig_with_plan(
                &position,
                RefocusPlan {
                    guide_coupled: true,
                    steps: Vec::new(),
                },
            );
            measures_a_v(&mut active, &position, 25_010);
            active.expect_guiding_active().returning(move || {
                Box::pin(async move {
                    if reachable {
                        Ok(false)
                    } else {
                        Err(FocusModelError::ToolCall("no guider".to_owned()))
                    }
                })
            });
            active.expect_pause_guiding().times(0);
            active.expect_resume_guiding().times(0);
            let cleanup = releasing_rig();

            let outcome = focus_train(
                Rig {
                    active: &active,
                    cleanup: &cleanup,
                },
                &store,
                &config(CONFIGURED),
                &params(None),
                &NoProgress,
            )
            .await
            .unwrap();
            assert!(!outcome.guiding_paused, "{label}");
            active.checkpoint();
        }
    }

    // --- the shared walk ------------------------------------------------

    #[tokio::test]
    async fn a_walk_runs_every_step_and_reports_them() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_with_plan(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![PlanStep {
                    focuser_id: "main-focuser".to_owned(),
                    run_train_id: "main".to_owned(),
                    camera_id: Some("main-cam".to_owned()),
                }],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &FocusTrainParams {
                train_id: "main".to_owned(),
                filter: None,
                center: None,
                lease_id: None,
            },
            &NoProgress,
        )
        .await
        .unwrap();

        let steps = outcome.steps;
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].focuser_id, "main-focuser");
        assert_eq!(steps[0].camera_id, "main-cam");
        assert_eq!(steps[0].position, 25_010);
        assert!(steps[0].confirmed);
    }

    #[tokio::test]
    async fn a_walk_stops_at_the_failing_step() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![
                    PlanStep {
                        focuser_id: "main-focuser".to_owned(),
                        run_train_id: "main".to_owned(),
                        camera_id: Some("main-cam".to_owned()),
                    },
                    PlanStep {
                        focuser_id: "guide-focuser".to_owned(),
                        run_train_id: "guide".to_owned(),
                        camera_id: None,
                    },
                ],
            },
        );
        measures_nothing(&mut active);
        // The guide step is never reached.
        active.expect_guider_state().times(0);
        active.expect_stop_guiding().times(0);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &FocusTrainParams {
                train_id: "main".to_owned(),
                filter: None,
                center: None,
                lease_id: None,
            },
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("not enough stars"), "{err}");
        active.checkpoint();
    }

    // --- the reads and the store writes ---------------------------------

    #[tokio::test]
    async fn the_model_reads_empty_then_fresh_then_stale() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);

        let view = get_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        assert_eq!(view.model, "empty");
        assert_eq!(view.runs_recorded, 0);
        assert!(view.last_run.is_none());

        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
        );
        record.set_offsets(Some("Luminance"), [("Ha".to_owned(), 46)].into());
        store.put(record.clone()).await.unwrap();
        let view = get_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        assert_eq!(view.model, "fresh");
        assert_eq!(view.offsets.get("Ha"), Some(&46));

        record.focuser_id = Some("other-focuser".to_owned());
        store.put(record).await.unwrap();
        let view = get_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        assert_eq!(
            view.model,
            "stale: focuser_id changed from other-focuser to main-focuser"
        );
        assert_eq!(view.stale.len(), 1);
    }

    #[tokio::test]
    async fn the_offsets_are_validated_before_they_are_written() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);

        let err = set_focus_offsets(
            &rig,
            &store,
            &config(CONFIGURED),
            "main",
            "Luminance",
            [("OIII".to_owned(), 12)].into(),
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("filter 'OIII'"), "{err}");
        assert!(
            store.get("main").await.unwrap().is_none(),
            "a refused call writes nothing"
        );

        let view = set_focus_offsets(
            &rig,
            &store,
            &config(CONFIGURED),
            "main",
            "Luminance",
            [("Ha".to_owned(), 46)].into(),
        )
        .await
        .unwrap();
        assert_eq!(view.reference_filter.as_deref(), Some("Luminance"));
        assert_eq!(view.offsets.get("Ha"), Some(&46));
        assert_eq!(view.offsets.get("Luminance"), Some(&0));
    }

    /// Hand-entered offsets replace the ones a coefficient was fitted
    /// with, so the coefficient goes with them rather than predicting
    /// a start on a scale the record no longer keeps. The runs stay,
    /// so re-fitting it is one call.
    #[tokio::test]
    async fn hand_entered_offsets_drop_a_coefficient_fitted_on_the_old_ones() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        record.set_offsets(Some("Luminance"), [("Ha".to_owned(), 46)].into());
        record.set_temperature_coefficient(
            Some(-7.4),
            6,
            4.5,
            [("Luminance".to_owned(), 0), ("Ha".to_owned(), 46)].into(),
            None,
        );
        store.put(record).await.unwrap();

        let view = set_focus_offsets(
            &rig,
            &store,
            &config(CONFIGURED),
            "main",
            "Luminance",
            [("Ha".to_owned(), 60)].into(),
        )
        .await
        .unwrap();

        assert_eq!(view.temperature_coefficient, None);
        assert_eq!(view.offsets.get("Ha"), Some(&60));
        assert!(
            view.coefficient_offsets.is_empty(),
            "{:?}",
            view.coefficient_offsets
        );
    }

    #[tokio::test]
    async fn a_reset_needs_a_record_and_keeps_the_offsets() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);

        let err = reset_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap_err();
        assert_eq!(err.tool_message(), "train 'main' has no focus model");

        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        record.set_offsets(Some("Luminance"), [("Ha".to_owned(), 46)].into());
        record.set_temperature_coefficient(Some(-7.4), 6, 4.5, BTreeMap::new(), None);
        record.set_last_good(LastGood {
            filter: None,
            position: 25_100,
            temperature_c: None,
            hfr: 1.0,
            at: "2026-09-10T20:00:00Z".to_owned(),
        });
        store.put(record).await.unwrap();

        let view = reset_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        assert_eq!(view.dropped.len(), 3);
        assert_eq!(view.kept, ["reference_filter", "offsets"]);
        let last_good = &view.model.last_good;
        assert!(last_good.is_empty(), "{last_good:?}");
        assert_eq!(view.model.temperature_coefficient, None);
        assert_eq!(view.model.offsets.get("Ha"), Some(&46));
    }

    #[tokio::test]
    async fn the_runs_read_back_newest_first_and_a_zero_limit_is_refused() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);

        let err = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 0, None)
            .await
            .unwrap_err();
        assert_eq!(err.tool_message(), "limit must be at least 1");

        let view = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(view.total, 0, "a train with no record has no runs");

        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        for (at, filter, position) in [
            ("2026-09-08T22:00:00Z", "Luminance", 1),
            ("2026-09-09T22:00:00Z", "Ha", 2),
            ("2026-09-10T22:00:00Z", "Luminance", 3),
        ] {
            let mut run = FocusRun::new(
                at.to_owned(),
                Some(filter.to_owned()),
                RunOutcome::Confirmed,
                10,
                40,
                crate::sizing::SweepSource::Configured,
            );
            run.position = Some(position);
            run.hfr = Some(1.0);
            record.push_run(run, 50);
        }
        store.put(record).await.unwrap();

        let view = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 2, None)
            .await
            .unwrap();
        assert_eq!(view.total, 3);
        assert_eq!(view.runs.len(), 2);
        assert_eq!(view.runs[0].position, Some(3));

        let view = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 20, Some("Ha"))
            .await
            .unwrap();
        assert_eq!(view.total, 1);
        assert_eq!(view.runs[0].position, Some(2));
    }

    #[tokio::test]
    async fn the_sweep_plan_reports_the_configured_override_and_the_measured_slope() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);

        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        let mut run = FocusRun::new(
            "2026-09-10T22:00:00Z".to_owned(),
            Some("Luminance".to_owned()),
            RunOutcome::Confirmed,
            10,
            40,
            crate::sizing::SweepSource::Configured,
        );
        run.wing_slope = Some(3.9);
        record.push_run(run, 50);
        store.put(record).await.unwrap();

        let view = get_sweep_plan(&rig, &store, &config(CONFIGURED), "main", None)
            .await
            .unwrap();
        assert_eq!(view.plan.step_size, 10);
        assert_eq!(view.plan.half_width, 40);
        assert_eq!(view.measured_slope, Some(3.9));
        assert_eq!(view.configured.unwrap().step_size, Some(10));
    }

    #[tokio::test]
    async fn the_measured_slope_passes_over_a_short_run_to_the_newest_sweep() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);

        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        for (at, method, wing_slope) in [
            ("2026-09-10T22:00:00Z", SweepMethod::Sweep, Some(3.9)),
            ("2026-09-10T23:00:00Z", SweepMethod::Short, None),
        ] {
            let mut run = FocusRun::new(
                at.to_owned(),
                Some("Luminance".to_owned()),
                RunOutcome::Confirmed,
                10,
                40,
                crate::sizing::SweepSource::Configured,
            );
            run.method = method;
            run.wing_slope = wing_slope;
            record.push_run(run, 50);
        }
        store.put(record).await.unwrap();

        let view = get_sweep_plan(&rig, &store, &config(CONFIGURED), "main", None)
            .await
            .unwrap();
        assert_eq!(view.measured_slope, Some(3.9));
    }

    #[tokio::test]
    async fn a_train_without_optics_or_a_configured_sweep_names_the_missing_fact() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);
        let bare = config(r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#);

        let err = get_sweep_plan(&rig, &store, &bare, "main", None)
            .await
            .unwrap_err();
        assert!(
            err.tool_message().contains("focal_length_mm is unknown"),
            "{err}"
        );
        assert!(
            err.tool_message().contains("trains.main.step_size"),
            "{err}"
        );
    }

    // --- the failure paths the record must not lose ---------------------

    /// The coupling is the only thing that says whether the sweep will
    /// move a focuser the guiding train shares, so a plan `rp` cannot
    /// answer fails the call instead of sweeping uncoupled.
    #[tokio::test]
    async fn a_plan_that_cannot_be_read_fails_the_call_before_anything_moves() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_without_a_plan(&position);
        active.expect_measure_stars().times(0);
        let cleanup = releasing_rig();

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("rp cannot answer"), "{err}");
        assert_eq!(position.get(), 25_000, "nothing moved");
        active.checkpoint();
    }

    /// A focuser that refuses the predicted start is a failed run like
    /// any other: put back, recorded, readable the morning after.
    #[tokio::test]
    async fn a_move_that_fails_before_the_sweep_is_recorded_as_a_failed_run() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        record.set_last_good(LastGood {
            filter: Some("Luminance".to_owned()),
            position: 25_200,
            temperature_c: Some(11.0),
            hfr: 1.1,
            at: "2026-09-10T22:00:00Z".to_owned(),
        });
        store.put(record).await.unwrap();

        let mut active = MockFocusRig::new();
        active.expect_move_focuser().returning(|_, _, _| {
            Box::pin(async { Err(FocusModelError::ToolCall("focuser jammed".to_owned())) })
        });
        let mut active = base_rig(active, &position);
        active
            .expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        active.expect_measure_stars().times(0);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("focuser jammed"), "{err}");

        let runs = get_focus_runs(&active, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.total, 1, "the failed call is in the history");
        assert_eq!(runs.runs[0].outcome, RunOutcome::Error);
        assert_eq!(
            runs.runs[0].error.as_deref(),
            Some("focuser jammed"),
            "the run names what failed"
        );
        active.checkpoint();
    }

    /// The sweep found focus; only the guider did not come back. The
    /// run is written before the error surfaces, which names the
    /// guider's answer, and the resume runs on the client a
    /// cancellation cannot reach.
    #[tokio::test]
    async fn a_resume_that_fails_after_a_good_sweep_still_records_the_run() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_with_plan(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: Vec::new(),
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active
            .expect_guiding_active()
            .returning(|| Box::pin(async { Ok(true) }));
        active
            .expect_pause_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_resume_guiding().times(0);
        let mut cleanup = releasing_rig();
        cleanup.expect_resume_guiding().times(1).returning(|_| {
            Box::pin(async { Err(FocusModelError::ToolCall("the guider is gone".to_owned())) })
        });

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(
            err.tool_message().contains("guiding could not be resumed"),
            "{err}"
        );
        assert!(err.tool_message().contains("the guider is gone"), "{err}");

        let runs = get_focus_runs(&active, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.total, 1, "the sweep that worked is recorded");
        assert_eq!(runs.runs[0].position, Some(25_010));
        active.checkpoint();
        cleanup.checkpoint();
    }

    // --- the walk through the guide camera ------------------------------

    /// The trains of a walk's tests: the imaging train, the guiding
    /// train with a focuser of its own, and a train ending in a focuser
    /// both share.
    const WALK: &str = r#"{
        "mcp_server_url": "http://127.0.0.1:1/mcp",
        "trains": {
            "main": {
                "duration": "10ms", "step_size": 10, "half_width": 40,
                "min_fit_points": 3, "max_attempts": 1
            },
            "guide": {
                "duration": "10ms", "step_size": 10, "half_width": 40,
                "min_fit_points": 3, "max_attempts": 1
            },
            "upper": {
                "duration": "10ms", "step_size": 10, "half_width": 40,
                "min_fit_points": 3, "max_attempts": 1
            }
        }
    }"#;

    /// The reference train's plan: its own focuser.
    fn main_plan() -> RefocusPlan {
        RefocusPlan {
            guide_coupled: false,
            steps: vec![main_step()],
        }
    }

    fn main_step() -> PlanStep {
        PlanStep {
            focuser_id: "main-focuser".to_owned(),
            run_train_id: "main".to_owned(),
            camera_id: Some("main-cam".to_owned()),
        }
    }

    /// The guiding train's own step as a plan that names no camera for
    /// it gives it.
    fn guide_step() -> PlanStep {
        PlanStep {
            focuser_id: "guide-focuser".to_owned(),
            run_train_id: "guide".to_owned(),
            camera_id: None,
        }
    }

    /// Each walk train as `rp` describes it.
    fn walk_info(train_id: &str) -> TrainInfo {
        match train_id {
            "guide" => TrainInfo {
                purpose: Some("guiding".to_owned()),
                camera_id: Some("guide-cam".to_owned()),
                terminal_focuser_id: Some("guide-focuser".to_owned()),
                ..train_info(false, true, true)
            },
            "upper" => TrainInfo {
                terminal_focuser_id: Some("shared-focuser".to_owned()),
                ..train_info(true, true, true)
            },
            _ => train_info(true, true, true),
        }
    }

    /// A rig answering `plan` and each train of [`walk_info`].
    fn walk_rig(position: &Position, plan: RefocusPlan) -> MockFocusRig {
        let mut rig = MockFocusRig::new();
        rig.expect_get_refocus_plan().returning(move |_| {
            let plan = plan.clone();
            Box::pin(async move { Ok(plan) })
        });
        rig.expect_get_train_info().returning(|train_id| {
            let info = walk_info(train_id);
            Box::pin(async move { Ok(info) })
        });
        base_rig(rig, position)
    }

    /// The guider reports `state`.
    fn guider_reports(rig: &mut MockFocusRig, state: &'static str) {
        rig.expect_guider_state()
            .returning(move || Box::pin(async move { Ok(Some(state.to_owned())) }));
    }

    fn center() -> Center {
        Center {
            train_id: "main".to_owned(),
            ra: 5.5,
            dec: -5.4,
            duration: "5s".to_owned(),
            tolerance_arcsec: 30.0,
            max_attempts: 3,
        }
    }

    async fn walk(
        active: &MockFocusRig,
        cleanup: &MockFocusRig,
        store: &FocusStore,
        train_id: &str,
        center: Option<Center>,
    ) -> Result<FocusTrainOutcome> {
        focus_train(
            Rig { active, cleanup },
            store,
            &config(WALK),
            &FocusTrainParams {
                train_id: train_id.to_owned(),
                filter: None,
                center,
                lease_id: None,
            },
            &NoProgress,
        )
        .await
    }

    /// `pier1`'s walk: the shared focuser through the imaging camera
    /// under one pause, then the guiding train's own through the guide
    /// camera. The stop releases the pause, so nothing resumes it, and
    /// guiding starts again after the walk. The result is the imaging
    /// step's, `steps` naming both sweeps and their cameras.
    #[tokio::test]
    async fn a_walk_pauses_for_its_imaging_step_and_stops_guiding_for_its_guide_step() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: vec![
                    PlanStep {
                        focuser_id: "shared-focuser".to_owned(),
                        run_train_id: "upper".to_owned(),
                        camera_id: Some("main-cam".to_owned()),
                    },
                    guide_step(),
                ],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active
            .expect_guiding_active()
            .returning(|| Box::pin(async { Ok(true) }));
        active
            .expect_pause_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        guider_reports(&mut active, "paused");
        active
            .expect_stop_guiding()
            .withf(Option::is_some)
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        active
            .expect_start_guiding()
            .withf(Option::is_some)
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_resume_guiding().times(0);
        let mut cleanup = releasing_rig();
        cleanup.expect_resume_guiding().times(0);

        let outcome = walk(&active, &cleanup, &store, "guide", None)
            .await
            .unwrap();

        assert_eq!(outcome.train_id, "guide");
        assert_eq!(outcome.steps.len(), 2);
        assert_eq!(outcome.steps[0].run_train_id, "upper");
        assert_eq!(outcome.steps[0].camera_id, "main-cam");
        assert_eq!(outcome.steps[1].run_train_id, "guide");
        assert_eq!(outcome.steps[1].camera_id, "guide-cam");
        assert_eq!(outcome.steps[1].focuser_id, "guide-focuser");
        assert_eq!(
            outcome.camera_id, "main-cam",
            "the top level is the imaging step's"
        );
        assert!(outcome.guiding_paused);
        assert!(outcome.guiding_stopped);
        assert_eq!(outcome.recentred, None);
        let runs = get_focus_runs(&active, &store, &config(WALK), "guide", 20, None)
            .await
            .unwrap();
        assert_eq!(
            runs.total, 1,
            "the guide sweep is recorded on the guiding train"
        );
        active.checkpoint();
        cleanup.checkpoint();
    }

    /// A separate guide scope: the stop comes before the sweep's first
    /// move, the re-centre after its last, then the start, all under
    /// the run's own lease, which is released last; the lease names
    /// the train `center` names.
    #[tokio::test]
    async fn a_guide_scope_is_swept_with_guiding_stopped_then_recentred_and_guiding_started() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let log = Log::default();
        let mut active = MockFocusRig::new();
        let seen = log.clone();
        active
            .expect_acquire_train_lease()
            .withf(|_, trains| trains == &["guide", "main"])
            .times(1)
            .returning(move |lease_id, _| {
                seen.push(format!("acquire {lease_id}"));
                Box::pin(async { Ok(()) })
            });
        let (seen, at) = (log.clone(), position.clone());
        active.expect_move_focuser().returning(move |_, to, _| {
            seen.push("move".to_owned());
            at.set(to);
            Box::pin(async move { Ok(to) })
        });
        active.expect_get_refocus_plan().returning(|_| {
            Box::pin(async {
                Ok(RefocusPlan {
                    guide_coupled: false,
                    steps: vec![guide_step()],
                })
            })
        });
        active.expect_get_train_info().returning(|train_id| {
            let info = walk_info(train_id);
            Box::pin(async move { Ok(info) })
        });
        let mut active = base_rig(active, &position);
        measures_a_v(&mut active, &position, 25_010);
        guider_reports(&mut active, "guiding");
        let seen = log.clone();
        active.expect_stop_guiding().times(1).returning(move |_| {
            seen.push("stop".to_owned());
            Box::pin(async { Ok(()) })
        });
        let seen = log.clone();
        active
            .expect_center_on_target()
            .withf(|center_args, lease_id| *center_args == center() && lease_id.is_some())
            .times(1)
            .returning(move |_, _| {
                seen.push("center".to_owned());
                Box::pin(async { Ok(serde_json::json!({ "converged": true })) })
            });
        let seen = log.clone();
        active.expect_start_guiding().times(1).returning(move |_| {
            seen.push("start".to_owned());
            Box::pin(async { Ok(()) })
        });
        let mut cleanup = MockFocusRig::new();
        let seen = log.clone();
        cleanup.expect_release_train_lease().returning(move |_| {
            seen.push("release".to_owned());
            Box::pin(async { Ok(true) })
        });

        let outcome = walk(&active, &cleanup, &store, "guide", Some(center()))
            .await
            .unwrap();

        let entries = log.entries();
        let first_move = entries.iter().position(|e| e == "move").unwrap();
        let last_move = entries.iter().rposition(|e| e == "move").unwrap();
        let at = |what: &str| entries.iter().position(|e| e == what).unwrap();
        assert!(at("stop") < first_move, "{entries:?}");
        assert!(last_move < at("center"), "{entries:?}");
        assert!(at("center") < at("start"), "{entries:?}");
        assert_eq!(entries.last().unwrap(), "release", "{entries:?}");
        assert!(outcome.guiding_stopped);
        assert_eq!(
            outcome.recentred,
            Some(serde_json::json!({ "converged": true }))
        );
        assert_eq!(outcome.camera_id, "guide-cam", "its only step");
        active.checkpoint();
        cleanup.checkpoint();
    }

    /// A re-centre that fails leaves guiding stopped rather than
    /// starting it off the target, and fails a walk that focused.
    #[tokio::test]
    async fn a_failed_recentre_leaves_guiding_stopped() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![guide_step()],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        guider_reports(&mut active, "guiding");
        active
            .expect_stop_guiding()
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_center_on_target().times(1).returning(|_, _| {
            Box::pin(async { Err(FocusModelError::ToolCall("plate solve failed".to_owned())) })
        });
        active.expect_start_guiding().times(0);
        let cleanup = releasing_rig();

        let err = walk(&active, &cleanup, &store, "guide", Some(center()))
            .await
            .unwrap_err();

        assert_eq!(
            err.tool_message(),
            "the target could not be re-centred after the sweep through the guide camera: \
             plate solve failed; guiding was left stopped"
        );
        let runs = get_focus_runs(&active, &store, &config(WALK), "guide", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.total, 1, "the sweep is recorded before the error");
        active.checkpoint();
    }

    /// A walk that failed starts guiding again all the same, and a
    /// start that fails is named after the walk's own error.
    #[tokio::test]
    async fn a_failed_walk_starts_guiding_again_and_names_a_start_that_fails() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![guide_step()],
            },
        );
        measures_nothing(&mut active);
        guider_reports(&mut active, "star_lost");
        active
            .expect_stop_guiding()
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_start_guiding().times(1).returning(|_| {
            Box::pin(async { Err(FocusModelError::ToolCall("calibration failed".to_owned())) })
        });
        let cleanup = cleanup_rig(&position, 25_000);

        let err = walk(&active, &cleanup, &store, "guide", None)
            .await
            .unwrap_err();

        let message = err.tool_message();
        assert!(message.starts_with("not enough stars"), "{message}");
        assert!(
            message.ends_with(
                "; guiding was stopped for the sweep through the guide camera and did not start \
                 again: calibration failed"
            ),
            "{message}"
        );
        active.checkpoint();
    }

    /// A cancelled walk neither re-centres nor starts guiding: it puts
    /// back and answers the cancellation, the guider left stopped.
    #[tokio::test]
    async fn a_cancelled_walk_neither_recentres_nor_starts_guiding() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![guide_step()],
            },
        );
        active.expect_measure_stars().returning(|_, _, _, _, _| {
            Box::pin(async { Err(FocusModelError::Cancelled("the caller left".to_owned())) })
        });
        guider_reports(&mut active, "guiding");
        active
            .expect_stop_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_center_on_target().times(0);
        active.expect_start_guiding().times(0);
        let cleanup = cleanup_rig(&position, 25_000);

        let err = walk(&active, &cleanup, &store, "guide", Some(center()))
            .await
            .unwrap_err();

        assert!(err.is_cancelled(), "{err}");
        assert_eq!(position.get(), 25_000);
        active.checkpoint();
    }

    /// A loop exposes on the guide camera as a run does, so it is
    /// stopped; it is no run, so nothing is started afterwards.
    #[tokio::test]
    async fn a_looping_guider_is_stopped_and_not_started_again() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![guide_step()],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        guider_reports(&mut active, "looping");
        active
            .expect_stop_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        active.expect_center_on_target().times(0);
        active.expect_start_guiding().times(0);
        let cleanup = releasing_rig();

        let outcome = walk(&active, &cleanup, &store, "guide", Some(center()))
            .await
            .unwrap();

        assert!(!outcome.guiding_stopped);
        assert_eq!(outcome.recentred, None);
        active.checkpoint();
    }

    /// A guider whose state cannot be read stops the call before the
    /// guide sweep moves anything: nothing else keeps its frames off a
    /// camera the guider may be exposing on.
    #[tokio::test]
    async fn a_guider_that_cannot_be_read_refuses_the_guide_sweep_before_it_moves() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![guide_step()],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active.expect_guider_state().returning(|| {
            Box::pin(async { Err(FocusModelError::ToolCall("the guider is gone".to_owned())) })
        });
        active.expect_stop_guiding().times(0);
        active.expect_start_guiding().times(0);
        let cleanup = releasing_rig();

        let err = walk(&active, &cleanup, &store, "guide", None)
            .await
            .unwrap_err();

        assert_eq!(err.tool_message(), "the guider is gone");
        assert_eq!(position.get(), 25_000, "nothing moved");
        active.checkpoint();
    }

    /// A stop that fails is relayed before the guide sweep moves, and
    /// the pause the walk held for its imaging step is resumed.
    #[tokio::test]
    async fn a_failed_stop_is_relayed_and_the_held_pause_resumed() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: vec![
                    PlanStep {
                        focuser_id: "shared-focuser".to_owned(),
                        run_train_id: "upper".to_owned(),
                        camera_id: Some("main-cam".to_owned()),
                    },
                    guide_step(),
                ],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active
            .expect_guiding_active()
            .returning(|| Box::pin(async { Ok(true) }));
        active
            .expect_pause_guiding()
            .returning(|_| Box::pin(async { Ok(()) }));
        guider_reports(&mut active, "paused");
        active.expect_stop_guiding().times(1).returning(|_| {
            Box::pin(async {
                Err(FocusModelError::ToolCall(
                    "stop_guiding: timed out".to_owned(),
                ))
            })
        });
        active.expect_start_guiding().times(0);
        let mut cleanup = releasing_rig();
        cleanup
            .expect_resume_guiding()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));

        let err = walk(&active, &cleanup, &store, "guide", None)
            .await
            .unwrap_err();

        assert_eq!(err.tool_message(), "stop_guiding: timed out");
        active.checkpoint();
        cleanup.checkpoint();
    }

    /// Where `rp` has no guider configured the guide sweep stops
    /// nothing and starts nothing.
    #[tokio::test]
    async fn a_rig_without_a_guider_sweeps_the_guide_camera_without_stopping_anything() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![guide_step()],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active
            .expect_guider_state()
            .returning(|| Box::pin(async { Ok(None) }));
        active.expect_stop_guiding().times(0);
        active.expect_start_guiding().times(0);
        let cleanup = releasing_rig();

        let outcome = walk(&active, &cleanup, &store, "guide", None)
            .await
            .unwrap();
        assert!(!outcome.guiding_stopped);
        active.checkpoint();
    }

    /// A guiding train with no focuser of its own is focused through
    /// the imaging camera: its plan's one step runs in the imaging
    /// train, and the guider is not read.
    #[tokio::test]
    async fn a_guiding_train_without_a_focuser_of_its_own_is_focused_through_the_imaging_camera() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = walk_rig(
            &position,
            RefocusPlan {
                guide_coupled: false,
                steps: vec![main_step()],
            },
        );
        measures_a_v(&mut active, &position, 25_010);
        active.expect_guider_state().times(0);
        let cleanup = releasing_rig();

        let outcome = walk(&active, &cleanup, &store, "guide", None)
            .await
            .unwrap();
        assert_eq!(outcome.train_id, "guide");
        assert_eq!(outcome.steps[0].run_train_id, "main");
        assert_eq!(outcome.steps[0].camera_id, "main-cam");
        active.checkpoint();
    }

    /// A walk's progress counts on across its steps: it never restarts,
    /// and each step raises the total by its own.
    #[tokio::test]
    async fn a_walks_progress_counts_on_across_its_steps() {
        #[derive(Default)]
        struct Ticks(Mutex<Vec<(f64, Option<f64>)>>);
        #[async_trait]
        impl Progress for Ticks {
            async fn tick(&self, progress: f64, total: Option<f64>, _message: String) {
                self.0.lock().unwrap().push((progress, total));
            }
        }
        let ticks = Ticks::default();
        let walk = WalkProgress::new(&ticks);
        walk.tick(1.0, Some(11.0), String::new()).await;
        walk.tick(11.0, Some(11.0), String::new()).await;
        walk.next_step();
        walk.tick(1.0, Some(11.0), String::new()).await;
        walk.tick(12.0, Some(11.0), String::new()).await;
        assert_eq!(
            *ticks.0.lock().unwrap(),
            [
                (1.0, Some(11.0)),
                (11.0, Some(11.0)),
                (12.0, Some(22.0)),
                (23.0, Some(22.0)),
            ]
        );
    }

    /// A step `rp` names no camera for, or still marks with a metric,
    /// is read as the capture step every step is.
    #[test]
    fn plan_steps_without_a_metric_or_a_camera_deserialize() {
        let plan: RefocusPlan = serde_json::from_value(serde_json::json!({
            "guide_coupled": false,
            "steps": [
                { "focuser_id": "g", "run_train_id": "guide", "camera_id": null, "metric": "guide" },
                { "focuser_id": "m", "run_train_id": "main", "camera_id": "main-cam" }
            ]
        }))
        .unwrap();
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].camera_id, None);
    }

    /// A run under its caller's lease carries it on every call and
    /// takes and releases no lease of its own.
    #[tokio::test]
    async fn a_run_under_the_callers_lease_takes_no_lease_of_its_own() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = MockFocusRig::new();
        active.expect_acquire_train_lease().times(0);
        let at = position.clone();
        active
            .expect_move_focuser()
            .withf(|_, _, lease_id| lease_id.as_deref() == Some("night"))
            .returning(move |_, to, _| {
                at.set(to);
                Box::pin(async move { Ok(to) })
            });
        active
            .expect_capture()
            .withf(|_, _, lease_id| lease_id.as_deref() == Some("night"))
            .returning(|_, _, _| {
                Box::pin(async {
                    Ok(CaptureResult {
                        document_id: "doc".to_owned(),
                    })
                })
            });
        active.expect_get_refocus_plan().returning(|_| {
            Box::pin(async {
                Ok(RefocusPlan {
                    guide_coupled: false,
                    steps: vec![main_step()],
                })
            })
        });
        let mut active = base_rig(active, &position);
        measures_a_v(&mut active, &position, 25_010);
        let mut cleanup = MockFocusRig::new();
        cleanup.expect_release_train_lease().times(0);

        focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &FocusTrainParams {
                lease_id: Some("night".to_owned()),
                ..params(None)
            },
            &NoProgress,
        )
        .await
        .unwrap();
        active.checkpoint();
        cleanup.checkpoint();
    }

    /// A capture step whose focuser its run train does not end in — a
    /// shared focuser terminal in no train — is one a sweep of that
    /// train cannot measure, so the walk is refused before it pauses
    /// guiding or moves anything.
    #[tokio::test]
    async fn a_plan_step_a_sweep_cannot_measure_is_refused_before_anything_moves() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_with_plan(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: vec![
                    PlanStep {
                        focuser_id: "shared-focuser".to_owned(),
                        run_train_id: "main".to_owned(),
                        camera_id: Some("main-cam".to_owned()),
                    },
                    PlanStep {
                        focuser_id: "guide-focuser".to_owned(),
                        run_train_id: "guide".to_owned(),
                        camera_id: None,
                    },
                ],
            },
        );
        active.expect_pause_guiding().times(0);
        active.expect_stop_guiding().times(0);
        let cleanup = releasing_rig();

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &FocusTrainParams {
                train_id: "guide".to_owned(),
                filter: None,
                center: None,
                lease_id: None,
            },
            &NoProgress,
        )
        .await
        .unwrap_err();

        assert_eq!(
            err.tool_message(),
            "train 'guide' has a plan step this provider cannot sweep: focuser \
             'shared-focuser' in train 'main', whose sweep moves 'main-focuser'"
        );
        assert_eq!(position.get(), 25_000);
        active.checkpoint();
    }

    /// `get_sweep_plan` previews the sweep `focus_train` would run, so
    /// with no filter argument it sizes for the one in the path.
    #[tokio::test]
    async fn the_sweep_plan_sizes_for_the_filter_in_the_path() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut rig = MockFocusRig::new();
        rig.expect_get_filter()
            .returning(|_| Box::pin(async { Ok(Some("Ha".to_owned())) }));
        rig.expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let rig = base_rig(rig, &position);

        let view = get_sweep_plan(&rig, &store, &config(CONFIGURED), "main", None)
            .await
            .unwrap();
        assert_eq!(view.filter.as_deref(), Some("Ha"));
        assert_eq!(
            view.plan.wavelength_nm, 656.0,
            "the wheel's filter, not the 550 nm default"
        );
    }

    /// A wheel that cannot be read leaves the filter in the path
    /// unknown, so the preview is refused naming the train and the
    /// wheel, with the wheel's own error and the argument that plans
    /// without it.
    #[tokio::test]
    async fn the_sweep_plan_refuses_a_wheel_it_cannot_read() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut rig = MockFocusRig::new();
        rig.expect_get_filter().returning(|_| {
            Box::pin(async {
                Err(FocusModelError::ToolCall(
                    "get_filter: failed to get filter position: ASCOM error NOT_CONNECTED: \
                     The communications channel is not connected."
                        .to_owned(),
                ))
            })
        });
        rig.expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let rig = base_rig(rig, &position);

        let err = get_sweep_plan(&rig, &store, &config(CONFIGURED), "main", None)
            .await
            .unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' cannot preview the filter in the path: wheel 'main-fw' could not be \
             read (get_filter: failed to get filter position: ASCOM error NOT_CONNECTED: The \
             communications channel is not connected.); pass filter to preview a named filter \
             without reading the wheel"
        );
    }

    /// A caller that cancels during the wheel read gets the
    /// cancellation, not a refusal of the wheel.
    #[tokio::test]
    async fn a_cancelled_wheel_read_stays_a_cancellation() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut rig = MockFocusRig::new();
        rig.expect_get_filter().returning(|_| {
            Box::pin(async {
                Err(FocusModelError::Cancelled(
                    "the caller cancelled".to_owned(),
                ))
            })
        });
        rig.expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let rig = base_rig(rig, &position);

        let err = get_sweep_plan(&rig, &store, &config(CONFIGURED), "main", None)
            .await
            .unwrap_err();
        assert!(err.is_cancelled(), "{err}");
    }

    /// A named filter is planned from configuration and the record, so
    /// the preview answers without reading the wheel.
    #[tokio::test]
    async fn the_sweep_plan_for_a_named_filter_reads_no_wheel() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut rig = MockFocusRig::new();
        rig.expect_get_filter().never();
        rig.expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let rig = base_rig(rig, &position);

        let view = get_sweep_plan(&rig, &store, &config(CONFIGURED), "main", Some("Ha"))
            .await
            .unwrap();
        assert_eq!(view.filter.as_deref(), Some("Ha"));
    }

    /// The reset adopts the train as it stands and says which fields
    /// it took over, because the offsets it keeps were measured on the
    /// old one.
    #[tokio::test]
    async fn a_reset_reports_the_identity_it_adopted() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("old-cam"),
            Some(wheel_filters()),
        );
        record.set_offsets(Some("Luminance"), [("Ha".to_owned(), 40)].into());
        store.put(record).await.unwrap();

        let view = reset_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        assert_eq!(
            view.adopted,
            vec!["camera_id changed from old-cam to main-cam".to_owned()]
        );
        assert_eq!(view.model.offsets.get("Ha"), Some(&40), "the offsets stay");
        assert_eq!(view.model.model, "fresh");
    }

    /// A camera swapped and not yet connected reports no pixel size;
    /// the reset must not carry the old camera's into the new record,
    /// where it would go stale once the new one reports its own.
    #[tokio::test]
    async fn a_reset_takes_the_trains_optics_as_they_stand() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("old-cam"),
            Some(wheel_filters()),
        );
        record.optics = Some(OpticsIdentity {
            pixel_size_um: Some(5.6),
            ..OpticsIdentity::default()
        });
        store.put(record).await.unwrap();

        let view = reset_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        let optics = view.model.optics.expect("the reset records the optics");
        assert_eq!(
            optics.pixel_size_um, None,
            "the old camera's pixel size goes"
        );
        assert_eq!(optics.filter_wavelengths_nm.get("Ha"), Some(&Some(656.0)));
    }

    /// A store that cannot take a run does not turn a focused train
    /// into a failed call: the focuser is at focus, and the result
    /// says the record is not.
    #[test]
    fn a_run_that_could_not_be_written_is_reported_not_raised() {
        let (recorded, model) = recorded_or_not(
            Err(FocusModelError::Workflow("the disk is full".to_owned())),
            "main",
        );
        assert_eq!(model, "unrecorded");
        assert_eq!(recorded.runs, 0);
        assert!(!recorded.last_good_updated);
        assert_eq!(recorded.error.as_deref(), Some("the disk is full"));
    }

    /// A grid that cannot be walked is an error before anything moves,
    /// which means before the move to the predicted start, not after
    /// it inside the sweep.
    #[tokio::test]
    async fn an_unwalkable_grid_is_refused_before_the_predicted_move() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        record.set_last_good(LastGood {
            filter: Some("Luminance".to_owned()),
            position: 25_400,
            temperature_c: Some(11.0),
            hfr: 1.1,
            at: "2026-09-10T22:00:00Z".to_owned(),
        });
        store.put(record).await.unwrap();

        // step_size 1 over a half width of 4000 is 8001 positions.
        let wide = config(
            r#"{
                "mcp_server_url": "http://127.0.0.1:1/mcp",
                "trains": { "main": {
                    "duration": "10ms", "step_size": 1, "half_width": 4000,
                    "min_fit_points": 3, "max_attempts": 1
                } }
            }"#,
        );
        let mut active = rig(&position);
        active.expect_measure_stars().times(0);
        let cleanup = releasing_rig();

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &wide,
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("more than the cap"), "{err}");
        assert_eq!(position.get(), 25_000, "the predicted move never happened");
        active.checkpoint();
    }

    /// A focuser parked past a bound cannot be put back there, so the
    /// call is refused before it sweeps into range and strands it.
    #[tokio::test]
    async fn a_focuser_outside_its_travel_is_refused_before_it_moves() {
        let store = FocusStore::in_memory();
        let position = Position::new(61_000);
        let mut active = MockFocusRig::new();
        let at = position.clone();
        active.expect_get_focuser_position().returning(move |_| {
            let position = at.get();
            Box::pin(async move {
                Ok(FocuserPosition {
                    position,
                    min_position: Some(0),
                    max_position: Some(60_000),
                    backlash: None,
                })
            })
        });
        let mut active = base_rig(active, &position);
        active
            .expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        active.expect_measure_stars().times(0);
        let cleanup = releasing_rig();

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(
            err.tool_message()
                .contains("outside its configured travel [0, 60000]"),
            "{err}"
        );
        assert_eq!(position.get(), 61_000, "nothing moved");

        let runs = get_focus_runs(&active, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.total, 1, "the refusal is in the history");
        active.checkpoint();
    }

    /// A caller who gives up while the guider is being read has
    /// cancelled the call, not left an unreadable guider behind: the
    /// handshake ends the call rather than sweeping on.
    #[tokio::test]
    async fn a_cancellation_during_the_guider_read_stops_the_call() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_with_plan(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: Vec::new(),
            },
        );
        active.expect_guiding_active().returning(|| {
            Box::pin(async {
                Err(FocusModelError::Cancelled(
                    "the caller cancelled the focus run".to_owned(),
                ))
            })
        });
        active.expect_pause_guiding().times(0);
        active.expect_measure_stars().times(0);
        let cleanup = releasing_rig();

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("cancelled"), "{err}");
        assert_eq!(position.get(), 25_000, "nothing moved");

        let runs = get_focus_runs(&active, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.runs[0].outcome, RunOutcome::Cancelled);
        active.checkpoint();
    }

    /// A guider that will not pause stops the call before anything
    /// moves — and the attempt is still in the history, because that
    /// is where the morning after looks for why the train never
    /// focused.
    #[tokio::test]
    async fn a_guider_that_will_not_pause_is_recorded_as_a_failed_run() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig_with_plan(
            &position,
            RefocusPlan {
                guide_coupled: true,
                steps: Vec::new(),
            },
        );
        active
            .expect_guiding_active()
            .returning(|| Box::pin(async { Ok(true) }));
        active.expect_pause_guiding().returning(|_| {
            Box::pin(async {
                Err(FocusModelError::ToolCall(
                    "the guider will not pause".to_owned(),
                ))
            })
        });
        active.expect_measure_stars().times(0);
        let cleanup = releasing_rig();

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(
            err.tool_message().contains("the guider will not pause"),
            "{err}"
        );
        assert_eq!(position.get(), 25_000, "nothing moved");

        let runs = get_focus_runs(&active, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.total, 1);
        assert_eq!(runs.runs[0].outcome, RunOutcome::Error);
        assert_eq!(
            runs.runs[0].error.as_deref(),
            Some("the guider will not pause"),
            "the run names what refused"
        );
        active.checkpoint();
    }

    /// A move `rp` abandoned for the cancellation can carry the
    /// focuser on after the put-back has landed, so the put-back reads
    /// back and goes again rather than reporting a position it never
    /// confirmed.
    #[tokio::test]
    async fn a_put_back_the_focuser_drifts_out_of_is_repeated() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = rig(&position);
        measures_nothing(&mut active);

        let mut cleanup = releasing_rig();
        let at = position.clone();
        let moves = Arc::new(Mutex::new(0_u32));
        let counted = Arc::clone(&moves);
        cleanup.expect_move_focuser().returning(move |_, to, _| {
            let mut count = counted.lock().unwrap();
            *count += 1;
            // The abandoned sweep move lands after the first put-back.
            at.set(if *count == 1 { 24_991 } else { to });
            Box::pin(async move { Ok(to) })
        });
        let at = position.clone();
        cleanup.expect_get_focuser_position().returning(move |_| {
            let position = at.get();
            Box::pin(async move {
                Ok(FocuserPosition {
                    position,
                    ..FocuserPosition::default()
                })
            })
        });

        let err = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(err.tool_message().contains("not enough stars"), "{err}");
        assert!(
            !err.tool_message().contains("could not be restored"),
            "the second move put it back: {err}"
        );
        assert_eq!(position.get(), 25_000);
        assert_eq!(*moves.lock().unwrap(), 2, "one retry, not a loop");
    }

    /// A focuser whose probe hiccups still focuses: the temperature is
    /// a term of the prediction, not a precondition of the sweep.
    #[tokio::test]
    async fn a_temperature_read_that_fails_is_no_reading_not_a_failed_call() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let mut active = MockFocusRig::new();
        active.expect_get_focuser_temperature().returning(|_| {
            Box::pin(async { Err(FocusModelError::ToolCall("thermistor busy".to_owned())) })
        });
        active
            .expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let mut active = base_rig(active, &position);
        measures_a_v(&mut active, &position, 25_010);
        let cleanup = releasing_rig();

        let outcome = focus_train(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(CONFIGURED),
            &params(None),
            &NoProgress,
        )
        .await
        .unwrap();
        assert_eq!(outcome.temperature_c, None);
        assert_eq!(outcome.position, 25_010, "the sweep ran anyway");
    }

    /// The configured train, another focuser's probe standing in for
    /// its own.
    const STAND_IN: &str = r#"{
        "mcp_server_url": "http://127.0.0.1:1/mcp",
        "trains": {
            "main": {
                "duration": "10ms", "step_size": 10, "half_width": 40,
                "min_fit_points": 3, "max_attempts": 1,
                "temperature_sensor": "oag-focuser"
            }
        }
    }"#;

    /// One focuser's answer to a temperature read.
    type Probe = fn() -> Result<Option<f64>>;

    /// A rig whose own focuser answers a temperature read with `own`
    /// and the stand-in with `stand_in`, read at most `stand_in_reads`
    /// times; it measures a V centred at 25010.
    fn probed_rig(
        position: &Position,
        own: Probe,
        stand_in: Probe,
        stand_in_reads: usize,
    ) -> MockFocusRig {
        let mut rig = MockFocusRig::new();
        rig.expect_get_focuser_temperature()
            .withf(|focuser_id| focuser_id == "main-focuser")
            .returning(move |_| Box::pin(async move { own() }));
        rig.expect_get_focuser_temperature()
            .withf(|focuser_id| focuser_id == "oag-focuser")
            .times(0..=stand_in_reads)
            .returning(move |_| Box::pin(async move { stand_in() }));
        rig.expect_get_refocus_plan()
            .returning(|_| Box::pin(async { Ok(main_plan()) }));
        let mut rig = base_rig(rig, position);
        measures_a_v(&mut rig, position, 25_010);
        rig
    }

    async fn focus_with_stand_in(
        store: &FocusStore,
        active: &MockFocusRig,
    ) -> Result<FocusTrainOutcome> {
        focus_train(
            Rig {
                active,
                cleanup: &releasing_rig(),
            },
            store,
            &config(STAND_IN),
            &params(None),
            &NoProgress,
        )
        .await
    }

    /// A train whose focuser has no probe takes the stand-in's reading
    /// for the prediction and the run, and its record carries the
    /// sensor the readings came from.
    #[tokio::test]
    async fn a_train_whose_focuser_has_no_probe_reads_the_stand_in() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let active = probed_rig(&position, || Ok(None), || Ok(Some(7.5)), 1);

        let outcome = focus_with_stand_in(&store, &active).await.unwrap();
        assert_eq!(outcome.temperature_c, Some(7.5));
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_sensor.as_deref(), Some("oag-focuser"));
        assert_eq!(record.runs[0].temperature_c, Some(7.5));
        assert_eq!(record.last_good[0].temperature_c, Some(7.5));
    }

    /// A focuser with a probe is the one a session refocuses on, so a
    /// stand-in named for its train is refused before anything moves,
    /// and before the sweep is planned, so nothing is recorded.
    #[tokio::test]
    async fn a_stand_in_is_refused_while_the_trains_own_focuser_reports_a_temperature() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let active = probed_rig(&position, || Ok(Some(11.5)), || Ok(Some(7.5)), 0);

        let err = focus_with_stand_in(&store, &active).await.unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' names temperature_sensor 'oag-focuser', but its own focuser \
             'main-focuser' reports a temperature (11.5 °C): a session refocuses on that \
             focuser's readings, so a stand-in would put its baseline on another sensor; remove \
             trains.main.temperature_sensor from focus-model.json"
        );
        assert_eq!(position.get(), 25_000, "nothing moved");
        assert!(
            store.get("main").await.unwrap().is_none(),
            "nothing recorded"
        );
    }

    /// A stand-in without a probe, or whose read fails, is no reading:
    /// the sweep runs without a temperature term.
    #[tokio::test]
    async fn a_stand_in_without_a_reading_is_no_reading() {
        let answers: [Probe; 2] = [
            || Ok(None),
            || {
                Err(FocusModelError::ToolCall(
                    "failed to read focuser temperature: timeout".to_owned(),
                ))
            },
        ];
        for stand_in in answers {
            let store = FocusStore::in_memory();
            let position = Position::new(25_000);
            let active = probed_rig(&position, || Ok(None), stand_in, 1);

            let outcome = focus_with_stand_in(&store, &active).await.unwrap();
            assert_eq!(outcome.temperature_c, None);
            assert_eq!(outcome.position, 25_010, "the sweep ran anyway");
        }
    }

    /// A stand-in `rp` does not know is a mistyped config, refused
    /// before anything moves rather than read as a missing probe on
    /// every sweep.
    #[tokio::test]
    async fn a_stand_in_rp_does_not_know_is_refused() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let active = probed_rig(
            &position,
            || Ok(None),
            || {
                Err(FocusModelError::ToolCall(
                    "focuser not found: oag-focuser".to_owned(),
                ))
            },
            1,
        );

        let err = focus_with_stand_in(&store, &active).await.unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' names temperature_sensor 'oag-focuser', which rp does not know \
             (focuser not found: oag-focuser); name a focuser in rp's config, or remove \
             trains.main.temperature_sensor from focus-model.json"
        );
        assert_eq!(position.get(), 25_000, "nothing moved");
        assert!(
            store.get("main").await.unwrap().is_none(),
            "nothing recorded"
        );
    }

    /// A failed read cannot tell a focuser without a probe from one
    /// whose probe hiccupped, and only the first may stand a sensor in,
    /// so the stand-in is not read at all.
    #[tokio::test]
    async fn a_failed_read_of_the_trains_own_focuser_reads_no_stand_in() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let active = probed_rig(
            &position,
            || Err(FocusModelError::ToolCall("thermistor busy".to_owned())),
            || Ok(Some(7.5)),
            0,
        );

        let outcome = focus_with_stand_in(&store, &active).await.unwrap();
        assert_eq!(outcome.temperature_c, None);
    }

    /// Naming a stand-in makes a record read through the train's own
    /// focuser stale; a reset takes the sensor on and keeps the
    /// offsets.
    #[tokio::test]
    async fn naming_a_stand_in_makes_the_record_stale_until_a_reset_takes_it_on() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = probed_rig(&position, || Ok(None), || Ok(Some(7.5)), 1);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
        );
        record.set_offsets(Some("Luminance"), [("Ha".to_owned(), 46)].into());
        store.put(record).await.unwrap();

        let view = get_focus_model(&rig, &store, &config(STAND_IN), "main")
            .await
            .unwrap();
        assert_eq!(
            view.model,
            "stale: temperature_sensor changed from none to oag-focuser"
        );
        let reset = reset_focus_model(&rig, &store, &config(STAND_IN), "main")
            .await
            .unwrap();
        assert_eq!(
            reset.adopted,
            ["temperature_sensor changed from none to oag-focuser"]
        );
        assert_eq!(reset.model.model, "fresh");
        assert_eq!(
            reset.model.temperature_sensor.as_deref(),
            Some("oag-focuser")
        );
        assert_eq!(reset.model.offsets.get("Ha"), Some(&46));
    }

    /// Neither the reset nor a hand-entered offset takes on a sensor
    /// every sweep would refuse: one rp does not know, or one named on
    /// a train whose own focuser reports a temperature. The record is
    /// left as it was.
    #[tokio::test]
    async fn a_write_refuses_a_stand_in_a_sweep_would_refuse() {
        let unknown = || {
            Err(FocusModelError::ToolCall(
                "get_focuser_temperature: focuser not found: oag-focuser".to_owned(),
            ))
        };
        let cases: [(Probe, Probe, usize, &str); 2] = [
            (|| Ok(None), unknown, 2, "which rp does not know"),
            (
                || Ok(Some(11.5)),
                || Ok(Some(7.5)),
                0,
                "reports a temperature (11.5 °C)",
            ),
        ];
        for (own, stand_in, stand_in_reads, refusal) in cases {
            let store = FocusStore::in_memory();
            let position = Position::new(25_000);
            let rig = probed_rig(&position, own, stand_in, stand_in_reads);
            let held = FocusRecord::new(
                "main",
                Some("main-focuser"),
                Some("main-cam"),
                Some(vec!["Luminance".to_owned(), "Ha".to_owned()]),
            );
            let held = store.put(held).await.unwrap();

            let err = reset_focus_model(&rig, &store, &config(STAND_IN), "main")
                .await
                .unwrap_err();
            assert!(err.tool_message().contains(refusal), "{err}");
            let err = set_focus_offsets(
                &rig,
                &store,
                &config(STAND_IN),
                "main",
                "Luminance",
                [("Ha".to_owned(), 46)].into(),
            )
            .await
            .unwrap_err();
            assert!(err.tool_message().contains(refusal), "{err}");
            assert_eq!(store.get("main").await.unwrap(), Some(held));
        }
    }

    /// After a wheel change the old filter's runs are exactly what an
    /// operator wants to read, so the history takes a name the record
    /// knows even when the wheel no longer does.
    #[tokio::test]
    async fn the_history_answers_for_a_filter_the_wheel_has_lost() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(vec!["Luminance".to_owned(), "OIII".to_owned()]),
        );
        record.push_run(
            FocusRun::new(
                "2026-09-10T22:00:00Z".to_owned(),
                Some("OIII".to_owned()),
                RunOutcome::Confirmed,
                10,
                40,
                crate::sizing::SweepSource::Configured,
            ),
            50,
        );
        store.put(record).await.unwrap();

        let view = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 20, Some("OIII"))
            .await
            .unwrap();
        assert_eq!(view.total, 1, "the wheel has Luminance and Ha now");

        let err = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 20, Some("SII"))
            .await
            .unwrap_err();
        assert!(
            err.tool_message().contains("is not on train 'main'"),
            "a name neither side knows is still refused: {err}"
        );
    }

    /// The model read answers with the model: the last run is a
    /// summary, and its samples are `get_focus_runs`.
    #[tokio::test]
    async fn the_model_reports_the_last_run_without_its_samples() {
        let store = FocusStore::in_memory();
        let position = Position::new(25_000);
        let rig = rig(&position);
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(wheel_filters()),
        );
        let mut run = FocusRun::new(
            "2026-09-10T22:00:00Z".to_owned(),
            Some("Luminance".to_owned()),
            RunOutcome::Confirmed,
            10,
            40,
            crate::sizing::SweepSource::Configured,
        );
        let reference = Reference {
            position: 25_000,
            document_id: "ref".to_owned(),
            listed: 100,
        };
        let confirmation = Confirmation {
            position: 25_010,
            document_id: "c".to_owned(),
            hfr: Some(1.05),
            star_count: 98,
            accepted: true,
            rejected: None,
        };
        run.reference = Some(reference.clone());
        run.confirmation = Some(confirmation.clone());
        run.curve_points = vec![
            crate::sweep::CurvePoint {
                position: 24_990,
                hfr: Some(2.0),
                star_count: 100,
                document_id: "a".to_owned(),
                rejected: None,
            },
            crate::sweep::CurvePoint {
                position: 25_010,
                hfr: Some(1.0),
                star_count: 100,
                document_id: "b".to_owned(),
                rejected: None,
            },
        ];
        record.push_run(run, 50);
        store.put(record).await.unwrap();

        let view = get_focus_model(&rig, &store, &config(CONFIGURED), "main")
            .await
            .unwrap();
        let last = view.last_run.unwrap();
        assert_eq!(last.curve_points_recorded, 2);
        assert_eq!(last.outcome, RunOutcome::Confirmed);
        assert_eq!(last.reference, Some(reference));
        assert_eq!(last.confirmation, Some(confirmation));

        let runs = get_focus_runs(&rig, &store, &config(CONFIGURED), "main", 20, None)
            .await
            .unwrap();
        assert_eq!(runs.runs[0].curve_points.len(), 2, "the samples live here");
    }

    // --- sweeps through the guide camera ----------------------------------

    /// The guiding train's sweep: 9 points, one attempt.
    const GUIDING: &str = r#"{
        "mcp_server_url": "http://127.0.0.1:1/mcp",
        "trains": {
            "guide": {
                "duration": "10ms", "step_size": 10, "half_width": 40,
                "min_fit_points": 3, "max_attempts": 1
            }
        }
    }"#;

    fn guiding_info(shared_with: &[&str]) -> TrainInfo {
        TrainInfo {
            purpose: Some("guiding".to_owned()),
            terminal_focuser_shared_with: shared_with.iter().map(|id| (*id).to_owned()).collect(),
            ..train_info(false, true, true)
        }
    }

    fn guide_params() -> FocusTrainParams {
        FocusTrainParams {
            train_id: "guide".to_owned(),
            filter: None,
            center: None,
            lease_id: None,
        }
    }

    /// What the rig was asked, in order, across both clients.
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    impl Log {
        fn push(&self, entry: String) {
            self.0.lock().unwrap().push(entry);
        }

        fn entries(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }

        /// The id the run's lease was acquired under.
        fn lease_id(&self) -> String {
            let entries = self.entries();
            let acquire = entries
                .iter()
                .find(|entry| entry.starts_with("acquire "))
                .unwrap_or_else(|| panic!("no lease was acquired: {entries:?}"));
            acquire.split(' ').nth(2).unwrap().to_owned()
        }
    }

    /// The why of a lease the unsafe transition ended.
    const ENDED: &str = "ended at the unsafe transition";

    fn lease_name(lease_id: Option<String>) -> String {
        lease_id.unwrap_or_else(|| "-".to_owned())
    }

    /// The guiding train's active client, logging the acquire, the
    /// guider read, and each move and capture with the lease it ran
    /// under. Its plan is guide-coupled, so the handshake reads the
    /// guider, which reports no loop.
    /// An answer `rig` already holds keeps winning.
    fn guiding_rig(
        mut rig: MockFocusRig,
        position: &Position,
        log: &Log,
        refusal: Option<&'static str>,
    ) -> MockFocusRig {
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(guiding_info(&[])) }));
        rig.expect_get_refocus_plan().returning(|_| {
            Box::pin(async {
                Ok(RefocusPlan {
                    guide_coupled: true,
                    steps: vec![PlanStep {
                        focuser_id: "main-focuser".to_owned(),
                        run_train_id: "guide".to_owned(),
                        camera_id: None,
                    }],
                })
            })
        });
        // The guider is idle: the sweep through the guide camera stops
        // nothing.
        rig.expect_guider_state()
            .returning(|| Box::pin(async { Ok(Some("idle".to_owned())) }));
        let seen = log.clone();
        rig.expect_guiding_active().returning(move || {
            seen.push("guiding?".to_owned());
            Box::pin(async { Ok(false) })
        });
        let seen = log.clone();
        rig.expect_acquire_train_lease()
            .returning(move |lease_id, train_ids| {
                seen.push(format!("acquire {} {lease_id}", train_ids.join(",")));
                Box::pin(async move {
                    match refusal {
                        Some(text) => Err(FocusModelError::ToolCall(text.to_owned())),
                        None => Ok(()),
                    }
                })
            });
        let (seen, at) = (log.clone(), position.clone());
        rig.expect_move_focuser().returning(move |_, to, lease_id| {
            seen.push(format!("move {to} {}", lease_name(lease_id)));
            at.set(to);
            Box::pin(async move { Ok(to) })
        });
        let seen = log.clone();
        rig.expect_capture().returning(move |_, _, lease_id| {
            seen.push(format!("capture {}", lease_name(lease_id)));
            Box::pin(async {
                Ok(CaptureResult {
                    document_id: "doc".to_owned(),
                })
            })
        });
        base_rig(rig, position)
    }

    /// The put-back client, logging each move with its lease and the
    /// release. With `ended` `rp` has ended the lease for that reason,
    /// and refuses a move under it.
    fn guiding_cleanup(
        position: &Position,
        log: &Log,
        ended: Option<&'static str>,
    ) -> MockFocusRig {
        let mut rig = MockFocusRig::new();
        let (seen, at) = (log.clone(), position.clone());
        rig.expect_move_focuser().returning(move |_, to, lease_id| {
            seen.push(format!("put back {to} {}", lease_name(lease_id.clone())));
            if let (Some(why), Some(id)) = (ended, lease_id) {
                let text = format!("move_focuser: lease '{id}' is not held: {why}");
                return Box::pin(async move { Err(FocusModelError::ToolCall(text)) });
            }
            at.set(to);
            Box::pin(async move { Ok(to) })
        });
        let at = position.clone();
        rig.expect_get_focuser_position().returning(move |_| {
            let position = at.get();
            Box::pin(async move {
                Ok(FocuserPosition {
                    position,
                    ..FocuserPosition::default()
                })
            })
        });
        let seen = log.clone();
        rig.expect_release_train_lease().returning(move |lease_id| {
            seen.push(format!("release {lease_id}"));
            Box::pin(async { Ok(true) })
        });
        rig
    }

    async fn train_guide(
        active: &MockFocusRig,
        cleanup: &MockFocusRig,
        json: &str,
        store: &FocusStore,
    ) -> Result<FocusTrainOutcome> {
        focus_train(
            Rig { active, cleanup },
            store,
            &config(json),
            &guide_params(),
            &NoProgress,
        )
        .await
    }

    #[tokio::test]
    async fn the_refusal_names_every_train_that_has_the_focuser() {
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(guiding_info(&["main", "wide"])) }));
        let ctx = resolve_train(&rig, &config(CONFIGURED), "guide")
            .await
            .unwrap();
        assert_eq!(
            ctx.check_borrowed_focuser().unwrap_err().tool_message(),
            "guiding train 'guide' has no focuser of its own: its terminal focuser \
             'main-focuser' is in trains 'main', 'wide', whose sweeps focus it"
        );
    }

    /// The guard is the guiding train's alone: an imaging train shares
    /// its focuser with the guiding train and is focused as ever.
    #[tokio::test]
    async fn an_imaging_train_sharing_its_focuser_is_no_training_run() {
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info().returning(|_| {
            Box::pin(async {
                Ok(TrainInfo {
                    purpose: Some("imaging".to_owned()),
                    terminal_focuser_shared_with: vec!["guide".to_owned()],
                    ..train_info(false, true, true)
                })
            })
        });
        let ctx = resolve_train(&rig, &config(CONFIGURED), "main")
            .await
            .unwrap();
        assert!(!ctx.guiding);
        ctx.check_borrowed_focuser().unwrap();
    }

    /// One lease covers the run: taken before the handshake, every
    /// move and capture under it, the put-back too, and released last.
    #[tokio::test]
    async fn a_training_run_holds_one_lease_from_before_the_handshake_to_after_the_put_back() {
        let position = Position::new(25_000);
        let log = Log::default();
        let mut active = guiding_rig(MockFocusRig::new(), &position, &log, None);
        measures_nothing(&mut active);
        let cleanup = guiding_cleanup(&position, &log, None);
        let store = FocusStore::in_memory();

        let err = train_guide(&active, &cleanup, GUIDING, &store)
            .await
            .unwrap_err();

        assert!(err.tool_message().starts_with("not enough stars"), "{err}");
        let id = log.lease_id();
        assert!(id.starts_with("focus-model-"), "{id}");
        let entries = log.entries();
        let (head, rest) = entries.split_at(2);
        assert_eq!(
            head,
            [format!("acquire guide {id}"), "guiding?".to_owned()],
            "the lease comes before the handshake"
        );
        let (walk, tail) = rest.split_at(rest.len() - 2);
        assert_eq!(
            walk.len(),
            19,
            "the reference frame's capture, and a move and a capture per point: {walk:?}"
        );
        for entry in walk {
            assert!(
                entry.ends_with(&format!(" {id}")),
                "{entry} ran outside the lease"
            );
        }
        assert_eq!(
            tail,
            [format!("put back 25000 {id}"), format!("release {id}")]
        );
        assert_eq!(position.get(), 25_000);
    }

    /// A lease `rp` refuses is the call's failure before anything
    /// pauses or moves, and the id is released all the same.
    #[tokio::test]
    async fn a_refused_lease_moves_nothing_and_is_released() {
        let position = Position::new(25_000);
        let log = Log::default();
        let refusal = "acquire_train_lease: focuser 'guide-focuser' in train 'guide' is held \
                       by lease lease-1a2b3c4d (guide-darks)";
        let active = guiding_rig(MockFocusRig::new(), &position, &log, Some(refusal));
        let cleanup = guiding_cleanup(&position, &log, None);
        let store = FocusStore::in_memory();

        let err = train_guide(&active, &cleanup, GUIDING, &store)
            .await
            .unwrap_err();

        assert_eq!(err.tool_message(), refusal);
        let id = log.lease_id();
        assert_eq!(
            log.entries(),
            [format!("acquire guide {id}"), format!("release {id}")]
        );
        assert_eq!(position.get(), 25_000);
    }

    /// A lease that ended under the run fails its next call; the
    /// put-back `rp` refuses under it goes again as an ordinary move.
    #[tokio::test]
    async fn a_put_back_the_ended_lease_refuses_is_sent_again_without_it() {
        let position = Position::new(25_000);
        let log = Log::default();
        let mut active = MockFocusRig::new();
        let seen = log.clone();
        active.expect_capture().returning(move |_, _, lease_id| {
            let lease = lease_name(lease_id);
            seen.push(format!("capture {lease}"));
            let text = format!("capture: lease '{lease}' is not held: {ENDED}");
            Box::pin(async move { Err(FocusModelError::ToolCall(text)) })
        });
        let active = guiding_rig(active, &position, &log, None);
        let cleanup = guiding_cleanup(&position, &log, Some(ENDED));
        let store = FocusStore::in_memory();

        let err = train_guide(&active, &cleanup, GUIDING, &store)
            .await
            .unwrap_err();

        assert!(
            err.tool_message()
                .contains(&format!("is not held: {ENDED}")),
            "{err}"
        );
        let id = log.lease_id();
        let entries = log.entries();
        assert_eq!(
            entries[entries.len() - 3..],
            [
                format!("put back 25000 {id}"),
                "put back 25000 -".to_owned(),
                format!("release {id}"),
            ]
        );
        assert_eq!(position.get(), 25_000);
    }

    /// An operator who released the run's lease by its handle holds the
    /// devices now: the put-back `rp` refuses under the lease is not
    /// sent again, and the error names it.
    #[tokio::test]
    async fn a_run_whose_lease_an_operator_released_puts_nothing_back() {
        const FORCED: &str = "released by an operator, by its handle";
        let position = Position::new(25_000);
        let log = Log::default();
        let mut active = MockFocusRig::new();
        let seen = log.clone();
        active.expect_capture().returning(move |_, _, lease_id| {
            let lease = lease_name(lease_id);
            seen.push(format!("capture {lease}"));
            let text = format!("capture: lease '{lease}' is not held: {FORCED}");
            Box::pin(async move { Err(FocusModelError::ToolCall(text)) })
        });
        let active = guiding_rig(active, &position, &log, None);
        let cleanup = guiding_cleanup(&position, &log, Some(FORCED));
        let store = FocusStore::in_memory();

        let err = train_guide(&active, &cleanup, GUIDING, &store)
            .await
            .unwrap_err();

        let id = log.lease_id();
        assert!(err.tool_message().contains(FORCED), "{err}");
        let entries = log.entries();
        assert!(
            !entries.iter().any(|entry| entry.ends_with(" -")),
            "a put-back went out without the lease: {entries:?}"
        );
        assert_eq!(
            entries[entries.len() - 2..],
            [format!("put back 25000 {id}"), format!("release {id}")]
        );
    }

    /// A plan whose critical focus zone is `cfz_steps`.
    fn plan_with_zone(cfz_steps: Option<f64>) -> SweepPlan {
        SweepPlan {
            step_size: 17,
            half_width: 68,
            points: 9,
            source: crate::sizing::SweepSource::Derived,
            end_ratio: 4.0,
            wavelength_nm: 550.0,
            cfz_steps,
            hfr_focus: None,
            predicted_slope: None,
        }
    }

    /// Half of a 160.064-step zone is 80.032 steps, so a move of 80 is
    /// inside it: the smallest move worth making is 81.
    #[test]
    fn the_smallest_prediction_move_is_half_a_zone_rounded_up() {
        let config = config(r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#);
        assert_eq!(
            min_prediction_move(&config, &plan_with_zone(Some(160.064))),
            81
        );
    }

    /// Half of an 854-step zone is 427 steps exactly, and a move of
    /// 427 is not inside it.
    #[test]
    fn half_a_zone_of_whole_steps_is_the_smallest_prediction_move() {
        let config = config(r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#);
        assert_eq!(
            min_prediction_move(&config, &plan_with_zone(Some(854.0))),
            427
        );
    }

    #[test]
    fn the_configured_floor_is_the_smallest_prediction_move_beneath_a_narrow_zone_or_none() {
        let config = config(r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#);
        assert_eq!(min_prediction_move(&config, &plan_with_zone(Some(4.0))), 5);
        assert_eq!(min_prediction_move(&config, &plan_with_zone(None)), 5);
    }
}
