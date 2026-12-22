//! The flats workflow (docs/services/calibrator-flats.md § Tools).
//!
//! Train resolution, the proportional exposure search with its
//! brightness ladder and floor (§ Exposure search), the cover/panel
//! guard, and the bodies of `train_flats`, `take_flats`,
//! `get_flat_training` and `delete_flat_training`.
//!
//! Everything here but `delete_flat_training`, which reads and writes the
//! store alone, talks to `rp` through [`FlatsRig`], a trait the real
//! [`crate::mcp_client::McpClient`] implements and `mockall` mocks in the
//! unit tests. A tool body gets a [`Rig`] pair: the `active` rig, whose
//! calls the caller's cancellation reaches, and the `cleanup` rig, whose
//! calls it cannot — panel off and cover restore run on the latter.

use std::time::Duration;

use async_trait::async_trait;
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::Config;
use crate::error::{CalibratorFlatsError, Result};
use crate::store::{record_key, CameraFacts, CaptureSettings, Deletion, FlatRecord, FlatStore};

// ---------------------------------------------------------------------------
// What the workflow needs from rp
// ---------------------------------------------------------------------------

/// What a capture is for: a throwaway search exposure, or a flat filed
/// as `frame_type: "Flat"`. Both are lit by the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    Probe,
    Flat,
}

/// The members of a train as `rp`'s `get_train_info` reports them.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TrainInfo {
    #[serde(default)]
    pub camera_id: Option<String>,
    #[serde(default)]
    pub filter_wheel_id: Option<String>,
    /// The wheel's configured names in position order; `None` without a
    /// sole wheel.
    #[serde(default)]
    pub filters: Option<Vec<String>>,
    #[serde(default)]
    pub calibrator_id: Option<String>,
}

/// What `get_camera_info` reports: the search bounds, the facts a record
/// is only valid at, and the settings the camera has and is at.
///
/// Not its `bin_x`/`bin_y`: those are what the last capture left, and
/// every capture here names its own binning
/// (docs/services/calibrator-flats.md § Binning and camera settings).
#[derive(Debug, Clone, Deserialize)]
pub struct CameraInfo {
    pub max_adu: u32,
    #[serde(with = "humantime_serde")]
    pub exposure_min: Duration,
    #[serde(with = "humantime_serde")]
    pub exposure_max: Duration,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    /// The name of the camera's current readout mode; `None` when `rp`
    /// reports none. A record names its mode, never the mode's index,
    /// which shifts when a camera SDK lists a mode more or less.
    #[serde(default)]
    pub readout_mode_name: Option<String>,
    /// The index of the camera's current readout mode; `None` for a
    /// camera without readout modes.
    #[serde(default)]
    pub readout_mode: Option<u32>,
    /// The names of the camera's readout modes; `None` for a camera
    /// without them.
    #[serde(default)]
    pub readout_modes: Option<Vec<String>>,
}

impl CameraInfo {
    /// The facts a record is judged against, for the camera `camera_id`.
    #[must_use]
    pub fn facts(&self, camera_id: &str) -> CameraFacts {
        CameraFacts {
            camera_id: camera_id.to_owned(),
            max_adu: self.max_adu,
            gain: self.gain,
            offset: self.offset,
            readout_mode: self.readout_mode_name.clone(),
        }
    }
}

/// Result from the `capture` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct CaptureResult {
    pub image_path: String,
    pub document_id: String,
}

/// Result from the `compute_image_stats` tool.
#[derive(Debug, Clone, Deserialize)]
pub struct ImageStats {
    pub median_adu: u32,
}

/// The `rp` tools the workflow drives, behind a trait so the bodies can
/// be tested against a mock rig.
#[async_trait]
#[cfg_attr(test, mockall::automock)]
pub trait FlatsRig: Send + Sync {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo>;
    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo>;
    /// The cover state name as `rp` reports it (`NotPresent` | `Closed` |
    /// `Moving` | `Open` | `Unknown` | `Error`).
    async fn get_cover_state(&self, calibrator_id: &str) -> Result<String>;
    async fn close_cover(&self, calibrator_id: &str) -> Result<()>;
    async fn open_cover(&self, calibrator_id: &str) -> Result<()>;
    /// Light the panel; returns the brightness `rp` applied (the device
    /// maximum when `brightness` is `None`).
    async fn calibrator_on(&self, calibrator_id: &str, brightness: Option<u32>) -> Result<u32>;
    async fn calibrator_off(&self, calibrator_id: &str) -> Result<()>;
    async fn set_filter(&self, filter_wheel_id: &str, filter: &str) -> Result<()>;
    /// Capture at `settings`, which `rp` sets on the camera before the
    /// exposure.
    async fn capture(
        &self,
        camera_id: &str,
        duration: Duration,
        settings: &CaptureSettings,
        frame: Frame,
    ) -> Result<CaptureResult>;
    async fn compute_image_stats(&self, image_path: &str, document_id: &str) -> Result<ImageStats>;
}

/// Where a tool body reports progress: the rmcp `notifications/progress`
/// relay in `tools.rs`, or nowhere.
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
    pub active: &'a dyn FlatsRig,
    pub cleanup: &'a dyn FlatsRig,
}

// ---------------------------------------------------------------------------
// Parameters and outcomes
// ---------------------------------------------------------------------------

/// `train_flats` arguments.
#[derive(Debug, Clone)]
pub struct TrainFlatsParams {
    pub train_id: String,
    pub filters: Option<Vec<String>>,
    pub brightness: Option<u32>,
    /// The binning and settings every probe is taken at and every record
    /// is keyed and stamped with.
    pub settings: CaptureSettings,
}

/// `take_flats` arguments.
#[derive(Debug, Clone)]
pub struct TakeFlatsParams {
    pub train_id: String,
    pub count: u32,
    pub filters: Option<Vec<String>>,
    /// The binning and settings every flat is taken at, and the records
    /// read are those trained at them.
    pub settings: CaptureSettings,
}

/// `delete_flat_training` arguments.
#[derive(Debug, Clone)]
pub struct DeleteFlatTrainingParams {
    pub train_id: String,
    /// The filters whose records go, by the names the records carry, a
    /// `None` entry naming a filterless train's record; `None` for every
    /// record of the train at the settings.
    pub filters: Option<Vec<Option<String>>>,
    /// The binning and settings of the records that go, a `None` setting
    /// matching a record that names none.
    pub settings: CaptureSettings,
}

/// One filter `train_flats` could not converge; nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unconverged {
    pub filter: Option<String>,
    #[serde(with = "humantime_serde")]
    pub best_duration: Duration,
    pub median_adu: u32,
}

/// The `train_flats` result.
#[derive(Debug, Clone, Serialize)]
pub struct TrainFlatsOutcome {
    pub train_id: String,
    pub trained: Vec<FlatRecord>,
    pub unconverged: Vec<Unconverged>,
    pub cover_restored: bool,
    pub warnings: Vec<String>,
}

/// A flat whose median left the verification band.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutOfRange {
    pub image_path: String,
    pub median_adu: u32,
}

/// One filter's `take_flats` result.
#[derive(Debug, Clone, Serialize)]
pub struct FilterFlats {
    pub filter: Option<String>,
    #[serde(with = "humantime_serde")]
    pub duration: Duration,
    pub brightness: u32,
    /// The binning the flats were taken at: the call's.
    pub binning: Binning,
    pub frames: u32,
    pub out_of_range: Vec<OutOfRange>,
}

/// The `take_flats` result.
#[derive(Debug, Clone, Serialize)]
pub struct TakeFlatsOutcome {
    pub train_id: String,
    /// The call's binning and settings, which every flat was taken at.
    #[serde(flatten)]
    pub settings: CaptureSettings,
    pub filters: Vec<FilterFlats>,
    pub total_frames: u32,
    pub cover_restored: bool,
    pub warnings: Vec<String>,
}

/// One stored record judged against the live camera.
#[derive(Debug, Clone, Serialize)]
pub struct TrainingView {
    pub record: FlatRecord,
    /// `"trained"`, `"stale"`, or `"unknown"` while the camera cannot be
    /// read.
    pub status: &'static str,
    /// Each changed field, `<field> changed from <recorded> to <current>`.
    pub stale: Vec<String>,
    /// Why the status is `"unknown"`: the failed camera read's message.
    pub reason: Option<String>,
}

/// The `get_flat_training` result.
#[derive(Debug, Clone, Serialize)]
pub struct TrainingOutcome {
    pub train_id: String,
    /// The train's camera as `rp` reports it; `None` when it could not be
    /// read.
    pub camera: Option<CameraFacts>,
    /// The failed `get_camera_info`'s message, when it failed.
    pub camera_error: Option<String>,
    pub records: Vec<TrainingView>,
}

/// The `delete_flat_training` result.
#[derive(Debug, Clone, Serialize)]
pub struct DeleteOutcome {
    pub train_id: String,
    /// The call's binning and settings, which every deleted record was
    /// trained at.
    #[serde(flatten)]
    pub settings: CaptureSettings,
    /// Each record deleted, in key order.
    pub deleted: Vec<FlatRecord>,
}

// ---------------------------------------------------------------------------
// Train resolution
// ---------------------------------------------------------------------------

/// A train as the workflow sees it: the resolved members and the
/// capture groups (`filters`) a tool call works through.
#[derive(Debug, Clone)]
pub struct TrainContext {
    pub train_id: String,
    pub camera_id: String,
    pub calibrator_id: Option<String>,
    pub filter_wheel_id: Option<String>,
    /// The capture groups in order: the requested (or every) wheel
    /// filter, or the single `None` group of a filterless train.
    pub filters: Vec<Option<String>>,
    pub camera: CameraInfo,
}

impl TrainContext {
    /// The camera facts a record is judged against.
    #[must_use]
    pub fn camera_facts(&self) -> CameraFacts {
        self.camera.facts(&self.camera_id)
    }

    /// The cover calibrator an actuating tool needs.
    fn calibrator(&self) -> Result<&str> {
        self.calibrator_id.as_deref().ok_or_else(|| {
            CalibratorFlatsError::Workflow(format!(
                "train '{}' has no cover calibrator",
                self.train_id
            ))
        })
    }

    /// Check a call's settings against what the camera has
    /// (docs/services/calibrator-flats.md § Binning and camera settings):
    /// `null` only for a property the camera does not have, a value only
    /// for one it has, and a readout mode the camera lists, matched
    /// exactly as `capture` matches it. The binning is `rp`'s to check,
    /// when it captures.
    ///
    /// # Errors
    ///
    /// [`CalibratorFlatsError::Workflow`] naming the first setting that
    /// fails.
    pub fn check_settings(&self, settings: &CaptureSettings) -> Result<()> {
        let camera = &self.camera_id;
        let refuse = |message: String| Err(CalibratorFlatsError::Workflow(message));
        let modes = self
            .camera
            .readout_modes
            .as_deref()
            .filter(|modes| !modes.is_empty());
        // A camera in a readout mode whose list rp could not read at
        // connect has modes the run cannot name: neither a name nor a
        // null would say what its flats are taken at.
        if modes.is_none() && self.camera.readout_mode.is_some() {
            return refuse(format!(
                "camera '{camera}' is in a readout mode, but rp could not read its readout modes \
                 when it connected; reconnect the camera"
            ));
        }
        match (modes, settings.readout_mode.as_deref()) {
            (None, Some(_)) => {
                return refuse(format!(
                    "camera '{camera}' has no readout modes; pass readout_mode null"
                ));
            }
            (Some(modes), None) => {
                return refuse(format!(
                    "camera '{camera}' has readout modes ({}); name the readout mode its flats are taken at",
                    modes.join(", ")
                ));
            }
            (Some(modes), Some(mode)) if !modes.iter().any(|listed| listed == mode) => {
                return refuse(format!(
                    "readout mode '{mode}' is not one of camera '{camera}''s readout modes ({})",
                    modes.join(", ")
                ));
            }
            _ => {}
        }
        for (property, article, argument, has, named) in [
            (
                "Gain",
                "a",
                "gain",
                self.camera.gain.is_some(),
                settings.gain.is_some(),
            ),
            (
                "Offset",
                "an",
                "offset",
                self.camera.offset.is_some(),
                settings.offset.is_some(),
            ),
        ] {
            match (has, named) {
                (true, false) => {
                    return refuse(format!(
                        "camera '{camera}' has {article} {property}; name the {argument} its flats are taken at"
                    ));
                }
                (false, true) => {
                    return refuse(format!(
                        "camera '{camera}' has no {property}; pass {argument} null"
                    ));
                }
                _ => {}
            }
        }
        debug!(camera_id = %camera, %settings, "the call's settings are the camera's");
        Ok(())
    }

    /// Refuse, before anything moves, a filter the store could not key a
    /// record for at `settings`.
    ///
    /// # Errors
    ///
    /// The store's [`crate::store::StoreError::InvalidKey`].
    fn check_keys(&self, settings: &CaptureSettings) -> Result<()> {
        for filter in &self.filters {
            record_key(&self.train_id, filter.as_deref(), settings)?;
        }
        Ok(())
    }
}

/// Resolve `train_id` through `rp` and select the capture groups
/// (docs/services/calibrator-flats.md § Filter selection). Reads only:
/// `get_train_info` and `get_camera_info`.
///
/// # Errors
///
/// Returns [`CalibratorFlatsError::Workflow`] if the train has no
/// camera, if `requested` is given for a filterless train, is empty, or
/// names a filter the wheel does not have, or if the wheel has no
/// configured names; and the `rp` error for an unknown train.
pub async fn resolve_train(
    rig: &dyn FlatsRig,
    train_id: &str,
    requested: Option<&[String]>,
) -> Result<TrainContext> {
    let members = resolve_members(rig, train_id, requested).await?;
    let camera = rig.get_camera_info(&members.camera_id).await?;
    Ok(TrainContext {
        train_id: train_id.to_owned(),
        camera_id: members.camera_id,
        calibrator_id: members.calibrator_id,
        filter_wheel_id: members.filter_wheel_id,
        filters: members.filters,
        camera,
    })
}

/// A train's members and capture groups, before its camera is read.
struct TrainMembers {
    camera_id: String,
    calibrator_id: Option<String>,
    filter_wheel_id: Option<String>,
    filters: Vec<Option<String>>,
}

/// The `get_train_info` half of [`resolve_train`]: the members and the
/// capture groups, with the same errors bar the camera's read.
async fn resolve_members(
    rig: &dyn FlatsRig,
    train_id: &str,
    requested: Option<&[String]>,
) -> Result<TrainMembers> {
    let info = rig.get_train_info(train_id).await?;
    let camera_id = info.camera_id.ok_or_else(|| {
        CalibratorFlatsError::Workflow(format!("train '{train_id}' has no camera"))
    })?;

    let filters: Vec<Option<String>> = match (&info.filter_wheel_id, requested) {
        (None, Some(_)) => {
            return Err(CalibratorFlatsError::Workflow(format!(
                "train '{train_id}' has no filter wheel; do not pass filters"
            )));
        }
        (None, None) => vec![None],
        (Some(wheel), requested) => {
            let names = info.filters.clone().unwrap_or_default();
            if names.is_empty() {
                return Err(CalibratorFlatsError::Workflow(format!(
                    "the filter wheel '{wheel}' of train '{train_id}' has no configured filters"
                )));
            }
            match requested {
                None => names.into_iter().map(Some).collect(),
                Some([]) => {
                    return Err(CalibratorFlatsError::Workflow(
                        "filters must name at least one filter".to_owned(),
                    ));
                }
                Some(list) => {
                    if let Some(unknown) = list.iter().find(|f| !names.contains(f)) {
                        return Err(CalibratorFlatsError::Workflow(format!(
                            "filter '{unknown}' is not on train '{train_id}' (wheel '{wheel}' has: {})",
                            names.join(", ")
                        )));
                    }
                    list.iter().cloned().map(Some).collect()
                }
            }
        }
    };

    Ok(TrainMembers {
        camera_id,
        calibrator_id: info.calibrator_id,
        filter_wheel_id: info.filter_wheel_id,
        filters,
    })
}

/// How a capture group is named in messages.
fn filter_label(filter: Option<&str>) -> String {
    filter.map_or_else(|| "(no filter)".to_owned(), str::to_owned)
}

// ---------------------------------------------------------------------------
// The exposure search
// ---------------------------------------------------------------------------

/// The 50 % target for a camera.
fn target_adu(max_adu: u32) -> Result<u32> {
    let target = max_adu / 2;
    if target == 0 {
        return Err(CalibratorFlatsError::Workflow(format!(
            "the camera reports max_adu {max_adu}; the 50 % target is 0"
        )));
    }
    Ok(target)
}

/// The proportional step: `current * (target / median)`, doubling when
/// the median is zero. Unrounded and unclamped — the caller rounds it
/// and applies the floor and the ceiling, because a step *below* the
/// floor is information: it ends the pass as over-bright.
fn proposed_duration(current: Duration, target_adu: u32, last_median: u32) -> Duration {
    if last_median == 0 {
        return current.saturating_mul(2);
    }
    let ratio = f64::from(target_adu) / f64::from(last_median);
    Duration::try_from_secs_f64(current.as_secs_f64() * ratio).unwrap_or(Duration::MAX)
}

/// A search exposure rounded to the nearest whole millisecond, or below
/// a millisecond to the nearest whole microsecond, half a step rounding
/// up. The search converges within `tolerance` (5 % by default), so a
/// finer duration means nothing for a flat; it would only reach the
/// record and the flats' file names (docs/services/calibrator-flats.md
/// § Exposure search).
fn round_exposure(duration: Duration) -> Duration {
    let nanos = duration.subsec_nanos();
    // Both steps divide a second, so what lies under a step is in the
    // subsecond part.
    let (step, under) = if duration >= Duration::from_millis(1) {
        (Duration::from_millis(1), nanos % 1_000_000)
    } else {
        (Duration::from_micros(1), nanos % 1_000)
    };
    let under = Duration::from_nanos(u64::from(under));
    let down = duration.saturating_sub(under);
    if under.saturating_mul(2) < step {
        return down;
    }
    down.checked_add(step).unwrap_or(down)
}

/// Fractional deviation of a measured median from the target.
fn deviation(target_adu: u32, median: u32) -> f64 {
    (f64::from(median) - f64::from(target_adu)).abs() / f64::from(target_adu)
}

/// What a run's search aims at and its records stamp: the camera's
/// `max_adu` and its 50 % target, read once the run's first probe has
/// put the camera in the call's settings, since a readout mode can change
/// the `MaxADU` (docs/services/calibrator-flats.md § Binning and camera
/// settings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Aim {
    max_adu: u32,
    target: u32,
}

impl Aim {
    /// Read the aim off the camera as it is now.
    async fn read(rig: &dyn FlatsRig, camera_id: &str) -> Result<Self> {
        let camera = rig.get_camera_info(camera_id).await?;
        let aim = Self {
            max_adu: camera.max_adu,
            target: target_adu(camera.max_adu)?,
        };
        debug!(
            camera_id,
            max_adu = aim.max_adu,
            target_adu = aim.target,
            "read the camera facts in the call's settings"
        );
        Ok(aim)
    }
}

/// One pass of the search, at one brightness level.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SearchOutcome {
    /// The converged exposure, or the best guess when not.
    duration: Duration,
    median: u32,
    iterations: u32,
    converged: bool,
    /// The pass ended pinned over the target — by saturation, or by a
    /// step that wanted less than the floor — so dimming the panel is
    /// the way down.
    over_bright: bool,
    /// Why the ladder stopped when the panel refused its step, for the
    /// result's warnings.
    refused: Option<String>,
}

/// One pass of the search. `aim` is read after the pass's first probe
/// when the run has none yet, and that probe is judged against it.
#[expect(
    clippy::too_many_arguments,
    reason = "the search bounds are distinct facts (config floor, camera ceiling, pass start) and a struct would only rename them"
)]
async fn search_pass(
    rig: &dyn FlatsRig,
    camera_id: &str,
    settings: &CaptureSettings,
    config: &Config,
    aim: &mut Option<Aim>,
    floor: Duration,
    ceiling: Duration,
    start: Duration,
    progress: &dyn Progress,
    ticks: &mut u32,
    label: &str,
) -> Result<SearchOutcome> {
    let mut duration = round_exposure(start).max(floor).min(ceiling);
    let mut last_median = 0u32;

    for iteration in 1..=config.max_iterations {
        let captured = rig
            .capture(camera_id, duration, settings, Frame::Probe)
            .await?;
        let target = match *aim {
            Some(known) => known.target,
            None => aim.insert(Aim::read(rig, camera_id).await?).target,
        };
        let stats = rig
            .compute_image_stats(&captured.image_path, &captured.document_id)
            .await?;
        last_median = stats.median_adu;
        let dev = deviation(target, last_median);
        *ticks = ticks.saturating_add(1);
        progress
            .tick(
                f64::from(*ticks),
                None,
                format!(
                    "{label}: {} → median {last_median} ADU (target {target})",
                    humantime::format_duration(duration)
                ),
            )
            .await;
        debug!(
            filter = %label,
            iteration,
            duration = %humantime::format_duration(duration),
            median_adu = last_median,
            target_adu = target,
            deviation = format!("{:.1}%", dev * 100.0),
            "exposure iteration"
        );

        if dev <= config.tolerance {
            return Ok(SearchOutcome {
                duration,
                median: last_median,
                iterations: iteration,
                converged: true,
                over_bright: false,
                refused: None,
            });
        }

        let wanted = round_exposure(proposed_duration(duration, target, last_median));
        if wanted < floor {
            debug!(
                filter = %label,
                wanted = %humantime::format_duration(wanted),
                floor = %humantime::format_duration(floor),
                "the step wants less than the floor: over-bright"
            );
            return Ok(SearchOutcome {
                duration,
                median: last_median,
                iterations: iteration,
                converged: false,
                over_bright: true,
                refused: None,
            });
        }
        duration = wanted.min(ceiling);
    }

    Ok(SearchOutcome {
        duration,
        median: last_median,
        iterations: config.max_iterations,
        converged: false,
        over_bright: aim.is_some_and(|aim| last_median > aim.target),
        refused: None,
    })
}

/// ASCOM's `INVALID_VALUE`: the code a panel refusing a brightness relays
/// through `rp`.
const ASCOM_INVALID_VALUE: u16 = 0x401;

/// The search with its brightness ladder (docs/services/calibrator-flats.md
/// § Exposure search): a pass that ends over-bright halves the panel and
/// runs again from its last duration, down to a brightness floor of 1. A
/// step the panel refuses ends the ladder like the floor does. `brightness`
/// is the level the panel is lit at, updated in place as the ladder dims
/// it, so the caller records the level the search ended at.
#[expect(
    clippy::too_many_arguments,
    reason = "the ladder threads the pass inputs plus the two accumulators (brightness, ticks) through one call site per group"
)]
async fn search_with_ladder(
    rig: &dyn FlatsRig,
    ctx: &TrainContext,
    settings: &CaptureSettings,
    config: &Config,
    aim: &mut Option<Aim>,
    brightness: &mut u32,
    progress: &dyn Progress,
    ticks: &mut u32,
    filter: Option<&str>,
) -> Result<SearchOutcome> {
    let label = filter_label(filter);
    let floor = config.min_exposure.max(ctx.camera.exposure_min);
    let ceiling = ctx.camera.exposure_max;
    let mut start = config.initial_duration;
    let mut total_iterations = 0u32;

    loop {
        let mut pass = search_pass(
            rig,
            &ctx.camera_id,
            settings,
            config,
            aim,
            floor,
            ceiling,
            start,
            progress,
            ticks,
            &label,
        )
        .await?;
        total_iterations = total_iterations.saturating_add(pass.iterations);
        pass.iterations = total_iterations;
        if pass.converged {
            return Ok(pass);
        }

        let halved = *brightness / 2;
        if !pass.over_bright || halved == 0 {
            return Ok(pass);
        }
        info!(
            filter = %label,
            brightness = halved,
            median_adu = pass.median,
            target_adu = ?aim.map(|aim| aim.target),
            "panel over-bright, stepping brightness down"
        );
        let applied = match rig.calibrator_on(ctx.calibrator()?, Some(halved)).await {
            Ok(applied) => applied,
            Err(CalibratorFlatsError::Device {
                code: ASCOM_INVALID_VALUE,
                message,
            }) => {
                warn!(
                    filter = %label,
                    asked = halved,
                    brightness = *brightness,
                    %message,
                    "the panel refused the dimmer level; ending the search"
                );
                pass.refused = Some(format!(
                    "the panel refused brightness {halved} and stayed at {}: {message}",
                    *brightness
                ));
                return Ok(pass);
            }
            Err(e) => return Err(e),
        };
        if applied >= *brightness {
            warn!(
                filter = %label,
                asked = halved,
                applied,
                "the panel did not dim; ending the search"
            );
            return Ok(pass);
        }
        *brightness = applied;
        start = pass.duration;
    }
}

// ---------------------------------------------------------------------------
// The cover / panel guard
// ---------------------------------------------------------------------------

/// The cover and panel for the length of a tool body: the cover's
/// initial state is read before anything moves, the cover is closed,
/// and [`PanelSession::finish`] puts things back on every exit.
pub struct PanelSession {
    calibrator_id: String,
    started_open: bool,
}

/// What cleanup did.
#[derive(Debug, Default)]
pub struct Cleanup {
    /// The cover started open and was reopened.
    pub cover_restored: bool,
    pub warnings: Vec<String>,
}

impl PanelSession {
    /// Read the cover state, then close the cover. A failed read aborts
    /// with nothing to clean up.
    ///
    /// # Errors
    ///
    /// Returns the `rp` error of `get_cover_state` or `close_cover`.
    pub async fn start(rig: &dyn FlatsRig, calibrator_id: &str) -> Result<Self> {
        let initial = rig.get_cover_state(calibrator_id).await?;
        debug!(calibrator_id, initial_cover = %initial, "recorded the initial cover state");
        rig.close_cover(calibrator_id).await?;
        Ok(Self {
            calibrator_id: calibrator_id.to_owned(),
            started_open: initial == "Open",
        })
    }

    /// Light the panel; returns the brightness applied.
    ///
    /// # Errors
    ///
    /// Returns the `rp` error of `calibrator_on`.
    pub async fn light(&self, rig: &dyn FlatsRig, brightness: Option<u32>) -> Result<u32> {
        rig.calibrator_on(&self.calibrator_id, brightness).await
    }

    /// Panel off; cover reopened only if it started open. Nothing here
    /// fails: every problem is a warning, and a reopen `rp` refuses for
    /// safety says the cover correctly stays closed.
    pub async fn finish(self, rig: &dyn FlatsRig) -> Cleanup {
        let mut cleanup = Cleanup::default();
        if let Err(e) = rig.calibrator_off(&self.calibrator_id).await {
            warn!(error = %e, "failed to turn the panel off during cleanup");
            cleanup.warnings.push(format!(
                "calibrator_off failed during cleanup: {}",
                e.tool_message()
            ));
        }
        if !self.started_open {
            debug!("the cover did not start open; leaving it closed");
            return cleanup;
        }
        match rig.open_cover(&self.calibrator_id).await {
            Ok(()) => cleanup.cover_restored = true,
            Err(CalibratorFlatsError::SafetyRefused(message)) => {
                warn!(%message, "open_cover refused for safety; the cover stays closed");
                cleanup.warnings.push(format!(
                    "open_cover was refused — conditions are unsafe, the cover stays closed: {message}"
                ));
            }
            Err(e) => {
                warn!(error = %e, "failed to reopen the cover during cleanup");
                cleanup.warnings.push(format!(
                    "open_cover failed during cleanup — the cover stays closed: {}",
                    e.tool_message()
                ));
            }
        }
        cleanup
    }
}

// ---------------------------------------------------------------------------
// train_flats
// ---------------------------------------------------------------------------

/// The `train_flats` body (docs/services/calibrator-flats.md § `train_flats`).
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], a
/// [`CalibratorFlatsError::Workflow`] for a train without a calibrator,
/// and — after cleanup — any `rp`, store or cancellation error of the
/// run itself.
pub async fn train_flats(
    rig: Rig<'_>,
    store: &FlatStore,
    config: &Config,
    params: &TrainFlatsParams,
    progress: &dyn Progress,
) -> Result<TrainFlatsOutcome> {
    let ctx = resolve_train(rig.active, &params.train_id, params.filters.as_deref()).await?;
    let calibrator_id = ctx.calibrator()?.to_owned();
    ctx.check_settings(&params.settings)?;
    ctx.check_keys(&params.settings)?;
    info!(
        train_id = %ctx.train_id,
        camera_id = %ctx.camera_id,
        settings = %params.settings,
        groups = ctx.filters.len(),
        "training flats"
    );

    let session = PanelSession::start(rig.active, &calibrator_id).await?;
    let outcome = train_body(
        rig.active,
        store,
        config,
        &ctx,
        &params.settings,
        params.brightness,
        progress,
    )
    .await;
    let cleanup = session.finish(rig.cleanup).await;

    let (trained, unconverged, mut warnings) = outcome?;
    warnings.extend(cleanup.warnings);
    Ok(TrainFlatsOutcome {
        train_id: ctx.train_id,
        trained,
        unconverged,
        cover_restored: cleanup.cover_restored,
        warnings,
    })
}

/// The training loop. Every filter's search starts with the panel lit at
/// `start`, the call's starting level (the device maximum when `None`),
/// so a level an earlier filter's ladder dimmed to never caps a later
/// filter. The camera facts the records stamp, and the target the search
/// aims at, are read after the run's first probe.
async fn train_body(
    rig: &dyn FlatsRig,
    store: &FlatStore,
    config: &Config,
    ctx: &TrainContext,
    settings: &CaptureSettings,
    start: Option<u32>,
    progress: &dyn Progress,
) -> Result<(Vec<FlatRecord>, Vec<Unconverged>, Vec<String>)> {
    let mut trained = Vec::new();
    let mut unconverged = Vec::new();
    let mut warnings = Vec::new();
    let mut ticks = 0u32;
    let mut aim: Option<Aim> = None;

    for filter in &ctx.filters {
        let mut brightness = rig.calibrator_on(ctx.calibrator()?, start).await?;
        debug!(
            filter = %filter_label(filter.as_deref()),
            brightness,
            "panel lit at the starting level"
        );
        if let (Some(wheel), Some(name)) = (&ctx.filter_wheel_id, filter) {
            debug!(filter = %name, "switching filter");
            rig.set_filter(wheel, name).await?;
        }
        let pass = search_with_ladder(
            rig,
            ctx,
            settings,
            config,
            &mut aim,
            &mut brightness,
            progress,
            &mut ticks,
            filter.as_deref(),
        )
        .await?;
        let label = filter_label(filter.as_deref());
        // A pass converges only on a probe it judged, so its aim is read.
        if let (true, Some(aim)) = (pass.converged, aim) {
            info!(
                filter = %label,
                duration = %humantime::format_duration(pass.duration),
                median_adu = pass.median,
                brightness,
                iterations = pass.iterations,
                "exposure converged; recording"
            );
            let record = FlatRecord {
                train_id: ctx.train_id.clone(),
                filter: filter.clone(),
                duration: pass.duration,
                brightness,
                median_adu: pass.median,
                bin_x: settings.binning.x,
                bin_y: settings.binning.y,
                gain: settings.gain,
                offset: settings.offset,
                readout_mode: settings.readout_mode.clone(),
                max_adu: aim.max_adu,
                camera_id: ctx.camera_id.clone(),
                trained_at: format!("{:.0}", jiff::Timestamp::now()),
            };
            store.put(record.clone()).await?;
            trained.push(record);
        } else {
            warn!(
                filter = %label,
                duration = %humantime::format_duration(pass.duration),
                median_adu = pass.median,
                iterations = pass.iterations,
                "exposure did not converge; nothing recorded"
            );
            if let Some(why) = &pass.refused {
                warnings.push(format!("{label}: {why}"));
            }
            unconverged.push(Unconverged {
                filter: filter.clone(),
                best_duration: pass.duration,
                median_adu: pass.median,
            });
        }
    }
    Ok((trained, unconverged, warnings))
}

// ---------------------------------------------------------------------------
// take_flats
// ---------------------------------------------------------------------------

/// The `take_flats` body (docs/services/calibrator-flats.md § `take_flats`).
///
/// # Errors
///
/// Returns the resolution errors of [`resolve_train`], a
/// [`CalibratorFlatsError::Workflow`] for a zero `count`, a train without
/// a calibrator, settings the camera does not have, or any filter
/// untrained or stale at the call's settings — all before anything is
/// actuated — and, after cleanup, a record whose `max_adu` differs once
/// the first flat has put the camera in the call's readout mode, and any
/// `rp` or cancellation error of the run itself.
pub async fn take_flats(
    rig: Rig<'_>,
    store: &FlatStore,
    config: &Config,
    params: &TakeFlatsParams,
    progress: &dyn Progress,
) -> Result<TakeFlatsOutcome> {
    if params.count == 0 {
        return Err(CalibratorFlatsError::Workflow(
            "count must be at least 1".to_owned(),
        ));
    }
    let ctx = resolve_train(rig.active, &params.train_id, params.filters.as_deref()).await?;
    let calibrator_id = ctx.calibrator()?.to_owned();
    let settings = &params.settings;
    ctx.check_settings(settings)?;

    // Pre-flight: every filter trained at the call's settings and
    // current, or nothing moves. A record's max_adu is judged now only
    // while the camera is in the call's readout mode.
    let facts = ctx.camera_facts();
    let in_mode = facts.readout_mode == settings.readout_mode;
    let mut plan: Vec<(Option<String>, FlatRecord)> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    for filter in &ctx.filters {
        let label = filter_label(filter.as_deref());
        let Some(record) = store
            .get(&ctx.train_id, filter.as_deref(), settings)
            .await?
        else {
            problems.push(format!("{label} untrained"));
            continue;
        };
        let stale = record.stale_fields(&facts);
        if stale.is_empty() {
            plan.push((filter.clone(), record));
        } else {
            problems.push(stale_problem(&label, &stale));
        }
    }
    if !problems.is_empty() {
        return Err(not_ready(&ctx.train_id, settings, &problems));
    }
    let total = params
        .count
        .saturating_mul(u32::try_from(plan.len()).unwrap_or(u32::MAX));
    info!(
        train_id = %ctx.train_id,
        camera_id = %ctx.camera_id,
        settings = %settings,
        count = params.count,
        groups = plan.len(),
        "taking flats"
    );

    let session = PanelSession::start(rig.active, &calibrator_id).await?;
    let outcome = take_body(
        rig.active,
        config,
        &ctx,
        &plan,
        TakeRun {
            settings,
            count: params.count,
            total,
            max_adu_unjudged: !in_mode,
        },
        &session,
        progress,
    )
    .await;
    let cleanup = session.finish(rig.cleanup).await;

    let (filters, mut warnings) = outcome?;
    warnings.extend(cleanup.warnings);
    let total_frames = filters
        .iter()
        .map(|f| f.frames)
        .fold(0u32, u32::saturating_add);
    Ok(TakeFlatsOutcome {
        train_id: ctx.train_id,
        settings: settings.clone(),
        filters,
        total_frames,
        cover_restored: cleanup.cover_restored,
        warnings,
    })
}

/// A stale filter as the refusal names it.
fn stale_problem(label: &str, stale: &[crate::store::StaleField]) -> String {
    let changes: Vec<String> = stale.iter().map(ToString::to_string).collect();
    format!("{label} stale ({})", changes.join("; "))
}

/// `take_flats`'s refusal of untrained or stale filters at `settings`.
fn not_ready(
    train_id: &str,
    settings: &CaptureSettings,
    problems: &[String],
) -> CalibratorFlatsError {
    CalibratorFlatsError::Workflow(not_ready_message(train_id, settings, problems))
}

fn not_ready_message(train_id: &str, settings: &CaptureSettings, problems: &[String]) -> String {
    format!(
        "train '{train_id}' is not ready for take_flats at {settings}: {} — run train_flats first",
        problems.join("; ")
    )
}

/// The knobs of one `take_flats` run that its capture loop needs.
struct TakeRun<'a> {
    settings: &'a CaptureSettings,
    count: u32,
    /// `count` × the number of filters, the progress total.
    total: u32,
    /// The camera was in another readout mode at the pre-flight, so the
    /// records' `max_adu` is judged after the first flat.
    max_adu_unjudged: bool,
}

/// Judge every planned record's `max_adu` against the camera's, now that
/// the run's first flat, `first`, has put the camera in the call's
/// readout mode. A mismatch names that flat: it was taken at a duration
/// trained for another `max_adu`, and the caller discards it.
async fn judge_max_adu(
    rig: &dyn FlatsRig,
    ctx: &TrainContext,
    plan: &[(Option<String>, FlatRecord)],
    settings: &CaptureSettings,
    first: &CaptureResult,
) -> Result<()> {
    let camera = rig.get_camera_info(&ctx.camera_id).await?;
    debug!(camera_id = %ctx.camera_id, max_adu = camera.max_adu, "judging the records' max_adu in the call's readout mode");
    let problems: Vec<String> = plan
        .iter()
        .filter_map(|(filter, record)| {
            let change = record.max_adu_change(camera.max_adu)?;
            Some(stale_problem(&filter_label(filter.as_deref()), &[change]))
        })
        .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(CalibratorFlatsError::Workflow(format!(
            "{}; the flat taken before the camera's max_adu could be read in the call's readout \
             mode, {}, is not a valid flat",
            not_ready_message(&ctx.train_id, settings, &problems),
            first.image_path
        )))
    }
}

async fn take_body(
    rig: &dyn FlatsRig,
    config: &Config,
    ctx: &TrainContext,
    plan: &[(Option<String>, FlatRecord)],
    run: TakeRun<'_>,
    session: &PanelSession,
    progress: &dyn Progress,
) -> Result<(Vec<FilterFlats>, Vec<String>)> {
    let TakeRun {
        settings,
        count,
        total,
        mut max_adu_unjudged,
    } = run;
    let mut filters = Vec::new();
    let mut warnings = Vec::new();
    let mut done = 0u32;

    for (filter, record) in plan {
        let label = filter_label(filter.as_deref());
        // The record's max_adu is the camera's in the call's readout
        // mode: judged at the pre-flight, or after the first flat.
        let target = target_adu(record.max_adu)?;
        if let (Some(wheel), Some(name)) = (&ctx.filter_wheel_id, filter) {
            debug!(filter = %name, "switching filter");
            rig.set_filter(wheel, name).await?;
        }
        let applied = session.light(rig, Some(record.brightness)).await?;
        if applied != record.brightness {
            warnings.push(format!(
                "{label}: the panel lit at brightness {applied} instead of the trained {}",
                record.brightness
            ));
        }

        let mut out_of_range = Vec::new();
        // Frame n's statistics run while frame n + 1 exposes.
        let mut pending: Option<CaptureResult> = None;
        for index in 1..=count {
            debug!(filter = %label, frame = index, total = count, "capturing flat");
            let capture = rig.capture(&ctx.camera_id, record.duration, settings, Frame::Flat);
            let captured = match pending.take() {
                Some(previous) => {
                    let (captured, stats) = tokio::join!(
                        capture,
                        rig.compute_image_stats(&previous.image_path, &previous.document_id)
                    );
                    verify_frame(
                        &previous,
                        stats,
                        target,
                        config.flat_warn_tolerance,
                        &mut out_of_range,
                        &mut warnings,
                    );
                    captured?
                }
                None => capture.await?,
            };
            if std::mem::take(&mut max_adu_unjudged) {
                judge_max_adu(rig, ctx, plan, settings, &captured).await?;
            }
            done = done.saturating_add(1);
            progress
                .tick(
                    f64::from(done),
                    Some(f64::from(total)),
                    format!("{label}: frame {index} of {count}"),
                )
                .await;
            pending = Some(captured);
        }
        if let Some(last) = pending.take() {
            let stats = rig
                .compute_image_stats(&last.image_path, &last.document_id)
                .await;
            verify_frame(
                &last,
                stats,
                target,
                config.flat_warn_tolerance,
                &mut out_of_range,
                &mut warnings,
            );
        }

        filters.push(FilterFlats {
            filter: filter.clone(),
            duration: record.duration,
            brightness: record.brightness,
            binning: settings.binning,
            frames: count,
            out_of_range,
        });
    }
    Ok((filters, warnings))
}

/// Judge one captured flat: a median outside the band is a
/// warning and an `out_of_range` entry; a failed measurement is a
/// warning alone (there is no median to report). Neither is a failure.
fn verify_frame(
    frame: &CaptureResult,
    stats: Result<ImageStats>,
    target: u32,
    tolerance: f64,
    out_of_range: &mut Vec<OutOfRange>,
    warnings: &mut Vec<String>,
) {
    match stats {
        Ok(stats) => {
            let dev = deviation(target, stats.median_adu);
            if dev > tolerance {
                warn!(
                    image_path = %frame.image_path,
                    median_adu = stats.median_adu,
                    target_adu = target,
                    "flat median outside the verification band"
                );
                warnings.push(format!(
                    "{}: median {} ADU is outside {target} ± {:.0} %",
                    frame.image_path,
                    stats.median_adu,
                    tolerance * 100.0
                ));
                out_of_range.push(OutOfRange {
                    image_path: frame.image_path.clone(),
                    median_adu: stats.median_adu,
                });
            }
        }
        Err(e) => {
            warn!(image_path = %frame.image_path, error = %e, "flat could not be verified");
            warnings.push(format!(
                "{}: could not verify: {}",
                frame.image_path,
                e.tool_message()
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// get_flat_training
// ---------------------------------------------------------------------------

/// The `get_flat_training` body: the train's records (or one filter's),
/// at every binning and set of settings, each judged against the live
/// camera as `take_flats` judges it before anything moves. Reads only.
///
/// The records are stored data and only their verdict needs the camera,
/// so a `get_camera_info` that fails does not fail the call: every record
/// is listed `"unknown"`, its reason the failed read's message.
///
/// # Errors
///
/// Returns the `rp` error of `get_train_info`, the resolution errors of
/// [`resolve_train`] bar the camera's read, a store error, or
/// [`CalibratorFlatsError::Cancelled`] when the caller cancelled.
pub async fn get_flat_training(
    rig: &dyn FlatsRig,
    store: &FlatStore,
    train_id: &str,
    filter: Option<&str>,
) -> Result<TrainingOutcome> {
    let members = resolve_members(rig, train_id, None).await?;
    let facts = match rig.get_camera_info(&members.camera_id).await {
        Ok(camera) => Ok(camera.facts(&members.camera_id)),
        Err(e @ CalibratorFlatsError::Cancelled(_)) => return Err(e),
        Err(e) => {
            debug!(train_id, error = %e, "camera unreadable; listing the records as unknown");
            Err(e.tool_message())
        }
    };
    let mut records = store.list(train_id).await?;
    if let Some(filter) = filter {
        records.retain(|record| record.filter.as_deref() == Some(filter));
    }
    let records = records
        .into_iter()
        .map(|record| match &facts {
            Ok(facts) => {
                let stale: Vec<String> = record
                    .stale_fields(facts)
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                TrainingView {
                    status: if stale.is_empty() { "trained" } else { "stale" },
                    stale,
                    reason: None,
                    record,
                }
            }
            Err(reason) => TrainingView {
                status: "unknown",
                stale: Vec::new(),
                reason: Some(reason.clone()),
                record,
            },
        })
        .collect();
    let (camera, camera_error) = match facts {
        Ok(facts) => (Some(facts), None),
        Err(reason) => (None, Some(reason)),
    };
    Ok(TrainingOutcome {
        train_id: train_id.to_owned(),
        camera,
        camera_error,
        records,
    })
}

/// `1x1, readout mode none, gain 30, offset none`: every part of a record
/// key's settings, a `None` one as `none`, since a delete matches the
/// records that name no such setting.
fn every_setting(settings: &CaptureSettings) -> String {
    let optional = |value: Option<i32>| value.map_or_else(|| "none".to_owned(), |v| v.to_string());
    format!(
        "{}, readout mode {}, gain {}, offset {}",
        settings.binning,
        settings.readout_mode.as_deref().unwrap_or("none"),
        optional(settings.gain),
        optional(settings.offset)
    )
}

/// The `delete_flat_training` body (docs/services/calibrator-flats.md
/// § `delete_flat_training`).
///
/// Removes the records of the named filters at the call's settings, or of
/// every filter at them, all or none. Reads and writes the store alone.
///
/// # Errors
///
/// [`CalibratorFlatsError::Workflow`] for an empty `filters` list, a named
/// filter with no record at the settings, or a call no record matches;
/// [`CalibratorFlatsError::Store`] when the store fails.
pub async fn delete_flat_training(
    store: &FlatStore,
    params: &DeleteFlatTrainingParams,
) -> Result<DeleteOutcome> {
    if params
        .filters
        .as_deref()
        .is_some_and(<[Option<String>]>::is_empty)
    {
        return Err(CalibratorFlatsError::Workflow(
            "filters must name at least one filter".to_owned(),
        ));
    }
    let deletion = store
        .delete(
            &params.train_id,
            params.filters.as_deref(),
            &params.settings,
        )
        .await?;
    match deletion {
        Deletion::Missing(missing) => Err(CalibratorFlatsError::Workflow(format!(
            "train '{}' has no flat record for {} at {}; nothing was deleted",
            params.train_id,
            missing
                .iter()
                .map(|filter| filter.as_deref().unwrap_or("(no filter)"))
                .collect::<Vec<_>>()
                .join(", "),
            every_setting(&params.settings)
        ))),
        Deletion::Deleted(deleted) if deleted.is_empty() => {
            Err(CalibratorFlatsError::Workflow(format!(
                "train '{}' has no flat record at {}",
                params.train_id,
                every_setting(&params.settings)
            )))
        }
        Deletion::Deleted(deleted) => {
            debug!(
                train_id = %params.train_id,
                settings = %params.settings,
                deleted = deleted.len(),
                "deleted flat training records"
            );
            Ok(DeleteOutcome {
                train_id: params.train_id.clone(),
                settings: params.settings.clone(),
                deleted,
            })
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::config::parse_config;

    const MIN: Duration = Duration::from_micros(10);
    const MAX: Duration = Duration::from_hours(1);
    const TARGET: u32 = 32_767;
    const ONE_BY_ONE: Binning = Binning { x: 1, y: 1 };
    const TWO_BY_TWO: Binning = Binning { x: 2, y: 2 };
    const MODE: &str = "PhotoGraphic DSO 16BIT";
    const HIGH_GAIN: &str = "High Gain Mode 16BIT";
    /// The aim of a 16-bit camera.
    const AIM: Aim = Aim {
        max_adu: 65_535,
        target: TARGET,
    };

    /// A camera with readout modes, a gain and an offset, in [`MODE`].
    fn camera() -> CameraInfo {
        CameraInfo {
            max_adu: 65_535,
            exposure_min: MIN,
            exposure_max: MAX,
            gain: Some(100),
            offset: Some(10),
            readout_mode_name: Some(MODE.into()),
            readout_mode: Some(0),
            readout_modes: Some(vec![MODE.into(), HIGH_GAIN.into()]),
        }
    }

    /// [`camera`] in [`HIGH_GAIN`], an 8-bit mode.
    fn camera_in_high_gain() -> CameraInfo {
        CameraInfo {
            max_adu: 255,
            readout_mode_name: Some(HIGH_GAIN.into()),
            readout_mode: Some(1),
            ..camera()
        }
    }

    /// The settings [`record`] is trained at, which [`camera`] is in.
    fn settings() -> CaptureSettings {
        CaptureSettings {
            binning: ONE_BY_ONE,
            readout_mode: Some(MODE.into()),
            gain: Some(100),
            offset: Some(10),
        }
    }

    /// Settings other than [`settings`] in every part.
    fn high_gain_settings() -> CaptureSettings {
        CaptureSettings {
            binning: TWO_BY_TWO,
            readout_mode: Some(HIGH_GAIN.into()),
            gain: Some(30),
            offset: Some(20),
        }
    }

    fn train_params(filters: Option<Vec<&str>>, settings: CaptureSettings) -> TrainFlatsParams {
        TrainFlatsParams {
            train_id: "main".into(),
            filters: filters.map(|list| list.into_iter().map(str::to_owned).collect()),
            brightness: None,
            settings,
        }
    }

    fn take_params(
        count: u32,
        filters: Option<Vec<&str>>,
        settings: CaptureSettings,
    ) -> TakeFlatsParams {
        TakeFlatsParams {
            train_id: "main".into(),
            count,
            filters: filters.map(|list| list.into_iter().map(str::to_owned).collect()),
            settings,
        }
    }

    fn config(json: &str) -> Config {
        let mut base = serde_json::json!({
            "mcp_server_url": "http://localhost:1/mcp",
            "initial_duration": "1s",
            "min_exposure": "0ms",
            "max_iterations": 5,
            "tolerance": 0.05
        });
        let overrides: serde_json::Value = serde_json::from_str(json).unwrap();
        for (k, v) in overrides.as_object().unwrap() {
            base[k] = v.clone();
        }
        parse_config(&base.to_string(), "test").unwrap()
    }

    fn train_info(wheel: bool, calibrator: bool) -> TrainInfo {
        TrainInfo {
            camera_id: Some("main-cam".into()),
            filter_wheel_id: wheel.then(|| "main-fw".to_owned()),
            filters: wheel.then(|| vec!["Luminance".to_owned(), "Red".to_owned()]),
            calibrator_id: calibrator.then(|| "flat-panel".to_owned()),
        }
    }

    /// A rig that resolves `main` to `info` and answers the camera.
    fn rig_resolving(info: TrainInfo) -> MockFlatsRig {
        rig_resolving_to(info, camera())
    }

    /// A rig that resolves `main` to `info` and answers `camera`.
    fn rig_resolving_to(info: TrainInfo, camera: CameraInfo) -> MockFlatsRig {
        let mut rig = MockFlatsRig::new();
        rig.expect_get_train_info()
            .withf(|id| id == "main")
            .returning(move |_| {
                let info = info.clone();
                Box::pin(async move { Ok(info) })
            });
        rig.expect_get_camera_info().returning(move |_| {
            let camera = camera.clone();
            Box::pin(async move { Ok(camera) })
        });
        rig
    }

    /// A rig that resolves `main` to `info` and answers `before` until
    /// its first capture, `after` from then on; the returned count is the
    /// `get_camera_info` calls made.
    fn rig_switching_modes(
        info: TrainInfo,
        before: CameraInfo,
        after: CameraInfo,
    ) -> (MockFlatsRig, Arc<AtomicBool>, Arc<AtomicUsize>) {
        let mut rig = MockFlatsRig::new();
        rig.expect_get_train_info().returning(move |_| {
            let info = info.clone();
            Box::pin(async move { Ok(info) })
        });
        let captured = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicUsize::new(0));
        let (seen, counted) = (Arc::clone(&captured), Arc::clone(&reads));
        rig.expect_get_camera_info().returning(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let camera = if seen.load(Ordering::SeqCst) {
                after.clone()
            } else {
                before.clone()
            };
            Box::pin(async move { Ok(camera) })
        });
        (rig, captured, reads)
    }

    /// Answer the search's captures and statistics from a queue of
    /// medians (the last one repeats).
    fn expect_measurements(rig: &mut MockFlatsRig, medians: &[u32]) -> Arc<Mutex<Vec<Duration>>> {
        expect_measurements_at(rig, None, None, medians)
    }

    /// [`expect_measurements`], with every capture at `settings` when it
    /// is given: a capture at other settings matches no expectation and
    /// panics the mock. `captured` is set at the first capture.
    fn expect_measurements_at(
        rig: &mut MockFlatsRig,
        settings: Option<CaptureSettings>,
        captured: Option<Arc<AtomicBool>>,
        medians: &[u32],
    ) -> Arc<Mutex<Vec<Duration>>> {
        let durations = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&durations);
        rig.expect_capture()
            .withf(move |_, _, at, _| settings.as_ref().is_none_or(|want| at == want))
            .returning(move |_, duration, _, _| {
                seen.lock().unwrap().push(duration);
                if let Some(captured) = &captured {
                    captured.store(true, Ordering::SeqCst);
                }
                Box::pin(async move {
                    Ok(CaptureResult {
                        image_path: format!("/tmp/{}.fits", duration.as_millis()),
                        document_id: "doc".into(),
                    })
                })
            });
        let queue = Arc::new(Mutex::new(
            medians.iter().copied().collect::<VecDeque<u32>>(),
        ));
        let last = *medians.last().unwrap();
        rig.expect_compute_image_stats().returning(move |_, _| {
            let median = queue.lock().unwrap().pop_front().unwrap_or(last);
            Box::pin(async move { Ok(ImageStats { median_adu: median }) })
        });
        durations
    }

    /// A cleanup rig expecting the panel off and, if `reopen`, the cover
    /// reopened.
    fn cleanup_rig(reopen: bool) -> MockFlatsRig {
        let mut rig = MockFlatsRig::new();
        rig.expect_calibrator_off()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        rig.expect_open_cover()
            .times(usize::from(reopen))
            .returning(|_| Box::pin(async { Ok(()) }));
        rig
    }

    /// The active-rig cover/panel guard expectations for a cover that
    /// starts in `initial`.
    fn expect_guard(rig: &mut MockFlatsRig, initial: &'static str) {
        rig.expect_get_cover_state()
            .times(1)
            .returning(move |_| Box::pin(async move { Ok(initial.to_owned()) }));
        rig.expect_close_cover()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
    }

    /// A record trained at [`settings`] on [`camera`].
    fn record(filter: Option<&str>) -> FlatRecord {
        FlatRecord {
            train_id: "main".into(),
            filter: filter.map(str::to_owned),
            duration: Duration::from_millis(800),
            brightness: 127,
            median_adu: 32_000,
            max_adu: 65_535,
            bin_x: 1,
            bin_y: 1,
            gain: Some(100),
            offset: Some(10),
            readout_mode: Some(MODE.into()),
            camera_id: "main-cam".into(),
            trained_at: "2026-09-05T19:02:11Z".into(),
        }
    }

    /// What a mocked `capture` answers.
    type CaptureAnswer =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<CaptureResult>> + Send>>;

    /// Answer every capture with the next numbered flat.
    fn numbered_flats() -> impl FnMut(&str, Duration, &CaptureSettings, Frame) -> CaptureAnswer {
        let next = AtomicU32::new(0);
        move |_, _, _, _| {
            let n = next.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Ok(CaptureResult {
                    image_path: format!("/flats/{n}.fits"),
                    document_id: format!("doc-{n}"),
                })
            })
        }
    }

    // --- the proportional step ---------------------------------------

    #[test]
    fn proposed_duration_doubles_for_half_signal() {
        assert_eq!(
            proposed_duration(Duration::from_secs(1), 32_000, 16_000),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn proposed_duration_halves_for_double_signal() {
        assert_eq!(
            proposed_duration(Duration::from_secs(1), 32_000, 64_000),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn proposed_duration_doubles_when_zero_signal() {
        assert_eq!(
            proposed_duration(Duration::from_millis(500), 32_000, 0),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn proposed_duration_preserves_microsecond_precision() {
        assert_eq!(
            proposed_duration(Duration::from_micros(50), 32_000, 32_000),
            Duration::from_micros(50)
        );
    }

    #[test]
    fn proposed_duration_saturates_instead_of_overflowing() {
        assert_eq!(proposed_duration(Duration::MAX, 1, 0), Duration::MAX);
        assert_eq!(proposed_duration(Duration::MAX, 60_000, 1), Duration::MAX);
    }

    // --- rounding ----------------------------------------------------

    #[test]
    fn an_exposure_of_a_millisecond_or_more_rounds_to_the_nearest_millisecond() {
        assert_eq!(
            round_exposure(Duration::from_nanos(173_040_769)),
            Duration::from_millis(173)
        );
        assert_eq!(
            round_exposure(Duration::from_nanos(666_673_448)),
            Duration::from_millis(667)
        );
        assert_eq!(
            round_exposure(Duration::from_nanos(1_000_499_999)),
            Duration::from_secs(1)
        );
        assert_eq!(
            round_exposure(Duration::from_millis(1)),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn an_exposure_under_a_millisecond_rounds_to_the_nearest_microsecond() {
        assert_eq!(
            round_exposure(Duration::from_nanos(32_400)),
            Duration::from_micros(32)
        );
        assert_eq!(
            round_exposure(Duration::from_nanos(999_600)),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn half_a_step_rounds_up() {
        assert_eq!(
            round_exposure(Duration::from_micros(1_500)),
            Duration::from_millis(2)
        );
        assert_eq!(
            round_exposure(Duration::from_nanos(32_500)),
            Duration::from_micros(33)
        );
    }

    #[test]
    fn rounding_the_longest_duration_rounds_down_instead_of_overflowing() {
        assert_eq!(
            round_exposure(Duration::MAX),
            Duration::new(u64::MAX, 999_000_000)
        );
    }

    #[test]
    fn deviation_is_symmetric_and_zero_on_target() {
        assert_eq!(deviation(32_000, 32_000), 0.0);
        assert_eq!(deviation(32_000, 16_000), 0.5);
        assert_eq!(deviation(32_000, 48_000), 0.5);
    }

    #[test]
    fn the_target_is_half_the_well_and_never_zero() {
        assert_eq!(target_adu(65_535).unwrap(), 32_767);
        assert!(target_adu(1)
            .unwrap_err()
            .to_string()
            .contains("target is 0"));
    }

    // --- train resolution --------------------------------------------

    #[tokio::test]
    async fn resolution_defaults_to_every_wheel_filter_in_order() {
        let rig = rig_resolving(train_info(true, true));
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        assert_eq!(ctx.camera_id, "main-cam");
        assert_eq!(ctx.calibrator_id.as_deref(), Some("flat-panel"));
        assert_eq!(
            ctx.filters,
            vec![Some("Luminance".to_owned()), Some("Red".to_owned())]
        );
        assert_eq!(ctx.camera_facts().gain, Some(100));
    }

    #[tokio::test]
    async fn resolution_keeps_the_requested_order_and_names_an_unknown_filter() {
        let rig = rig_resolving(train_info(true, true));
        let ctx = resolve_train(&rig, "main", Some(&["Red".to_owned()]))
            .await
            .unwrap();
        assert_eq!(ctx.filters, vec![Some("Red".to_owned())]);

        let err = resolve_train(&rig, "main", Some(&["Ha".to_owned()]))
            .await
            .unwrap_err();
        assert_eq!(
            err.tool_message(),
            "filter 'Ha' is not on train 'main' (wheel 'main-fw' has: Luminance, Red)"
        );

        let err = resolve_train(&rig, "main", Some(&[])).await.unwrap_err();
        assert!(err.tool_message().contains("at least one filter"));
    }

    #[tokio::test]
    async fn a_filterless_train_is_one_group_and_refuses_filters() {
        let rig = rig_resolving(train_info(false, true));
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        assert_eq!(ctx.filters, vec![None]);
        assert!(ctx.filter_wheel_id.is_none());

        let err = resolve_train(&rig, "main", Some(&["Luminance".to_owned()]))
            .await
            .unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' has no filter wheel; do not pass filters"
        );
    }

    #[tokio::test]
    async fn a_train_without_a_camera_or_calibrator_is_named() {
        let mut no_camera = train_info(true, true);
        no_camera.camera_id = None;
        let rig = rig_resolving(no_camera);
        let err = resolve_train(&rig, "main", None).await.unwrap_err();
        assert_eq!(err.tool_message(), "train 'main' has no camera");

        let rig = rig_resolving(train_info(true, false));
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        assert_eq!(
            ctx.calibrator().unwrap_err().tool_message(),
            "train 'main' has no cover calibrator"
        );
    }

    #[tokio::test]
    async fn an_rp_error_resolving_the_train_propagates() {
        let mut rig = MockFlatsRig::new();
        rig.expect_get_train_info().returning(|_| {
            Box::pin(async {
                Err(CalibratorFlatsError::ToolCall(
                    "train not found: nope".into(),
                ))
            })
        });
        let err = resolve_train(&rig, "nope", None).await.unwrap_err();
        assert_eq!(err.tool_message(), "train not found: nope");
    }

    // --- the search --------------------------------------------------

    async fn run_pass(
        rig: &MockFlatsRig,
        cfg: &Config,
        floor: Duration,
        start: Duration,
    ) -> SearchOutcome {
        let mut ticks = 0;
        search_pass(
            rig,
            "main-cam",
            &settings(),
            cfg,
            &mut Some(AIM),
            floor,
            MAX,
            start,
            &NoProgress,
            &mut ticks,
            "L",
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_pass_converges_on_the_first_exposure_within_tolerance() {
        let mut rig = MockFlatsRig::new();
        expect_measurements(&mut rig, &[TARGET]);
        let pass = run_pass(&rig, &config("{}"), MIN, Duration::from_secs(1)).await;
        assert!(pass.converged);
        assert_eq!(pass.iterations, 1);
        assert_eq!(pass.duration, Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_pass_adjusts_proportionally_then_converges() {
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[TARGET / 2, TARGET]);
        let pass = run_pass(&rig, &config("{}"), MIN, Duration::from_secs(1)).await;
        assert!(pass.converged);
        assert_eq!(pass.iterations, 2);
        // Half the signal doubles the exposure, to the millisecond.
        assert_eq!(durations.lock().unwrap()[1], Duration::from_secs(2));
    }

    #[tokio::test]
    async fn a_pass_exposes_and_converges_at_the_rounded_step() {
        // 1 s reads 49 150 ADU: the step wants 666.673448 ms, and the
        // search exposes, and settles on, 667 ms.
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[49_150, TARGET]);
        let pass = run_pass(&rig, &config("{}"), MIN, Duration::from_secs(1)).await;
        assert!(pass.converged);
        assert_eq!(durations.lock().unwrap()[1], Duration::from_millis(667));
        assert_eq!(pass.duration, Duration::from_millis(667));
    }

    #[tokio::test]
    async fn a_pass_starts_at_the_rounded_start() {
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[TARGET]);
        let pass = run_pass(&rig, &config("{}"), MIN, Duration::new(1, 400)).await;
        assert_eq!(durations.lock().unwrap()[0], Duration::from_secs(1));
        assert_eq!(pass.duration, Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_step_that_rounds_to_the_floor_is_taken_at_the_floor() {
        // 300 ms reads 39 383 ADU: the step wants 249.6026 ms, just
        // under the 250 ms floor, and rounds to it — the pass exposes
        // the floor instead of ending over-bright.
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[39_383, TARGET]);
        let floor = Duration::from_millis(250);
        let pass = run_pass(&rig, &config("{}"), floor, Duration::from_millis(300)).await;
        assert!(pass.converged);
        assert!(!pass.over_bright);
        assert_eq!(
            *durations.lock().unwrap(),
            vec![Duration::from_millis(300), floor]
        );
    }

    #[tokio::test]
    async fn a_start_raised_to_the_floor_exposes_the_floor_unrounded() {
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[TARGET]);
        let floor = Duration::from_nanos(250_000_400);
        run_pass(&rig, &config("{}"), floor, Duration::from_millis(100)).await;
        assert_eq!(durations.lock().unwrap()[0], floor);
    }

    #[tokio::test]
    async fn a_pass_that_never_converges_reports_the_last_median_and_is_not_over_bright_when_dim() {
        let mut rig = MockFlatsRig::new();
        expect_measurements(&mut rig, &[1_000]);
        let pass = run_pass(
            &rig,
            &config(r#"{"max_iterations": 3}"#),
            MIN,
            Duration::from_secs(1),
        )
        .await;
        assert!(!pass.converged);
        assert!(!pass.over_bright);
        assert_eq!(pass.iterations, 3);
        assert_eq!(pass.median, 1_000);
    }

    #[tokio::test]
    async fn a_saturated_pass_is_over_bright() {
        let mut rig = MockFlatsRig::new();
        expect_measurements(&mut rig, &[65_535]);
        let pass = run_pass(
            &rig,
            &config(r#"{"max_iterations": 2}"#),
            MIN,
            Duration::from_secs(1),
        )
        .await;
        assert!(!pass.converged);
        assert!(pass.over_bright);
    }

    #[tokio::test]
    async fn a_start_below_the_floor_is_raised_to_the_floor() {
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[TARGET]);
        let floor = Duration::from_millis(250);
        run_pass(&rig, &config("{}"), floor, Duration::from_millis(100)).await;
        assert_eq!(durations.lock().unwrap()[0], floor);
    }

    #[tokio::test]
    async fn a_step_below_the_floor_ends_the_pass_over_bright_at_once() {
        // 250 ms reads 50 % over the target: the step wants ~167 ms,
        // under the 250 ms floor — the pass stops after one exposure,
        // over-bright, with iterations to spare.
        let mut rig = MockFlatsRig::new();
        let durations = expect_measurements(&mut rig, &[TARGET + TARGET / 2]);
        let floor = Duration::from_millis(250);
        let pass = run_pass(
            &rig,
            &config(r#"{"max_iterations": 5}"#),
            floor,
            Duration::from_millis(250),
        )
        .await;
        assert!(!pass.converged);
        assert!(pass.over_bright);
        assert_eq!(pass.iterations, 1);
        assert_eq!(pass.duration, floor, "the best guess stays at the floor");
        assert_eq!(durations.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_effective_floor_is_the_larger_of_min_exposure_and_the_camera_minimum() {
        // The camera's exposure_min (2 s) beats min_exposure (250 ms):
        // the ladder's first exposure is 2 s.
        let mut rig = rig_resolving(train_info(false, true));
        let mut cam = camera();
        cam.exposure_min = Duration::from_secs(2);
        rig.checkpoint();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(train_info(false, true)) }));
        rig.expect_get_camera_info().returning(move |_| {
            let cam = cam.clone();
            Box::pin(async move { Ok(cam) })
        });
        let durations = expect_measurements(&mut rig, &[TARGET]);
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let cfg = config(r#"{"min_exposure": "250ms", "initial_duration": "100ms"}"#);
        let mut brightness = 255;
        let mut ticks = 0;
        search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap();
        assert_eq!(durations.lock().unwrap()[0], Duration::from_secs(2));
    }

    #[tokio::test]
    async fn the_ladder_steps_brightness_down_until_convergence() {
        // Saturated for a whole pass at 255, converges at once at 127.
        let mut rig = rig_resolving(train_info(false, true));
        expect_measurements(&mut rig, &[65_535, 65_535, TARGET]);
        rig.expect_calibrator_on()
            .times(1)
            .withf(|id, b| id == "flat-panel" && *b == Some(127))
            .returning(|_, b| Box::pin(async move { Ok(b.unwrap()) }));
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let cfg = config(r#"{"max_iterations": 2}"#);
        let mut brightness = 255;
        let mut ticks = 0;
        let pass = search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap();
        assert!(pass.converged);
        assert_eq!(
            brightness, 127,
            "the ladder leaves the level it converged at"
        );
        assert_eq!(pass.iterations, 3, "2 saturated + 1 converging");
        assert_eq!(ticks, 3, "one progress tick per exposure");
    }

    #[tokio::test]
    async fn the_ladder_does_not_engage_under_bright_and_stops_at_its_floor() {
        // Under-bright: no dimming, best effort.
        let mut rig = rig_resolving(train_info(false, true));
        expect_measurements(&mut rig, &[1_000]);
        rig.expect_calibrator_on().times(0);
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let cfg = config(r#"{"max_iterations": 2}"#);
        let mut brightness = 255;
        let mut ticks = 0;
        let pass = search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap();
        assert!(!pass.converged);
        assert_eq!(brightness, 255);

        // Over-bright at brightness 1: halving would reach 0, so the
        // ladder gives up rather than turning the panel off.
        let mut rig = rig_resolving(train_info(false, true));
        expect_measurements(&mut rig, &[65_535]);
        rig.expect_calibrator_on().times(0);
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let mut brightness = 1;
        let pass = search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap();
        assert!(!pass.converged);
        assert_eq!(brightness, 1);
    }

    #[tokio::test]
    async fn a_panel_that_will_not_dim_ends_the_ladder() {
        let mut rig = rig_resolving(train_info(false, true));
        expect_measurements(&mut rig, &[65_535]);
        // The device answers the old level back.
        rig.expect_calibrator_on()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(255) }));
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let cfg = config(r#"{"max_iterations": 1}"#);
        let mut brightness = 255;
        let mut ticks = 0;
        let pass = search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap();
        assert!(!pass.converged);
        assert_eq!(brightness, 255);
    }

    #[tokio::test]
    async fn a_refused_step_ends_the_ladder_at_the_level_the_panel_took() {
        let mut rig = rig_resolving(train_info(false, true));
        expect_measurements(&mut rig, &[65_535]);
        rig.expect_calibrator_on()
            .times(1)
            .withf(|_, b| *b == Some(127))
            .returning(|_, _| {
                Box::pin(async {
                    Err(CalibratorFlatsError::Device {
                        code: ASCOM_INVALID_VALUE,
                        message: "calibrator_on: brightness 127 is below the configured minimum"
                            .into(),
                    })
                })
            });
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let cfg = config(r#"{"max_iterations": 1}"#);
        let mut brightness = 255;
        let mut ticks = 0;
        let pass = search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap();
        assert!(!pass.converged);
        assert_eq!(brightness, 255, "the panel stays at the level it took");
    }

    #[tokio::test]
    async fn any_other_failed_step_fails_the_search() {
        let mut rig = rig_resolving(train_info(false, true));
        expect_measurements(&mut rig, &[65_535]);
        rig.expect_calibrator_on().times(1).returning(|_, _| {
            Box::pin(async {
                Err(CalibratorFlatsError::Device {
                    code: 0x40B,
                    message: "calibrator_on: lamp failure".into(),
                })
            })
        });
        let ctx = resolve_train(&rig, "main", None).await.unwrap();
        let cfg = config(r#"{"max_iterations": 1}"#);
        let mut brightness = 255;
        let mut ticks = 0;
        let err = search_with_ladder(
            &rig,
            &ctx,
            &settings(),
            &cfg,
            &mut Some(AIM),
            &mut brightness,
            &NoProgress,
            &mut ticks,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, CalibratorFlatsError::Device { code: 0x40B, .. }),
            "got {err:?}"
        );
    }

    // --- the settings check ------------------------------------------

    async fn resolved(camera: CameraInfo) -> TrainContext {
        let rig = rig_resolving_to(train_info(true, true), camera);
        resolve_train(&rig, "main", None).await.unwrap()
    }

    #[tokio::test]
    async fn settings_the_camera_has_pass_the_check() {
        let ctx = resolved(camera()).await;
        ctx.check_settings(&settings()).unwrap();
        ctx.check_settings(&high_gain_settings()).unwrap();
    }

    #[tokio::test]
    async fn null_settings_pass_the_check_for_a_camera_without_the_properties() {
        let ctx = resolved(CameraInfo {
            gain: None,
            offset: None,
            readout_mode_name: None,
            readout_mode: None,
            readout_modes: None,
            ..camera()
        })
        .await;
        ctx.check_settings(&CaptureSettings {
            binning: ONE_BY_ONE,
            readout_mode: None,
            gain: None,
            offset: None,
        })
        .unwrap();
    }

    #[tokio::test]
    async fn a_camera_in_a_readout_mode_whose_list_rp_could_not_read_is_refused() {
        let ctx = resolved(CameraInfo {
            readout_mode_name: None,
            readout_modes: None,
            ..camera()
        })
        .await;
        let unnamed = CaptureSettings {
            readout_mode: None,
            ..settings()
        };
        assert_eq!(
            ctx.check_settings(&unnamed).unwrap_err().tool_message(),
            "camera 'main-cam' is in a readout mode, but rp could not read its readout modes when it connected; reconnect the camera"
        );
    }

    #[tokio::test]
    async fn a_null_setting_for_a_property_the_camera_has_is_refused_naming_it() {
        let ctx = resolved(camera()).await;
        let refusal = |change: fn(&mut CaptureSettings)| {
            let mut settings = settings();
            change(&mut settings);
            ctx.check_settings(&settings).unwrap_err().tool_message()
        };
        assert_eq!(
            refusal(|s| s.readout_mode = None),
            "camera 'main-cam' has readout modes (PhotoGraphic DSO 16BIT, High Gain Mode 16BIT); name the readout mode its flats are taken at"
        );
        assert_eq!(
            refusal(|s| s.gain = None),
            "camera 'main-cam' has a Gain; name the gain its flats are taken at"
        );
        assert_eq!(
            refusal(|s| s.offset = None),
            "camera 'main-cam' has an Offset; name the offset its flats are taken at"
        );
    }

    #[tokio::test]
    async fn a_setting_for_a_property_the_camera_lacks_is_refused_naming_it() {
        let ctx = resolved(CameraInfo {
            gain: None,
            offset: None,
            readout_mode_name: None,
            readout_mode: None,
            readout_modes: None,
            ..camera()
        })
        .await;
        let refusal =
            |settings: CaptureSettings| ctx.check_settings(&settings).unwrap_err().tool_message();
        let unset = CaptureSettings {
            binning: ONE_BY_ONE,
            readout_mode: None,
            gain: None,
            offset: None,
        };
        assert_eq!(
            refusal(CaptureSettings {
                readout_mode: Some(MODE.into()),
                ..unset
            }),
            "camera 'main-cam' has no readout modes; pass readout_mode null"
        );
        assert_eq!(
            refusal(CaptureSettings {
                gain: Some(30),
                ..unset.clone()
            }),
            "camera 'main-cam' has no Gain; pass gain null"
        );
        assert_eq!(
            refusal(CaptureSettings {
                offset: Some(10),
                ..unset
            }),
            "camera 'main-cam' has no Offset; pass offset null"
        );
    }

    #[tokio::test]
    async fn a_readout_mode_the_camera_does_not_list_is_refused_naming_its_modes() {
        let ctx = resolved(camera()).await;
        let mut settings = settings();
        // Matched exactly, as capture matches it.
        settings.readout_mode = Some("High Gain".into());
        assert_eq!(
            ctx.check_settings(&settings).unwrap_err().tool_message(),
            "readout mode 'High Gain' is not one of camera 'main-cam''s readout modes (PhotoGraphic DSO 16BIT, High Gain Mode 16BIT)"
        );
    }

    // --- train_flats -------------------------------------------------

    #[tokio::test]
    async fn a_refused_step_marks_the_filter_unconverged_and_the_run_goes_on() {
        let store = FlatStore::in_memory();
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Closed");
        // Once per filter: Red starts at the call's level after Luminance's refused step.
        active
            .expect_calibrator_on()
            .times(2)
            .withf(|_, b| *b == Some(255))
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active
            .expect_calibrator_on()
            .times(1)
            .withf(|_, b| *b == Some(127))
            .returning(|_, _| {
                Box::pin(async {
                    Err(CalibratorFlatsError::Device {
                        code: ASCOM_INVALID_VALUE,
                        message: "calibrator_on: brightness 127 is below the configured minimum"
                            .into(),
                    })
                })
            });
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        // Luminance saturates its one-exposure pass; Red lands on target.
        expect_measurements(&mut active, &[65_535, TARGET]);
        let cleanup = cleanup_rig(false);

        let mut params = train_params(Some(vec!["Luminance", "Red"]), settings());
        params.brightness = Some(255);
        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(r#"{"max_iterations": 1}"#),
            &params,
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.unconverged.len(), 1, "{:?}", outcome.unconverged);
        assert_eq!(outcome.unconverged[0].filter.as_deref(), Some("Luminance"));
        assert_eq!(outcome.trained.len(), 1, "{:?}", outcome.trained);
        assert_eq!(outcome.trained[0].filter.as_deref(), Some("Red"));
        assert_eq!(
            outcome.trained[0].brightness, 255,
            "Red trains at the call's starting level"
        );
        assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
        assert!(
            outcome.warnings[0].starts_with("Luminance: the panel refused brightness 127"),
            "{:?}",
            outcome.warnings
        );
    }

    #[tokio::test]
    async fn a_filter_after_one_the_ladder_dimmed_starts_at_the_calls_starting_level() {
        let store = FlatStore::in_memory();
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Closed");
        active
            .expect_calibrator_on()
            .times(2)
            .withf(|_, b| *b == Some(255))
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active
            .expect_calibrator_on()
            .times(1)
            .withf(|_, b| *b == Some(127))
            .returning(|_, _| Box::pin(async { Ok(127) }));
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        // Luminance saturates at 255 and converges at 127; Red converges at once.
        expect_measurements(&mut active, &[65_535, TARGET, TARGET]);
        let cleanup = cleanup_rig(false);

        let mut params = train_params(Some(vec!["Luminance", "Red"]), settings());
        params.brightness = Some(255);
        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(r#"{"max_iterations": 1}"#),
            &params,
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.trained.len(), 2, "{:?}", outcome.unconverged);
        assert_eq!(outcome.trained[0].filter.as_deref(), Some("Luminance"));
        assert_eq!(outcome.trained[0].brightness, 127);
        assert_eq!(outcome.trained[1].filter.as_deref(), Some("Red"));
        assert_eq!(
            outcome.trained[1].brightness, 255,
            "Red starts at the call's level, not at the 127 Luminance dimmed to"
        );
    }

    #[tokio::test]
    async fn a_call_without_a_brightness_lights_every_filter_at_the_device_maximum() {
        let store = FlatStore::in_memory();
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Closed");
        active
            .expect_calibrator_on()
            .times(2)
            .withf(|_, b| b.is_none())
            .returning(|_, _| Box::pin(async { Ok(4096) }));
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        expect_measurements(&mut active, &[TARGET]);
        let cleanup = cleanup_rig(false);

        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(Some(vec!["Luminance", "Red"]), settings()),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.trained.len(), 2, "{:?}", outcome.unconverged);
        assert!(
            outcome
                .trained
                .iter()
                .all(|record| record.brightness == 4096),
            "{:?}",
            outcome.trained
        );
    }

    #[tokio::test]
    async fn train_flats_records_a_converged_filter_with_the_camera_facts_and_restores_the_cover() {
        let store = FlatStore::in_memory();
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Open");
        active
            .expect_calibrator_on()
            .times(1)
            .withf(|_, b| b.is_none())
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active
            .expect_set_filter()
            .times(1)
            .withf(|wheel, f| wheel == "main-fw" && f == "Red")
            .returning(|_, _| Box::pin(async { Ok(()) }));
        expect_measurements_at(&mut active, Some(settings()), None, &[TARGET]);
        let cleanup = cleanup_rig(true);

        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(Some(vec!["Red"]), settings()),
            &NoProgress,
        )
        .await
        .unwrap();

        assert!(outcome.cover_restored);
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        assert!(outcome.unconverged.is_empty(), "{:?}", outcome.unconverged);
        assert_eq!(outcome.trained.len(), 1);
        let stored = store
            .get("main", Some("Red"), &settings())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored, outcome.trained[0]);
        assert_eq!(stored.brightness, 255);
        assert_eq!(stored.camera_id, "main-cam");
        assert_eq!(stored.max_adu, 65_535);
        assert_eq!(stored.duration, Duration::from_secs(1));
        // RFC 3339, UTC, whole seconds.
        assert_eq!(
            stored.trained_at.len(),
            "2026-12-14T04:01:51Z".len(),
            "{}",
            stored.trained_at
        );
        assert!(stored.trained_at.ends_with('Z'), "{}", stored.trained_at);
        stored.trained_at.parse::<jiff::Timestamp>().unwrap();
    }

    #[tokio::test]
    async fn train_flats_probes_at_the_settings_it_names_and_keys_and_stamps_the_record_with_them()
    {
        let store = FlatStore::in_memory();
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Closed");
        active
            .expect_calibrator_on()
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        // Two probes, both at the call's settings, though the camera
        // reads the record's mode only once it has been switched.
        let durations = expect_measurements_at(
            &mut active,
            Some(high_gain_settings()),
            None,
            &[TARGET / 2, TARGET],
        );
        let cleanup = cleanup_rig(false);

        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(Some(vec!["Red"]), high_gain_settings()),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(durations.lock().unwrap().len(), 2);
        assert_eq!(outcome.trained.len(), 1);
        assert_eq!(outcome.trained[0].settings(), high_gain_settings());
        assert!(store
            .get("main", Some("Red"), &high_gain_settings())
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            store.get("main", Some("Red"), &settings()).await.unwrap(),
            None,
            "nothing is kept at the settings the camera was in"
        );
    }

    #[tokio::test]
    async fn train_flats_stamps_and_aims_at_the_max_adu_read_after_its_first_probe() {
        // The camera is in the 8-bit mode until the first probe switches
        // it to the call's 16-bit one. The first probe's median is the
        // 16-bit target, which converges only when judged against the
        // facts read after it.
        let store = FlatStore::in_memory();
        let (mut active, captured, reads) =
            rig_switching_modes(train_info(true, true), camera_in_high_gain(), camera());
        expect_guard(&mut active, "Closed");
        active
            .expect_calibrator_on()
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        let durations =
            expect_measurements_at(&mut active, Some(settings()), Some(captured), &[TARGET]);
        let cleanup = cleanup_rig(false);

        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(Some(vec!["Luminance", "Red"]), settings()),
            &NoProgress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.trained.len(), 2, "{:?}", outcome.unconverged);
        assert_eq!(durations.lock().unwrap().len(), 2, "one probe per filter");
        assert!(outcome
            .trained
            .iter()
            .all(|record| record.max_adu == 65_535));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            2,
            "read at resolution and once after the run's first probe"
        );
    }

    #[tokio::test]
    async fn train_flats_refuses_settings_the_camera_does_not_have_before_touching_anything() {
        let store = FlatStore::in_memory();
        // No cover, panel, wheel or capture expectations: any actuation
        // panics the mock.
        let active = rig_resolving(train_info(true, true));
        let cleanup = MockFlatsRig::new();
        let mut no_gain = settings();
        no_gain.gain = None;

        let err = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(None, no_gain),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.tool_message(),
            "camera 'main-cam' has a Gain; name the gain its flats are taken at"
        );
    }

    #[tokio::test]
    async fn train_flats_refuses_a_readout_mode_the_store_cannot_key_before_touching_anything() {
        let store = FlatStore::in_memory();
        let active = rig_resolving_to(
            train_info(true, true),
            CameraInfo {
                readout_modes: Some(vec![String::new()]),
                ..camera()
            },
        );
        let cleanup = MockFlatsRig::new();
        let mut unnamed = settings();
        unnamed.readout_mode = Some(String::new());

        let err = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(None, unnamed),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(
            err.tool_message().contains("readout_mode \"\" is empty"),
            "{}",
            err.tool_message()
        );
    }

    #[tokio::test]
    async fn an_unconverged_filter_writes_nothing_and_keeps_an_earlier_record() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Closed");
        active
            .expect_calibrator_on()
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        expect_measurements(&mut active, &[1_000]);
        let cleanup = cleanup_rig(false);

        let mut params = train_params(Some(vec!["Red"]), settings());
        params.brightness = Some(255);
        let outcome = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(r#"{"max_iterations": 2}"#),
            &params,
            &NoProgress,
        )
        .await
        .unwrap();

        assert!(
            !outcome.cover_restored,
            "a closed cover has nothing to restore"
        );
        assert!(outcome.trained.is_empty(), "{:?}", outcome.trained);
        assert_eq!(outcome.unconverged.len(), 1);
        assert_eq!(outcome.unconverged[0].filter.as_deref(), Some("Red"));
        assert_eq!(outcome.unconverged[0].median_adu, 1_000);
        assert_eq!(
            store.get("main", Some("Red"), &settings()).await.unwrap(),
            Some(record(Some("Red"))),
            "the earlier record is untouched"
        );
    }

    #[tokio::test]
    async fn train_flats_cleans_up_on_a_mid_run_error_and_returns_it() {
        let store = FlatStore::in_memory();
        let mut active = rig_resolving(train_info(false, true));
        expect_guard(&mut active, "Open");
        active
            .expect_calibrator_on()
            .returning(|_, _| Box::pin(async { Ok(255) }));
        active.expect_capture().returning(|_, _, _, _| {
            Box::pin(async {
                Err(CalibratorFlatsError::ToolCall(
                    "capture: exposure aborted".into(),
                ))
            })
        });
        let mut cleanup = cleanup_rig(true);

        let err = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(None, settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert_eq!(err.tool_message(), "capture: exposure aborted");
        cleanup.checkpoint();
    }

    #[tokio::test]
    async fn train_flats_refuses_a_train_without_a_calibrator_before_touching_anything() {
        let store = FlatStore::in_memory();
        let active = rig_resolving(train_info(true, false));
        let cleanup = MockFlatsRig::new();
        let err = train_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &train_params(None, settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert_eq!(err.tool_message(), "train 'main' has no cover calibrator");
    }

    // --- take_flats --------------------------------------------------

    #[tokio::test]
    async fn take_flats_refuses_untrained_and_stale_filters_before_actuating() {
        let store = FlatStore::in_memory();
        let mut stale = record(Some("Red"));
        stale.camera_id = "old-cam".into();
        stale.max_adu = 4095;
        store.put(stale).await.unwrap();
        // No cover, panel, wheel or capture expectations: any actuation
        // panics the mock.
        let active = rig_resolving(train_info(true, true));
        let cleanup = MockFlatsRig::new();

        let err = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(3, None, settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' is not ready for take_flats at 1x1, readout mode PhotoGraphic DSO 16BIT, gain 100, offset 10: Luminance untrained; Red stale (camera_id changed from old-cam to main-cam; max_adu changed from 4095 to 65535) — run train_flats first"
        );
    }

    #[tokio::test]
    async fn take_flats_refuses_a_filter_trained_only_at_other_settings_before_actuating() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        // No cover, panel, wheel or capture expectations: any actuation
        // panics the mock.
        let active = rig_resolving(train_info(true, true));
        let cleanup = MockFlatsRig::new();

        let err = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(1, Some(vec!["Luminance"]), high_gain_settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.tool_message(),
            "train 'main' is not ready for take_flats at 2x2, readout mode High Gain Mode 16BIT, gain 30, offset 20: Luminance untrained — run train_flats first"
        );
    }

    #[tokio::test]
    async fn take_flats_refuses_settings_the_camera_does_not_have_before_actuating() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        let active = rig_resolving(train_info(true, true));
        let cleanup = MockFlatsRig::new();
        let mut unlisted = settings();
        unlisted.readout_mode = Some("Turbo".into());

        let err = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(1, Some(vec!["Luminance"]), unlisted),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(
            err.tool_message().starts_with(
                "readout mode 'Turbo' is not one of camera 'main-cam''s readout modes"
            ),
            "{}",
            err.tool_message()
        );
    }

    #[tokio::test]
    async fn take_flats_refuses_a_zero_count() {
        let store = FlatStore::in_memory();
        let active = MockFlatsRig::new();
        let cleanup = MockFlatsRig::new();
        let err = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(0, None, settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert_eq!(err.tool_message(), "count must be at least 1");
    }

    /// Counts progress ticks and keeps the last total.
    struct CountingProgress(Mutex<(u32, Option<f64>)>);

    #[async_trait]
    impl Progress for CountingProgress {
        async fn tick(&self, _progress: f64, total: Option<f64>, _message: String) {
            let mut guard = self.0.lock().unwrap();
            guard.0 = guard.0.saturating_add(1);
            guard.1 = total;
        }
    }

    #[tokio::test]
    async fn take_flats_captures_at_the_trained_timing_and_the_calls_settings_and_flags_out_of_range_frames(
    ) {
        let store = FlatStore::in_memory();
        let mut trained = record(Some("Red"));
        trained.bin_x = 2;
        trained.bin_y = 2;
        store.put(trained).await.unwrap();
        let wanted = CaptureSettings {
            binning: TWO_BY_TWO,
            ..settings()
        };
        let mut active = rig_resolving(train_info(true, true));
        expect_guard(&mut active, "Open");
        active
            .expect_set_filter()
            .times(1)
            .returning(|_, _| Box::pin(async { Ok(()) }));
        active
            .expect_calibrator_on()
            .times(1)
            .withf(|_, b| *b == Some(127))
            .returning(|_, b| Box::pin(async move { Ok(b.unwrap()) }));
        let at = wanted.clone();
        active
            .expect_capture()
            .times(3)
            .withf(move |_, duration, settings, frame| {
                *duration == Duration::from_millis(800) && *settings == at && *frame == Frame::Flat
            })
            .returning(numbered_flats());
        // Frame 1 on target, frame 2 far off, frame 3 unmeasurable.
        active.expect_compute_image_stats().returning(|path, _| {
            let path = path.to_owned();
            Box::pin(async move {
                match path.as_str() {
                    "/flats/0.fits" => Ok(ImageStats { median_adu: TARGET }),
                    "/flats/1.fits" => Ok(ImageStats { median_adu: 10_000 }),
                    _ => Err(CalibratorFlatsError::ToolCall("stats: no such file".into())),
                }
            })
        });
        let cleanup = cleanup_rig(true);
        let progress = CountingProgress(Mutex::new((0, None)));

        let outcome = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config(r#"{"flat_warn_tolerance": 0.1}"#),
            &take_params(3, Some(vec!["Red"]), wanted.clone()),
            &progress,
        )
        .await
        .unwrap();

        assert_eq!(outcome.settings, wanted);
        assert_eq!(outcome.total_frames, 3);
        assert!(outcome.cover_restored);
        assert_eq!(outcome.filters.len(), 1);
        let red = &outcome.filters[0];
        assert_eq!(red.filter.as_deref(), Some("Red"));
        assert_eq!(red.frames, 3);
        assert_eq!(red.duration, Duration::from_millis(800));
        assert_eq!(red.brightness, 127);
        assert_eq!(red.binning, TWO_BY_TWO);
        assert_eq!(
            red.out_of_range,
            vec![OutOfRange {
                image_path: "/flats/1.fits".into(),
                median_adu: 10_000
            }]
        );
        assert_eq!(outcome.warnings.len(), 2, "{:?}", outcome.warnings);
        assert!(
            outcome.warnings[0].contains("/flats/1.fits: median 10000 ADU is outside 32767 ± 10 %")
        );
        assert!(outcome.warnings[1].contains("/flats/2.fits: could not verify"));
        assert_eq!(*progress.0.lock().unwrap(), (3, Some(3.0)));
        assert!(
            store
                .get("main", Some("Red"), &wanted)
                .await
                .unwrap()
                .is_some(),
            "take_flats never writes"
        );
    }

    #[tokio::test]
    async fn the_result_names_the_calls_settings_at_its_top_level() {
        let outcome = TakeFlatsOutcome {
            train_id: "main".into(),
            settings: high_gain_settings(),
            filters: Vec::new(),
            total_frames: 0,
            cover_restored: false,
            warnings: Vec::new(),
        };
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(json["binning"], "2x2", "{json}");
        assert_eq!(json["readout_mode"], HIGH_GAIN, "{json}");
        assert_eq!(json["gain"], 30, "{json}");
        assert_eq!(json["offset"], 20, "{json}");
    }

    /// A `take_flats` of Red whose camera starts in the 8-bit mode, with
    /// Red trained in the 16-bit one; `after` is the camera once the
    /// first flat has switched it. Returns the outcome, the captures made
    /// and the `get_camera_info` reads.
    async fn take_red_switching_modes(
        after: CameraInfo,
        count: u32,
    ) -> (Result<TakeFlatsOutcome>, usize, usize) {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();
        let (mut active, switched, reads) =
            rig_switching_modes(train_info(true, true), camera_in_high_gain(), after);
        expect_guard(&mut active, "Open");
        active
            .expect_set_filter()
            .returning(|_, _| Box::pin(async { Ok(()) }));
        active
            .expect_calibrator_on()
            .returning(|_, b| Box::pin(async move { Ok(b.unwrap()) }));
        let captures = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&captures);
        let mut flats = numbered_flats();
        active
            .expect_capture()
            .withf(|_, _, at, _| *at == settings())
            .returning(move |camera, duration, settings, frame| {
                switched.store(true, Ordering::SeqCst);
                counted.fetch_add(1, Ordering::SeqCst);
                flats(camera, duration, settings, frame)
            });
        active
            .expect_compute_image_stats()
            .returning(|_, _| Box::pin(async { Ok(ImageStats { median_adu: TARGET }) }));
        let mut cleanup = cleanup_rig(true);

        let outcome = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(count, Some(vec!["Red"]), settings()),
            &NoProgress,
        )
        .await;
        cleanup.checkpoint();
        (
            outcome,
            captures.load(Ordering::SeqCst),
            reads.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn a_record_not_in_the_cameras_mode_at_the_pre_flight_is_judged_after_the_first_flat() {
        let (outcome, captures, reads) = take_red_switching_modes(camera(), 3).await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.total_frames, 3);
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
        assert_eq!(captures, 3);
        assert_eq!(
            reads, 2,
            "read at the pre-flight and once after the first flat"
        );
    }

    #[tokio::test]
    async fn a_max_adu_that_differs_after_the_first_flat_ends_the_run_after_cleanup() {
        let (outcome, captures, _) = take_red_switching_modes(
            CameraInfo {
                max_adu: 255,
                ..camera()
            },
            3,
        )
        .await;
        assert_eq!(
            outcome.unwrap_err().tool_message(),
            "train 'main' is not ready for take_flats at 1x1, readout mode PhotoGraphic DSO 16BIT, gain 100, offset 10: Red stale (max_adu changed from 65535 to 255) — run train_flats first; the flat taken before the camera's max_adu could be read in the call's readout mode, /flats/0.fits, is not a valid flat"
        );
        assert_eq!(captures, 1, "the run ends at its first flat");
    }

    #[tokio::test]
    async fn a_camera_in_the_records_mode_has_its_max_adu_judged_before_anything_moves() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();
        // No cover, panel, wheel or capture expectations: any actuation
        // panics the mock.
        let active = rig_resolving_to(
            train_info(true, true),
            CameraInfo {
                max_adu: 4095,
                ..camera()
            },
        );
        let cleanup = MockFlatsRig::new();

        let err = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(1, Some(vec!["Red"]), settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(
            err.tool_message()
                .contains("Red stale (max_adu changed from 65535 to 4095)"),
            "{}",
            err.tool_message()
        );
    }

    #[tokio::test]
    async fn a_cancelled_take_flats_cleans_up_on_the_cleanup_rig_and_reports_the_cancellation() {
        let store = FlatStore::in_memory();
        store.put(record(None)).await.unwrap();
        let mut active = rig_resolving(train_info(false, true));
        expect_guard(&mut active, "Open");
        active
            .expect_calibrator_on()
            .returning(|_, b| Box::pin(async move { Ok(b.unwrap()) }));
        active.expect_capture().returning(|_, _, _, _| {
            Box::pin(async {
                Err(CalibratorFlatsError::Cancelled(
                    "the caller cancelled the flats run".into(),
                ))
            })
        });
        // Nothing on the active rig after the cancellation: cleanup
        // goes to the other view.
        active.expect_calibrator_off().times(0);
        active.expect_open_cover().times(0);
        let mut cleanup = cleanup_rig(true);

        let err = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(5, None, settings()),
            &NoProgress,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, CalibratorFlatsError::Cancelled(_)), "{err:?}");
        assert_eq!(
            err.tool_message(),
            "cancelled: the caller cancelled the flats run"
        );
        cleanup.checkpoint();
    }

    #[tokio::test]
    async fn a_refused_reopen_is_a_warning_and_the_flats_still_succeed() {
        let store = FlatStore::in_memory();
        store.put(record(None)).await.unwrap();
        let mut active = rig_resolving(train_info(false, true));
        expect_guard(&mut active, "Open");
        active
            .expect_calibrator_on()
            .returning(|_, b| Box::pin(async move { Ok(b.unwrap()) }));
        active.expect_capture().returning(|_, _, _, _| {
            Box::pin(async {
                Ok(CaptureResult {
                    image_path: "/flats/a.fits".into(),
                    document_id: "doc".into(),
                })
            })
        });
        active
            .expect_compute_image_stats()
            .returning(|_, _| Box::pin(async { Ok(ImageStats { median_adu: TARGET }) }));
        let mut cleanup = MockFlatsRig::new();
        cleanup
            .expect_calibrator_off()
            .times(1)
            .returning(|_| Box::pin(async { Ok(()) }));
        cleanup.expect_open_cover().times(1).returning(|_| {
            Box::pin(async {
                Err(CalibratorFlatsError::SafetyRefused(
                    "open_cover: safety: conditions are unsafe".into(),
                ))
            })
        });

        let outcome = take_flats(
            Rig {
                active: &active,
                cleanup: &cleanup,
            },
            &store,
            &config("{}"),
            &take_params(1, None, settings()),
            &NoProgress,
        )
        .await
        .unwrap();
        assert_eq!(outcome.total_frames, 1);
        assert!(!outcome.cover_restored);
        assert_eq!(outcome.warnings.len(), 1);
        assert!(
            outcome.warnings[0].starts_with(
                "open_cover was refused — conditions are unsafe, the cover stays closed"
            ),
            "{}",
            outcome.warnings[0]
        );
    }

    #[tokio::test]
    async fn a_failed_calibrator_off_is_a_warning_too() {
        let mut cleanup = MockFlatsRig::new();
        cleanup.expect_calibrator_off().returning(|_| {
            Box::pin(async {
                Err(CalibratorFlatsError::ToolCall(
                    "calibrator_off: gone".into(),
                ))
            })
        });
        cleanup.expect_open_cover().returning(|_| {
            Box::pin(async { Err(CalibratorFlatsError::ToolCall("open_cover: gone".into())) })
        });
        let session = PanelSession {
            calibrator_id: "flat-panel".into(),
            started_open: true,
        };
        let result = session.finish(&cleanup).await;
        assert!(!result.cover_restored);
        assert_eq!(
            result.warnings,
            vec![
                "calibrator_off failed during cleanup: calibrator_off: gone",
                "open_cover failed during cleanup — the cover stays closed: open_cover: gone"
            ]
        );
    }

    // --- get_flat_training -------------------------------------------

    #[tokio::test]
    async fn get_flat_training_judges_each_record_against_the_live_camera() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        let mut stale = record(Some("Red"));
        stale.camera_id = "old-cam".into();
        stale.max_adu = 4095;
        store.put(stale).await.unwrap();
        let rig = rig_resolving(train_info(true, true));

        let outcome = get_flat_training(&rig, &store, "main", None).await.unwrap();
        assert_eq!(outcome.camera.unwrap().camera_id, "main-cam");
        assert_eq!(outcome.camera_error, None);
        assert_eq!(outcome.records.len(), 2);
        assert_eq!(outcome.records[0].status, "trained");
        assert!(
            outcome.records[0].stale.is_empty(),
            "{:?}",
            outcome.records[0].stale
        );
        assert_eq!(outcome.records[0].reason, None);
        assert_eq!(outcome.records[1].status, "stale");
        assert_eq!(outcome.records[1].reason, None);
        assert_eq!(
            outcome.records[1].stale,
            vec![
                "camera_id changed from old-cam to main-cam",
                "max_adu changed from 4095 to 65535"
            ]
        );

        let one = get_flat_training(&rig, &store, "main", Some("Red"))
            .await
            .unwrap();
        assert_eq!(one.records.len(), 1);
        assert_eq!(one.records[0].record.filter.as_deref(), Some("Red"));

        let none = get_flat_training(&rig, &store, "main", Some("Blue"))
            .await
            .unwrap();
        assert!(none.records.is_empty());
    }

    #[tokio::test]
    async fn get_flat_training_lists_a_filters_records_at_every_setting_judging_max_adu_in_its_own_mode(
    ) {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();
        // Trained in the 8-bit mode the camera is not in: its max_adu is
        // not the camera's now, and is not judged.
        let mut high_gain = record(Some("Red"));
        high_gain.bin_x = 2;
        high_gain.bin_y = 2;
        high_gain.readout_mode = Some(HIGH_GAIN.into());
        high_gain.max_adu = 255;
        store.put(high_gain).await.unwrap();
        let rig = rig_resolving(train_info(true, true));

        let outcome = get_flat_training(&rig, &store, "main", Some("Red"))
            .await
            .unwrap();
        let listed: Vec<(Binning, &str)> = outcome
            .records
            .iter()
            .map(|view| (view.record.settings().binning, view.status))
            .collect();
        assert_eq!(
            listed,
            vec![(ONE_BY_ONE, "trained"), (TWO_BY_TWO, "trained")]
        );
    }

    #[tokio::test]
    async fn get_flat_training_reports_the_cameras_readout_mode() {
        let store = FlatStore::in_memory();
        let rig = rig_resolving(train_info(true, true));

        let outcome = get_flat_training(&rig, &store, "main", None).await.unwrap();
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(json["camera"]["readout_mode"], MODE, "{json}");
    }

    /// A rig that resolves `main` to `info` and fails `get_camera_info`
    /// with `error`.
    fn rig_failing_camera_read(
        info: TrainInfo,
        error: fn() -> CalibratorFlatsError,
    ) -> MockFlatsRig {
        let mut rig = MockFlatsRig::new();
        rig.expect_get_train_info()
            .withf(|id| id == "main")
            .returning(move |_| {
                let info = info.clone();
                Box::pin(async move { Ok(info) })
            });
        rig.expect_get_camera_info()
            .returning(move |_| Box::pin(async move { Err(error()) }));
        rig
    }

    fn camera_not_connected() -> CalibratorFlatsError {
        CalibratorFlatsError::ToolCall("get_camera_info: camera not connected: main-cam".into())
    }

    #[tokio::test]
    async fn get_flat_training_lists_every_record_as_unknown_while_the_camera_cannot_be_read() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        let mut stale = record(Some("Red"));
        stale.camera_id = "old-cam".into();
        store.put(stale).await.unwrap();
        let rig = rig_failing_camera_read(train_info(true, true), camera_not_connected);

        let outcome = get_flat_training(&rig, &store, "main", None).await.unwrap();
        let reason = "get_camera_info: camera not connected: main-cam";
        assert_eq!(outcome.camera, None);
        assert_eq!(outcome.camera_error.as_deref(), Some(reason));
        let listed: Vec<(Option<&str>, &str, usize, Option<&str>)> = outcome
            .records
            .iter()
            .map(|view| {
                (
                    view.record.filter.as_deref(),
                    view.status,
                    view.stale.len(),
                    view.reason.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            vec![
                (Some("Luminance"), "unknown", 0, Some(reason)),
                (Some("Red"), "unknown", 0, Some(reason)),
            ]
        );
    }

    #[tokio::test]
    async fn get_flat_training_lists_one_filters_records_while_the_camera_cannot_be_read() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        store.put(record(Some("Red"))).await.unwrap();
        let rig = rig_failing_camera_read(train_info(true, true), camera_not_connected);

        let outcome = get_flat_training(&rig, &store, "main", Some("Red"))
            .await
            .unwrap();
        assert_eq!(outcome.records.len(), 1);
        assert_eq!(outcome.records[0].record.filter.as_deref(), Some("Red"));
        assert_eq!(outcome.records[0].status, "unknown");
    }

    #[tokio::test]
    async fn get_flat_training_lists_the_records_as_unknown_when_the_camera_read_fails_with_a_device_error(
    ) {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        let rig =
            rig_failing_camera_read(train_info(true, true), || CalibratorFlatsError::Device {
                code: 0x407,
                message: "get_camera_info: failed to read max_adu: not connected".into(),
            });

        let outcome = get_flat_training(&rig, &store, "main", None).await.unwrap();
        let reason = "get_camera_info: failed to read max_adu: not connected";
        assert_eq!(outcome.camera_error.as_deref(), Some(reason));
        assert_eq!(outcome.records[0].status, "unknown");
        assert_eq!(outcome.records[0].reason.as_deref(), Some(reason));
    }

    #[tokio::test]
    async fn get_flat_training_answers_null_camera_and_its_error_on_the_wire() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        let rig = rig_failing_camera_read(train_info(true, true), camera_not_connected);

        let outcome = get_flat_training(&rig, &store, "main", None).await.unwrap();
        let json = serde_json::to_value(&outcome).unwrap();
        let reason = "get_camera_info: camera not connected: main-cam";
        assert!(json["camera"].is_null(), "{json}");
        assert_eq!(json["camera_error"], reason, "{json}");
        assert_eq!(json["records"][0]["status"], "unknown", "{json}");
        assert_eq!(json["records"][0]["stale"], serde_json::json!([]), "{json}");
        assert_eq!(json["records"][0]["reason"], reason, "{json}");
    }

    #[tokio::test]
    async fn a_cancelled_camera_read_cancels_get_flat_training() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Luminance"))).await.unwrap();
        let rig = rig_failing_camera_read(train_info(true, true), || {
            CalibratorFlatsError::Cancelled("the caller went away".into())
        });

        let err = get_flat_training(&rig, &store, "main", None)
            .await
            .unwrap_err();
        assert_eq!(err.tool_message(), "cancelled: the caller went away");
    }

    #[tokio::test]
    async fn get_flat_training_of_a_train_without_a_camera_is_an_error() {
        let mut no_camera = train_info(true, true);
        no_camera.camera_id = None;
        let mut rig = MockFlatsRig::new();
        rig.expect_get_train_info().returning(move |_| {
            let info = no_camera.clone();
            Box::pin(async move { Ok(info) })
        });
        rig.expect_get_camera_info().never();

        let err = get_flat_training(&rig, &FlatStore::in_memory(), "main", None)
            .await
            .unwrap_err();
        assert_eq!(err.tool_message(), "train 'main' has no camera");
    }

    // --- get_camera_info ---------------------------------------------

    #[test]
    fn camera_info_reads_the_readout_mode_by_its_name_and_the_modes_listed() {
        let info: CameraInfo = serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "max_adu": 65_535,
            "exposure_min": "10us", "exposure_max": "1h",
            "gain": 100, "offset": 10,
            "readout_mode": 1,
            "readout_mode_name": MODE,
            "readout_modes": [HIGH_GAIN, MODE]
        }))
        .unwrap();
        assert_eq!(info.readout_mode_name.as_deref(), Some(MODE));
        assert_eq!(
            info.readout_modes,
            Some(vec![HIGH_GAIN.to_owned(), MODE.to_owned()])
        );
    }

    // --- delete_flat_training ----------------------------------------

    fn delete_params(
        filters: Option<Vec<&str>>,
        settings: CaptureSettings,
    ) -> DeleteFlatTrainingParams {
        DeleteFlatTrainingParams {
            train_id: "main".into(),
            filters: filters.map(|f| f.into_iter().map(|f| Some(f.to_owned())).collect()),
            settings,
        }
    }

    #[tokio::test]
    async fn a_delete_answers_the_settings_and_each_record_deleted() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();
        store.put(record(Some("Blue"))).await.unwrap();

        let outcome = delete_flat_training(&store, &delete_params(Some(vec!["Red"]), settings()))
            .await
            .unwrap();

        assert_eq!(outcome.train_id, "main");
        assert_eq!(outcome.settings, settings());
        assert_eq!(outcome.deleted, [record(Some("Red"))]);
        assert_eq!(store.list("main").await.unwrap(), [record(Some("Blue"))]);
    }

    #[tokio::test]
    async fn a_delete_naming_a_filter_without_a_record_names_it_and_deletes_nothing() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();

        let err = delete_flat_training(
            &store,
            &delete_params(Some(vec!["Red", "Blue", "Green"]), settings()),
        )
        .await
        .unwrap_err();

        assert_eq!(
            err.tool_message(),
            format!(
                "train 'main' has no flat record for Blue, Green at 1x1, readout mode {MODE}, \
                 gain 100, offset 10; nothing was deleted"
            )
        );
        assert_eq!(store.list("main").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_delete_no_record_matches_names_the_train_and_every_setting() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();

        let err = delete_flat_training(
            &store,
            &delete_params(
                None,
                CaptureSettings {
                    readout_mode: None,
                    gain: None,
                    ..settings()
                },
            ),
        )
        .await
        .unwrap_err();

        assert_eq!(
            err.tool_message(),
            "train 'main' has no flat record at 1x1, readout mode none, gain none, offset 10"
        );
    }

    #[tokio::test]
    async fn a_delete_naming_the_filterless_record_says_so_when_there_is_none() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();

        let params = DeleteFlatTrainingParams {
            filters: Some(vec![None]),
            ..delete_params(None, settings())
        };
        let err = delete_flat_training(&store, &params).await.unwrap_err();

        assert_eq!(
            err.tool_message(),
            format!(
                "train 'main' has no flat record for (no filter) at 1x1, readout mode {MODE}, \
                 gain 100, offset 10; nothing was deleted"
            )
        );
    }

    #[tokio::test]
    async fn a_delete_naming_no_filter_in_its_list_is_refused() {
        let store = FlatStore::in_memory();
        store.put(record(Some("Red"))).await.unwrap();

        let err = delete_flat_training(&store, &delete_params(Some(Vec::new()), settings()))
            .await
            .unwrap_err();

        assert_eq!(err.tool_message(), "filters must name at least one filter");
        assert_eq!(store.list("main").await.unwrap().len(), 1);
    }

    #[test]
    fn camera_info_without_readout_modes_reads_none() {
        let info: CameraInfo = serde_json::from_value(serde_json::json!({
            "camera_id": "main-cam", "max_adu": 65_535,
            "exposure_min": "10us", "exposure_max": "1h",
            "gain": null, "offset": null,
            "readout_mode": null, "readout_mode_name": null, "readout_modes": null
        }))
        .unwrap();
        assert_eq!(info.readout_mode_name, None);
        assert_eq!(info.readout_modes, None);
    }
}
