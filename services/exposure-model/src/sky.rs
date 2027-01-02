//! The sky model as the tools run it (docs/services/exposure-model.md
//! § The sky model): which of `rp`'s frames count and what each measured,
//! the fit's record, and the prediction made from it.
//!
//! Everything here is arithmetic on what `rp` recorded. Nothing moves.

use async_trait::async_trait;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use rp_ephemeris::{Ephemeris, ErfarsEphemeris, IcrsCoord, Site};
use rp_exposure_model::{
    trailed, Adu, Airmass, AirmassTerm, DarkLevelBasis, ElectronsPerSecond, ExposureModel,
    Extinction, FilterSky, HalfFluxRadius, ModeKey, MoonlightScale, NanoLamberts, PixelScale,
    SkyError, SkyGeometry, TargetDarkLevel, TypicalDarkLevel,
};
use rp_frame_grading::Grade;
use rp_targets::TargetSlug;
use rp_vocabulary::Binning;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::cloud::{self, CLOUD_PERCENT};
use crate::config::{CloudLimits, Grading, Predict, Sky};
use crate::error::{ExposureModelError, Result};
use crate::sky_fit::{self, median, Fit, Observation};
use crate::store::{CameraModeRecord, ExposureModelStore};

/// The clear moon-down frames a dark level needs.
const DARK_FRAMES: usize = 3;
/// How far below the horizon the Moon stands in a moon-down frame.
const MOON_DOWN: f64 = -5.0;
/// The Sun's highest altitude a frame counts at, and the highest a sky is
/// predicted at unless the config says otherwise.
pub(crate) const SUN_DOWN: f64 = -17.0;
/// The background a frame needs above the bias, in ADU.
const LEAST_BACKGROUND: f64 = 3.0;
/// How far from `rp`'s site, in degrees of latitude or longitude, a frame
/// may have been taken.
const SAME_SITE: f64 = 0.1;

// ---------------------------------------------------------------------------
// rp
// ---------------------------------------------------------------------------

/// The optical train a fit is of, as `get_train_info` reports it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SkyTrain {
    #[serde(default)]
    pub camera_id: Option<String>,
    pub devices: Vec<TrainDevice>,
    /// The names of the wheel's filters; `None` without exactly one wheel.
    #[serde(default)]
    pub filters: Option<Vec<String>>,
}

impl SkyTrain {
    /// Whether the train has a filter wheel, one or several.
    pub(crate) fn has_wheel(&self) -> bool {
        self.devices
            .iter()
            .any(|device| device.kind == FILTER_WHEEL)
    }

    /// The angle the train's frames of a target stand at, in degrees east of
    /// north: the target's `own` where a rotator, one or several, can turn the
    /// camera to it, else the one the camera is mounted at.
    ///
    /// The rule is `rp`'s, `mosaic_angle` in its `mosaics.rs`, by which it
    /// lays a mosaic's panels out ([rp.md § Mosaics, Panel
    /// geometry](../../../docs/services/rp.md#mosaics)).
    pub(crate) fn frame_angle(&self, own: Option<f64>, optics: &TrainOptics) -> f64 {
        let has_rotator = self.devices.iter().any(|device| device.kind == ROTATOR);
        own.filter(|_| has_rotator)
            .or(optics.default_position_angle_degrees)
            .unwrap_or_default()
    }
}

/// One device in a train's light path.
#[derive(Debug, Clone, Deserialize)]
pub struct TrainDevice {
    /// What it is, in `rp`'s words.
    pub kind: String,
}

/// The kind `rp` calls a filter wheel.
const FILTER_WHEEL: &str = "filter wheel";
/// The kind it calls a rotator.
const ROTATOR: &str = "rotator";

/// A place on the Earth, as `get_site` and a frame's record name it.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Place {
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
}

/// A place in the sky.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Pointing {
    pub ra_hours: f64,
    pub dec_degrees: f64,
}

/// The target a frame names.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FrameTarget {
    pub slug: String,
    #[serde(default)]
    pub ra_hours: Option<f64>,
    #[serde(default)]
    pub dec_degrees: Option<f64>,
}

/// How bright the brightest region of a frame's target is, in levels as the
/// frame holds them ([rp.md § The target's
/// highlight](../../../docs/services/rp.md#the-targets-highlight)).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FrameHighlight {
    #[serde(default)]
    pub peak_adu: Option<f64>,
    #[serde(default)]
    pub clip_level_adu: Option<f64>,
    /// How many pixels the peak is the largest over.
    #[serde(default)]
    pub footprint_pixels: Option<u32>,
    /// `None` when no star could be left out of the peak.
    #[serde(default)]
    pub star_radius_px: Option<f64>,
    /// The pixels past the usable well; `None` where `rp` had no level.
    #[serde(default)]
    pub pixels_at_usable_well: Option<u32>,
    /// The clipped regions left out because they have the shape of a star.
    #[serde(default)]
    pub star_like_regions: Vec<IgnoredAny>,
}

/// The part of a frame's `image_analysis` section the provider reads.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Analysis {
    #[serde(default)]
    pub background_mean: Option<f64>,
    /// The stars' half-flux radius, in the frame's own pixels.
    #[serde(default)]
    pub hfr: Option<f64>,
    #[serde(default)]
    pub star_count: Option<u32>,
    #[serde(default)]
    pub saturated_star_count: Option<u32>,
    #[serde(default)]
    pub target_highlight: Option<FrameHighlight>,
}

/// The selection of guide stars a flux was measured on.
#[derive(Debug, Clone, Deserialize)]
pub struct GuideStars {
    /// The run of the guider service the selection was made in.
    pub epoch: String,
    /// The guider's count of selections.
    pub selections: u64,
}

/// The part of a frame's `guiding` block the provider reads.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FrameGuiding {
    #[serde(default)]
    pub guided_throughout: Option<bool>,
    /// The guide stars' mean flux over the exposure, over their references.
    #[serde(default)]
    pub relative_flux: Option<f64>,
    #[serde(default)]
    pub selection: Option<GuideStars>,
}

/// A frame's plate solution.
#[derive(Debug, Clone, Deserialize)]
pub struct FrameSolution {
    pub ra_degrees: f64,
    pub dec_degrees: f64,
    /// The field's distance from the target.
    #[serde(default)]
    pub offset_arcsec: Option<f64>,
}

/// Whether a frame's FITS header carries its grade, as `rp` says it
/// ([rp.md § Recording a
/// grade](../../../docs/services/rp.md#recording-a-grade)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderStatus {
    Written,
    /// The file could not be written; grading the frame again writes it.
    Behind,
    /// The header has no cards for a grade.
    Unreserved,
    /// No file is the frame's.
    Unconfirmed,
}

/// The part of a frame's `grading` section the provider reads back.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FrameGrade {
    #[serde(default)]
    pub transparency: Option<f64>,
    #[serde(default)]
    pub star_count_ratio: Option<f64>,
    /// The bias the frame was graded against; `None` where the camera table
    /// had none.
    #[serde(default)]
    pub bias_adu: Option<f64>,
    /// Whether the frame's FITS header carries the grade; `None` where the
    /// section does not say.
    #[serde(default)]
    pub fits_header: Option<HeaderStatus>,
}

/// One light frame of `list_frames` ([rp.md § Frame
/// Records](../../../docs/services/rp.md#frame-records)).
#[derive(Debug, Clone, Deserialize)]
pub struct FrameRecord {
    #[serde(default)]
    pub document_id: Option<String>,
    /// The night `rp` lists the frame under.
    #[serde(default)]
    pub night: Option<Date>,
    pub exposure_started_at: Timestamp,
    #[serde(default)]
    pub exposure_secs: Option<f64>,
    #[serde(default)]
    pub target: Option<FrameTarget>,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub binning: Option<Binning>,
    #[serde(default)]
    pub readout_mode: Option<u32>,
    #[serde(default)]
    pub readout_mode_name: Option<String>,
    #[serde(default)]
    pub gain: Option<i32>,
    #[serde(default)]
    pub offset: Option<i32>,
    #[serde(default)]
    pub pointing: Option<Pointing>,
    #[serde(default)]
    pub site: Option<Place>,
    #[serde(default)]
    pub sky_temperature_c: Option<f64>,
    #[serde(default)]
    pub airmass: Option<f64>,
    /// Whether a plate solver found its solution; `None` when none has
    /// looked.
    #[serde(default)]
    pub solved: Option<bool>,
    #[serde(default)]
    pub solution: Option<FrameSolution>,
    #[serde(default)]
    pub guiding: Option<FrameGuiding>,
    /// Its grade, once it has one.
    #[serde(default)]
    pub grading: Option<FrameGrade>,
    /// Whether its stars are trailed, as the train's other frames show.
    #[serde(skip)]
    pub trailed: bool,
    /// Whether its background stands above that of the frames around it.
    #[serde(skip)]
    pub under_cloud: bool,
    #[serde(default)]
    pub image_analysis: Option<Analysis>,
}

impl FrameRecord {
    /// The camera mode the frame records; `None` for one without a binning,
    /// or with a readout mode it does not name.
    pub(crate) fn mode_key(&self) -> Option<ModeKey> {
        if self.readout_mode.is_some() && self.readout_mode_name.is_none() {
            return None;
        }
        Some(ModeKey {
            readout_mode: self.readout_mode_name.clone(),
            gain: self.gain,
            offset: self.offset,
            binning: self.binning?,
        })
    }

    /// What in the frame's grade says that it was taken through cloud;
    /// `None` for one without a grade too.
    pub(crate) fn cloud_by_grade(&self, limits: CloudLimits) -> Option<String> {
        let grade = self.grading.as_ref()?;
        let is_below = |figure: Option<f64>, least: f64| figure.is_some_and(|it| it < least);
        let (clear, stars) = (limits.min_transparency(), limits.min_star_count_ratio());
        if is_below(grade.transparency, clear) {
            return Some(format!("its transparency was below {clear}"));
        }
        is_below(grade.star_count_ratio, stars)
            .then(|| format!("its star count was below {stars} of the clear count of its kind"))
    }
}

/// One answer of `list_frames`: whole nights, and the night to go on from.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FramePage {
    pub frames: Vec<FrameRecord>,
    #[serde(default)]
    pub next_night: Option<Date>,
}

/// What a train's frames look like, as `get_target_context` reports it.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TrainOptics {
    #[serde(default)]
    pub default_position_angle_degrees: Option<f64>,
    /// `None` while `rp` does not know the focal length or the sensor.
    #[serde(default)]
    pub field_of_view_degrees: Option<Field>,
    /// Of an unbinned pixel; `None` likewise.
    #[serde(default)]
    pub pixel_scale_arcsec: Option<PixelScale>,
    /// The sub lengths the camera has darks for, as humantime strings.
    #[serde(default)]
    pub dark_exposures: Vec<String>,
}

/// What a frame sees, along the sensor's axes.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Field {
    pub width: f64,
    pub height: f64,
}

/// A target of `rp`'s store, and its mosaic's panels.
#[derive(Debug, Clone, Deserialize)]
pub struct TargetRow {
    /// Where the frames point, which need not be at the object.
    pub coord: IcrsCoord,
    /// The catalogue's name of the object; `None` for a target added by its
    /// coordinates.
    #[serde(default)]
    pub catalog_ref: Option<String>,
    /// The catalogue's type of the object; `None` for a target added by
    /// its coordinates.
    #[serde(default)]
    pub object_type: Option<String>,
    #[serde(default)]
    pub magnitude: Option<f64>,
    #[serde(default)]
    pub size_arcmin: Option<f64>,
    #[serde(default)]
    pub position_angle_degrees: Option<f64>,
    /// `Some` for a mosaic.
    #[serde(default)]
    pub mosaic: Option<serde_json::Value>,
    /// The mosaic's, empty while `rp` does not know the train's field.
    #[serde(default)]
    pub panels: Vec<PanelRow>,
}

/// A mosaic's panel, as `get_target` lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct PanelRow {
    pub slug: String,
    pub coord: IcrsCoord,
}

/// Whether `rp` counts a frame toward its goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Good,
    Rejected,
}

/// What `rp` makes of a grade at its target's thresholds.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Judged {
    pub verdict: Verdict,
    /// Every metric that fails its threshold, by `rp`'s name of it.
    pub failing: Vec<String>,
    /// Whether the frame's FITS header took the grade.
    pub fits_header: HeaderStatus,
}

/// What the tools that move nothing ask of `rp`. None of it acts on a
/// device.
#[async_trait]
pub trait SkySource: Send + Sync {
    async fn train(&self, train_id: &str) -> Result<SkyTrain>;
    async fn site(&self) -> Result<Place>;
    async fn frames(
        &self,
        train_id: &str,
        first_night: Option<Date>,
        last_night: Option<Date>,
    ) -> Result<FramePage>;
    /// The coordinate of a target, or of a mosaic's panel, by its slug.
    async fn target(&self, slug: &str) -> Result<IcrsCoord>;
    /// A target's row, by its own slug.
    async fn target_row(&self, slug: &str) -> Result<TargetRow>;
    /// What the train's frames look like.
    async fn optics(&self, train_id: &str) -> Result<TrainOptics>;
    /// Store `grade` in the frame's document, and say what it comes to.
    async fn record_grading(&self, document_id: &str, grade: &Grade) -> Result<Judged>;
    /// Hand `rp` the published document.
    async fn publish(&self, model: &ExposureModel) -> Result<()>;
}

// ---------------------------------------------------------------------------
// The record of a fit
// ---------------------------------------------------------------------------

/// Frames a fit left out for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub reason: String,
    pub frames: u32,
}

/// What became of the frames a fit read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameCounts {
    pub read: u32,
    pub used: u32,
    /// Of the used ones, those with the Moon above the horizon.
    pub moonlit: u32,
    /// Of the used ones, those nothing but their background screened for
    /// cloud.
    pub no_sky_temperature: u32,
    pub left_out: Vec<LeftOut>,
}

/// How far the frames lie from the model, in the natural logarithm of the
/// rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Residuals {
    pub rms_ln: f64,
    #[serde(default)]
    pub moonlit_rms_ln: Option<f64>,
    pub median_abs_ln: f64,
    pub outliers: u32,
}

/// What a fit found of one filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilterFit {
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default)]
    pub scale_e_per_s_per_nl: Option<MoonlightScale>,
    pub frames: u32,
    pub moonlit_frames: u32,
    /// The medians over the filter's frames: the sky it is typically imaged
    /// under.
    pub typical_airmass: Airmass,
    pub typical_moonlight_nl: NanoLamberts,
    /// In unbinned pixels; `None` when `rp` measured no star's.
    #[serde(default)]
    pub typical_hfr_px: Option<HalfFluxRadius>,
}

/// A filter's and mode's dark level over the targets a fit found.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypicalFit {
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    pub rate_e_per_s: ElectronsPerSecond,
    pub targets: u32,
}

/// What a fit found of one target in a filter and mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetFit {
    pub target: String,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    pub rate_e_per_s: ElectronsPerSecond,
    pub frames: u32,
}

/// One fit of a camera's sky.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkyFitRecord {
    pub train_id: String,
    /// The camera's id in `rp`'s configuration when the fit was made.
    pub camera_id: String,
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    pub fitted_at: Timestamp,
    #[serde(default)]
    pub first_night: Option<Date>,
    #[serde(default)]
    pub last_night: Option<Date>,
    pub frames: FrameCounts,
    pub airmass_term: AirmassTerm,
    /// Whether the frames fixed the airmass term.
    pub airmass_term_fitted: bool,
    pub extinction_mag_per_airmass: Extinction,
    /// Whether the frames fixed the extinction.
    pub extinction_fitted: bool,
    pub residuals: Residuals,
    pub filters: Vec<FilterFit>,
    pub typical_dark_levels: Vec<TypicalFit>,
    /// Kept in a table of their own, keyed by target.
    #[serde(default)]
    pub target_dark_levels: Vec<TargetFit>,
}

impl SkyFitRecord {
    /// Whether the fit was asked to read `night`.
    #[must_use]
    pub fn covers(&self, night: Date) -> bool {
        self.first_night.is_none_or(|first| night >= first)
            && self.last_night.is_none_or(|last| night <= last)
    }

    /// Add the fit to the document `rp` is sent.
    pub fn publish_in(&self, model: &mut ExposureModel) {
        let unique_id = || self.unique_id.clone();
        model
            .sky_filters
            .extend(self.filters.iter().map(|fit| FilterSky {
                unique_id: unique_id(),
                filter: fit.filter.clone(),
                scale_e_per_s_per_nl: fit.scale_e_per_s_per_nl,
                extinction_mag_per_airmass: self.extinction_mag_per_airmass,
                airmass_term: self.airmass_term,
                frames: fit.frames,
                moonlit_frames: fit.moonlit_frames,
                fitted_at: self.fitted_at,
            }));
        model
            .typical_dark_levels
            .extend(self.typical_dark_levels.iter().map(|fit| TypicalDarkLevel {
                unique_id: unique_id(),
                filter: fit.filter.clone(),
                mode: fit.mode.clone(),
                rate_e_per_s: fit.rate_e_per_s,
                targets: fit.targets,
            }));
        model
            .target_dark_levels
            .extend(self.target_dark_levels.iter().map(|fit| TargetDarkLevel {
                unique_id: unique_id(),
                target: fit.target.clone(),
                filter: fit.filter.clone(),
                mode: fit.mode.clone(),
                rate_e_per_s: fit.rate_e_per_s,
                frames: fit.frames,
            }));
    }
}

// ---------------------------------------------------------------------------
// Which frames count
// ---------------------------------------------------------------------------

/// Why frames were left out, and how many for each reason, in the order
/// the reasons first came up.
#[derive(Debug, Default)]
pub(crate) struct Tally(pub(crate) Vec<LeftOut>);

impl Tally {
    pub(crate) fn add(&mut self, reason: String) {
        match self.0.iter_mut().find(|entry| entry.reason == reason) {
            Some(entry) => entry.frames = entry.frames.saturating_add(1),
            None => self.0.push(LeftOut { reason, frames: 1 }),
        }
    }

    pub(crate) fn total(&self) -> u32 {
        self.0
            .iter()
            .fold(0, |total, entry| total.saturating_add(entry.frames))
    }
}

/// `463 because rp measured no background, 12 because …`.
impl std::fmt::Display for Tally {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, entry) in self.0.iter().enumerate() {
            let separator = if index == 0 { "" } else { ", " };
            write!(f, "{separator}{} because {}", entry.frames, entry.reason)?;
        }
        Ok(())
    }
}

/// What a dark level and a highlight are of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LevelKey {
    pub(crate) target: String,
    pub(crate) filter: Option<String>,
    pub(crate) mode: ModeKey,
}

/// ` in Ha`, or nothing on a train without a filter wheel.
pub(crate) fn in_filter(filter: Option<&str>) -> String {
    filter.map_or_else(String::new, |filter| format!(" in {filter}"))
}

impl LevelKey {
    /// The key's place in the order the results are listed in.
    pub(crate) fn order(&self) -> (Option<&str>, String, &str) {
        (self.filter.as_deref(), self.mode.to_string(), &self.target)
    }
}

/// What `frame` is of and how long it was exposed, or why its record does
/// not say.
pub(crate) fn subject(
    frame: &FrameRecord,
    has_wheel: bool,
) -> std::result::Result<(LevelKey, SignedDuration), String> {
    let because = |reason: &str| reason.to_owned();
    let target = frame
        .target
        .as_ref()
        .filter(|target| !target.slug.is_empty())
        .ok_or_else(|| because("it names no target"))?;
    let exposure = frame
        .exposure_secs
        .and_then(|secs| SignedDuration::try_from_secs_f64(secs).ok())
        .filter(SignedDuration::is_positive);
    let (Some(exposure), Some(binning)) = (exposure, frame.binning) else {
        return Err(because("it records no exposure or binning"));
    };
    if has_wheel && frame.filter.is_none() {
        return Err(because("it records no filter"));
    }
    if let (Some(index), None) = (frame.readout_mode, &frame.readout_mode_name) {
        return Err(format!("it records readout mode {index} without its name"));
    }
    let key = LevelKey {
        target: target.slug.clone(),
        filter: frame.filter.clone(),
        mode: ModeKey {
            readout_mode: frame.readout_mode_name.clone(),
            gain: frame.gain,
            offset: frame.offset,
            binning,
        },
    };
    Ok((key, exposure))
}

/// The camera's measurement at `mode`, or why there is none.
pub(crate) fn measured_at<'a>(
    modes: &'a [CameraModeRecord],
    mode: &ModeKey,
) -> std::result::Result<&'a CameraModeRecord, String> {
    modes
        .iter()
        .find(|record| record.mode_key() == *mode)
        .ok_or_else(|| format!("no measured camera mode at {mode}"))
}

/// The middle of `frame`'s `exposure`.
fn middle_of(
    frame: &FrameRecord,
    exposure: SignedDuration,
) -> std::result::Result<Timestamp, String> {
    exposure
        .checked_div(2)
        .and_then(|half| frame.exposure_started_at.checked_add(half).ok())
        .ok_or_else(|| "it records no exposure or binning".to_owned())
}

/// A frame that counts, and the sky it saw.
#[derive(Debug, Clone)]
pub(crate) struct Sighting {
    pub(crate) key: LevelKey,
    pub(crate) rate: ElectronsPerSecond,
    pub(crate) geometry: SkyGeometry,
    moon_down: bool,
    screened_for_cloud: bool,
    /// The stars' half-flux radius, in unbinned pixels.
    hfr: Option<f64>,
}

/// What a frame is read against.
pub(crate) struct Screen<'a> {
    pub(crate) ephemeris: ErfarsEphemeris,
    pub(crate) site: Site,
    pub(crate) has_wheel: bool,
    pub(crate) clear_below: f64,
    /// Below which a grade reads cloud.
    pub(crate) cloud_limits: CloudLimits,
    /// The camera's newest measurement at each of its settings.
    pub(crate) modes: &'a [CameraModeRecord],
}

impl Screen<'_> {
    /// The sky `frame` saw, or why it does not count.
    pub(crate) fn read(&self, frame: &FrameRecord) -> std::result::Result<Sighting, String> {
        let because = |reason: &str| reason.to_owned();
        let (key, exposure) = subject(frame, self.has_wheel)?;
        if frame.site.is_some_and(|place| !self.is_here(place)) {
            return Err(because("it was taken at another site"));
        }
        let background = frame
            .image_analysis
            .as_ref()
            .and_then(|analysis| analysis.background_mean)
            .and_then(|mean| Adu::try_from(mean).ok())
            .ok_or_else(|| because("rp measured no background"))?;
        self.is_clear(frame)?;

        let rate = self.rate(&key.mode, background, exposure)?;
        let middle = middle_of(frame, exposure)?;
        let coord = frame
            .target
            .as_ref()
            .and_then(|target| position(target, frame.pointing))
            .ok_or_else(|| because("it records no coordinate"))?;
        self.is_dark(middle)?;
        let geometry =
            SkyGeometry::at(&self.ephemeris, &self.site, coord, middle).map_err(|e| match e {
                SkyError::BelowHorizon { .. } => because("the target was below the horizon"),
                other => other.to_string(),
            })?;
        let moon = self.ephemeris.moon_position(&self.site, middle);
        Ok(Sighting {
            hfr: frame
                .image_analysis
                .as_ref()
                .and_then(|analysis| analysis.hfr)
                .map(|hfr| hfr * f64::from(key.mode.binning.x)),
            key,
            rate,
            geometry,
            moon_down: moon.alt_az.altitude_degrees <= MOON_DOWN,
            screened_for_cloud: frame.sky_temperature_c.is_some(),
        })
    }

    /// Whether nothing between the stars and the camera dimmed or drowned
    /// them in `frame`, or what did.
    pub(crate) fn is_fair(&self, frame: &FrameRecord) -> std::result::Result<(), String> {
        let (_, exposure) = subject(frame, self.has_wheel)?;
        self.is_clear(frame)?;
        self.is_dark(middle_of(frame, exposure)?)
    }

    fn is_clear(&self, frame: &FrameRecord) -> std::result::Result<(), String> {
        match frame.sky_temperature_c {
            Some(temperature) if temperature > self.clear_below => Err(format!(
                "the sky temperature was above {} °C",
                self.clear_below
            )),
            _ if frame.under_cloud => Err(format!(
                "its background was more than {CLOUD_PERCENT} % above frames before and after it"
            )),
            _ => frame.cloud_by_grade(self.cloud_limits).map_or(Ok(()), Err),
        }
    }

    fn is_dark(&self, at: Timestamp) -> std::result::Result<(), String> {
        let sun = self.ephemeris.sun_position(&self.site, at);
        if sun.alt_az.altitude_degrees > SUN_DOWN {
            return Err(format!("the Sun was above {SUN_DOWN}°"));
        }
        Ok(())
    }

    fn is_here(&self, place: Place) -> bool {
        let across = (place.longitude_degrees - self.site.longitude_degrees).rem_euclid(360.0);
        (place.latitude_degrees - self.site.latitude_degrees).abs() <= SAME_SITE
            && across.min(360.0 - across) <= SAME_SITE
    }

    /// The electrons a second a background at `mode` stands for.
    fn rate(
        &self,
        mode: &ModeKey,
        background: Adu,
        exposure: SignedDuration,
    ) -> std::result::Result<ElectronsPerSecond, String> {
        let measured = measured_at(self.modes, mode)?;
        let above = background.get() - measured.bias_adu.get();
        if above < LEAST_BACKGROUND {
            return Err(format!(
                "its background was less than {LEAST_BACKGROUND} ADU above the bias"
            ));
        }
        Adu::try_from(above)
            .and_then(|above| measured.conversion_gain_e_per_adu.electrons(above))
            .and_then(|e| ElectronsPerSecond::try_from(e.get() / exposure.as_secs_f64()))
            .map_err(|e| e.to_string())
    }
}

/// Where a frame looked: its target's coordinate, else where the mount
/// pointed.
pub(crate) fn position(target: &FrameTarget, pointing: Option<Pointing>) -> Option<IcrsCoord> {
    match (target.ra_hours, target.dec_degrees) {
        (Some(ra_hours), Some(dec_degrees)) => Some(IcrsCoord {
            ra_hours,
            dec_degrees,
        }),
        _ => pointing.map(|pointing| IcrsCoord {
            ra_hours: pointing.ra_hours,
            dec_degrees: pointing.dec_degrees,
        }),
    }
}

// ---------------------------------------------------------------------------
// The fit
// ---------------------------------------------------------------------------

/// What `fit_sky_model` is asked.
#[derive(Debug, Clone, Default)]
pub struct FitParams {
    pub train_id: String,
    pub first_night: Option<Date>,
    pub last_night: Option<Date>,
}

/// The `fit_sky_model` result.
#[derive(Debug, Serialize)]
pub struct FitOutcome {
    #[serde(flatten)]
    pub fit: SkyFitRecord,
    pub published: bool,
    pub warnings: Vec<String>,
}

pub(crate) fn refused(message: impl Into<String>) -> ExposureModelError {
    ExposureModelError::Workflow(message.into())
}

/// Fit the sky to the train's light frames, keep the fit and publish it.
///
/// # Errors
///
/// [`ExposureModelError`] for a train without a camera or whose camera has
/// no measured mode, for frames that fix no dark level, and for a call to
/// `rp` or the store that failed. Nothing is stored then.
pub async fn fit_sky_model(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    (sky, grading): (&Sky, &Grading),
    params: FitParams,
) -> Result<FitOutcome> {
    let train = source.train(&params.train_id).await?;
    let camera_id = camera_of(&params.train_id, &train)?;
    let mut modes = store.current().await?;
    let unique_id = measured_camera(&modes, &camera_id)?;
    modes.retain(|record| record.unique_id == unique_id);
    let site = site_of(source).await?;
    let mut frames = all_frames(source, &params).await?;
    let has_wheel = train.has_wheel();
    cloud::mark(&mut frames, has_wheel, &modes);
    debug!(train_id = %params.train_id, frames = frames.len(), "fitting the sky");

    let clear_below = sky.clear_sky_temperature_c();
    let cloud_limits = grading.cloud_limits();
    // A few thousand frames take the ephemeris a good part of a second.
    let fit = tokio::task::spawn_blocking(move || {
        let screen = Screen {
            ephemeris: ErfarsEphemeris,
            site,
            has_wheel,
            clear_below,
            cloud_limits,
            modes: &modes,
        };
        fit_frames(&screen, &frames).map(|found| SkyFitRecord {
            train_id: params.train_id,
            camera_id,
            unique_id,
            fitted_at: Timestamp::now(),
            first_night: params.first_night,
            last_night: params.last_night,
            frames: found.frames,
            airmass_term: found.airmass_term.value,
            airmass_term_fitted: found.airmass_term.fitted,
            extinction_mag_per_airmass: found.extinction.value,
            extinction_fitted: found.extinction.fitted,
            residuals: found.residuals,
            filters: found.filters,
            typical_dark_levels: found.typical,
            target_dark_levels: found.targets,
        })
    })
    .await
    .map_err(|e| refused(format!("the sky fit failed: {e}")))??;
    store.put_sky_fit(fit.clone()).await?;

    let (published, warnings) = publish(source, store, "the sky fit was").await;
    Ok(FitOutcome {
        fit,
        published,
        warnings,
    })
}

/// Hand `rp` what the store holds. What is kept stays kept when `rp` does
/// not take it, and the warnings say that `what` not published.
pub(crate) async fn publish(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    what: &str,
) -> (bool, Vec<String>) {
    let sent = async {
        let model = store.publication(Timestamp::now()).await?;
        source.publish(&model).await
    };
    match sent.await {
        Ok(()) => (true, Vec::new()),
        Err(e) => {
            warn!(error = %e, "{what} not published");
            (false, vec![format!("{what} not published: {e}")])
        }
    }
}

/// The `UniqueID` the camera `camera_id` was last measured under.
pub(crate) fn measured_camera(modes: &[CameraModeRecord], camera_id: &str) -> Result<String> {
    modes
        .iter()
        .filter(|record| record.camera_id == camera_id)
        .max_by_key(|record| record.measured_at)
        .map(|record| record.unique_id.clone())
        .ok_or_else(|| {
            refused(format!(
                "camera '{camera_id}' has no measured mode; run characterize_mode first"
            ))
        })
}

pub(crate) fn camera_of(train_id: &str, train: &SkyTrain) -> Result<String> {
    train
        .camera_id
        .clone()
        .ok_or_else(|| refused(format!("train '{train_id}' has no camera")))
}

pub(crate) async fn site_of(source: &dyn SkySource) -> Result<Site> {
    let place = source.site().await?;
    Site::new(place.latitude_degrees, place.longitude_degrees)
        .map_err(|e| refused(format!("rp's site is none: {e}")))
}

/// Every frame of the nights asked for, page by page, the trailed ones
/// marked.
pub(crate) async fn all_frames(
    source: &dyn SkySource,
    params: &FitParams,
) -> Result<Vec<FrameRecord>> {
    let mut frames = Vec::new();
    let mut from = params.first_night;
    loop {
        let page = source
            .frames(&params.train_id, from, params.last_night)
            .await?;
        frames.extend(page.frames);
        match page.next_night {
            None => break,
            Some(next) if from.is_some_and(|from| next <= from) => {
                return Err(ExposureModelError::Rp(format!(
                    "list_frames: goes on from {next}, which it was asked to start at"
                )));
            }
            next => from = next,
        }
    }
    let alike: Vec<_> = frames
        .iter()
        .map(|frame| {
            // One that does not say what it is of is left out for that.
            let like = subject(frame, false)
                .ok()
                .map(|(key, exposure)| (key.target, key.filter, key.mode.binning, exposure));
            let analysis = frame.image_analysis.as_ref();
            (like, analysis.and_then(|analysis| analysis.hfr))
        })
        .collect();
    for (frame, trailed) in frames.iter_mut().zip(trailed(&alike)) {
        frame.trailed = trailed;
    }
    Ok(frames)
}

/// What a fit found, as the record holds it.
#[derive(Debug)]
struct Found {
    frames: FrameCounts,
    airmass_term: sky_fit::Shared<AirmassTerm>,
    extinction: sky_fit::Shared<Extinction>,
    residuals: Residuals,
    filters: Vec<FilterFit>,
    typical: Vec<TypicalFit>,
    targets: Vec<TargetFit>,
}

pub(crate) fn count(items: usize) -> u32 {
    u32::try_from(items).unwrap_or(u32::MAX)
}

/// Screen `frames` and fit the sky to those that count.
fn fit_frames(screen: &Screen<'_>, frames: &[FrameRecord]) -> Result<Found> {
    let mut left_out = Tally::default();
    let mut sightings = Vec::with_capacity(frames.len());
    for frame in frames {
        match screen.read(frame) {
            Ok(sighting) => sightings.push(sighting),
            Err(reason) => left_out.add(reason),
        }
    }
    let levels = levels_with_dark_frames(&mut sightings, &mut left_out);
    if levels.is_empty() {
        return Err(refused(nothing_to_fit(frames.len(), &left_out)));
    }
    let mut filters: Vec<Option<String>> = Vec::new();
    for level in &levels {
        if !filters.contains(&level.filter) {
            filters.push(level.filter.clone());
        }
    }
    let place = |sighting: &Sighting| {
        let level = levels.iter().position(|level| *level == sighting.key)?;
        let filter = filters
            .iter()
            .position(|filter| *filter == sighting.key.filter)?;
        Some((level, filter))
    };
    let observations: Vec<Observation> = sightings
        .iter()
        .filter_map(|sighting| {
            let (level, filter) = place(sighting)?;
            let binning = sighting.key.mode.binning;
            Some(Observation {
                level,
                filter,
                pixels: f64::from(binning.x) * f64::from(binning.y),
                rate: sighting.rate.get(),
                geometry: sighting.geometry,
            })
        })
        .collect();
    let fit = sky_fit::fit(&observations, levels.len(), filters.len())
        .map_err(|e| refused(e.to_string()))?;
    for (sighting, used) in sightings.iter().zip(&fit.used) {
        if !used {
            left_out.add(format!(
                "too few moonlit frames{} fix the moonlight scale",
                in_filter(sighting.key.filter.as_deref())
            ));
        }
    }
    found(
        frames.len(),
        &levels,
        &filters,
        &sightings,
        &observations,
        &fit,
        left_out,
    )
}

fn nothing_to_fit(read: usize, left_out: &Tally) -> String {
    let why = if left_out.0.is_empty() {
        String::new()
    } else {
        format!(" ({left_out})")
    };
    format!(
        "no target has the {DARK_FRAMES} clear moon-down frames a dark level needs: {read} frames read, {} left out{why}",
        left_out.total()
    )
}

/// The dark levels the sightings can fix, in the order the results are
/// listed in. Sightings of any other are taken out and counted.
fn levels_with_dark_frames(sightings: &mut Vec<Sighting>, left_out: &mut Tally) -> Vec<LevelKey> {
    let mut dark: Vec<(LevelKey, usize)> = Vec::new();
    for sighting in sightings.iter() {
        let more = usize::from(sighting.moon_down);
        match dark.iter_mut().find(|(key, _)| *key == sighting.key) {
            Some((_, frames)) => *frames = frames.saturating_add(more),
            None => dark.push((sighting.key.clone(), more)),
        }
    }
    sightings.retain(|sighting| {
        let frames = dark
            .iter()
            .find(|(key, _)| *key == sighting.key)
            .map_or(0, |(_, frames)| *frames);
        if frames < DARK_FRAMES {
            let key = &sighting.key;
            left_out.add(format!(
                "too few clear moon-down frames of {}{} at {}: {frames} of {DARK_FRAMES}",
                key.target,
                in_filter(key.filter.as_deref()),
                key.mode
            ));
        }
        frames >= DARK_FRAMES
    });
    let mut levels: Vec<LevelKey> = dark
        .into_iter()
        .filter(|(_, frames)| *frames >= DARK_FRAMES)
        .map(|(key, _)| key)
        .collect();
    levels.sort_by(|a, b| a.order().cmp(&b.order()));
    levels
}

/// Put a fit's numbers beside what they are of.
fn found(
    read: usize,
    levels: &[LevelKey],
    filters: &[Option<String>],
    sightings: &[Sighting],
    observations: &[Observation],
    fit: &Fit,
    left_out: Tally,
) -> Result<Found> {
    let out_of_range = |e: rp_exposure_model::UnitError| refused(format!("the sky fit: {e}"));
    let used: Vec<(&Sighting, &Observation)> = sightings
        .iter()
        .zip(observations)
        .zip(&fit.used)
        .filter_map(|(pair, used)| used.then_some(pair))
        .collect();
    let is_moonlit = |sighting: &Sighting| sighting.geometry.moon().is_some();

    let mut by_filter = Vec::with_capacity(filters.len());
    for (index, (filter, scale)) in filters.iter().zip(&fit.scales).enumerate() {
        let of_filter = || used.iter().filter(move |(_, o)| o.filter == index);
        let mut moonlight = Vec::new();
        for (sighting, _) in of_filter() {
            let brightness = sighting.geometry.moonlight(fit.extinction.value);
            moonlight.push(brightness.map_err(out_of_range)?.get());
        }
        let airmass = of_filter()
            .map(|(s, _)| s.geometry.airmass().get())
            .collect();
        // Each filter has the moon-down frames of a dark level.
        let (Some(airmass), Some(moonlight)) = (median(airmass), median(moonlight)) else {
            continue;
        };
        let hfr = median(of_filter().filter_map(|(s, _)| s.hfr).collect());
        by_filter.push(FilterFit {
            filter: filter.clone(),
            scale_e_per_s_per_nl: scale
                .map(MoonlightScale::try_from)
                .transpose()
                .map_err(out_of_range)?,
            frames: count(of_filter().count()),
            moonlit_frames: count(of_filter().filter(|(s, _)| is_moonlit(s)).count()),
            typical_airmass: Airmass::try_from(airmass).map_err(out_of_range)?,
            typical_moonlight_nl: NanoLamberts::try_from(moonlight).map_err(out_of_range)?,
            typical_hfr_px: hfr.and_then(|hfr| HalfFluxRadius::try_from(hfr).ok()),
        });
    }

    let mut targets = Vec::with_capacity(levels.len());
    for (index, (key, rate)) in levels.iter().zip(&fit.levels).enumerate() {
        targets.push(TargetFit {
            target: key.target.clone(),
            filter: key.filter.clone(),
            mode: key.mode.clone(),
            rate_e_per_s: ElectronsPerSecond::try_from(*rate).map_err(out_of_range)?,
            frames: count(used.iter().filter(|(_, o)| o.level == index).count()),
        });
    }
    // The levels are in the order of their filter and mode.
    let mut typical = Vec::new();
    for together in targets.chunk_by(|a, b| a.filter == b.filter && a.mode == b.mode) {
        let rates = together.iter().map(|fit| fit.rate_e_per_s.get()).collect();
        if let (Some(first), Some(rate)) = (together.first(), median(rates)) {
            typical.push(TypicalFit {
                filter: first.filter.clone(),
                mode: first.mode.clone(),
                rate_e_per_s: ElectronsPerSecond::try_from(rate).map_err(out_of_range)?,
                targets: count(together.len()),
            });
        }
    }

    Ok(Found {
        frames: FrameCounts {
            read: count(read),
            used: count(used.len()),
            moonlit: count(used.iter().filter(|(s, _)| is_moonlit(s)).count()),
            no_sky_temperature: count(used.iter().filter(|(s, _)| !s.screened_for_cloud).count()),
            left_out: left_out.0,
        },
        airmass_term: fit.airmass_term,
        extinction: fit.extinction,
        residuals: Residuals {
            rms_ln: fit.scatter.rms,
            moonlit_rms_ln: fit.scatter.moonlit_rms,
            median_abs_ln: fit.scatter.median_abs,
            outliers: count(fit.scatter.outliers),
        },
        filters: by_filter,
        typical,
        targets,
    })
}

// ---------------------------------------------------------------------------
// The prediction
// ---------------------------------------------------------------------------

/// What `predict_sky` is asked.
#[derive(Debug, Clone)]
pub struct PredictParams {
    pub train_id: String,
    pub target: TargetSlug,
    pub filter: Option<String>,
    pub mode: ModeKey,
    pub time: Timestamp,
}

/// The Moon a prediction was made under.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PredictedMoon {
    pub altitude_degrees: f64,
    pub separation_degrees: f64,
    pub elongation_degrees: f64,
    /// The moonlit sky at the target.
    pub brightness_nl: f64,
}

/// The dark level a prediction rests on.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "basis", rename_all = "lowercase")]
pub enum PredictedLevel {
    /// The target's own, from this many of its frames.
    Target {
        rate_e_per_s: ElectronsPerSecond,
        frames: u32,
    },
    /// The filter's and mode's typical one, over this many targets.
    Typical {
        rate_e_per_s: ElectronsPerSecond,
        targets: u32,
    },
}

/// The `predict_sky` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Prediction {
    pub target: String,
    pub filter: Option<String>,
    pub time: Timestamp,
    pub sky_e_per_s: ElectronsPerSecond,
    pub dark_e_per_s: ElectronsPerSecond,
    pub moonlight_e_per_s: ElectronsPerSecond,
    pub airmass: f64,
    /// `None` while the Moon is below the horizon.
    pub moon: Option<PredictedMoon>,
    pub dark_level: PredictedLevel,
    pub fitted_at: Timestamp,
    /// The filter's frames the fit used, and the moonlit ones of them.
    pub frames: u32,
    pub moonlit_frames: u32,
}

/// What the newest fit of the train's camera says the sky is. It reads the
/// document `rp` is sent, through the function `rp` calls.
///
/// # Errors
///
/// [`ExposureModelError`] for a camera without a fit, a filter and mode
/// the fit does not hold, a target below the horizon, a Sun above the
/// configured limit, a Moon up in a filter without a moonlight scale, and
/// a call to `rp` or the store that failed.
pub async fn predict_sky(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    config: &Predict,
    params: PredictParams,
) -> Result<Prediction> {
    let train = source.train(&params.train_id).await?;
    let camera_id = camera_of(&params.train_id, &train)?;
    let unique_id = store
        .current_sky_fits()
        .await?
        .into_iter()
        .filter(|fit| fit.camera_id == camera_id)
        .max_by_key(|fit| fit.fitted_at)
        .map(|fit| fit.unique_id)
        .ok_or_else(|| {
            refused(format!(
                "camera '{camera_id}' has no sky fit; run fit_sky_model first"
            ))
        })?;
    let model = store.publication(params.time).await?;
    let filter = params.filter.as_deref();
    let (Some(sky), Some(level)) = (
        model.filter_sky(&unique_id, filter),
        model.dark_level(&unique_id, params.target.as_str(), filter, &params.mode),
    ) else {
        let filter = filter.map_or_else(
            || "without a filter".to_owned(),
            |filter| format!("in filter '{filter}'"),
        );
        return Err(refused(format!(
            "the sky fit has no dark level {filter} at {}",
            params.mode
        )));
    };
    let site = site_of(source).await?;
    let coord = source.target(params.target.as_str()).await?;
    let failed = |e: SkyError| refused(e.to_string());
    let geometry = SkyGeometry::at(&ErfarsEphemeris, &site, coord, params.time).map_err(failed)?;
    let sun = ErfarsEphemeris.sun_position(&site, params.time);
    let (sun_altitude, limit) = (
        sun.alt_az.altitude_degrees,
        config.max_sun_altitude_degrees(),
    );
    if sun_altitude > limit {
        return Err(refused(format!(
            "the Sun is at {sun_altitude:.1}° at {}, above predict.max_sun_altitude_degrees \
             ({limit}°), and the model knows only the night sky; name a time in the dark, \
             which get_night answers",
            params.time
        )));
    }
    let rate = sky
        .rate(level.rate, params.mode.binning, &geometry)
        .map_err(failed)?;
    let brightness = geometry
        .moonlight(sky.extinction_mag_per_airmass)
        .map_err(|e| failed(e.into()))?;
    Ok(Prediction {
        target: params.target.to_string(),
        filter: params.filter,
        time: params.time,
        sky_e_per_s: rate.total,
        dark_e_per_s: rate.dark,
        moonlight_e_per_s: rate.moonlight,
        airmass: geometry.airmass().get(),
        moon: geometry.moon().map(|moon| PredictedMoon {
            altitude_degrees: moon.altitude_degrees,
            separation_degrees: moon.separation_degrees,
            elongation_degrees: moon.elongation_degrees,
            brightness_nl: brightness.get(),
        }),
        dark_level: match level.basis {
            DarkLevelBasis::Target { frames } => PredictedLevel::Target {
                rate_e_per_s: level.rate,
                frames,
            },
            DarkLevelBasis::Typical { targets } => PredictedLevel::Typical {
                rate_e_per_s: level.rate,
                targets,
            },
        },
        fitted_at: sky.fitted_at,
        frames: sky.frames,
        moonlit_frames: sky.moonlit_frames,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests;
