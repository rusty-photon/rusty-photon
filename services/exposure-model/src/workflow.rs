//! The characterization (docs/services/exposure-model.md § Tools).
//!
//! The checks before anything moves, the search for the exposures, the
//! frames of each binning, and the guard that puts the rig back.
//!
//! Everything here talks to `rp` through [`CameraRig`], a trait the real
//! client implements and the unit tests fake. A run gets a [`Rig`] pair:
//! the `active` rig, whose calls the caller's cancellation reaches, and
//! the `cleanup` rig, whose calls it cannot. The rig is put back on the
//! latter.

use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use ndarray::Array2;
use rp_exposure_model::{Adu, ElectronsPerAdu, ExposureModel, UnitError};
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::config::Characterize;
use crate::error::{ExposureModelError, Result};
use crate::statistics::{frame_statistics, pair_variance, share_at_zero};
use crate::store::{CameraModeRecord, ExposureModelStore, LevelRecord};
use crate::transfer::{self, Level, ENDS_EARLY};

/// The share of the bias frames' pixels that may read 0 ADU. A camera cuts
/// off there what lies below, and with this much cut off a normal
/// distribution still keeps 99 % of its spread. Dead pixels read 0 in a
/// healthy bias too, and are far fewer.
const MAX_SHARE_AT_ZERO: f64 = 0.01;

/// The longest flat, over the exposure that saturates. The levels past
/// saturation show where the response leaves its line.
const PAST_SATURATION: f64 = 1.2;

/// A probe within this share of the camera's range above bias tells the
/// exposure that saturates.
const PROBE_USABLE: std::ops::RangeInclusive<f64> = 0.1..=0.8;

/// Where a probe is aimed within the range.
const PROBE_AIM: f64 = 0.4;

/// How much longer a probe goes whose light is lost in the noise.
const PROBE_LONGER: f64 = 10.0;

/// A probe's share of the range that says how much longer the next must
/// be; below it, the bias's own scatter decides the figure.
const PROBE_READABLE: f64 = 0.02;

/// The probes of one binning, at most.
const MAX_PROBES: u32 = 12;

// ---------------------------------------------------------------------------
// What the run needs from rp
// ---------------------------------------------------------------------------

/// What `rp`'s `get_train_info` reports of a train, as far as a run reads
/// it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TrainInfo {
    #[serde(default)]
    pub camera_id: Option<String>,
    #[serde(default)]
    pub calibrator_id: Option<String>,
}

/// What `rp`'s `get_camera_info` reports of a camera, as far as a run
/// reads it.
#[derive(Debug, Clone, Deserialize)]
pub struct CameraInfo {
    #[serde(default)]
    pub unique_id: Option<String>,
    #[serde(default)]
    pub driver_version: Option<String>,
    /// ASCOM's name of the sensor type, `Monochrome` or a colour one.
    #[serde(default)]
    pub sensor_type: Option<String>,
    pub max_adu: u32,
    #[serde(default)]
    pub max_bin_x: Option<u8>,
    #[serde(default)]
    pub max_bin_y: Option<u8>,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    #[serde(default)]
    pub readout_mode_name: Option<String>,
    #[serde(default)]
    pub readout_modes: Option<Vec<String>>,
    #[serde(with = "humantime_serde")]
    pub exposure_min: Duration,
    #[serde(with = "humantime_serde")]
    pub exposure_max: Duration,
}

impl CameraInfo {
    /// The largest binning with both factors alike; 1 for a camera whose
    /// binnings `rp` could not read.
    fn largest_symmetric_bin(&self) -> u8 {
        self.max_bin_x
            .unwrap_or(1)
            .min(self.max_bin_y.unwrap_or(1))
            .max(1)
    }
}

/// The settings a camera takes a frame at; `None` for one it does not
/// have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CameraSettings {
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// What a frame is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// Behind the closed cover, the panel off.
    Bias,
    /// By the panel's light.
    Flat,
    /// The cleanup's: a bias frame whose settings are the ones the camera
    /// was at, since `rp` sets a camera's settings only as it captures.
    PutBack,
}

/// One frame to take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub exposure: Duration,
    pub binning: Binning,
    pub settings: CameraSettings,
}

/// The `rp` tools and reads a run drives, behind a trait so the bodies
/// can be tested against a fake rig.
#[async_trait]
pub trait CameraRig: Send + Sync {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo>;
    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo>;
    /// The cover state name as `rp` reports it (`NotPresent` | `Closed` |
    /// `Moving` | `Open` | `Unknown` | `Error`).
    async fn get_cover_state(&self, train_id: &str) -> Result<String>;
    async fn close_cover(&self, train_id: &str) -> Result<()>;
    async fn open_cover(&self, train_id: &str) -> Result<()>;
    /// Light the panel, at its maximum when `brightness` is `None`;
    /// returns the level it is at.
    async fn calibrator_on(&self, train_id: &str, brightness: Option<u32>) -> Result<u32>;
    async fn calibrator_off(&self, train_id: &str) -> Result<()>;
    /// Take a frame; returns its exposure document's id.
    async fn capture(&self, train_id: &str, frame: &Frame) -> Result<String>;
    /// The central square of a frame's pixels.
    async fn read_centre(&self, document_id: &str) -> Result<Array2<i32>>;
    /// Hand `rp` the published document.
    async fn publish(&self, model: &ExposureModel) -> Result<()>;
    /// How often the run's own lease ended and was taken again. Another
    /// workflow can have had the train in between.
    fn lease_takes(&self) -> usize {
        0
    }
}

/// Where a run reports progress: the rmcp `notifications/progress` relay
/// in `tools.rs`, or nowhere.
#[async_trait]
pub trait Progress: Send + Sync {
    async fn tick(&self, progress: f64, message: String);
}

/// A [`Progress`] that drops every tick.
pub struct NoProgress;

#[async_trait]
impl Progress for NoProgress {
    async fn tick(&self, _progress: f64, _message: String) {}
}

/// The two views of one connection to `rp` a run works with: `active`,
/// whose calls the caller's cancellation reaches, and `cleanup`, whose
/// calls it cannot.
#[derive(Clone, Copy)]
pub struct Rig<'a> {
    pub active: &'a dyn CameraRig,
    pub cleanup: &'a dyn CameraRig,
}

// ---------------------------------------------------------------------------
// Parameters and outcomes
// ---------------------------------------------------------------------------

/// `characterize_mode` arguments.
#[derive(Debug, Clone, Default)]
pub struct CharacterizeParams {
    pub train_id: String,
    pub settings: CameraSettings,
    /// The binnings to measure; every symmetric one the camera offers when
    /// `None`.
    pub binnings: Option<Vec<Binning>>,
    pub brightness: Option<u32>,
}

/// One binning the run has no measurement of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failed {
    pub binning: Binning,
    pub error: String,
}

/// The `characterize_mode` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outcome {
    pub train_id: String,
    pub camera_id: String,
    pub measured: Vec<CameraModeRecord>,
    pub failed: Vec<Failed>,
    /// Whether `rp` took the publication.
    pub published: bool,
    /// Whether the cover was reopened.
    pub cover_restored: bool,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------

/// A run that has passed every check.
#[derive(Debug, Clone)]
struct Plan {
    train_id: String,
    camera_id: String,
    unique_id: String,
    driver_version: String,
    /// The settings to measure.
    settings: CameraSettings,
    /// The settings the camera is at, to be put back.
    found: CameraSettings,
    /// The binnings the call names, in ascending order.
    binnings: Option<Vec<Binning>>,
    brightness: Option<u32>,
    /// The largest symmetric binning, in the mode the camera is in now.
    max_bin: u8,
    exposure_min: Duration,
}

fn refused(message: impl Into<String>) -> ExposureModelError {
    ExposureModelError::Workflow(message.into())
}

/// A value that is present and not blank.
fn named(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

/// Check what `rp` can answer before anything moves
/// (docs/services/exposure-model.md § `characterize_mode`, step 1). It
/// answers no range for a gain, an offset or a brightness, so one outside
/// the device's range passes here, and the device refuses it. Reads only.
async fn check(rig: &dyn CameraRig, params: &CharacterizeParams) -> Result<Plan> {
    if params.brightness == Some(0) {
        return Err(refused("brightness must be at least 1"));
    }
    let binnings = params
        .binnings
        .as_deref()
        .map(ascending_binnings)
        .transpose()?;
    let train_id = params.train_id.clone();
    let train = rig.get_train_info(&train_id).await?;
    let camera_id = train
        .camera_id
        .ok_or_else(|| refused(format!("train '{train_id}' has no camera")))?;
    if train.calibrator_id.is_none() {
        return Err(refused(format!(
            "train '{train_id}' has no cover calibrator"
        )));
    }
    let info = rig.get_camera_info(&camera_id).await?;
    let identity = |field: &str, value: Option<String>| {
        named(value).ok_or_else(|| {
            refused(format!(
                "camera '{camera_id}' reports no {field}; its measurement could not be told from another camera's"
            ))
        })
    };
    let unique_id = identity("unique_id", info.unique_id.clone())?;
    let driver_version = identity("driver_version", info.driver_version.clone())?;
    check_sensor(&camera_id, info.sensor_type.as_deref())?;
    check_settings(&camera_id, &info, &params.settings)?;
    let max_bin = info.largest_symmetric_bin();
    if let Some(binning) = binnings.iter().flatten().find(|named| named.x > max_bin) {
        return Err(refused(format!(
            "camera '{camera_id}' offers no binning of {binning}; its largest symmetric one is {max_bin}x{max_bin}"
        )));
    }
    Ok(Plan {
        unique_id,
        driver_version,
        settings: params.settings.clone(),
        binnings,
        max_bin,
        found: CameraSettings {
            readout_mode: info.readout_mode_name,
            gain: info.gain,
            offset: info.offset,
        },
        brightness: params.brightness,
        exposure_min: info.exposure_min,
        train_id,
        camera_id,
    })
}

/// The binnings a call names, in ascending order. Refuses a list that
/// names none, one twice, or one that is not symmetric.
fn ascending_binnings(named: &[Binning]) -> Result<Vec<Binning>> {
    if named.is_empty() {
        return Err(refused(
            "binnings names none; leave it out to measure every symmetric binning the camera offers",
        ));
    }
    if let Some(binning) = named.iter().find(|named| named.x != named.y) {
        return Err(refused(format!(
            "binnings: {binning} is not symmetric; only symmetric binnings are characterized"
        )));
    }
    if let Some(binning) = named.iter().find(|named| named.x == 0) {
        return Err(refused(format!(
            "binnings: {binning} is no binning; the smallest is 1x1"
        )));
    }
    let mut ascending = named.to_vec();
    ascending.sort_unstable_by_key(|binning| binning.x);
    if let Some((binning, _)) = ascending
        .iter()
        .zip(ascending.iter().skip(1))
        .find(|(one, next)| one == next)
    {
        return Err(refused(format!("binnings: {binning} is named twice")));
    }
    Ok(ascending)
}

/// Refuse a camera that is not known to be monochrome: the pixels under a
/// colour mosaic's filters saturate at different exposures, and the mean
/// over them leaves its line before any of them is full.
fn check_sensor(camera_id: &str, sensor_type: Option<&str>) -> Result<()> {
    match sensor_type {
        Some("Monochrome") => Ok(()),
        Some(colour) => Err(refused(format!(
            "camera '{camera_id}' has a colour sensor ({colour}); only a monochrome one is characterized"
        ))),
        None => Err(refused(format!(
            "camera '{camera_id}' reports no sensor_type; only a monochrome one is characterized"
        ))),
    }
}

/// Refuse a setting the camera has and the call leaves out, one it does
/// not have, and a readout mode it does not list.
fn check_settings(camera_id: &str, info: &CameraInfo, settings: &CameraSettings) -> Result<()> {
    for (article, property, argument, has, given) in [
        (
            "a",
            "Gain",
            "gain",
            info.gain.is_some(),
            settings.gain.is_some(),
        ),
        (
            "an",
            "Offset",
            "offset",
            info.offset.is_some(),
            settings.offset.is_some(),
        ),
    ] {
        if has && !given {
            return Err(refused(format!(
                "camera '{camera_id}' has {article} {property}; name the {argument} to characterize"
            )));
        }
        if given && !has {
            return Err(refused(format!(
                "camera '{camera_id}' has no {property}; leave {argument} out"
            )));
        }
    }
    let modes = info.readout_modes.as_deref().unwrap_or_default();
    match &settings.readout_mode {
        None if modes.is_empty() => Ok(()),
        None => Err(refused(format!(
            "camera '{camera_id}' has readout modes ({}); name the readout mode to characterize",
            modes.join(", ")
        ))),
        Some(_) if modes.is_empty() => Err(refused(format!(
            "camera '{camera_id}' has no readout modes; leave readout_mode out"
        ))),
        Some(mode) if modes.contains(mode) => Ok(()),
        Some(mode) => Err(refused(format!(
            "readout mode '{mode}' is not one of camera '{camera_id}''s readout modes ({})",
            modes.join(", ")
        ))),
    }
}

// ---------------------------------------------------------------------------
// The guard
// ---------------------------------------------------------------------------

/// The rig for the length of a run: the cover's state is read before
/// anything moves, and [`Guard::finish`] puts the rig back on every exit
/// (docs/services/exposure-model.md § Cleanup and cancellation).
struct Guard {
    started_open: bool,
}

impl Guard {
    /// Read the cover's state. A failed read ends the run with nothing
    /// moved.
    async fn start(rig: &dyn CameraRig, train_id: &str) -> Result<Self> {
        let initial = rig.get_cover_state(train_id).await?;
        debug!(train_id, initial_cover = %initial, "recorded the initial cover state");
        Ok(Self {
            started_open: initial == "Open",
        })
    }

    /// The panel off, the camera back at the settings it was at, and the
    /// cover reopened only if it started open. Nothing here fails: each
    /// problem is a warning. Returns whether the cover was reopened.
    async fn finish(
        self,
        rig: &dyn CameraRig,
        plan: &Plan,
        exposed: bool,
        warnings: &mut Vec<String>,
    ) -> bool {
        let mut warned = |what: &str, e: &ExposureModelError| {
            warn!(error = %e, "{what}");
            warnings.push(format!("{what}: {e}"));
        };
        if let Err(e) = rig.calibrator_off(&plan.train_id).await {
            warned("the panel could not be turned off", &e);
        }
        if exposed && plan.found != plan.settings {
            let frame = Frame {
                kind: FrameKind::PutBack,
                exposure: plan.exposure_min,
                binning: Binning { x: 1, y: 1 },
                settings: plan.found.clone(),
            };
            if let Err(e) = rig.capture(&plan.train_id, &frame).await {
                warned(
                    "the camera could not be put back to the settings it was at",
                    &e,
                );
            }
        }
        if !self.started_open {
            debug!("the cover did not start open; leaving it closed");
            return false;
        }
        match rig.open_cover(&plan.train_id).await {
            Ok(()) => true,
            Err(e) => {
                warned("the cover stays closed", &e);
                false
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The measurement
// ---------------------------------------------------------------------------

/// Round to whole milliseconds, or to microseconds below one.
fn rounded(exposure: Duration) -> Duration {
    if exposure < Duration::from_millis(1) {
        return Duration::from_micros(u64::from(exposure.subsec_micros()));
    }
    let half_up = exposure.saturating_add(Duration::from_micros(500));
    Duration::new(
        half_up.as_secs(),
        half_up.subsec_millis().saturating_mul(1_000_000),
    )
}

/// `exposure` times `factor`, the longest there is when that is past it.
fn scaled(exposure: Duration, factor: f64) -> Duration {
    Duration::try_from_secs_f64(exposure.as_secs_f64() * factor).unwrap_or(Duration::MAX)
}

/// The exposures that saturate which a binning's levels fit under: the
/// shortest level is not below the shortest a flat may be, nor the
/// longest above the longest.
#[derive(Debug, Clone, Copy)]
struct SaturatingRange {
    min: Duration,
    max: Duration,
}

impl SaturatingRange {
    fn new(config: &Characterize, info: &CameraInfo) -> Self {
        let shortest = config.min_exposure().max(info.exposure_min);
        let longest = config.max_exposure().min(info.exposure_max);
        Self {
            min: scaled(shortest, f64::from(config.levels()) / PAST_SATURATION),
            max: scaled(longest, 1.0 / PAST_SATURATION),
        }
    }
}

/// What the bias frames of a binning say.
struct Dark {
    bias_adu: f64,
    /// The spread of one frame's pixels, in ADU.
    spread_adu: f64,
    /// The variance from one frame to the next, in ADU squared.
    variance_adu2: f64,
}

/// The exposures of a binning's levels, and the panel's.
struct Exposures {
    saturating: Duration,
    brightness: u32,
}

/// The run past its checks: what its frames are taken with, and how many
/// it has asked for.
struct Run<'a> {
    rig: &'a dyn CameraRig,
    plan: &'a Plan,
    config: &'a Characterize,
    progress: &'a dyn Progress,
    /// The largest symmetric binning, read again in the measured mode.
    max_bin: u8,
    frames: f64,
    /// [`CameraRig::lease_takes`] as the binning's cover closed.
    lease_takes: usize,
}

impl Run<'_> {
    /// Take one frame and read its centre.
    async fn take(
        &mut self,
        kind: FrameKind,
        exposure: Duration,
        binning: Binning,
        purpose: &str,
    ) -> Result<Array2<i32>> {
        self.frames += 1.0;
        self.progress
            .tick(
                self.frames,
                format!(
                    "{binning}: {purpose}, {}",
                    humantime::format_duration(exposure)
                ),
            )
            .await;
        let frame = Frame {
            kind,
            exposure,
            binning,
            settings: self.plan.settings.clone(),
        };
        let document_id = self.rig.capture(&self.plan.train_id, &frame).await?;
        if self.rig.lease_takes() != self.lease_takes {
            return Err(refused(
                "the train lease ended during the binning and was taken again: the cover, the panel or the filter may have been moved in between",
            ));
        }
        self.rig.read_centre(&document_id).await
    }

    /// The bias frames, the panel off.
    async fn dark(&mut self, binning: Binning) -> Result<Dark> {
        self.rig.calibrator_off(&self.plan.train_id).await?;
        let (mut frames, mut bias, mut spread, mut variance) = (0.0, 0.0, 0.0, 0.0);
        let mut at_zero = 0.0;
        for _ in 0..self.config.bias_pairs() {
            let first = self
                .take(FrameKind::Bias, self.plan.exposure_min, binning, "bias")
                .await?;
            let second = self
                .take(FrameKind::Bias, self.plan.exposure_min, binning, "bias")
                .await?;
            for frame in [&first, &second] {
                let found = frame_statistics(frame)?;
                frames += 1.0;
                bias += found.mean;
                spread += found.variance.sqrt();
                at_zero += share_at_zero(frame);
            }
            variance += pair_variance(&first, &second)?;
        }
        let at_zero = at_zero / frames;
        if spread <= 0.0 || variance <= 0.0 || at_zero > MAX_SHARE_AT_ZERO {
            return Err(refused(format!(
                "the bias frames, at {:.0} ADU with {:.1} % of their pixels at 0, do not show the camera's whole noise, so there is no read noise to measure: the offset may be too low, or the driver repeats a frame",
                bias / frames,
                at_zero * 100.0
            )));
        }
        Ok(Dark {
            bias_adu: bias / frames,
            spread_adu: spread / frames,
            variance_adu2: variance / f64::from(self.config.bias_pairs()),
        })
    }

    /// Light the panel and find the exposure that saturates
    /// (docs/services/exposure-model.md § Finding the exposures).
    async fn find_exposures(
        &mut self,
        binning: Binning,
        bias_adu: f64,
        info: &CameraInfo,
    ) -> Result<Exposures> {
        let range_adu = f64::from(info.max_adu) - bias_adu;
        if range_adu <= 0.0 {
            return Err(refused(format!(
                "the bias level, {bias_adu:.0} ADU, is not below the camera's MaxADU {}",
                info.max_adu
            )));
        }
        let allowed = SaturatingRange::new(self.config, info);
        if allowed.min > allowed.max {
            return Err(refused(format!(
                "the camera takes no exposure long enough for {} levels of at least {}",
                self.config.levels(),
                humantime::format_duration(self.config.min_exposure().max(info.exposure_min)),
            )));
        }
        let mut brightness = self
            .rig
            .calibrator_on(&self.plan.train_id, self.plan.brightness)
            .await?;
        let mut exposure = rounded(scaled(allowed.min, PROBE_AIM));
        for _ in 0..MAX_PROBES {
            let probe = self
                .take(FrameKind::Flat, exposure, binning, "looking for saturation")
                .await?;
            let share = (frame_statistics(&probe)?.mean - bias_adu) / range_adu;
            debug!(%binning, ?exposure, brightness, share, "probed");
            if share > *PROBE_USABLE.end() {
                let shorter = scaled(exposure, 0.25);
                if shorter >= self.config.min_exposure().max(info.exposure_min) {
                    exposure = rounded(shorter);
                } else {
                    brightness = self.dim(brightness, brightness / 4).await?;
                }
                continue;
            }
            if share < *PROBE_USABLE.start() {
                let longest = rounded(scaled(allowed.max, PROBE_AIM));
                if exposure >= longest {
                    return Err(too_faint(self.config.max_exposure().min(info.exposure_max)));
                }
                let factor = if share < PROBE_READABLE {
                    PROBE_LONGER
                } else {
                    PROBE_AIM / share
                };
                exposure = rounded(scaled(exposure, factor)).min(longest);
                continue;
            }
            let saturating = scaled(exposure, 1.0 / share);
            if saturating > allowed.max {
                return Err(too_faint(self.config.max_exposure().min(info.exposure_max)));
            }
            if saturating >= allowed.min {
                return Ok(Exposures {
                    saturating,
                    brightness,
                });
            }
            brightness = self
                .dim(
                    brightness,
                    in_proportion(brightness, saturating, allowed.min),
                )
                .await?;
            exposure = rounded(scaled(allowed.min, PROBE_AIM));
        }
        Err(refused(format!(
            "no exposure that saturates was found in {MAX_PROBES} probes: the panel's light is not steady, or {ENDS_EARLY}"
        )))
    }

    /// Dim the panel from `from` to `to`, at least 1; returns the level it
    /// is at.
    async fn dim(&self, from: u32, to: u32) -> Result<u32> {
        if from <= 1 {
            return Err(refused(format!(
                "the panel is too bright at its lowest level for exposures of {} and longer: set a narrower filter",
                humantime::format_duration(self.config.min_exposure())
            )));
        }
        self.rig
            .calibrator_on(&self.plan.train_id, Some(to.max(1)))
            .await
    }

    /// Shut out the light for a binning, whoever had the train before it.
    async fn shut_out_light(&mut self) -> Result<()> {
        self.rig.close_cover(&self.plan.train_id).await?;
        self.lease_takes = self.rig.lease_takes();
        Ok(())
    }

    /// Why `binning` has no bias frames, `e` being what failed them. A
    /// binning the call names can be one the mode does not offer, and the
    /// first one is asked for before the mode's own limits are known. They
    /// are read here, for this binning's message and for the ones after it.
    async fn bias_failure(
        &mut self,
        binning: Binning,
        e: ExposureModelError,
    ) -> ExposureModelError {
        if e.ends_run() || self.plan.binnings.is_none() {
            return e;
        }
        match self.rig.get_camera_info(&self.plan.camera_id).await {
            Ok(info) => {
                self.max_bin = info.largest_symmetric_bin();
                if binning.x > self.max_bin {
                    refused(format!("{}: {e}", self.not_offered(binning)))
                } else {
                    e
                }
            }
            Err(read) if read.ends_run() => read,
            Err(read) => {
                debug!(%binning, error = %read, "the mode's binnings could not be read");
                e
            }
        }
    }

    /// The message of a named binning that the measured mode does not
    /// offer.
    fn not_offered(&self, binning: Binning) -> String {
        format!(
            "camera '{}' offers no binning of {binning} in the measured mode; its largest symmetric one there is {max}x{max}",
            self.plan.camera_id,
            max = self.max_bin
        )
    }

    /// Measure the camera at `binning`.
    async fn measure(&mut self, binning: Binning) -> Result<CameraModeRecord> {
        let dark = match self.dark(binning).await {
            Ok(dark) => dark,
            Err(e) => return Err(self.bias_failure(binning, e).await),
        };
        // The bias frames have put the camera in the mode, which can have
        // a MaxADU and binnings of its own.
        let info = self.rig.get_camera_info(&self.plan.camera_id).await?;
        self.max_bin = info.largest_symmetric_bin();
        let found = self.find_exposures(binning, dark.bias_adu, &info).await?;

        let count = self.config.levels();
        let shortest = self.config.min_exposure().max(info.exposure_min);
        let mut levels = Vec::new();
        for index in 1..=count {
            let step = PAST_SATURATION * f64::from(index) / f64::from(count);
            let exposure = rounded(scaled(found.saturating, step)).max(shortest);
            let purpose = format!("level {index} of {count}");
            let first = self
                .take(FrameKind::Flat, exposure, binning, &purpose)
                .await?;
            let second = self
                .take(FrameKind::Flat, exposure, binning, &purpose)
                .await?;
            let mean = f64::midpoint(
                frame_statistics(&first)?.mean,
                frame_statistics(&second)?.mean,
            );
            levels.push(Level {
                exposure,
                signal_adu: mean - dark.bias_adu,
                variance_adu2: pair_variance(&first, &second)?,
            });
        }
        let response = transfer::fit(
            &levels,
            dark.variance_adu2,
            self.config.linearity_tolerance(),
        )?;
        if let Some(reference) = response.last_in_line() {
            let repeated = self
                .take(
                    FrameKind::Flat,
                    reference.exposure,
                    binning,
                    "checking that the panel's light is steady",
                )
                .await?;
            transfer::check_steady(
                &reference,
                frame_statistics(&repeated)?.mean - dark.bias_adu,
                self.config.linearity_tolerance(),
            )?;
        }
        self.record(binning, &dark, &response, info.max_adu, found.brightness)
            .map_err(|e| refused(format!("the frames give an impossible figure: {e}")))
    }

    fn record(
        &self,
        binning: Binning,
        dark: &Dark,
        response: &transfer::Response,
        max_adu: u32,
        brightness: u32,
    ) -> std::result::Result<CameraModeRecord, UnitError> {
        let gain = ElectronsPerAdu::try_from(response.conversion_gain)?;
        Ok(CameraModeRecord {
            camera_id: self.plan.camera_id.clone(),
            unique_id: self.plan.unique_id.clone(),
            driver_version: self.plan.driver_version.clone(),
            readout_mode: self.plan.settings.readout_mode.clone(),
            gain: self.plan.settings.gain,
            offset: self.plan.settings.offset,
            binning,
            bias_adu: Adu::try_from(dark.bias_adu)?,
            conversion_gain_e_per_adu: gain,
            read_noise_e: gain.electrons(Adu::try_from(dark.spread_adu)?)?,
            temporal_noise_e: gain.electrons(Adu::try_from(dark.variance_adu2.sqrt())?)?,
            usable_well_e: gain.electrons(Adu::try_from(response.saturation_signal_adu)?)?,
            saturation_adu: Adu::try_from(response.saturation_signal_adu + dark.bias_adu)?,
            max_adu,
            brightness,
            levels: response
                .levels
                .iter()
                .map(|placed| LevelRecord {
                    exposure: placed.level.exposure,
                    signal_adu: placed.level.signal_adu,
                    variance_adu2: placed.level.variance_adu2,
                    departure: placed.departure,
                    in_line: placed.in_line,
                })
                .collect(),
            measured_at: Timestamp::now(),
        })
    }
}

fn too_faint(longest: Duration) -> ExposureModelError {
    refused(format!(
        "the panel's light does not saturate the camera within {}: set a broader filter or a brighter panel; or {ENDS_EARLY}",
        humantime::format_duration(longest)
    ))
}

/// The panel level that saturates in `target` when `brightness` does in
/// `found`, light being in proportion to the level; always a lower one.
fn in_proportion(brightness: u32, found: Duration, target: Duration) -> u32 {
    let level = u128::from(brightness)
        .saturating_mul(found.as_nanos())
        .checked_div(target.as_nanos())
        .and_then(|level| u32::try_from(level).ok())
        .unwrap_or(1);
    level.min(brightness.saturating_sub(1))
}

// ---------------------------------------------------------------------------
// characterize_mode
// ---------------------------------------------------------------------------

/// The `characterize_mode` body (docs/services/exposure-model.md §
/// `characterize_mode`).
///
/// # Errors
///
/// Every refusal of the checks, before anything moves; a failed read of
/// the cover's state, with nothing moved; and, after cleanup, a failure to
/// close the cover or to store a record, the end of the lease the run
/// works under, and a cancellation.
pub async fn characterize_mode(
    rig: Rig<'_>,
    store: &ExposureModelStore,
    config: &Characterize,
    params: &CharacterizeParams,
    progress: &dyn Progress,
) -> Result<Outcome> {
    let plan = check(rig.active, params).await?;
    info!(
        train_id = %plan.train_id,
        camera_id = %plan.camera_id,
        readout_mode = ?plan.settings.readout_mode,
        gain = ?plan.settings.gain,
        offset = ?plan.settings.offset,
        "characterizing the camera mode"
    );

    let guard = Guard::start(rig.active, &plan.train_id).await?;
    let mut run = Run {
        rig: rig.active,
        plan: &plan,
        config,
        progress,
        max_bin: plan.max_bin,
        frames: 0.0,
        lease_takes: 0,
    };
    let mut measured = Vec::new();
    let mut failed = Vec::new();
    let ended = gather(&mut run, store, &mut measured, &mut failed).await;

    let mut warnings = Vec::new();
    let exposed = run.frames > 0.0;
    let cover_restored = guard
        .finish(rig.cleanup, &plan, exposed, &mut warnings)
        .await;
    let published = !measured.is_empty()
        && match publish(rig.cleanup, store).await {
            Ok(()) => true,
            Err(e) => {
                warn!(error = %e, "the camera table was not published");
                warnings.push(format!("the camera table was not published: {e}"));
                false
            }
        };
    ended?;
    Ok(Outcome {
        train_id: plan.train_id,
        camera_id: plan.camera_id,
        measured,
        failed,
        published,
        cover_restored,
        warnings,
    })
}

/// Shut out the light, measure and store, for each binning: the ones the
/// call names, or every symmetric one the measured mode offers. A binning
/// fails alone, unless what failed it ends the run, as a cover that does
/// not close does.
async fn gather(
    run: &mut Run<'_>,
    store: &ExposureModelStore,
    measured: &mut Vec<CameraModeRecord>,
    failed: &mut Vec<Failed>,
) -> Result<()> {
    let named = run.plan.binnings.as_deref();
    let every = (1..=u8::MAX).map(|side| Binning { x: side, y: side });
    let binnings: Vec<Binning> = named.map_or_else(|| every.collect(), <[Binning]>::to_vec);
    for binning in binnings {
        if binning.x > run.max_bin {
            if named.is_none() {
                break;
            }
            let error = run.not_offered(binning);
            debug!(%binning, error, "skipped the binning");
            failed.push(Failed { binning, error });
            continue;
        }
        run.shut_out_light().await?;
        match run.measure(binning).await {
            Ok(record) => {
                info!(
                    %binning,
                    bias_adu = record.bias_adu.get(),
                    conversion_gain_e_per_adu = record.conversion_gain_e_per_adu.get(),
                    read_noise_e = record.read_noise_e.get(),
                    usable_well_e = record.usable_well_e.get(),
                    "measured the camera mode"
                );
                store.put(record.clone()).await?;
                measured.push(record);
            }
            Err(e) if e.ends_run() => return Err(e),
            Err(e) => {
                warn!(%binning, error = %e, "the binning was not measured");
                failed.push(Failed {
                    binning,
                    error: e.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// Send `rp` the current camera table.
async fn publish(rig: &dyn CameraRig, store: &ExposureModelStore) -> Result<()> {
    let model = store.publication(Timestamp::now()).await?;
    debug!(camera_modes = model.camera_modes.len(), "publishing");
    rig.publish(&model).await
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
