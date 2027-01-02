//! `score_frames` (docs/services/exposure-model.md § The scored record).
//!
//! It holds each light frame against the predictions that stood when it was taken,
//! and what was known of each target against its first frames.
//!
//! Everything here is arithmetic on what `rp` recorded and the store
//! keeps. Nothing moves and nothing is published.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use jiff::civil::Date;
use jiff::Timestamp;
use rp_catalog::FieldStar;
use rp_ephemeris::{ErfarsEphemeris, IcrsCoord};
use rp_exposure_model::{ElectronsPerSecond, ExposureModel, SwampFactor};
use rp_targets::TargetSlug;
use rp_vocabulary::Binning;
use serde::Serialize;
use tracing::debug;

use crate::advice::{dark_level, is_of, ladder, typical_sky};
use crate::cloud;
use crate::config::{CloudLimits, Grading, Recommend, Sky};
use crate::error::{ExposureModelError, Result};
use crate::flux::{self, FluxScale, StarPeaks, TargetKind};
use crate::highlights::{self, Camera, Evidence, HighlightRecord};
use crate::recommend::{choose, Candidate, Choice};
use crate::record::{
    ratio, ByCatalogue, ChosenRung, FirstFrames, FirstMeasured, FrameScore, HighlightReading,
    HighlightScore, Judgement, MeasuredBefore, MeasuredKind, RecommendationRecord,
    RecommendedSkyScore, RecommendedStars, SkyKind, SkyScore, StarsKind, StarsScore, TakenSub,
};
use crate::sky::{
    self, all_frames, camera_of, count, in_filter, measured_at, measured_camera, position, site_of,
    subject, FilterFit, FitParams, FrameRecord, LeftOut, LevelKey, Screen, SkyFitRecord, SkySource,
    SkyTrain, Tally, TargetRow, TrainOptics,
};
use crate::store::{CameraModeRecord, ExposureModelStore};

/// How far a frame's exposure may be from the recommended sub, in seconds,
/// and still be it.
const SAME_SUB: f64 = 0.01;

/// What became of the frames read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ScoredFrames {
    pub read: u32,
    /// Those that name their target, filter and mode, which the record
    /// holds.
    pub kept: u32,
    /// Of them, those it did not hold before.
    pub new: u32,
    /// Those passed over, because the record has their sky and only new
    /// frames were asked for.
    pub held: u32,
    /// Those held back until they have a grade.
    pub ungraded: u32,
}

/// What became of the frames in one of the scores.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ScoredPart {
    pub scored: u32,
    pub left_out: Vec<LeftOut>,
}

/// What became of the frames in the score of the sky.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ScoredSky {
    #[serde(flatten)]
    pub part: ScoredPart,
    /// Of the scored ones, those older than the fit they are held against.
    pub in_sample: u32,
}

/// The `score_frames` result.
#[derive(Debug, Clone, Serialize)]
pub struct Scored {
    pub train_id: String,
    pub camera_id: String,
    pub unique_id: String,
    pub frames: ScoredFrames,
    pub sky: ScoredSky,
    pub highlights: ScoredPart,
    pub stars: ScoredPart,
    /// The targets, each in a filter and binning, whose first frames were
    /// held against what was known of them.
    pub first_frames: u32,
    pub warnings: Vec<String>,
}

/// The slug of the target-store row a frame's target is of.
fn row_of(slug: &str) -> String {
    TargetSlug::new(slug)
        .ok()
        .and_then(|slug| slug.as_panel())
        .map_or_else(|| slug.to_owned(), |(row, _)| row.to_string())
}

// ---------------------------------------------------------------------------
// What stood when
// ---------------------------------------------------------------------------

/// One sky fit, and what is read of it.
struct Fit {
    record: SkyFitRecord,
    /// The document that carried it, its sky alone.
    model: ExposureModel,
    scales: Vec<FluxScale>,
}

impl Fit {
    fn of(record: SkyFitRecord, optics: &TrainOptics) -> Self {
        let mut model = ExposureModel {
            fitted_at: record.fitted_at,
            camera_modes: Vec::new(),
            sky_filters: Vec::new(),
            typical_dark_levels: Vec::new(),
            target_dark_levels: Vec::new(),
            target_highlights: Vec::new(),
        };
        record.publish_in(&mut model);
        let scales = optics
            .pixel_scale_arcsec
            .map_or_else(Vec::new, |scale| flux::flux_scales(&record, scale));
        Self {
            record,
            model,
            scales,
        }
    }

    fn filter(&self, filter: Option<&str>) -> Option<&FilterFit> {
        self.record
            .filters
            .iter()
            .find(|fit| fit.filter.as_deref() == filter)
    }
}

/// An estimate of a target: what the pixel would collect, and whether it
/// had been given by then.
#[derive(Debug, Clone, Copy)]
struct Estimated {
    peak: ElectronsPerSecond,
    given: bool,
}

/// What a target is imaged as: its row, its filter and its binning.
type Imaged = (String, Option<String>, (u8, u8));

/// What the record keeps of a target the catalogue described: its kind and
/// its estimate.
type Described = (TargetKind, Option<ElectronsPerSecond>);

/// The catalogue stars in the field of each slug's last frame, and its
/// centre.
type Fields = HashMap<String, (IcrsCoord, Vec<FieldStar>)>;

/// Everything frames are scored against.
struct Scorer {
    camera_id: String,
    unique_id: String,
    train: SkyTrain,
    /// The camera's newest measurement at each of its settings.
    modes: Vec<CameraModeRecord>,
    optics: TrainOptics,
    ladder: Vec<Duration>,
    swamp_target: SwampFactor,
    /// The camera's fits, the oldest first.
    fits: Vec<Fit>,
    /// The camera's highlights, the newest first.
    highlights: Vec<HighlightRecord>,
    /// The camera's recommendations, the newest first.
    recommendations: Vec<RecommendationRecord>,
    /// The targets' rows, by their own slug, where `rp` has one.
    rows: HashMap<String, TargetRow>,
    /// What the record holds of the targets, for those whose row is gone.
    described: HashMap<Imaged, Described>,
}

impl Scorer {
    /// The newest fit that stood at `at`, whether it holds `filter` or not.
    /// Where none did, the first one that was asked to read `night` and
    /// holds `filter`, or that read it at all while none does. The flag says
    /// that the fit is later than `at`.
    fn fit_at(&self, filter: Option<&str>, (at, night): (Timestamp, Date)) -> Option<(&Fit, bool)> {
        self.fits
            .iter()
            .rev()
            .find(|fit| fit.record.fitted_at <= at)
            .map(|fit| (fit, false))
            .or_else(|| {
                let mut covering = self.fits.iter().filter(|fit| fit.record.covers(night));
                let first = covering.clone().next();
                covering
                    .find(|fit| fit.filter(filter).is_some())
                    .or(first)
                    .map(|fit| (fit, true))
            })
    }

    /// The recommendation that stood at `at` for the target and filter of
    /// `key`, when it is of the mode too.
    fn recommended_at(&self, key: &LevelKey, at: Timestamp) -> Option<&RecommendationRecord> {
        self.recommendations
            .iter()
            .find(|one| {
                one.made_at <= at && is_of(&key.target, &one.target) && one.filter == key.filter
            })
            .filter(|one| one.mode == key.mode)
    }

    /// The recommendation that stood at `at` for frames of `key`, when it
    /// is of their exposure.
    fn recommended_sub_at(
        &self,
        key: &LevelKey,
        at: Timestamp,
        exposure_secs: f64,
    ) -> Option<&RecommendationRecord> {
        self.recommended_at(key, at)
            .filter(|one| (one.sub.as_secs_f64() - exposure_secs).abs() < SAME_SUB)
    }

    /// The highlight measured before `at` that `rp` and a recommendation go
    /// by.
    fn measured_before(&self, key: &LevelKey, at: Timestamp) -> Option<MeasuredBefore> {
        let stood = || {
            self.highlights.iter().filter(|record| {
                record.made_at <= at
                    && record.target == key.target
                    && record.filter == key.filter
                    && record.mode.binning == key.mode.binning
                    && matches!(record.evidence, Evidence::Measured { .. })
            })
        };
        let newest = stood().next()?;
        // One figure stands under each mode the target had frames in.
        let has_own = stood().any(|one| one.mode == key.mode && one.says_the_same(newest));
        Some(MeasuredBefore {
            predicted_e_per_s: newest.peak_e_per_s,
            kind: if has_own {
                MeasuredKind::Measured
            } else {
                MeasuredKind::MeasuredInAnotherMode
            },
            at_least: matches!(newest.evidence, Evidence::Measured { at_least: true, .. }),
            made_at: newest.made_at,
        })
    }

    /// The catalogue's estimate of the target `row`: the one that stood at
    /// `at`, else the one the fit of then gives.
    fn estimated(
        &self,
        row: &str,
        filter: Option<&str>,
        binning: Binning,
        (at, night): (Timestamp, Date),
    ) -> Option<Estimated> {
        let given = self.highlights.iter().find(|record| {
            record.made_at <= at
                && record.target == row
                && record.filter.as_deref() == filter
                && record.mode.binning == binning
                && matches!(record.evidence, Evidence::Catalogue { .. })
        });
        if let Some(record) = given {
            return Some(Estimated {
                peak: record.peak_e_per_s,
                given: true,
            });
        }
        let Some(target) = self.rows.get(row) else {
            let (_, estimate) = self.described(row, filter, binning)?;
            return estimate.map(|peak| Estimated { peak, given: false });
        };
        let (fit, _) = self.fit_at(filter, (at, night))?;
        let (peak, _) = flux::estimate(
            target,
            filter,
            &fit.scales,
            self.optics.pixel_scale_arcsec?,
            fit.filter(filter)?.typical_hfr_px,
            binning,
        )?;
        Some(Estimated { peak, given: false })
    }

    /// What the catalogue says the target `row` is, or said while there was
    /// a row.
    fn kind_of(&self, row: &str, filter: Option<&str>, binning: Binning) -> TargetKind {
        self.rows.get(row).map_or_else(
            || {
                self.described(row, filter, binning)
                    .map_or(TargetKind::Other, |(kind, _)| kind)
            },
            |row| TargetKind::of(row.object_type.as_deref()),
        )
    }

    fn described(&self, row: &str, filter: Option<&str>, binning: Binning) -> Option<Described> {
        let imaged = (
            row.to_owned(),
            filter.map(str::to_owned),
            (binning.x, binning.y),
        );
        self.described.get(&imaged).copied()
    }

    /// `score`, with what its `earlier` one says by the catalogue where the
    /// target's row is gone.
    fn as_described(&self, mut score: FrameScore, earlier: Option<&FrameScore>) -> FrameScore {
        let Some(earlier) = earlier.filter(|_| !self.rows.contains_key(&row_of(&score.target)))
        else {
            return score;
        };
        if let (HighlightReading::Seen(now), Some(before)) =
            (&mut score.highlight, earlier.highlight.seen())
        {
            now.catalogue = before.catalogue.clone().or_else(|| now.catalogue.take());
        }
        score.stars = earlier.stars.clone().or(score.stars);
        score
    }
}

// ---------------------------------------------------------------------------
// A frame
// ---------------------------------------------------------------------------

/// Why frames have no score, sort by sort.
#[derive(Debug, Default)]
struct Tallies {
    sky: Tally,
    highlights: Tally,
    stars: Tally,
}

impl Tallies {
    fn add_to_all(&mut self, reason: &str) {
        for tally in [&mut self.sky, &mut self.highlights, &mut self.stars] {
            tally.add(reason.to_owned());
        }
    }
}

impl Scorer {
    /// What `seen` of a frame's sky is against the fit that stood at `at`.
    fn sky(
        &self,
        seen: &sky::Sighting,
        (at, night): (Timestamp, Date),
    ) -> std::result::Result<SkyScore, String> {
        let key = &seen.key;
        let filter = key.filter.as_deref();
        let (fit, in_sample) = self
            .fit_at(filter, (at, night))
            .ok_or(if self.fits.is_empty() {
                "the camera has no sky fit"
            } else {
                "no sky fit covers its night"
            })?;
        let level = dark_level(&fit.model, &self.unique_id, &key.target, filter, &key.mode);
        let (Some(sky), Some(level)) = (fit.model.filter_sky(&self.unique_id, filter), level)
        else {
            return Err(format!(
                "the sky fit has no dark level{}",
                in_filter(filter)
            ));
        };
        let dark = ElectronsPerSecond::try_from(level.e_per_s).map_err(|e| e.to_string())?;
        let rate = sky
            .rate(dark, key.mode.binning, &seen.geometry)
            .map_err(|e| e.to_string())?;
        Ok(SkyScore {
            measured_e_per_s: seen.rate,
            predicted_e_per_s: rate.total,
            moonlight_e_per_s: rate.moonlight,
            airmass: seen.geometry.airmass().get(),
            kind: SkyKind::of(level.basis, level.mode != key.mode),
            fitted_at: fit.record.fitted_at,
            in_sample,
        })
    }

    fn highlight(
        &self,
        seen: &highlights::Sighting,
        clear: bool,
        at: (Timestamp, Date),
    ) -> HighlightScore {
        let key = &seen.key;
        let row = row_of(&key.target);
        let (filter, binning) = (key.filter.as_deref(), key.mode.binning);
        // The estimate is of the whole target, which one panel need not
        // hold the brightest region of.
        let catalogue = (row == key.target)
            .then(|| self.estimated(&row, filter, binning, at))
            .flatten()
            .map(|estimated| ByCatalogue {
                predicted_e_per_s: estimated.peak,
                kind: self.kind_of(&row, filter, binning),
                given: estimated.given,
            });
        HighlightScore {
            measured_e_per_s: seen.peak,
            proven_e_per_s: seen.proven,
            clipped: seen.clipped,
            clear,
            measured_before: self.measured_before(key, at.0),
            catalogue,
        }
    }

    /// The stars the target's own frames clip in this mode and sub, by the
    /// recommendation that stood; `None` for a mosaic, whose recommendation
    /// is of the panel with the most.
    fn stars_recommended(
        &self,
        key: &LevelKey,
        at: Timestamp,
        exposure_secs: f64,
    ) -> Option<RecommendedStars> {
        let is_whole = row_of(&key.target) == key.target
            && self
                .rows
                .get(&key.target)
                .is_none_or(|row| row.mosaic.is_none());
        self.recommended_sub_at(key, at, exposure_secs)
            .filter(|_| is_whole)?
            .stars
            .filter(|stars| stars.kind == StarsKind::Measured)
    }

    /// The stars `frame` clipped against those the target's earlier frames
    /// did, or against the catalogue's that clip under the predicted `sky`.
    fn stars(
        &self,
        frame: &FrameRecord,
        key: &LevelKey,
        (exposure_secs, night): (f64, Date),
        sky: Option<ElectronsPerSecond>,
        fields: &mut Fields,
    ) -> std::result::Result<StarsScore, String> {
        let at = frame.exposure_started_at;
        let analysis = frame.image_analysis.as_ref();
        let counted = analysis
            .and_then(|analysis| analysis.saturated_star_count)
            .ok_or("rp counted no clipped stars")?;
        if let Some(stars) = self.stars_recommended(key, at, exposure_secs) {
            return Ok(StarsScore {
                counted,
                predicted: stars.clipped_per_frame,
                kind: stars.kind,
            });
        }
        let sky = sky.ok_or("no sky was predicted for it")?;
        let peaks = self
            .fit_at(key.filter.as_deref(), (at, night))
            .and_then(|(fit, _)| Self::star_peaks(fit, key))
            .ok_or_else(|| {
                format!(
                    "how bright a star is{} is not known",
                    in_filter(key.filter.as_deref())
                )
            })?;
        let mode = measured_at(&self.modes, &key.mode)?;
        // The level rp counts a star at, which can lie past the usable well.
        let clip_adu = analysis
            .and_then(|analysis| analysis.target_highlight.as_ref()?.clip_level_adu)
            .unwrap_or_else(|| f64::from(mode.max_adu));
        let clip_e = (clip_adu - mode.bias_adu.get()) * mode.conversion_gain_e_per_adu.get();
        let limit = clip_e / exposure_secs - sky.get();
        let clipping = self
            .stars_about(frame, &key.target, fields)
            .ok_or("the stars in its field are not known")?
            .iter()
            .filter(|star| peaks.of(star.magnitude) > limit)
            .count();
        Ok(StarsScore {
            counted,
            predicted: count(clipping),
            kind: StarsKind::Catalogue,
        })
    }

    fn star_peaks(fit: &Fit, key: &LevelKey) -> Option<StarPeaks> {
        let filter = key.filter.as_deref();
        let flux = fit
            .scales
            .iter()
            .find(|flux| flux.filter.as_deref() == filter)?;
        let hfr = fit.filter(filter)?.typical_hfr_px?;
        Some(StarPeaks::new(flux, hfr, key.mode.binning))
    }

    /// The catalogue stars in the framed field of `frame`'s target, found
    /// anew when its centre is another than the last one's.
    fn stars_about<'a>(
        &self,
        frame: &FrameRecord,
        target: &str,
        fields: &'a mut Fields,
    ) -> Option<&'a [FieldStar]> {
        let centre = position(frame.target.as_ref()?, frame.pointing)?;
        let is_known = fields.get(target).is_some_and(|(last, _)| *last == centre);
        if !is_known {
            let row = self.rows.get(&row_of(target));
            let own = row.and_then(|row| row.position_angle_degrees);
            let angle = self.train.frame_angle(own, &self.optics);
            let stars = flux::stars_in(centre, self.optics.field_of_view_degrees?, angle);
            fields.insert(target.to_owned(), (centre, stars));
        }
        fields.get(target).map(|(_, stars)| stars.as_slice())
    }

    /// Everything there is to score of `frame`; `None` for one the record
    /// has no place for.
    fn score(
        &self,
        screen: &Screen<'_>,
        frame: &FrameRecord,
        tallies: &mut Tallies,
        fields: &mut Fields,
    ) -> Option<FrameScore> {
        let (Some(document_id), Some(night)) = (&frame.document_id, frame.night) else {
            tallies.add_to_all("it records no document id or night");
            return None;
        };
        let (key, exposure) = match subject(frame, self.train.has_wheel()) {
            Ok(subject) => subject,
            Err(reason) => {
                tallies.add_to_all(&reason);
                return None;
            }
        };
        let exposure_secs = exposure.as_secs_f64();
        let at = frame.exposure_started_at;
        let seen = screen.read(frame);
        let recommended_sky = seen.as_ref().ok().and_then(|seen| {
            let one = self.recommended_at(&key, at)?;
            Some(RecommendedSkyScore {
                measured_e_per_s: seen.rate,
                predicted_e_per_s: one.sky_e_per_s,
                kind: one.sky_kind,
                made_at: one.made_at,
            })
        });
        let sky = seen
            .and_then(|seen| self.sky(&seen, (at, night)))
            .map_err(|reason| tallies.sky.add(reason))
            .ok();
        let camera = Camera {
            camera_id: &self.camera_id,
            unique_id: &self.unique_id,
            has_wheel: self.train.has_wheel(),
            modes: &self.modes,
        };
        let fair = screen.is_fair(frame);
        let highlight = highlights::sighting(camera, frame)
            .map(|seen| self.highlight(&seen, fair.is_ok(), (at, night)))
            .map_or_else(
                |reason| {
                    tallies.highlights.add(reason.clone());
                    HighlightReading::LeftOut(reason)
                },
                HighlightReading::Seen,
            );
        let predicted = sky.as_ref().map(|sky| sky.predicted_e_per_s);
        let stars = fair
            .and_then(|()| self.stars(frame, &key, (exposure_secs, night), predicted, fields))
            .map_err(|reason| tallies.stars.add(reason))
            .ok();
        Some(FrameScore {
            camera_id: self.camera_id.clone(),
            unique_id: self.unique_id.clone(),
            document_id: document_id.clone(),
            night,
            exposure_started_at: at,
            exposure_secs,
            target: key.target,
            filter: key.filter,
            mode: key.mode,
            sky,
            recommended_sky,
            highlight,
            stars,
        })
    }
}

// ---------------------------------------------------------------------------
// The first frames
// ---------------------------------------------------------------------------

fn key_of(score: &FrameScore) -> LevelKey {
    LevelKey {
        target: score.target.clone(),
        filter: score.filter.clone(),
        mode: score.mode.clone(),
    }
}

/// The frames of the earliest night among `scores`, and that night.
fn first_night<'a>(scores: &[&'a FrameScore]) -> Option<(Date, Vec<&'a FrameScore>)> {
    let night = scores.iter().map(|score| score.night).min()?;
    let frames = scores
        .iter()
        .copied()
        .filter(|score| score.night == night)
        .collect();
    Some((night, frames))
}

/// The highlight of a target, or the largest of its panels', on the first
/// night of `scores` that measured one. They are all of one target, filter
/// and binning.
fn first_measured(scores: &[&FrameScore]) -> Option<FirstMeasured> {
    let seen: Vec<&FrameScore> = scores
        .iter()
        .copied()
        .filter(|score| score.highlight.seen().is_some_and(HighlightScore::tells))
        .collect();
    let (night, frames) = first_night(&seen)?;
    let mut panels: BTreeMap<&str, Vec<highlights::Sighting>> = BTreeMap::new();
    for score in frames {
        let Some(seen) = score.highlight.seen() else {
            continue;
        };
        panels
            .entry(&score.target)
            .or_default()
            .push(highlights::Sighting {
                key: key_of(score),
                peak: seen.measured_e_per_s,
                proven: seen.proven_e_per_s,
                clipped: seen.clipped,
                document_id: None,
            });
    }
    let (e_per_s, at_least, kept) = panels
        .into_values()
        .filter_map(highlights::combined)
        .max_by(|(a, ..), (b, ..)| a.get().total_cmp(&b.get()))?;
    Some(FirstMeasured {
        night,
        e_per_s,
        frames: count(kept.len()),
        at_least,
    })
}

fn imaged(score: &FrameScore) -> Imaged {
    let binning = score.mode.binning;
    (
        row_of(&score.target),
        score.filter.clone(),
        (binning.x, binning.y),
    )
}

impl Scorer {
    /// What was known of each target in `scores` against its first frames.
    fn first_frames(&self, scores: &BTreeMap<String, FrameScore>) -> Result<Vec<FirstFrames>> {
        let mut of: BTreeMap<Imaged, Vec<&FrameScore>> = BTreeMap::new();
        for score in scores.values() {
            of.entry(imaged(score)).or_default().push(score);
        }
        let mut compared = Vec::new();
        for ((row, filter, (x, y)), scores) in of {
            let Some((night, frames)) = first_night(&scores) else {
                continue;
            };
            let Some(at) = frames.iter().map(|score| score.exposure_started_at).min() else {
                continue;
            };
            let binning = Binning { x, y };
            let measured = first_measured(&scores);
            let estimated = self
                .estimated(&row, filter.as_deref(), binning, (at, night))
                .map(|estimated| estimated.peak);
            let judgement = match &measured {
                Some(first) => {
                    let imaged = (row.as_str(), filter.as_deref(), binning);
                    self.judge(imaged, (at, night), first.e_per_s, estimated)?
                }
                None => None,
            };
            compared.push(FirstFrames {
                camera_id: self.camera_id.clone(),
                unique_id: self.unique_id.clone(),
                kind: self.kind_of(&row, filter.as_deref(), binning),
                target: row,
                filter,
                binning,
                night,
                subs: self.subs(&frames),
                ratio: measured
                    .as_ref()
                    .zip(estimated)
                    .and_then(|(first, peak)| ratio(first.e_per_s.get(), peak.get())),
                measured,
                estimated_e_per_s: estimated,
                judgement,
            });
        }
        Ok(compared)
    }

    /// The subs `frames` were taken with, the most frequent first.
    fn subs(&self, frames: &[&FrameScore]) -> Vec<TakenSub> {
        let mut subs: Vec<TakenSub> = Vec::new();
        for score in frames {
            let at = score.exposure_started_at;
            let sub = Duration::from_secs_f64(score.exposure_secs);
            let seen = score.highlight.seen().filter(|seen| seen.tells());
            let taken = TakenSub {
                mode: score.mode.clone(),
                sub,
                frames: 1,
                seen: u32::from(seen.is_some()),
                clipped: u32::from(seen.is_some_and(|seen| seen.clipped)),
                recommended: self
                    .recommended_sub_at(&key_of(score), at, score.exposure_secs)
                    .is_some(),
            };
            let same = subs.iter_mut().find(|other| {
                other.mode == taken.mode
                    && other.sub == taken.sub
                    && other.recommended == taken.recommended
            });
            match same {
                Some(other) => {
                    other.frames = other.frames.saturating_add(1);
                    other.seen = other.seen.saturating_add(taken.seen);
                    other.clipped = other.clipped.saturating_add(taken.clipped);
                }
                None => subs.push(taken),
            }
        }
        subs.sort_by_key(|sub| std::cmp::Reverse(sub.frames));
        subs
    }

    /// The rung a recommendation at `at` would have chosen before the
    /// `measured` peak was known, beside the one it chooses with it. `None`
    /// without a ladder, or without a sky in every mode.
    fn judge(
        &self,
        (row, filter, binning): (&str, Option<&str>, Binning),
        (at, night): (Timestamp, Date),
        measured: ElectronsPerSecond,
        estimated: Option<ElectronsPerSecond>,
    ) -> Result<Option<Judgement>> {
        let failed = |e: rp_exposure_model::UnitError| ExposureModelError::Workflow(e.to_string());
        let modes: Vec<_> = self
            .modes
            .iter()
            .filter(|record| record.binning == binning)
            .map(CameraModeRecord::published)
            .collect();
        let Some((fit, _)) = self.fit_at(filter, (at, night)) else {
            return Ok(None);
        };
        let sky = fit.model.filter_sky(&self.unique_id, filter);
        let (Some(sky), Some(filter_fit)) = (sky, fit.filter(filter)) else {
            return Ok(None);
        };
        let mut skies = Vec::with_capacity(modes.len());
        for mode in &modes {
            let key = mode.key();
            let Some(level) = dark_level(&fit.model, &self.unique_id, row, filter, &key) else {
                return Ok(None);
            };
            skies.push(
                typical_sky(&level, sky, filter_fit, &key)
                    .map_err(failed)?
                    .e_per_s,
            );
        }
        let with = |peak: Option<ElectronsPerSecond>| -> Vec<Candidate<'_>> {
            modes
                .iter()
                .zip(&skies)
                .map(|(mode, sky)| Candidate {
                    mode,
                    sky: *sky,
                    peak,
                })
                .collect()
        };
        let known = with(Some(measured));
        let chosen = |candidates: &[Candidate<'_>]| {
            choose(candidates, &self.ladder, self.swamp_target).map_err(failed)
        };
        let (Some(unmeasured), Some(knowing)) = (chosen(&with(estimated))?, chosen(&known)?) else {
            return Ok(None);
        };
        // Whether a choice clips the target as it was measured.
        let clips = |choice: &Choice| {
            known
                .get(choice.index)
                .is_some_and(|of| of.mode.well_fill(measured, of.sky, choice.rung.sub) > 1.0)
        };
        let swamps = |choice: &Choice| choice.rung.swamp_factor >= self.swamp_target;
        let rung = |choice: &Choice| {
            known.get(choice.index).map(|of| ChosenRung {
                mode: of.mode.key(),
                sub: choice.rung.sub,
                swamp_factor: choice.rung.swamp_factor,
            })
        };
        let (Some(first_rung), Some(second_rung)) = (rung(&unmeasured), rung(&knowing)) else {
            return Ok(None);
        };
        Ok(Some(Judgement {
            rung_differs: first_rung != second_rung,
            would_clip: clips(&unmeasured) && !clips(&knowing),
            would_miss_swamp: !swamps(&unmeasured) && swamps(&knowing),
            unmeasured: first_rung,
            knowing: second_rung,
        }))
    }
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

/// The rows of the targets `frames` name, by their own slug, and a warning
/// for each `rp` has none of.
async fn rows_of(
    source: &dyn SkySource,
    frames: &[FrameRecord],
) -> Result<(HashMap<String, TargetRow>, Vec<String>)> {
    let slugs: BTreeSet<String> = frames
        .iter()
        .filter_map(|frame| frame.target.as_ref())
        .filter(|target| !target.slug.is_empty())
        .map(|target| row_of(&target.slug))
        .collect();
    let mut rows = HashMap::new();
    let mut warnings = Vec::new();
    for slug in slugs {
        // A name no store holds a row under is not asked for.
        let answer = match TargetSlug::new(&slug) {
            Ok(_) => source.target_row(&slug).await,
            Err(e) => Err(ExposureModelError::UnknownTarget(e.to_string())),
        };
        match answer {
            Ok(row) => {
                rows.insert(slug, row);
            }
            Err(ExposureModelError::UnknownTarget(message)) => warnings.push(format!(
                "target '{slug}' has no row to estimate it by: {message}"
            )),
            Err(e) => return Err(e),
        }
    }
    Ok((rows, warnings))
}

/// What scoring made of the frames.
struct Outcome {
    frames: ScoredFrames,
    in_sample: u32,
    tallies: Tallies,
    scores: Vec<FrameScore>,
    first_frames: Vec<FirstFrames>,
}

/// Score `frames`, and find each target's first ones among them and the
/// scores `kept` of the camera.
fn score(
    against: &Scorer,
    screen: &Screen<'_>,
    frames: &[FrameRecord],
    kept: Vec<FrameScore>,
) -> Result<Outcome> {
    let keyed = |score: FrameScore| Ok::<_, ExposureModelError>((score.key()?, score));
    let mut all: BTreeMap<String, FrameScore> =
        kept.into_iter().map(keyed).collect::<Result<_>>()?;
    let mut tallies = Tallies::default();
    let mut fields = Fields::new();
    let mut scores = Vec::with_capacity(frames.len());
    let mut new = 0_u32;
    for frame in frames {
        let Some(score) = against.score(screen, frame, &mut tallies, &mut fields) else {
            continue;
        };
        let key = score.key()?;
        let score = against.as_described(score, all.get(&key));
        if all.insert(key, score.clone()).is_none() {
            new = new.saturating_add(1);
        }
        scores.push(score);
    }
    let touched: BTreeSet<String> = scores.iter().map(|score| row_of(&score.target)).collect();
    all.retain(|_, score| touched.contains(&row_of(&score.target)));
    let in_sample = scores
        .iter()
        .filter(|score| score.sky.as_ref().is_some_and(|sky| sky.in_sample))
        .count();
    Ok(Outcome {
        frames: ScoredFrames {
            read: count(frames.len()),
            kept: count(scores.len()),
            new,
            held: 0,
            ungraded: 0,
        },
        in_sample: count(in_sample),
        tallies,
        first_frames: against.first_frames(&all)?,
        scores,
    })
}

/// What `score_frames` is asked.
#[derive(Debug, Clone, Default)]
pub struct ScoreParams {
    /// The train, and the nights whose frames are scored.
    pub frames: FitParams,
    /// Leave out the frames whose sky the record has, unless they read
    /// cloud by now, by the frames around them or by their grade.
    pub only_new: bool,
}

/// Take the frames whose sky `kept` holds out of `frames`. One that reads
/// cloud stays, so that its score is replaced: frames taken after it can
/// show what those before it did not, and a night graded again can come to
/// another grade.
fn leave_out_held(frames: &mut Vec<FrameRecord>, kept: &[FrameScore], limits: CloudLimits) {
    let held: HashSet<(&str, Timestamp)> = kept
        .iter()
        .filter(|score| score.sky.is_some())
        .map(|score| (score.document_id.as_str(), score.exposure_started_at))
        .collect();
    frames.retain(|frame| {
        let id = frame.document_id.as_deref().unwrap_or_default();
        frame.under_cloud
            || frame.cloud_by_grade(limits).is_some()
            || !held.contains(&(id, frame.exposure_started_at))
    });
}

/// Take the frames that are not scored out of `frames`, and count them: the
/// ones without a grade, and those whose sky the record `kept` has where it
/// is given.
///
/// A frame scored without its grade would keep, where only new ones are
/// scored, a score that its grade rules out.
fn leave_out(
    frames: &mut Vec<FrameRecord>,
    kept: Option<&Vec<FrameScore>>,
    limits: CloudLimits,
) -> ScoredFrames {
    let read = frames.len();
    frames.retain(|frame| frame.grading.is_some());
    let graded = frames.len();
    if let Some(kept) = kept {
        leave_out_held(frames, kept, limits);
    }
    ScoredFrames {
        read: count(read),
        held: count(graded.saturating_sub(frames.len())),
        ungraded: count(read.saturating_sub(graded)),
        ..ScoredFrames::default()
    }
}

/// What `kept` says the targets of the camera `unique_id` are.
fn described(kept: Vec<FirstFrames>, unique_id: &str) -> HashMap<Imaged, Described> {
    kept.into_iter()
        .filter(|of| of.unique_id == unique_id)
        .map(|of| {
            let binning = (of.binning.x, of.binning.y);
            let imaged = (of.target, of.filter, binning);
            (imaged, (of.kind, of.estimated_e_per_s))
        })
        .collect()
}

/// The fits of the camera `unique_id` among `newest_first`, the oldest first.
fn fits_of(newest_first: Vec<SkyFitRecord>, unique_id: &str, optics: &TrainOptics) -> Vec<Fit> {
    newest_first
        .into_iter()
        .rev()
        .filter(|fit| fit.unique_id == unique_id)
        .map(|fit| Fit::of(fit, optics))
        .collect()
}

/// Hold the train's graded light frames against what was predicted of them,
/// and keep the scores.
///
/// # Errors
///
/// [`ExposureModelError`] for a train without a camera or whose camera has
/// no measured mode, and for a call to `rp` or the store that failed.
/// Nothing is stored then.
pub async fn score_frames(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    config: (&Sky, &Grading, &Recommend),
    params: ScoreParams,
) -> Result<Scored> {
    let ScoreParams {
        frames: params,
        only_new,
    } = params;
    let train = source.train(&params.train_id).await?;
    let camera_id = camera_of(&params.train_id, &train)?;
    let mut modes = store.current().await?;
    let unique_id = measured_camera(&modes, &camera_id)?;
    modes.retain(|record| record.unique_id == unique_id);
    let site = site_of(source).await?;
    let optics = source.optics(&params.train_id).await?;
    let ladder = if optics.dark_exposures.is_empty() {
        Vec::new()
    } else {
        ladder(&optics, &camera_id)?
    };
    let mut frames = all_frames(source, &params).await?;
    // Before any go: the others are held against them too.
    cloud::mark(&mut frames, train.has_wheel(), &modes);
    let (sky, grading, recommend) = config;
    let cloud_limits = grading.cloud_limits();
    let mut kept = store.frame_scores().await?;
    kept.retain(|score| score.unique_id == unique_id);
    let counts = leave_out(&mut frames, only_new.then_some(&kept), cloud_limits);
    let (rows, warnings) = rows_of(source, &frames).await?;

    let fits = fits_of(store.sky_fits().await?, &unique_id, &optics);
    let mut highlights = store.highlights().await?;
    highlights.retain(|record| record.unique_id == unique_id);
    let mut recommendations = store.recommendations().await?;
    recommendations.retain(|record| record.unique_id == unique_id);
    let described = described(store.first_frames().await?, &unique_id);
    debug!(train_id = %params.train_id, frames = frames.len(), "scoring the frames");

    let clear_below = sky.clear_sky_temperature_c();
    let against = Scorer {
        camera_id: camera_id.clone(),
        unique_id: unique_id.clone(),
        train,
        modes,
        optics,
        ladder,
        swamp_target: recommend.swamp_target(),
        fits,
        highlights,
        recommendations,
        rows,
        described,
    };
    // As in a fit, the ephemeris takes its time over a few thousand frames.
    let outcome = tokio::task::spawn_blocking(move || {
        let screen = Screen {
            ephemeris: ErfarsEphemeris,
            site,
            has_wheel: against.train.has_wheel(),
            clear_below,
            cloud_limits,
            modes: &against.modes,
        };
        score(&against, &screen, &frames, kept)
    })
    .await
    .map_err(|e| sky::refused(format!("scoring the frames failed: {e}")))??;

    let scored = |is: fn(&FrameScore) -> bool| {
        count(outcome.scores.iter().filter(|score| is(score)).count())
    };
    let answer = Scored {
        train_id: params.train_id,
        camera_id,
        unique_id,
        frames: ScoredFrames {
            kept: outcome.frames.kept,
            new: outcome.frames.new,
            ..counts
        },
        sky: ScoredSky {
            part: ScoredPart {
                scored: scored(|score| score.sky.is_some()),
                left_out: outcome.tallies.sky.0,
            },
            in_sample: outcome.in_sample,
        },
        highlights: ScoredPart {
            scored: scored(|score| score.highlight.seen().is_some()),
            left_out: outcome.tallies.highlights.0,
        },
        stars: ScoredPart {
            scored: scored(|score| score.stars.is_some()),
            left_out: outcome.tallies.stars.0,
        },
        first_frames: count(outcome.first_frames.len()),
        warnings,
    };
    store
        .put_scores(outcome.scores, outcome.first_frames)
        .await?;
    Ok(answer)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
