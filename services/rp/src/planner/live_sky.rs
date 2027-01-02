//! Tonight's sky as the light frames measured it, against the published
//! model (rp.md § Moon Avoidance, Tonight's sky).
//!
//! [`light_frames`] reads a target's frames of tonight and what `rp`
//! measured of them, and [`FrameSky::correction`] takes from them the ratio of
//! measured to predicted sky for a goal. [`FrameSky::pass_sky`] answers
//! the sky a goal's next pass meets: the model's prediction and that
//! ratio, apart.

use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use rp_ephemeris::{Ephemeris, IcrsCoord, Site};
use rp_exposure_model::{
    trailed, Adu, DarkLevelBasis, Electrons, ElectronsPerSecond, ModeKey, PeakRecord, SkyError,
    SkyGeometry, SkyRate, UnitError,
};
use rp_targets::Binning;
use serde::Deserialize;
use tracing::debug;

use super::brightness::FrameHighlight;
use super::frame_records::solved;
use super::grading::{judge_document, EffectiveThresholds, Verdict};
use super::moon_cost::{FrameSky, TimeFactor};
use super::progress::filter_key;
use crate::persistence::{FramesBeingWritten, TakenAs};

/// The Sun's altitude above which a frame says nothing of the night sky,
/// in degrees: the model has no twilight.
const SUN_DOWN: f64 = -17.0;

/// The background a frame needs above the bias, in ADU. Below it the
/// bias's own drift shows in the rate.
const LEAST_BACKGROUND: f64 = 3.0;

/// A light frame of tonight, and what `rp` measured of it.
#[derive(Debug, Clone, PartialEq)]
pub struct LightFrame {
    pub document_id: Option<String>,
    pub started: Timestamp,
    pub exposure: Duration,
    /// `""` unfiltered.
    pub filter: String,
    pub mode: ModeKey,
    /// `None` until `rp` has measured the frame, and for one whose grading
    /// fails its target's thresholds.
    pub background: Option<Adu>,
    /// What the measurement says of the target's brightest region; `None`
    /// where `background` is, and when the region was not on the frame,
    /// could not be placed there or could be a star's, as on a trailed frame.
    pub highlight: Option<FrameHighlight>,
    /// The median half-flux radius of its detections; `None` where
    /// `background` is.
    pub hfr: Option<f64>,
}

impl LightFrame {
    /// When the exposure ended.
    fn ended(&self) -> Option<Timestamp> {
        self.started.checked_add(self.exposure).ok()
    }

    /// The middle of the exposure, where the model is asked.
    fn middle(&self) -> Option<Timestamp> {
        self.started.checked_add(self.exposure.checked_div(2)?).ok()
    }
}

/// The part of an exposure document a [`LightFrame`] is read from. A frame
/// still being written has all of it but the `sections`.
#[derive(Debug, Deserialize)]
struct FrameDocument {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    camera_id: Option<String>,
    exposure_started_at: Timestamp,
    #[serde(with = "humantime_serde")]
    duration: Duration,
    #[serde(default)]
    filter: Option<String>,
    binning: Binning,
    #[serde(default)]
    readout_mode: Option<u32>,
    #[serde(default)]
    readout_mode_name: Option<String>,
    #[serde(default)]
    gain: Option<i32>,
    #[serde(default)]
    offset: Option<i32>,
    #[serde(default)]
    target: Option<FrameTarget>,
    #[serde(default)]
    sections: Sections,
}

#[derive(Debug, Default, Deserialize)]
struct FrameTarget {
    #[serde(default)]
    catalog_object: Option<CatalogObject>,
}

#[derive(Debug, Deserialize)]
struct CatalogObject {
    #[serde(default)]
    size_arcmin: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct Sections {
    #[serde(default)]
    image_analysis: Option<ImageAnalysis>,
}

#[derive(Debug, Deserialize)]
struct ImageAnalysis {
    #[serde(default)]
    background_mean: Option<Adu>,
    #[serde(default)]
    hfr: Option<f64>,
    #[serde(default)]
    target_highlight: Option<Highlight>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
struct Highlight {
    #[serde(default)]
    peak_adu: Option<Adu>,
    #[serde(default)]
    footprint_pixels: Option<u64>,
    #[serde(default)]
    star_radius_px: Option<f64>,
    #[serde(default)]
    pixels_at_usable_well: Option<u64>,
    #[serde(default)]
    clip_level_adu: Option<Adu>,
}

impl From<TakenAs> for FrameDocument {
    fn from(taken: TakenAs) -> Self {
        Self {
            id: None,
            camera_id: Some(taken.camera_id),
            exposure_started_at: taken.exposure_started_at,
            duration: taken.duration,
            filter: taken.filter,
            binning: taken.binning,
            readout_mode: taken.readout_mode,
            readout_mode_name: taken.readout_mode_name,
            gain: taken.gain,
            offset: taken.offset,
            target: None,
            sections: Sections::default(),
        }
    }
}

impl FrameDocument {
    /// The frame this records when `camera_id` took it. One `graded_out`
    /// counts as not measured. `solved` is what a plate solver found of it.
    fn light_frame(
        self,
        camera_id: &str,
        graded_out: bool,
        solved: Option<bool>,
    ) -> Option<LightFrame> {
        let unnamed_mode = self.readout_mode.is_some() && self.readout_mode_name.is_none();
        if self.camera_id.as_deref() != Some(camera_id) || unnamed_mode || self.duration.is_zero() {
            return None;
        }
        let (background, highlight, hfr) = if graded_out {
            (None, None, None)
        } else {
            let analysis = self.sections.image_analysis.as_ref();
            let background = analysis.and_then(|analysis| analysis.background_mean);
            let hfr = analysis.and_then(|analysis| analysis.hfr);
            (background, self.highlight(solved), hfr)
        };
        Some(LightFrame {
            document_id: self.id,
            started: self.exposure_started_at,
            exposure: self.duration,
            filter: filter_key(self.filter.as_deref()),
            mode: ModeKey {
                readout_mode: self.readout_mode_name,
                gain: self.gain,
                offset: self.offset,
                binning: self.binning,
            },
            background,
            highlight,
            hfr,
        })
    }

    /// What the frame's measurement says of its target's brightest region.
    /// One that does not tell a star or has no solution says nothing of it:
    /// the peak may be a star's.
    fn highlight(&self, solved: Option<bool>) -> Option<FrameHighlight> {
        let analysis = self.sections.image_analysis.as_ref()?;
        analysis.background_mean?;
        let pixels = |count: u64| u32::try_from(count).unwrap_or(u32::MAX);
        if let Some(highlight) = analysis.target_highlight {
            let record = PeakRecord {
                background: analysis.background_mean,
                peak: highlight.peak_adu,
                footprint_pixels: highlight.footprint_pixels.map(pixels),
                star_radius_px: highlight.star_radius_px,
                // Told against the others, by `pass_over_trails`.
                trailed: false,
                solved,
                pixels_at_usable_well: highlight.pixels_at_usable_well.map(pixels),
                clip_level: highlight.clip_level_adu,
            };
            return record.complete().ok().map(FrameHighlight::Peak);
        }
        let size = self
            .target
            .as_ref()
            .and_then(|target| target.catalog_object.as_ref()?.size_arcmin);
        size.is_none().then_some(FrameHighlight::NothingToMeasure)
    }
}

/// The frame `document` records when `camera_id` took it. One whose
/// grading fails `thresholds` counts as not measured.
fn light_frame(
    document: &serde_json::Value,
    camera_id: &str,
    thresholds: &EffectiveThresholds,
) -> Option<LightFrame> {
    let graded_out = judge_document(document, thresholds).verdict() == Verdict::Rejected;
    FrameDocument::deserialize(document)
        .ok()?
        .light_frame(camera_id, graded_out, solved(document))
}

/// The frames `camera_id` took among `paths`, a target's light frames of
/// tonight, read from the exposure documents beside them.
///
/// One still being written has no document yet: it counts, not measured,
/// as what it was taken as. One a failed write left without a document is
/// passed over.
pub async fn light_frames(
    paths: &[PathBuf],
    camera_id: &str,
    thresholds: &EffectiveThresholds,
    writing: &FramesBeingWritten,
) -> Vec<LightFrame> {
    let mut frames = Vec::new();
    for path in paths {
        // Asked before the document is looked for: a write that ends in
        // between has left one.
        if let Some(taken) = writing.taken_as(path) {
            frames.extend(FrameDocument::from(taken).light_frame(camera_id, false, None));
            continue;
        }
        let Ok(bytes) = tokio::fs::read(path.with_extension("json")).await else {
            continue;
        };
        let Ok(document) = serde_json::from_slice(&bytes) else {
            debug!(path = %path.display(), "the frame's exposure document does not parse; passing it over");
            continue;
        };
        frames.extend(light_frame(&document, camera_id, thresholds));
    }
    pass_over_trails(&mut frames);
    frames
}

/// Take back what the trailed of `frames`, all of one target, say of its
/// brightest region: the peak may be a star's.
fn pass_over_trails(frames: &mut [LightFrame]) {
    let alike: Vec<_> = frames
        .iter()
        .map(|frame| {
            let like = (frame.filter.clone(), frame.mode.binning, frame.exposure);
            (like, frame.hfr)
        })
        .collect();
    for (frame, trailed) in frames.iter_mut().zip(trailed(&alike)) {
        if trailed && matches!(frame.highlight, Some(FrameHighlight::Peak(_))) {
            debug!(
                document_id = frame.document_id.as_deref(),
                "a frame's stars are trailed; passing over its highlight"
            );
            frame.highlight = None;
        }
    }
}

/// How many times brighter the sky was than the model said: a finite
/// number above 0.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct SkyRatio(f64);

impl SkyRatio {
    fn of(measured: ElectronsPerSecond, predicted: ElectronsPerSecond) -> Option<Self> {
        Some(measured.get() / predicted.get())
            .filter(|ratio| ratio.is_finite() && *ratio > 0.0)
            .map(Self)
    }

    /// The ratio as a plain number.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

/// Tonight's correction of a goal's sky, and the frame it rests on.
#[derive(Debug, Clone, PartialEq)]
pub struct SkyCorrection {
    pub ratio: SkyRatio,
    /// The sky the frame measured, per output pixel.
    pub measured: ElectronsPerSecond,
    /// The model's for the middle of that frame.
    pub predicted: ElectronsPerSecond,
    /// When the frame's exposure ended.
    pub frame_ended: Timestamp,
    pub document_id: Option<String>,
}

impl SkyCorrection {
    /// When the frame stops holding its goal back for haze.
    fn holds_until(&self, haze_hold: Duration) -> Option<Timestamp> {
        self.frame_ended.checked_add(haze_hold).ok()
    }
}

/// The sky a goal's pass meets: the model's prediction, what that rests
/// on, and tonight's correction where a frame gives one.
#[derive(Debug, Clone, PartialEq)]
pub struct PassSky<'a> {
    pub predicted: SkyRate,
    pub dark_level: DarkLevelBasis,
    pub correction: Option<&'a SkyCorrection>,
}

impl PassSky<'_> {
    /// The sky to expect, per output pixel: the prediction as tonight's
    /// correction scales it, or the prediction alone without one.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the product is too large for a number.
    pub fn expected(&self) -> Result<ElectronsPerSecond, UnitError> {
        let ratio = self.correction.map_or(1.0, |c| c.ratio.get());
        ElectronsPerSecond::try_from(self.predicted.total.get() * ratio)
    }

    /// What the predicted moonlight costs a frame of `exposure`:
    /// `(dark + moon + RN²) / (dark + RN²)` in electrons.
    #[must_use]
    pub fn time_factor(&self, exposure: Duration, read_noise: Electrons) -> Option<TimeFactor> {
        self.cost_over_the_dark(self.predicted.moonlight.get(), exposure, read_noise)
    }

    /// The time factor of the sky to [expect](Self::expected) at `now`,
    /// and when it stops counting, while it can hold a goal for haze: a
    /// frame ended less than `haze_hold` ago gives a correction, and the
    /// prediction it corrects rests on the target's own dark level. On a
    /// typical level the target's own light reads as haze.
    #[must_use]
    pub fn hazy_time_factor(
        &self,
        exposure: Duration,
        read_noise: Electrons,
        now: Timestamp,
        haze_hold: Duration,
    ) -> Option<(TimeFactor, Timestamp)> {
        if matches!(self.dark_level, DarkLevelBasis::Typical { .. }) {
            return None;
        }
        let until = self
            .correction?
            .holds_until(haze_hold)
            .filter(|until| now < *until)?;
        let over_the_dark = self.expected().ok()?.get() - self.predicted.dark.get();
        let factor = self.cost_over_the_dark(over_the_dark.max(0.0), exposure, read_noise)?;
        Some((factor, until))
    }

    /// The cost of a sky `over` electrons a second brighter than the dark
    /// one.
    fn cost_over_the_dark(
        &self,
        over: f64,
        exposure: Duration,
        read_noise: Electrons,
    ) -> Option<TimeFactor> {
        let secs = exposure.as_secs_f64();
        let read_noise = read_noise.get();
        TimeFactor::of(
            over * secs,
            self.predicted
                .dark
                .get()
                .mul_add(secs, read_noise * read_noise),
        )
    }
}

impl FrameSky {
    /// The sky a pass of the goal meets at `geometry`, the target's place
    /// at the time asked about ([`SkyGeometry::at`]).
    ///
    /// # Errors
    ///
    /// [`SkyError`] with the Moon up for a filter without a moonlight
    /// scale.
    pub fn pass_sky(&self, geometry: &SkyGeometry) -> Result<PassSky<'_>, SkyError> {
        Ok(PassSky {
            predicted: self
                .filter
                .rate(self.dark_level.rate, self.mode.binning, geometry)?,
            dark_level: self.dark_level.basis,
            correction: self.correction.as_ref(),
        })
    }

    /// Tonight's correction at `now` for a goal in `filter` of the target
    /// at `coord`, from the newest of `frames` that gives one.
    #[must_use]
    pub fn correction(
        &self,
        eph: &impl Ephemeris,
        site: &Site,
        coord: IcrsCoord,
        filter: Option<&str>,
        frames: &[LightFrame],
        now: Timestamp,
    ) -> Option<SkyCorrection> {
        let mut ended: Vec<(Timestamp, &LightFrame)> = self
            .frames_of(filter, frames)
            .filter_map(|frame| Some((frame.ended()?, frame)))
            .filter(|(ended, _)| *ended <= now)
            .collect();
        ended.sort_by_key(|(ended, _)| std::cmp::Reverse(*ended));
        ended.into_iter().find_map(|(frame_ended, frame)| {
            let measured = self.measured_sky(frame)?;
            let middle = frame.middle()?;
            if eph.sun_position(site, middle).alt_az.altitude_degrees > SUN_DOWN {
                return None;
            }
            let geometry = SkyGeometry::at(eph, site, coord, middle).ok()?;
            let predicted = self.pass_sky(&geometry).ok()?.predicted.total;
            Some(SkyCorrection {
                ratio: SkyRatio::of(measured, predicted)?,
                measured,
                predicted,
                frame_ended,
                document_id: frame.document_id.clone(),
            })
        })
    }

    /// The `frames` taken through `filter` in the goal's camera mode.
    pub fn frames_of<'f>(
        &self,
        filter: Option<&str>,
        frames: &'f [LightFrame],
    ) -> impl Iterator<Item = &'f LightFrame> + Clone {
        let filter = filter_key(filter);
        let mode = self.mode.key();
        frames
            .iter()
            .filter(move |frame| frame.filter == filter && frame.mode == mode)
    }

    /// The sky `frame`, one of the goal's camera mode, measured: its
    /// background above the bias in electrons a second. `None` for a frame
    /// not measured, or too near the bias to say.
    fn measured_sky(&self, frame: &LightFrame) -> Option<ElectronsPerSecond> {
        let above = frame.background?.get() - self.mode.bias_adu.get();
        if above < LEAST_BACKGROUND {
            return None;
        }
        let electrons = self
            .mode
            .conversion_gain_e_per_adu
            .electrons(Adu::try_from(above).ok()?)
            .ok()?;
        ElectronsPerSecond::try_from(electrons.get() / frame.exposure.as_secs_f64()).ok()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests {
    use rp_ephemeris::ErfarsEphemeris;

    use super::*;
    use crate::planner::moon_cost::tests::{camera_mode, frame_sky};
    use rp_exposure_model::FramePeak;

    /// A frame of `exposure` started at `started`, in [`camera_mode`],
    /// 1000 ADU bright, that says `highlight` of its target.
    #[must_use]
    pub fn light(
        started: Timestamp,
        exposure: Duration,
        highlight: Option<FrameHighlight>,
    ) -> LightFrame {
        LightFrame {
            document_id: None,
            started,
            exposure,
            filter: "L".to_owned(),
            mode: camera_mode().key(),
            background: Some(Adu::try_from(1000.0).unwrap()),
            highlight,
            hfr: None,
        }
    }

    /// A correction by `ratio` from a frame that ended at `frame_ended`.
    #[must_use]
    pub fn correction(ratio: f64, frame_ended: Timestamp) -> SkyCorrection {
        SkyCorrection {
            ratio: SkyRatio(ratio),
            measured: ElectronsPerSecond::try_from(ratio).unwrap(),
            predicted: ElectronsPerSecond::try_from(1.0).unwrap(),
            frame_ended,
            document_id: None,
        }
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    /// Midnight under a nearly full Moon.
    fn midnight() -> Timestamp {
        at("2026-01-03T00:00:00Z")
    }

    fn site() -> Site {
        Site::new(51.0786, -0.2944).unwrap()
    }

    /// 21° up at [`midnight`], 92° from the Moon.
    fn coord() -> IcrsCoord {
        IcrsCoord {
            ra_hours: 18.483,
            dec_degrees: 60.0,
        }
    }

    /// The document of a 5-minute frame started at `started`, 1000 ADU
    /// bright.
    fn document(started: &str) -> serde_json::Value {
        serde_json::json!({
            "id": started, "camera_id": "main-cam", "exposure_started_at": started,
            "duration": "5m", "frame_type": "Light", "filter": "R", "binning": "1x1",
            "readout_mode": 1, "readout_mode_name": "High Gain", "gain": 56, "offset": 30,
            "sections": { "image_analysis": { "background_mean": 1000.0 } }
        })
    }

    fn read(document: &serde_json::Value) -> Option<LightFrame> {
        light_frame(document, "main-cam", &EffectiveThresholds::of(None, None))
    }

    fn frame(started: &str) -> LightFrame {
        read(&document(started)).unwrap()
    }

    fn correct(frames: &[LightFrame]) -> Option<SkyCorrection> {
        frame_sky(Some(0.018), 6.5).correction(
            &ErfarsEphemeris::new(),
            &site(),
            coord(),
            Some("R"),
            frames,
            midnight(),
        )
    }

    #[test]
    fn a_background_above_the_bias_is_electrons_a_second_against_the_model_mid_frame() {
        let found = correct(&[frame("2026-01-02T23:45:00Z")]).unwrap();
        // 500 ADU above the bias at half an electron each, over 300 s.
        assert!((found.measured.get() - 250.0 / 300.0).abs() < 1e-12);
        let geometry = SkyGeometry::at(
            &ErfarsEphemeris::new(),
            &site(),
            coord(),
            at("2026-01-02T23:47:30Z"),
        )
        .unwrap();
        let sky = frame_sky(Some(0.018), 6.5);
        let predicted = sky.pass_sky(&geometry).unwrap().predicted.total;
        assert_eq!(found.predicted, predicted);
        assert_eq!(found.ratio.get(), found.measured.get() / predicted.get());
        assert_eq!(found.frame_ended, at("2026-01-02T23:50:00Z"));
        assert_eq!(found.document_id.unwrap(), "2026-01-02T23:45:00Z");
    }

    #[test]
    fn the_newest_frame_that_has_ended_gives_the_correction() {
        let frames = [
            frame("2026-01-02T23:40:00Z"),
            frame("2026-01-02T23:50:00Z"),
            frame("2026-01-02T23:30:00Z"),
            frame("2026-01-02T23:56:00Z"),
        ];
        assert_eq!(
            correct(&frames).unwrap().frame_ended,
            at("2026-01-02T23:55:00Z")
        );
        assert_eq!(correct(&[]), None);
    }

    #[test]
    fn a_frame_that_cannot_say_is_passed_over_for_the_next_newest() {
        let good = frame("2026-01-02T23:30:00Z");
        let mut near_the_bias = frame("2026-01-02T23:45:00Z");
        near_the_bias.background = Some(Adu::try_from(502.9).unwrap());
        let mut other_filter = frame("2026-01-02T23:45:00Z");
        other_filter.filter = "G".to_owned();
        let mut other_mode = frame("2026-01-02T23:45:00Z");
        other_mode.mode.gain = Some(0);
        for passed_over in [near_the_bias, other_filter, other_mode] {
            let found = correct(&[passed_over, good.clone()]).unwrap();
            assert_eq!(found.frame_ended, good.ended().unwrap());
        }
    }

    #[test]
    fn a_frame_of_another_exposure_corrects_the_goal_too() {
        let mut long = frame("2026-01-02T23:45:00Z");
        long.exposure = Duration::from_mins(10);
        correct(&[long]).unwrap();
    }

    #[test]
    fn twilight_gives_no_correction() {
        // The Sun sets here about 16:05.
        assert_eq!(correct(&[frame("2026-01-02T17:00:00Z")]), None);
    }

    #[test]
    fn a_moonlit_frame_in_a_filter_without_a_scale_gives_no_correction() {
        let sky = frame_sky(None, 6.5);
        let found = sky.correction(
            &ErfarsEphemeris::new(),
            &site(),
            coord(),
            Some("R"),
            &[frame("2026-01-02T23:45:00Z")],
            midnight(),
        );
        assert_eq!(found, None);
    }

    #[test]
    fn a_frame_of_another_camera_or_of_no_length_is_none() {
        let base = document("2026-01-02T23:45:00Z");
        read(&base).unwrap();
        for (pointer, value) in [
            ("/camera_id", serde_json::json!("guide-cam")),
            ("/readout_mode_name", serde_json::json!(null)),
            ("/duration", serde_json::json!("0s")),
        ] {
            let mut changed = base.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert_eq!(read(&changed), None, "{pointer}");
        }
    }

    #[test]
    fn a_frame_not_measured_gives_its_exposure_and_no_correction() {
        for pointer in [
            "/sections/image_analysis",
            "/sections/image_analysis/background_mean",
        ] {
            let mut changed = document("2026-01-02T23:45:00Z");
            *changed.pointer_mut(pointer).unwrap() = serde_json::json!(null);
            let frame = read(&changed).unwrap();
            assert_eq!(frame.exposure, Duration::from_mins(5));
            assert_eq!((frame.background, frame.highlight), (None, None));
            assert_eq!(correct(&[frame]), None, "{pointer}");
        }
    }

    #[test]
    fn a_frame_grading_rejects_counts_as_not_measured() {
        let mut graded = document("2026-01-02T23:45:00Z");
        graded["sections"]["grading"] = serde_json::json!({ "hfr": 4.0 });
        let measured = |max_hfr_pixels| {
            let limit = EffectiveThresholds {
                max_hfr_pixels: Some(max_hfr_pixels),
                ..EffectiveThresholds::of(None, None)
            };
            let frame = light_frame(&graded, "main-cam", &limit).unwrap();
            (frame.background.is_some(), frame.highlight.is_some())
        };
        assert_eq!(measured(3.0), (false, false));
        assert_eq!(measured(5.0), (true, true));
    }

    #[test]
    fn a_measured_frame_says_what_it_found_of_its_target() {
        let background = read(&document("2026-01-02T23:45:00Z"))
            .unwrap()
            .background
            .unwrap();
        let peak = |has_full_pixels| {
            Some(FrameHighlight::Peak(FramePeak {
                background,
                peak: Adu::try_from(2000.0).unwrap(),
                footprint_pixels: 900,
                has_full_pixels,
                clip_level: Some(Adu::try_from(65535.0).unwrap()),
            }))
        };
        let sized = serde_json::json!({"slug": "m31", "catalog_object": {"size_arcmin": 178.0}});
        let unsized_object =
            serde_json::json!({"slug": "vdb-34", "catalog_object": {"size_arcmin": null}});
        let by_coordinates = serde_json::json!({"slug": "field"});
        let record = |radius: Option<f64>, peak: Option<f64>, full: u32| {
            serde_json::json!({
                "peak_adu": peak, "clip_level_adu": 65535, "star_radius_px": radius,
                "footprint_pixels": 900, "pixels_at_usable_well": full
            })
        };
        let whole = record(Some(1.9), Some(2000.0), 0);
        let full = record(Some(1.9), Some(2000.0), 3);
        let maybe_a_star = record(None, Some(2000.0), 0);
        let no_peak = record(Some(1.9), None, 0);
        let nothing = Some(FrameHighlight::NothingToMeasure);
        let null = serde_json::Value::Null;
        for (target, highlight, says) in [
            (&sized, &whole, peak(false)),
            (&sized, &full, peak(true)),
            (&sized, &maybe_a_star, None),
            // Off the frame, or not placed on it yet.
            (&sized, &null, None),
            (&sized, &no_peak, None),
            (&unsized_object, &null, nothing),
            (&by_coordinates, &null, nothing),
        ] {
            let mut document = document("2026-01-02T23:45:00Z");
            document["target"] = target.clone();
            document["sections"]["image_analysis"]["target_highlight"] = highlight.clone();
            assert_eq!(
                read(&document).unwrap().highlight,
                says,
                "{target} {highlight}"
            );
        }
    }

    #[test]
    fn a_trailed_or_unsolved_frame_measures_its_sky_and_not_its_target() {
        let taken = |hfr: f64, solve: serde_json::Value| {
            let mut document = document("2026-01-02T23:45:00Z");
            document["sections"]["frame_solve"] = solve;
            let analysis = &mut document["sections"]["image_analysis"];
            analysis["hfr"] = serde_json::json!(hfr);
            analysis["target_highlight"] = serde_json::json!({
                "peak_adu": 2000.0, "star_radius_px": 1.4, "footprint_pixels": 900
            });
            read(&document).unwrap()
        };
        let solved = serde_json::json!({"offset_arcsec": 3.0});
        let failed = serde_json::json!({"error": "plate_solve: solve_failed: no stars matched"});
        let mut frames = [
            taken(2.9, solved.clone()),
            taken(21.1, solved.clone()),
            taken(3.0, solved.clone()),
            taken(2.8, failed),
            // Of another filter, where every detection is as wide.
            LightFrame {
                filter: "G".to_owned(),
                ..taken(21.1, solved)
            },
        ];
        pass_over_trails(&mut frames);
        let says = frames.map(|frame| (frame.background.is_some(), frame.highlight.is_some()));
        assert_eq!(
            says,
            [
                (true, true),
                (true, false),
                (true, true),
                (true, false),
                (true, true)
            ]
        );
    }

    #[tokio::test]
    async fn documents_missing_or_broken_are_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        std::fs::write(
            path("measured.json"),
            document("2026-01-02T23:45:00Z").to_string(),
        )
        .unwrap();
        std::fs::write(path("broken.json"), "{").unwrap();
        let frames = light_frames(
            &[
                path("without.fits"),
                path("broken.fits"),
                path("measured.fits"),
            ],
            "main-cam",
            &EffectiveThresholds::of(None, None),
            &FramesBeingWritten::default(),
        )
        .await;
        assert_eq!(frames, [frame("2026-01-02T23:45:00Z")]);
    }

    #[tokio::test]
    async fn a_frame_still_being_written_is_one_not_measured() {
        let mut unmeasured = document("2026-01-02T23:45:00Z");
        unmeasured["sections"] = serde_json::json!({});
        let expected = LightFrame {
            document_id: None,
            ..read(&unmeasured).unwrap()
        };
        let taken = TakenAs {
            camera_id: "main-cam".to_owned(),
            exposure_started_at: at("2026-01-02T23:45:00Z"),
            duration: Duration::from_mins(5),
            filter: Some("R".to_owned()),
            binning: Binning { x: 1, y: 1 },
            readout_mode: Some(1),
            readout_mode_name: Some("High Gain".to_owned()),
            gain: Some(56),
            offset: Some(30),
        };
        let path = PathBuf::from("/data/m31/a.fits");
        let writing = FramesBeingWritten::default();
        let _frame = writing.begin("doc", path.clone(), taken);
        for (camera, frames) in [("main-cam", vec![expected]), ("guide-cam", vec![])] {
            let read = light_frames(
                std::slice::from_ref(&path),
                camera,
                &EffectiveThresholds::of(None, None),
                &writing,
            )
            .await;
            assert_eq!(read, frames);
        }
    }

    #[test]
    fn the_expected_sky_is_the_prediction_scaled_by_the_correction() {
        let geometry =
            SkyGeometry::at(&ErfarsEphemeris::new(), &site(), coord(), midnight()).unwrap();
        let mut sky = frame_sky(Some(0.018), 6.5);
        let alone = sky.pass_sky(&geometry).unwrap();
        assert_eq!(alone.expected().unwrap(), alone.predicted.total);
        let predicted = alone.predicted.total.get();
        sky.correction = Some(correction(2.0, midnight()));
        let corrected = sky.pass_sky(&geometry).unwrap();
        assert_eq!(corrected.expected().unwrap().get(), 2.0 * predicted);
        assert_eq!(corrected.predicted.total.get(), predicted);
    }

    #[test]
    fn the_hazy_cost_is_the_corrected_sky_over_the_clear_dark_one() {
        let geometry =
            SkyGeometry::at(&ErfarsEphemeris::new(), &site(), coord(), midnight()).unwrap();
        let mut sky = frame_sky(Some(0.018), 6.5);
        sky.dark_level.basis = DarkLevelBasis::Target { frames: 41 };
        sky.correction = Some(correction(2.0, midnight()));
        let read_noise = camera_mode().read_noise_e;
        let pass = sky.pass_sky(&geometry).unwrap();
        let (factor, until) = pass
            .hazy_time_factor(
                Duration::from_mins(5),
                read_noise,
                midnight(),
                Duration::from_mins(30),
            )
            .unwrap();
        let noise = 1.3 * 1.3;
        let expected = pass.predicted.total.get().mul_add(2.0 * 300.0, noise)
            / pass.predicted.dark.get().mul_add(300.0, noise);
        assert!((factor.get() - expected).abs() < 1e-9);
        assert_eq!(until, at("2026-01-03T00:30:00Z"));
    }
}
