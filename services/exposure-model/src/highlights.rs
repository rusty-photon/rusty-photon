//! How bright the brightest region of a target is
//! (docs/services/exposure-model.md § Target highlights): taken from the
//! frames `rp` measured it on, kept with what it rests on, and published.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use rp_exposure_model::{
    Adu, ElectronsPerSecond, HighlightBasis, ModeKey, PixelScale, TargetHighlight,
};
use rp_targets::TargetSlug;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::error::Result;
use crate::sky::{
    all_frames, camera_of, count, measured_at, measured_camera, publish, subject, FitParams,
    FrameRecord, LeftOut, LevelKey, SkySource, Tally,
};
use crate::store::{CameraModeRecord, ExposureModelStore};

/// The part of a target's frames, brightest first, that a good frame is
/// among: seeing, focus and haze only dim a peak.
const BRIGHT_END: f64 = 0.9;

/// The noise of a 5 × 5 median, over that of one pixel.
const MEDIAN_NOISE: f64 = 0.25;
/// How far above what noise alone gives the largest median a peak stands
/// to be the target's: it is then no more than twice too bright.
const CLEAR_OF_NOISE: f64 = 2.0;

/// How much of the well a clipped peak fills at the least: where pixels fill
/// before the converter does, each stops at a level of its own, up to a
/// twentieth short.
const CLIPPED_FILL: f64 = 0.95;
/// How much of it a peak fills whose own core is what clips.
const CORE_FILL: f64 = 0.5;

/// Where the flux scale of an estimate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FluxBasis {
    /// The filter's fitted moonlight scale.
    Moonlight,
    /// The filter's dark sky, taken as the darkest there is: an upper
    /// limit.
    DarkSky,
}

/// What an estimated highlight was worked out from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Estimate {
    pub object_type: String,
    /// The whole object's.
    pub magnitude: f64,
    /// Its major axis.
    pub size_arcmin: f64,
    /// How many times brighter than its mean the brightest region was
    /// taken to be.
    pub concentration: f64,
    /// Whether the highlight is the limit a star of the object's whole
    /// magnitude sets.
    pub limited_as_a_star: bool,
    /// The electrons a second a star of V 0 gives the rig.
    pub flux_scale_e_per_s: f64,
    pub flux_scale_basis: FluxBasis,
    /// Of an unbinned pixel.
    pub pixel_scale_arcsec: PixelScale,
}

/// What a highlight rests on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
pub enum Evidence {
    Measured {
        frames: u32,
        /// Whether every one of them clipped, so that the target is at
        /// least this bright.
        at_least: bool,
        /// The frames' `document_id`s in `rp`.
        documents: Vec<String>,
    },
    Catalogue {
        estimate: Estimate,
    },
}

impl Evidence {
    /// The evidence as the publication carries it.
    #[must_use]
    pub const fn basis(&self) -> HighlightBasis {
        match self {
            Self::Measured {
                frames, at_least, ..
            } => HighlightBasis::Measured {
                frames: *frames,
                at_least: *at_least,
            },
            Self::Catalogue { .. } => HighlightBasis::Catalogue,
        }
    }
}

/// One highlight of a target in a filter and camera mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HighlightRecord {
    /// The camera's id in `rp`'s configuration when it was made.
    pub camera_id: String,
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    pub target: String,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    /// What the brightest region collects over the sky.
    pub peak_e_per_s: ElectronsPerSecond,
    #[serde(flatten)]
    pub evidence: Evidence,
    pub made_at: Timestamp,
}

impl HighlightRecord {
    /// Whether `other` says the same thing for the same reasons, whenever
    /// it was made.
    #[must_use]
    pub fn repeats(&self, other: &Self) -> bool {
        self.is_of_same(other) && self.says_the_same(other)
    }

    /// Whether `other` gives the same figure for the same reasons, of
    /// whichever mode.
    #[must_use]
    pub fn says_the_same(&self, other: &Self) -> bool {
        self.peak_e_per_s == other.peak_e_per_s && self.evidence == other.evidence
    }

    /// Whether `other` is of the same target, filter and binning: a peak
    /// over the sky does not depend on the mode, so they stand for one.
    #[must_use]
    pub fn shares_a_figure_with(&self, other: &Self) -> bool {
        self.unique_id == other.unique_id
            && self.target == other.target
            && self.filter == other.filter
            && self.mode.binning == other.mode.binning
    }

    /// Whether `other` is of the same target, filter and camera mode.
    #[must_use]
    pub fn is_of_same(&self, other: &Self) -> bool {
        self.unique_id == other.unique_id
            && self.target == other.target
            && self.filter == other.filter
            && self.mode == other.mode
    }

    /// The entry `rp` is sent of the record.
    #[must_use]
    pub fn published(&self) -> TargetHighlight {
        TargetHighlight {
            unique_id: self.unique_id.clone(),
            target: self.target.clone(),
            filter: self.filter.clone(),
            mode: self.mode.clone(),
            peak_e_per_s: self.peak_e_per_s,
            basis: self.evidence.basis(),
        }
    }
}

// ---------------------------------------------------------------------------
// From frames
// ---------------------------------------------------------------------------

/// A target's highlight on one frame.
#[derive(Debug, Clone)]
pub(crate) struct Sighting {
    pub(crate) key: LevelKey,
    pub(crate) peak: ElectronsPerSecond,
    /// What the target collects at the least, whatever the sky's part of
    /// the peak: the peak itself when it is not clipped.
    pub(crate) proven: ElectronsPerSecond,
    /// Whether the target reached the end of what the mode records.
    pub(crate) clipped: bool,
    pub(crate) document_id: Option<String>,
}

/// What the frames say of the targets on them.
#[derive(Debug)]
pub struct Taken {
    pub frames: HighlightFrames,
    pub highlights: Vec<HighlightRecord>,
}

/// What became of the frames read for highlights.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HighlightFrames {
    pub read: u32,
    pub used: u32,
    pub left_out: Vec<LeftOut>,
}

/// The camera the frames were taken with.
#[derive(Debug, Clone, Copy)]
pub struct Camera<'a> {
    pub camera_id: &'a str,
    pub unique_id: &'a str,
    pub has_wheel: bool,
    /// Its newest measurement at each of its settings.
    pub modes: &'a [CameraModeRecord],
}

/// The target's highlight on `frame`, or why it does not count.
pub(crate) fn sighting(
    camera: Camera<'_>,
    frame: &FrameRecord,
) -> std::result::Result<Sighting, String> {
    let (key, exposure) = subject(frame, camera.has_wheel)?;
    let analysis = frame.image_analysis.clone().unwrap_or_default();
    let level = |adu: Option<f64>| adu.and_then(|adu| Adu::try_from(adu).ok());
    let highlight = analysis.target_highlight.unwrap_or_default();
    let (Some(peak), Some(pixels)) = (level(highlight.peak_adu), highlight.footprint_pixels) else {
        return Err("rp measured no target highlight".to_owned());
    };
    if highlight.star_radius_px.is_none() {
        return Err(
            "no star could be told from its target, so its highlight may be a star's".to_owned(),
        );
    }
    let background =
        level(analysis.background_mean).ok_or_else(|| "rp measured no background".to_owned())?;
    let mode = measured_at(camera.modes, &key.mode)?.published();
    let well_end = mode.saturation_level().map_err(|e| e.to_string())?;
    let end = level(highlight.clip_level_adu)
        .filter(|clip| *clip < well_end)
        .unwrap_or(well_end);
    let fill = (peak.get() - mode.bias_adu.get()) / (end.get() - mode.bias_adu.get());
    let has_full_pixels = highlight.pixels_at_usable_well.is_some_and(|full| full > 0);
    let clipped = fill >= CLIPPED_FILL || (has_full_pixels && fill >= CORE_FILL);
    let above = peak.get().min(well_end.get()) - background.get();
    if above <= 0.0 {
        return Err("its highlight was not above its background".to_owned());
    }
    let noise = noise_peak(&mode, background, pixels);
    if above * mode.conversion_gain_e_per_adu.get() < CLEAR_OF_NOISE * noise {
        return Err("its highlight was no clearer than its noise".to_owned());
    }
    let proven = rate(&mode, above, exposure).map_err(|e| e.to_string())?;
    // The end of the well is all a clipped peak tells, sky included: the
    // same sub is then seen to clip whatever its sky.
    let peak = if clipped {
        rate(&mode, well_end.get() - mode.bias_adu.get(), exposure).map_err(|e| e.to_string())?
    } else {
        proven
    };
    Ok(Sighting {
        key,
        peak,
        proven,
        clipped,
        document_id: frame.document_id.clone(),
    })
}

/// What noise alone gives the largest 5 × 5 median over `pixels` of a frame
/// in `mode` with this `background`, in electrons over it: the extreme of
/// as many normal values.
fn noise_peak(mode: &rp_exposure_model::CameraMode, background: Adu, pixels: u32) -> f64 {
    let sky = (background.get() - mode.bias_adu.get()).max(0.0);
    let read_noise = mode.read_noise_e.get();
    let variance = sky.mul_add(
        mode.conversion_gain_e_per_adu.get(),
        read_noise * read_noise,
    );
    MEDIAN_NOISE * variance.sqrt() * (2.0 * f64::from(pixels.max(2)).ln()).sqrt()
}

fn rate(
    mode: &rp_exposure_model::CameraMode,
    adu: f64,
    exposure: SignedDuration,
) -> std::result::Result<ElectronsPerSecond, rp_exposure_model::UnitError> {
    let electrons = mode
        .conversion_gain_e_per_adu
        .electrons(Adu::try_from(adu)?)?;
    ElectronsPerSecond::try_from(electrons.get() / exposure.as_secs_f64())
}

/// The highlight `sightings`, all of one target, filter and mode, stand
/// for, whether it is a lower limit, and those that say so.
///
/// It is the bright end of the frames that did not clip, unless that rank
/// falls among the clipped ones once those that prove the target brighter
/// are counted with them.
pub(crate) fn combined(
    sightings: Vec<Sighting>,
) -> Option<(ElectronsPerSecond, bool, Vec<Sighting>)> {
    let (clipped, whole): (Vec<_>, Vec<_>) = sightings.into_iter().partition(|s| s.clipped);
    let sorted = |sightings: &[Sighting]| {
        let mut peaks: Vec<ElectronsPerSecond> = sightings.iter().map(|s| s.peak).collect();
        peaks.sort_by(|a, b| a.get().total_cmp(&b.get()));
        peaks
    };
    let peak = at_rank(&sorted(&whole), BRIGHT_END);
    let brighter: Vec<Sighting> = clipped
        .into_iter()
        .filter(|sighting| peak.is_none_or(|peak| sighting.proven > peak))
        .collect();
    let all = whole.len().saturating_add(brighter.len());
    if f64::from(count(whole.len())) < BRIGHT_END * f64::from(count(all)) {
        return Some((sorted(&brighter).last().copied()?, true, brighter));
    }
    Some((peak?, false, whole))
}

/// The value of `sorted` at the nearest rank to `share` of it.
fn at_rank(sorted: &[ElectronsPerSecond], share: f64) -> Option<ElectronsPerSecond> {
    let total = f64::from(count(sorted.len()));
    (1..=count(sorted.len()))
        .zip(sorted)
        .find(|(rank, _)| f64::from(*rank) >= share * total)
        .map(|(_, value)| *value)
}

/// Every target's highlight on `frames`, in the order of the filter, the
/// mode and the target.
///
/// It is one figure for all the camera modes of a filter and binning, given
/// under each mode it was measured in. A mosaic has the largest of its
/// panels'.
#[must_use]
pub fn take(camera: Camera<'_>, frames: &[FrameRecord], made_at: Timestamp) -> Taken {
    let mut left_out = Tally::default();
    let mut of: HashMap<_, Vec<Sighting>> = HashMap::new();
    for frame in frames {
        match sighting(camera, frame) {
            Ok(sighting) => {
                let key = sighting.key.clone();
                of.entry((key.target, key.filter, key.mode.binning))
                    .or_default()
                    .push(sighting);
            }
            Err(reason) => left_out.add(reason),
        }
    }
    let mut found: Vec<(LevelKey, HighlightRecord)> = Vec::new();
    let mut used = 0_usize;
    for sightings in of.into_values() {
        let seen = sightings.len();
        let measured_in: HashSet<LevelKey> = sightings.iter().map(|s| s.key.clone()).collect();
        let Some((peak, at_least, kept)) = combined(sightings) else {
            continue;
        };
        let reason = if at_least {
            "the target is brighter in others of its settings, where it clipped"
        } else {
            "the target clipped in it, and in others of its settings not"
        };
        for _ in kept.len()..seen {
            left_out.add(reason.to_owned());
        }
        used = used.saturating_add(kept.len());
        let evidence = Evidence::Measured {
            frames: count(kept.len()),
            at_least,
            documents: kept.into_iter().filter_map(|s| s.document_id).collect(),
        };
        found.extend(measured_in.into_iter().map(|key| {
            let record = HighlightRecord {
                camera_id: camera.camera_id.to_owned(),
                unique_id: camera.unique_id.to_owned(),
                target: key.target.clone(),
                filter: key.filter.clone(),
                mode: key.mode.clone(),
                peak_e_per_s: peak,
                evidence: evidence.clone(),
                made_at,
            };
            (key, record)
        }));
    }
    let in_order = |found: &mut Vec<(LevelKey, HighlightRecord)>| {
        found.sort_by(|(a, _), (b, _)| a.order().cmp(&b.order()));
    };
    // Of panels as bright as each other a mosaic goes by the first.
    in_order(&mut found);
    let mosaics = of_mosaics(&found);
    found.retain(|(key, _)| !mosaics.iter().any(|(mosaic, _)| mosaic == key));
    found.extend(mosaics);
    level(&mut found);
    in_order(&mut found);
    Taken {
        frames: HighlightFrames {
            read: count(frames.len()),
            used: count(used),
            left_out: left_out.0,
        },
        highlights: found.into_iter().map(|(_, record)| record).collect(),
    }
}

/// Give each target the largest of its figures at a filter and binning in
/// all of its modes: a mosaic's panels need not share one.
fn level(found: &mut [(LevelKey, HighlightRecord)]) {
    let of_modes = found.to_vec();
    for (_, record) in found {
        for (_, other) in &of_modes {
            if other.shares_a_figure_with(record) && record.peak_e_per_s < other.peak_e_per_s {
                record.peak_e_per_s = other.peak_e_per_s;
                record.evidence = other.evidence.clone();
            }
        }
    }
}

/// The highlight, mode by mode, of each mosaic whose panels are in `found`:
/// the largest of theirs, and of the frames taken under its own slug.
fn of_mosaics(found: &[(LevelKey, HighlightRecord)]) -> Vec<(LevelKey, HighlightRecord)> {
    let mut mosaics: Vec<(LevelKey, HighlightRecord)> = Vec::new();
    for (key, record) in found {
        let Some((row, _)) = TargetSlug::new(&key.target)
            .ok()
            .and_then(|slug| slug.as_panel())
        else {
            continue;
        };
        let whole = LevelKey {
            target: row.to_string(),
            ..key.clone()
        };
        if !mosaics.iter().any(|(key, _)| *key == whole) {
            mosaics.extend(found.iter().find(|(own, _)| *own == whole).cloned());
        }
        let of_whole = HighlightRecord {
            target: whole.target.clone(),
            ..record.clone()
        };
        match mosaics.iter_mut().find(|(key, _)| *key == whole) {
            Some((_, best)) if best.peak_e_per_s < of_whole.peak_e_per_s => *best = of_whole,
            Some(_) => {}
            None => mosaics.push((whole, of_whole)),
        }
    }
    mosaics
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

/// A highlight as `collect_highlights` answers it: without its frames'
/// ids, which `get_highlights` gives.
#[derive(Debug, Clone, Serialize)]
pub struct CollectedHighlight {
    pub target: String,
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    pub peak_e_per_s: ElectronsPerSecond,
    #[serde(flatten)]
    pub basis: HighlightBasis,
}

impl From<&HighlightRecord> for CollectedHighlight {
    fn from(record: &HighlightRecord) -> Self {
        Self {
            target: record.target.clone(),
            filter: record.filter.clone(),
            mode: record.mode.clone(),
            peak_e_per_s: record.peak_e_per_s,
            basis: record.evidence.basis(),
        }
    }
}

/// The `collect_highlights` result.
#[derive(Debug, Serialize)]
pub struct Collected {
    pub train_id: String,
    pub camera_id: String,
    pub unique_id: String,
    pub frames: HighlightFrames,
    pub highlights: Vec<CollectedHighlight>,
    pub published: bool,
    pub warnings: Vec<String>,
}

/// Take every target's highlight from the train's light frames, keep what
/// is new and publish it.
///
/// # Errors
///
/// [`ExposureModelError`](crate::error::ExposureModelError) for a train
/// without a camera or whose camera has no measured mode, and for a call
/// to `rp` or the store that failed.
pub async fn collect_highlights(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    params: FitParams,
) -> Result<Collected> {
    let train = source.train(&params.train_id).await?;
    let camera_id = camera_of(&params.train_id, &train)?;
    let mut modes = store.current().await?;
    let unique_id = measured_camera(&modes, &camera_id)?;
    modes.retain(|record| record.unique_id == unique_id);
    let frames = all_frames(source, &params).await?;
    let camera = Camera {
        camera_id: &camera_id,
        unique_id: &unique_id,
        has_wheel: train.has_wheel(),
        modes: &modes,
    };
    let taken = take(camera, &frames, Timestamp::now());
    debug!(
        train_id = %params.train_id,
        frames = taken.frames.read,
        highlights = taken.highlights.len(),
        "took the targets' highlights"
    );
    let highlights = taken
        .highlights
        .iter()
        .map(CollectedHighlight::from)
        .collect();
    let (published, warnings) = if taken.highlights.is_empty() {
        (false, Vec::new())
    } else {
        store.put_highlights(taken.highlights).await?;
        publish(source, store, "the highlights were").await
    };
    Ok(Collected {
        train_id: params.train_id,
        camera_id,
        unique_id,
        frames: taken.frames,
        highlights,
        published,
        warnings,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::sky::tests::FakeRp;
    use crate::store::tests::record;

    const MADE_AT: &str = "2026-12-28T12:00:00Z";

    /// A 100 s frame of `target` in L at gain 56 whose highlight stands
    /// `above` ADU over a background of 600.
    fn frame(target: &str, above: f64) -> FrameRecord {
        serde_json::from_value(serde_json::json!({
            "document_id": format!("{target}-{above}"),
            "exposure_started_at": "2026-12-26T03:00:00Z", "exposure_secs": 100.0,
            "target": { "slug": target }, "filter": "L", "binning": "1x1",
            "readout_mode": 1, "readout_mode_name": "High Gain Mode 16BIT",
            "gain": 56, "offset": 30,
            "image_analysis": {
                "background_mean": 600.0,
                "target_highlight": {
                    "peak_adu": 600.0 + above, "clip_level_adu": 60_000.0,
                    "footprint_pixels": 40_000_000_u64, "star_radius_px": 1.4
                }
            }
        }))
        .unwrap()
    }

    fn taken(frames: &[FrameRecord]) -> Taken {
        let modes = [record(56, MADE_AT), record(30, MADE_AT)];
        let camera = Camera {
            camera_id: "main-cam",
            unique_id: "cam-1",
            has_wheel: true,
            modes: &modes,
        };
        take(camera, frames, MADE_AT.parse().unwrap())
    }

    fn evidence(record: &HighlightRecord) -> (u32, bool, &[String]) {
        match &record.evidence {
            Evidence::Measured {
                frames,
                at_least,
                documents,
            } => (*frames, *at_least, documents),
            Evidence::Catalogue { .. } => panic!("{record:?} is no measurement"),
        }
    }

    #[test]
    fn a_peak_over_its_background_becomes_electrons_a_second() {
        let taken = taken(&[frame("m31", 1000.0)]);
        let highlight = &taken.highlights[0];
        assert!((highlight.peak_e_per_s.get() - 3.37).abs() < 1e-9);
        assert_eq!(
            evidence(highlight),
            (1, false, ["m31-1000".to_owned()].as_slice())
        );
        assert_eq!((taken.frames.read, taken.frames.used), (1, 1));
    }

    #[test]
    fn a_good_frames_peak_stands_for_the_target() {
        // Ten frames: the ninth by brightness is the 90th percentile.
        let frames: Vec<_> = (1..=10)
            .map(|step| frame("m31", 100.0 * f64::from(step)))
            .collect();
        let peak = taken(&frames).highlights[0].peak_e_per_s.get();
        assert!((peak - 900.0 * 0.337 / 100.0).abs() < 1e-9, "{peak}");
    }

    #[test]
    fn frames_that_all_clipped_give_the_most_they_prove() {
        let mut shorter = frame("m31", 59_500.0);
        shorter.exposure_secs = Some(50.0);
        let all = taken(&[frame("m31", 59_500.0), shorter]);
        let (frames, at_least, _) = evidence(&all.highlights[0]);
        assert_eq!((frames, at_least), (2, true));
        // The well of 21,900 e⁻ filled in 50 s.
        let peak = all.highlights[0].peak_e_per_s.get();
        assert!((peak - 438.0).abs() < 1e-6, "{peak}");
    }

    #[test]
    fn the_end_of_the_usable_well_clips_below_the_cameras_clip_level() {
        let mut full = frame("m31", 65_000.0);
        let analysis = full.image_analysis.as_mut().unwrap();
        analysis.target_highlight.as_mut().unwrap().clip_level_adu = None;
        assert!(evidence(&taken(&[full]).highlights[0]).1);
    }

    #[test]
    fn a_frame_that_does_not_count_is_left_out_with_its_reason() {
        type Change = fn(&mut FrameRecord);
        let cases: [(Change, &str); 6] = [
            (|f| f.target = None, "it names no target"),
            (|f| f.image_analysis = None, "rp measured no target highlight"),
            (
                |f| f.image_analysis.as_mut().unwrap().target_highlight = None,
                "rp measured no target highlight",
            ),
            (
                |f| f.image_analysis.as_mut().unwrap().background_mean = None,
                "rp measured no background",
            ),
            (
                |f| f.gain = Some(7),
                "no measured camera mode at 1x1, readout mode High Gain Mode 16BIT, gain 7, offset 30",
            ),
            (
                |f| f.image_analysis.as_mut().unwrap().background_mean = Some(2000.0),
                "its highlight was not above its background",
            ),
        ];
        for (change, reason) in cases {
            let mut bad = frame("m31", 1000.0);
            change(&mut bad);
            let taken = taken(&[bad]);
            assert_eq!(taken.highlights, []);
            assert_eq!(taken.frames.left_out[0].reason, reason);
        }
    }

    #[test]
    fn a_mosaic_has_the_largest_of_its_panels() {
        let taken = taken(&[
            frame("m31--p1", 100.0),
            frame("m31--p2", 900.0),
            frame("m31--p3", 300.0),
        ]);
        let found: Vec<_> = taken
            .highlights
            .iter()
            .map(|h| (h.target.as_str(), (h.peak_e_per_s.get() * 100.0).round()))
            .collect();
        assert_eq!(
            found,
            [
                ("m31", 303.0),
                ("m31--p1", 34.0),
                ("m31--p2", 303.0),
                ("m31--p3", 101.0)
            ]
        );
    }

    /// `frame`, with its highlight record changed.
    fn with(mut frame: FrameRecord, field: &str, value: serde_json::Value) -> FrameRecord {
        let analysis = frame.image_analysis.as_mut().unwrap();
        let mut highlight = serde_json::json!({
            "peak_adu": analysis.target_highlight.as_ref().unwrap().peak_adu,
            "clip_level_adu": 60_000.0, "footprint_pixels": 40_000_000, "star_radius_px": 1.4
        });
        highlight[field] = value;
        analysis.target_highlight = serde_json::from_value(highlight).unwrap();
        frame
    }

    /// Without the width of a star the peak may be a star's: the target is no
    /// brighter, and how much dimmer nothing says.
    #[test]
    fn a_frame_that_tells_no_star_from_the_target_does_not_measure_it() {
        let unsure = with(
            frame("ngc-7000", 40_000.0),
            "star_radius_px",
            serde_json::Value::Null,
        );
        let taken = taken(&[unsure, frame("ngc-7000", 1000.0)]);
        assert_eq!(evidence(&taken.highlights[0]).2, ["ngc-7000-1000"]);
        assert_eq!(
            taken.frames.left_out[0].reason,
            "no star could be told from its target, so its highlight may be a star's"
        );
    }

    /// Where pixels fill before the converter does, a clipped core stops a
    /// little short of the clip level.
    #[test]
    fn a_peak_just_under_the_end_of_the_well_is_clipped() {
        assert!(evidence(&taken(&[frame("m42", 57_000.0)]).highlights[0]).1);
        assert!(!evidence(&taken(&[frame("m42", 50_000.0)]).highlights[0]).1);
    }

    /// A few pixels past the well are the core of a peak that is bright
    /// itself, and a star's rest beside a dim one.
    #[test]
    fn a_core_narrower_than_the_median_clips_by_its_pixels() {
        for (above, clips) in [(35_000.0, true), (6400.0, false)] {
            let nine = with(frame("m31", above), "pixels_at_usable_well", 9.into());
            assert_eq!(evidence(&taken(&[nine]).highlights[0]).1, clips);
        }
    }

    /// Frames of a mosaic under its own slug are one more look at it.
    #[test]
    fn a_mosaics_own_frames_count_beside_its_panels() {
        for (own, panel, document) in [(100.0, 900.0, "m31--p2-900"), (900.0, 100.0, "m31-900")] {
            let taken = taken(&[frame("m31", own), frame("m31--p2", panel)]);
            let targets: Vec<_> = taken.highlights.iter().map(|h| &*h.target).collect();
            assert_eq!(targets, ["m31", "m31--p2"]);
            assert_eq!(evidence(&taken.highlights[0]).2, [document]);
        }
    }

    /// 40 clear frames of a core of 400 e⁻/s clip at 300 s, and two through
    /// cloud do not.
    #[test]
    fn dim_frames_do_not_hide_what_clipped_ones_prove() {
        let long = |above: f64| {
            let mut frame = frame("m42", above);
            frame.exposure_secs = Some(300.0);
            frame
        };
        let mut frames = vec![long(64_900.0); 40];
        frames.extend([long(26_700.0), long(26_700.0)]);
        let taken = taken(&frames);
        let highlight = &taken.highlights[0];
        assert!((highlight.peak_e_per_s.get() - 73.0).abs() < 0.1);
        assert_eq!((evidence(highlight).0, evidence(highlight).1), (40, true));
        assert_eq!(taken.frames.left_out[0].frames, 2);
    }

    /// A longer sub clips at a rate a shorter one measures whole, and one
    /// frame of many with a satellite on the core proves nothing.
    #[test]
    fn a_measured_peak_stands_beside_clipped_frames_that_do_not_contradict_it() {
        let mut long = frame("m31", 59_500.0);
        long.exposure_secs = Some(600.0);
        let mut frames = vec![frame("m31", 40_000.0); 2];
        frames.extend(vec![long; 30]);
        assert!(!evidence(&taken(&frames).highlights[0]).1);

        let mut frames = vec![frame("m31", 1000.0); 20];
        frames.push(frame("m31", 59_500.0));
        let taken = taken(&frames);
        assert_eq!(evidence(&taken.highlights[0]).0, 20);
        assert_eq!(taken.frames.left_out[0].frames, 1);
        assert!(taken.frames.left_out[0].reason.contains("clipped"));
    }

    /// 60 frames of 2 minutes of a nebula of 1 e⁻/s, and 50 of 100 ms, where
    /// the largest of so many medians is read noise.
    #[test]
    fn a_frame_too_short_to_show_the_target_says_nothing_of_it() {
        let shot = |secs: f64, electrons: f64| {
            let mut frame = frame("sh2-240", electrons / 0.337);
            frame.exposure_secs = Some(secs);
            let sky = 0.2 * secs / 0.337;
            let analysis = frame.image_analysis.as_mut().unwrap();
            analysis.background_mean = Some(487.0 + sky);
            let highlight = analysis.target_highlight.as_mut().unwrap();
            highlight.peak_adu = Some(487.0 + sky + electrons / 0.337);
            frame
        };
        let mut frames = vec![shot(120.0, 120.0); 60];
        frames.extend(vec![shot(0.1, 1.6); 50]);
        let taken = taken(&frames);
        let peak = taken.highlights[0].peak_e_per_s.get();
        assert!((peak - 1.0).abs() < 1e-6, "{peak}");
        assert_eq!(taken.frames.left_out[0].frames, 50);
    }

    /// `frame` in another mode of the camera, as bright.
    fn at_gain_30(mut frame: FrameRecord) -> FrameRecord {
        frame.gain = Some(30);
        frame.document_id = frame.document_id.map(|id| format!("{id}-30"));
        frame
    }

    /// 200 frames in one mode, and a single one in another with a satellite
    /// on the core.
    #[test]
    fn one_bad_frame_in_a_rare_mode_does_not_set_the_highlight() {
        let mut frames = vec![frame("m31", 1000.0); 200];
        frames.push(at_gain_30(frame("m31", 9000.0)));
        let taken = taken(&frames);
        let found: Vec<_> = taken.highlights.iter().map(|h| h.mode.gain).collect();
        assert_eq!(found, [Some(30), Some(56)]);
        for highlight in &taken.highlights {
            let peak = highlight.peak_e_per_s.get();
            assert!((peak - 3.37).abs() < 1e-9, "{peak}");
            // The figure rests on the frames of both.
            assert_eq!(evidence(highlight).0, 201);
        }
        assert_eq!(taken.frames.used, 201);
    }

    /// Frames at another binning collect another peak.
    #[test]
    fn each_binning_has_a_figure_of_its_own() {
        let mut modes = [record(56, MADE_AT), record(56, MADE_AT)];
        modes[1].binning = rp_vocabulary::Binning { x: 2, y: 2 };
        let camera = Camera {
            camera_id: "main-cam",
            unique_id: "cam-1",
            has_wheel: true,
            modes: &modes,
        };
        let mut binned = frame("m31", 4000.0);
        binned.binning = Some(modes[1].binning);
        let frames = [frame("m31", 1000.0), binned];
        let taken = take(camera, &frames, MADE_AT.parse().unwrap());
        let peaks: Vec<_> = taken
            .highlights
            .iter()
            .map(|h| (h.peak_e_per_s.get() * 100.0).round())
            .collect();
        assert_eq!(peaks, [337.0, 1348.0]);
    }

    /// A mosaic's figure is one for the modes of all its panels.
    #[test]
    fn a_mosaics_brightest_panel_counts_in_the_modes_of_the_others() {
        let frames = [frame("m31--p1", 100.0), at_gain_30(frame("m31--p2", 900.0))];
        let taken = taken(&frames);
        let of = |target: &str| -> Vec<_> {
            let own = taken.highlights.iter().filter(|h| h.target == target);
            own.map(|h| (h.mode.gain, evidence(h).2.to_vec())).collect()
        };
        let bright = vec!["m31--p2-900-30".to_owned()];
        assert_eq!(
            of("m31"),
            [(Some(30), bright.clone()), (Some(56), bright.clone())]
        );
        assert_eq!(of("m31--p2"), [(Some(30), bright)]);
        assert_eq!(of("m31--p1").len(), 1);
    }

    /// Two panels that clipped alike give the mosaic one figure in both of
    /// their modes, from the same frames every time.
    #[test]
    fn panels_as_bright_as_each_other_give_one_figure() {
        let frames: Vec<_> = ["m42--p1", "m42--p2"]
            .into_iter()
            .flat_map(|panel| [frame(panel, 59_500.0), at_gain_30(frame(panel, 59_500.0))])
            .collect();
        for _ in 0..20 {
            let taken = taken(&frames);
            let own = taken.highlights.iter().filter(|h| h.target == "m42");
            let documents: Vec<_> = own.map(|h| evidence(h).2.to_vec()).collect();
            let of_first = ["m42--p1-59500", "m42--p1-59500-30"].map(str::to_owned);
            assert_eq!(documents, [of_first.to_vec(), of_first.to_vec()]);
        }
    }

    /// The first collection reads frames of one mode, the second newer ones
    /// of another alone.
    #[tokio::test]
    async fn an_older_measurement_in_another_mode_does_not_outlive_newer_frames() {
        let store = ExposureModelStore::in_memory();
        for gain in [56, 30] {
            store.put(record(gain, MADE_AT)).await.unwrap();
        }
        let nights = [
            vec![at_gain_30(frame("m31", 9000.0))],
            vec![frame("m31", 1000.0)],
        ];
        for frames in nights {
            let params = FitParams {
                train_id: "main".to_owned(),
                ..FitParams::default()
            };
            let rp = FakeRp::with(frames);
            collect_highlights(&rp, &store, params).await.unwrap();
        }
        let model = store.publication(MADE_AT.parse().unwrap()).await.unwrap();
        for gain in [56, 30] {
            let mode = record(gain, MADE_AT).mode_key();
            let highlight = model.highlight("cam-1", "m31", Some("L"), &mode).unwrap();
            let peak = highlight.peak_e_per_s.get();
            assert!((peak - 3.37).abs() < 1e-9, "{peak}");
        }
        assert_eq!(store.highlights().await.unwrap().len(), 2);
    }

    async fn collected(frames: Vec<FrameRecord>, publishes: bool) -> (Collected, usize, usize) {
        let store = ExposureModelStore::in_memory();
        store.put(record(56, MADE_AT)).await.unwrap();
        let mut rp = FakeRp::with(frames);
        rp.publishes = publishes;
        let params = FitParams {
            train_id: "main".to_owned(),
            ..FitParams::default()
        };
        let collected = collect_highlights(&rp, &store, params).await.unwrap();
        let kept = store.highlights().await.unwrap().len();
        let published = rp.published.lock().unwrap().len();
        (collected, kept, published)
    }

    #[tokio::test]
    async fn what_is_collected_is_kept_and_published() {
        let (collected, kept, published) = collected(vec![frame("m31", 1000.0)], true).await;
        assert_eq!((collected.highlights.len(), kept, published), (1, 1, 1));
        assert!(collected.published);
    }

    #[tokio::test]
    async fn highlights_rp_does_not_take_are_kept_and_say_so() {
        let (collected, kept, _) = collected(vec![frame("m31", 1000.0)], false).await;
        assert_eq!((collected.published, kept), (false, 1));
        assert_eq!(
            collected.warnings,
            ["the highlights were not published: rp said no"]
        );
    }

    #[tokio::test]
    async fn frames_without_a_highlight_publish_nothing() {
        let (collected, kept, published) = collected(Vec::new(), true).await;
        assert_eq!((collected.published, kept, published), (false, 0, 0));
        assert_eq!(collected.warnings, Vec::<String>::new());
    }
}
