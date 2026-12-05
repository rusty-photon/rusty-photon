//! The build (docs/services/guide-darks.md § Tools).
//!
//! The checks a build makes before anything moves, the cover guard, and
//! the bodies of `build_guide_darks` and `get_guide_darks`.
//!
//! Everything here talks to `rp` through [`DarksRig`] and to the guider
//! through [`Guider`], traits the real clients implement and the unit
//! tests fake. A build gets a [`Rig`] pair: the `active`
//! rig, whose calls the caller's cancellation reaches, and the `cleanup`
//! rig, whose calls it cannot. The cover is put back on the latter.

use std::time::Duration;

use async_trait::async_trait;
use ndarray::Array2;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::config::{parse_exposures, Config, Frames};
use crate::error::{GuideDarksError, Result};
use crate::master::{self, DarkFrame, Expected};

// ---------------------------------------------------------------------------
// What the build needs from rp and from the guider
// ---------------------------------------------------------------------------

/// What `rp`'s `get_train_info` reports of a train, as far as a build
/// reads it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TrainInfo {
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub camera_id: Option<String>,
    #[serde(default)]
    pub calibrator_id: Option<String>,
}

/// What `rp`'s `get_camera_info` reports of the camera's exposure range.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct CameraInfo {
    #[serde(with = "humantime_serde")]
    pub exposure_min: Duration,
    #[serde(with = "humantime_serde")]
    pub exposure_max: Duration,
}

/// The settings every dark is taken at: the guider's binning, and its
/// gain and offset where its configuration sets them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureSettings {
    pub binning: u8,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// The `rp` tools and reads a build drives, behind a trait so the bodies
/// can be tested against a fake rig.
#[async_trait]
pub trait DarksRig: Send + Sync {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo>;
    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo>;
    /// The `UniqueID` of the device `rp`'s session bound for the camera
    /// (`GET /api/equipment`); `None` while it is disconnected.
    async fn camera_unique_id(&self, camera_id: &str) -> Result<Option<String>>;
    /// The cover state name as `rp` reports it (`NotPresent` | `Closed` |
    /// `Moving` | `Open` | `Unknown` | `Error`).
    async fn get_cover_state(&self, train_id: &str) -> Result<String>;
    async fn close_cover(&self, train_id: &str) -> Result<()>;
    async fn calibrator_off(&self, train_id: &str) -> Result<()>;
    async fn open_cover(&self, train_id: &str) -> Result<()>;
    /// Take one dark; returns its exposure document's id.
    async fn capture_dark(
        &self,
        train_id: &str,
        exposure: Duration,
        settings: CaptureSettings,
    ) -> Result<String>;
    /// Read a dark back: its document and its pixels.
    async fn read_dark(&self, document_id: &str) -> Result<DarkFrame>;
}

/// What the guider's `GET /api/v1/devices` reports of its camera, as far
/// as a build reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct GuiderCamera {
    #[serde(default)]
    pub unique_id: Option<String>,
    #[serde(default)]
    pub sensor_type: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

/// What a master's record says of it and of the camera it was taken
/// with: the record `PUT /api/v1/darks/{exposure}` takes (guider.md).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MasterRecord {
    pub exposure: String,
    pub made_at: String,
    pub frames: u32,
    pub noise_adu: f64,
    pub camera: TakenWith,
    pub documents: Vec<String>,
}

/// The camera and the settings a master was taken with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TakenWith {
    pub unique_id: String,
    pub width: u32,
    pub height: u32,
    pub sensor_type: String,
    pub binning: u8,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub readout_mode: Option<u32>,
}

/// The guider's endpoints a build calls, behind a trait so the bodies can
/// be tested against a fake guider.
#[async_trait]
pub trait Guider: Send + Sync {
    /// `GET /api/v1/darks`, as the guider answers it.
    async fn library(&self) -> Result<Value>;
    /// The guider's state, from `GET /api/v1/guiding/stats`.
    async fn state(&self) -> Result<String>;
    /// The guider's camera, from `GET /api/v1/devices`.
    async fn camera(&self) -> Result<GuiderCamera>;
    /// `PUT /api/v1/darks/{exposure}`; returns the number of defects the
    /// guider mapped.
    async fn store(
        &self,
        exposure: Duration,
        record: &MasterRecord,
        pixels: &Array2<i32>,
    ) -> Result<usize>;
}

/// Where a build reports progress: the rmcp `notifications/progress`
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

/// The two views of one connection to `rp` a build works with: `active`,
/// whose calls the caller's cancellation reaches, and `cleanup`, whose
/// calls it cannot.
#[derive(Clone, Copy)]
pub struct Rig<'a> {
    pub active: &'a dyn DarksRig,
    pub cleanup: &'a dyn DarksRig,
}

// ---------------------------------------------------------------------------
// Parameters and outcomes
// ---------------------------------------------------------------------------

/// `build_guide_darks` arguments.
#[derive(Debug, Clone, Default)]
pub struct BuildParams {
    pub train_id: String,
    pub exposures: Option<Vec<String>>,
    pub frames: Option<u32>,
}

/// The settings the darks were taken at, as their documents record them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub binning: u8,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub readout_mode: Option<u32>,
}

/// One master the guider stored.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Built {
    pub exposure: String,
    pub frames: u32,
    pub noise_adu: f64,
    pub defects: usize,
    pub documents: Vec<String>,
}

/// One exposure the build made no master of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failed {
    pub exposure: String,
    pub error: String,
}

/// What became of the cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CoverOutcome {
    /// It started open and was reopened.
    Reopened,
    /// It stays closed: it started closed, or its reopen failed.
    Closed,
    /// The train has no cover calibrator.
    None,
}

/// The `build_guide_darks` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BuildOutcome {
    pub train_id: String,
    pub camera_id: String,
    pub settings: Settings,
    pub built: Vec<Built>,
    pub failed: Vec<Failed>,
    pub cover: CoverOutcome,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------

/// The frame settings a master must be taken at, from the guider's
/// `GET /api/v1/darks`.
#[derive(Debug, Clone, Copy, Deserialize)]
struct FrameSettings {
    #[serde(with = "humantime_serde")]
    exposure: Duration,
    binning: Option<u8>,
    gain: Option<i32>,
    offset: Option<i32>,
}

/// A build that has passed every check: what it takes, and of what.
#[derive(Debug, Clone)]
struct Plan {
    train_id: String,
    camera_id: String,
    has_cover: bool,
    /// Shortest first.
    exposures: Vec<Duration>,
    frames: u32,
    settings: CaptureSettings,
    unique_id: String,
    width: u32,
    height: u32,
    sensor_type: String,
}

impl Plan {
    /// What every dark of a master must be.
    fn expected(&self) -> Expected {
        let binning = u32::from(self.settings.binning);
        let size = |pixels: u32| {
            usize::try_from(pixels.checked_div(binning).unwrap_or(pixels)).unwrap_or(usize::MAX)
        };
        Expected {
            width: size(self.width),
            height: size(self.height),
            binning: self.settings.binning,
            gain: self.settings.gain,
            offset: self.settings.offset,
        }
    }
}

fn refused(message: impl Into<String>) -> GuideDarksError {
    GuideDarksError::Workflow(message.into())
}

fn exposure_text(exposure: Duration) -> String {
    humantime::format_duration(exposure).to_string()
}

/// A value that is present and not blank.
fn named(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Check everything before anything moves (docs/services/guide-darks.md §
/// `build_guide_darks`, step 1). Reads only.
async fn check(
    rig: &dyn DarksRig,
    guider: &dyn Guider,
    config: &Config,
    params: &BuildParams,
) -> Result<Plan> {
    let frames = match params.frames {
        Some(frames) => Frames::try_from(frames).map_err(refused)?.get(),
        None => config.frames.get(),
    };
    let mut exposures = match &params.exposures {
        Some(texts) => parse_exposures(texts).map_err(refused)?,
        None => config.exposures.as_slice().to_vec(),
    };

    let train_id = params.train_id.clone();
    let train = rig.get_train_info(&train_id).await?;
    if train.purpose.as_deref() != Some("guiding") {
        return Err(refused(format!(
            "train '{train_id}' is not a guiding train"
        )));
    }
    let camera_id = train
        .camera_id
        .ok_or_else(|| refused(format!("train '{train_id}' has no camera")))?;

    let library = guider.library().await?;
    let settings: FrameSettings = library
        .get("frame_settings")
        .cloned()
        .map_or_else(
            || Err(serde::de::Error::custom("missing")),
            serde_json::from_value,
        )
        .map_err(|e| {
            GuideDarksError::Guider(format!(
                "the guider's frame_settings are not the shape the provider reads: {e}"
            ))
        })?;
    let binning = settings
        .binning
        .ok_or_else(|| refused("the guider has not read its camera's sensor type yet"))?;

    let state = guider.state().await?;
    if state != "idle" {
        return Err(refused(format!(
            "the guider is {state}; darks are taken while it is idle"
        )));
    }

    let camera = guider.camera().await?;
    let guider_id = named(camera.unique_id)
        .ok_or_else(|| refused("the guider's camera reports no unique_id"))?;
    let rp_id = named(rig.camera_unique_id(&camera_id).await?).ok_or_else(|| {
        refused(format!(
            "train '{train_id}''s camera '{camera_id}' reports no unique_id"
        ))
    })?;
    if guider_id != rp_id {
        return Err(refused(format!(
            "the guider's camera is '{guider_id}', and train '{train_id}''s camera '{camera_id}' is '{rp_id}'"
        )));
    }
    let (Some(sensor_type), Some(width), Some(height)) =
        (camera.sensor_type, camera.width, camera.height)
    else {
        return Err(refused(
            "the guider has not read its camera's sensor type yet",
        ));
    };

    if !exposures.contains(&settings.exposure) {
        debug!(
            exposure = %exposure_text(settings.exposure),
            "adding the guider's exposure"
        );
        exposures.push(settings.exposure);
    }
    exposures.sort();

    within_range(&exposures, rig.get_camera_info(&camera_id).await?)?;

    Ok(Plan {
        train_id,
        camera_id,
        has_cover: train.calibrator_id.is_some(),
        exposures,
        frames,
        settings: CaptureSettings {
            binning,
            gain: settings.gain,
            offset: settings.offset,
        },
        unique_id: guider_id,
        width,
        height,
        sensor_type,
    })
}

/// Refuse an exposure outside the camera's range.
fn within_range(exposures: &[Duration], range: CameraInfo) -> Result<()> {
    for &exposure in exposures {
        if exposure < range.exposure_min {
            return Err(refused(format!(
                "exposure {} is below the camera's minimum {}",
                exposure_text(exposure),
                exposure_text(range.exposure_min)
            )));
        }
        if exposure > range.exposure_max {
            return Err(refused(format!(
                "exposure {} is above the camera's maximum {}",
                exposure_text(exposure),
                exposure_text(range.exposure_max)
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The cover guard
// ---------------------------------------------------------------------------

/// The cover for the length of a build: its state is read before
/// anything moves, and [`CoverGuard::finish`] puts it back on every exit.
pub struct CoverGuard {
    train_id: String,
    started_open: bool,
}

/// What cleanup did.
#[derive(Debug)]
pub struct Cleanup {
    pub cover: CoverOutcome,
    pub warnings: Vec<String>,
}

impl CoverGuard {
    /// Read the cover's state. A failed read ends the build with nothing
    /// moved.
    ///
    /// # Errors
    ///
    /// Returns the `rp` error of `get_cover_state`.
    pub async fn start(rig: &dyn DarksRig, train_id: &str) -> Result<Self> {
        let initial = rig.get_cover_state(train_id).await?;
        debug!(train_id, initial_cover = %initial, "recorded the initial cover state");
        Ok(Self {
            train_id: train_id.to_owned(),
            started_open: initial == "Open",
        })
    }

    /// Reopen the cover only if it started open. Nothing here fails: a
    /// failed reopen is a warning, and a reopen `rp` refuses for safety
    /// says the cover correctly stays closed.
    pub async fn finish(self, rig: &dyn DarksRig) -> Cleanup {
        if !self.started_open {
            debug!("the cover did not start open; leaving it closed");
            return Cleanup {
                cover: CoverOutcome::Closed,
                warnings: Vec::new(),
            };
        }
        match rig.open_cover(&self.train_id).await {
            Ok(()) => Cleanup {
                cover: CoverOutcome::Reopened,
                warnings: Vec::new(),
            },
            Err(GuideDarksError::SafetyRefused(message)) => {
                warn!(%message, "open_cover refused for safety; the cover stays closed");
                Cleanup {
                    cover: CoverOutcome::Closed,
                    warnings: vec![format!(
                        "open_cover was refused, conditions are unsafe: the cover stays closed: {message}"
                    )],
                }
            }
            Err(e) => {
                warn!(error = %e, "failed to reopen the cover during cleanup");
                Cleanup {
                    cover: CoverOutcome::Closed,
                    warnings: vec![format!(
                        "open_cover failed during cleanup: the cover stays closed: {}",
                        e.tool_message()
                    )],
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// build_guide_darks
// ---------------------------------------------------------------------------

/// What the body of a build gathered.
struct Gathered {
    built: Vec<Built>,
    failed: Vec<Failed>,
    /// What the first dark read back records of the camera's settings.
    observed: Option<master::Agreed>,
    /// The darks taken so far, and all a build takes, for its progress.
    ticks: f64,
    total: f64,
}

/// The `build_guide_darks` body (docs/services/guide-darks.md §
/// `build_guide_darks`).
///
/// # Errors
///
/// Every refusal of the checks, before anything moves; a failed read of
/// the cover's state, with nothing moved; and, after cleanup, a failure
/// to close the cover or turn the panel off, and a cancellation.
pub async fn build_guide_darks(
    rig: Rig<'_>,
    guider: &dyn Guider,
    config: &Config,
    params: &BuildParams,
    progress: &dyn Progress,
) -> Result<BuildOutcome> {
    let plan = check(rig.active, guider, config, params).await?;
    info!(
        train_id = %plan.train_id,
        camera_id = %plan.camera_id,
        exposures = ?plan.exposures.iter().map(|&e| exposure_text(e)).collect::<Vec<_>>(),
        frames = plan.frames,
        binning = plan.settings.binning,
        "building the guide camera's darks"
    );

    let guard = if plan.has_cover {
        Some(CoverGuard::start(rig.active, &plan.train_id).await?)
    } else {
        debug!("the train has no cover calibrator; the operator has covered the guide scope");
        None
    };
    let outcome = async {
        if plan.has_cover {
            rig.active.close_cover(&plan.train_id).await?;
            rig.active.calibrator_off(&plan.train_id).await?;
        }
        gather(rig.active, guider, &plan, progress).await
    }
    .await;
    let cleanup = match guard {
        Some(guard) => guard.finish(rig.cleanup).await,
        None => Cleanup {
            cover: CoverOutcome::None,
            warnings: Vec::new(),
        },
    };

    let gathered = outcome?;
    let observed = gathered.observed.unwrap_or(master::Agreed {
        gain: plan.settings.gain,
        offset: plan.settings.offset,
        readout_mode: None,
    });
    Ok(BuildOutcome {
        train_id: plan.train_id,
        camera_id: plan.camera_id,
        settings: Settings {
            binning: plan.settings.binning,
            gain: observed.gain,
            offset: observed.offset,
            readout_mode: observed.readout_mode,
        },
        built: gathered.built,
        failed: gathered.failed,
        cover: cleanup.cover,
        warnings: cleanup.warnings,
    })
}

/// Take, combine and send each exposure's master, shortest first. A
/// failed capture ends the build; anything else that fails an exposure
/// leaves the next to be built. A cancellation, or the end of the
/// caller's lease, ends it at once.
async fn gather(
    rig: &dyn DarksRig,
    guider: &dyn Guider,
    plan: &Plan,
    progress: &dyn Progress,
) -> Result<Gathered> {
    let exposures = u32::try_from(plan.exposures.len()).unwrap_or(u32::MAX);
    let mut gathered = Gathered {
        built: Vec::new(),
        failed: Vec::new(),
        observed: None,
        ticks: 0.0,
        total: f64::from(exposures) * f64::from(plan.frames),
    };

    for (index, &exposure) in plan.exposures.iter().enumerate() {
        let text = exposure_text(exposure);
        match take(rig, plan, exposure, progress, &mut gathered).await {
            Taken::Darks(darks) => match send(guider, plan, exposure, &darks).await {
                Ok(built) => {
                    info!(
                        exposure = %text,
                        defects = built.defects,
                        noise_adu = built.noise_adu,
                        "the guider stored the master"
                    );
                    gathered.built.push(built);
                }
                Err(e) => {
                    warn!(exposure = %text, error = %e, "no master of this exposure");
                    gathered.failed.push(Failed {
                        exposure: text,
                        error: e.tool_message(),
                    });
                }
            },
            Taken::Unread(error) => {
                warn!(exposure = %text, %error, "a dark could not be read back");
                gathered.failed.push(Failed {
                    exposure: text,
                    error,
                });
            }
            Taken::CaptureFailed(error) => {
                warn!(exposure = %text, %error, "a dark failed; the build ends");
                gathered.failed.push(Failed {
                    exposure: text.clone(),
                    error,
                });
                for &later in plan.exposures.iter().skip(index.saturating_add(1)) {
                    gathered.failed.push(Failed {
                        exposure: exposure_text(later),
                        error: format!("not taken: the build ended when a dark of {text} failed"),
                    });
                }
                break;
            }
            Taken::Stopped(e) => return Err(e),
        }
    }
    Ok(gathered)
}

/// How an exposure's darks came out.
enum Taken {
    Darks(Vec<DarkFrame>),
    /// A dark was taken and could not be read back from `rp`.
    Unread(String),
    /// A capture failed.
    CaptureFailed(String),
    /// The build ends with this error: the caller cancelled, or its
    /// caller's lease ended.
    Stopped(GuideDarksError),
}

/// Take `plan.frames` darks of `exposure`, reading each back as it is
/// taken.
async fn take(
    rig: &dyn DarksRig,
    plan: &Plan,
    exposure: Duration,
    progress: &dyn Progress,
    gathered: &mut Gathered,
) -> Taken {
    let text = exposure_text(exposure);
    let mut darks: Vec<DarkFrame> =
        Vec::with_capacity(usize::try_from(plan.frames).unwrap_or_default());
    for n in 1..=plan.frames {
        let document_id = match rig
            .capture_dark(&plan.train_id, exposure, plan.settings)
            .await
        {
            Ok(id) => id,
            Err(e @ (GuideDarksError::Cancelled(_) | GuideDarksError::CallersLeaseEnded(_))) => {
                return Taken::Stopped(e)
            }
            Err(e) => return Taken::CaptureFailed(e.tool_message()),
        };
        gathered.ticks += 1.0;
        progress
            .tick(
                gathered.ticks,
                Some(gathered.total),
                format!("exposure {text}: dark {n} of {}", plan.frames),
            )
            .await;
        match rig.read_dark(&document_id).await {
            Ok(dark) => {
                gathered.observed.get_or_insert(master::Agreed {
                    gain: dark.recorded.gain,
                    offset: dark.recorded.offset,
                    readout_mode: dark.recorded.readout_mode,
                });
                darks.push(dark);
            }
            Err(e @ GuideDarksError::Cancelled(_)) => return Taken::Stopped(e),
            Err(e) => return Taken::Unread(e.tool_message()),
        }
    }
    Taken::Darks(darks)
}

/// Check the darks agree, make their master and send it to the guider.
async fn send(
    guider: &dyn Guider,
    plan: &Plan,
    exposure: Duration,
    darks: &[DarkFrame],
) -> Result<Built> {
    let agreed = master::agree(darks, &plan.expected()).map_err(refused)?;
    let master = master::combine(darks).map_err(refused)?;
    let documents: Vec<String> = darks.iter().map(|d| d.document_id.clone()).collect();
    let record = MasterRecord {
        exposure: exposure_text(exposure),
        made_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        frames: plan.frames,
        noise_adu: master.noise_adu,
        camera: TakenWith {
            unique_id: plan.unique_id.clone(),
            width: plan.width,
            height: plan.height,
            sensor_type: plan.sensor_type.clone(),
            binning: plan.settings.binning,
            gain: agreed.gain,
            offset: agreed.offset,
            readout_mode: agreed.readout_mode,
        },
        documents: documents.clone(),
    };
    let defects = guider.store(exposure, &record, &master.pixels).await?;
    Ok(Built {
        exposure: record.exposure,
        frames: plan.frames,
        noise_adu: master.noise_adu,
        defects,
        documents,
    })
}

// ---------------------------------------------------------------------------
// get_guide_darks
// ---------------------------------------------------------------------------

/// The `get_guide_darks` body: the guider's library as it answers it.
///
/// # Errors
///
/// The guider's error, or its unreachability.
pub async fn get_guide_darks(guider: &dyn Guider) -> Result<Value> {
    guider.library().await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
