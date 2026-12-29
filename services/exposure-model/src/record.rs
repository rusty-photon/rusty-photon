//! What the scored record keeps (docs/services/exposure-model.md § The
//! scored record), and `get_model_record`'s summary of it.
//!
//! Every ratio is what was measured over what was predicted.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use jiff::civil::Date;
use jiff::Timestamp;
use rp_exposure_model::{ElectronsPerSecond, HighlightBasis, ModeKey, SwampFactor};
use rp_targets::TargetSlug;
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

use crate::advice::{is_of, Quota, Recommendation, SkyBasis, StarsBasis};
use crate::error::Result;
use crate::flux::TargetKind;
use crate::sky::{count, LeftOut, Tally};
use crate::sky_fit::median;
use crate::store::ExposureModelStore;

/// What a median absolute deviation is multiplied by to be the standard
/// deviation of normally spread values.
const MAD_TO_SIGMA: f64 = 1.4826;

// ---------------------------------------------------------------------------
// What is kept
// ---------------------------------------------------------------------------

/// Whose dark level a predicted sky stands on, and whether it was measured
/// in the frame's own mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkyKind {
    Target,
    Typical,
    TargetInAnotherMode,
    TypicalInAnotherMode,
}

impl SkyKind {
    #[must_use]
    pub const fn of(basis: SkyBasis, in_another_mode: bool) -> Self {
        match (basis, in_another_mode) {
            (SkyBasis::Target { .. }, false) => Self::Target,
            (SkyBasis::Typical { .. }, false) => Self::Typical,
            (SkyBasis::Target { .. }, true) => Self::TargetInAnotherMode,
            (SkyBasis::Typical { .. }, true) => Self::TypicalInAnotherMode,
        }
    }
}

/// Whether the target had been measured in the frame's own mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasuredKind {
    Measured,
    MeasuredInAnotherMode,
}

/// Where a count of clipped stars was predicted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StarsKind {
    /// The target's own frames.
    Measured,
    Catalogue,
}

/// The target's brightness as a recommendation took it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendedHighlight {
    pub peak_e_per_s: ElectronsPerSecond,
    #[serde(flatten)]
    pub basis: HighlightBasis,
    pub well_fill: f64,
}

/// The stars a recommendation said its sub clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendedStars {
    pub clipped_per_frame: u32,
    pub kind: StarsKind,
}

/// What was recommended for one filter of a target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendationRecord {
    /// The camera's id in `rp`'s configuration when it was made.
    pub camera_id: String,
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    pub target: String,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    #[serde(with = "humantime_serde")]
    pub sub: Duration,
    /// The sky the sub was chosen for.
    pub sky_e_per_s: ElectronsPerSecond,
    pub sky_kind: SkyKind,
    pub swamp_factor: SwampFactor,
    #[serde(default)]
    pub highlight: Option<RecommendedHighlight>,
    #[serde(default)]
    pub stars: Option<RecommendedStars>,
    pub made_at: Timestamp,
}

impl RecommendationRecord {
    /// What `advice` says of its filter; `None` when it chose no mode and
    /// sub.
    #[must_use]
    pub fn of(
        (camera_id, unique_id, target): (&str, &str, &str),
        advice: &Recommendation,
        made_at: Timestamp,
    ) -> Option<Self> {
        let sky = advice.sky.as_ref()?;
        let (goal, fallback_sub) = advice.goals.iter().find_map(|goal| match &goal.quota {
            Quota::Time { fallback_sub, .. } => Some((goal, fallback_sub)),
            Quota::Frames { .. } => None,
        })?;
        Some(Self {
            camera_id: camera_id.to_owned(),
            unique_id: unique_id.to_owned(),
            target: target.to_owned(),
            filter: Some(advice.filter.clone()),
            mode: ModeKey {
                readout_mode: goal.readout_mode.clone(),
                gain: goal.gain,
                offset: goal.offset,
                binning: goal.binning,
            },
            sub: humantime::parse_duration(fallback_sub).ok()?,
            sky_e_per_s: sky.e_per_s,
            sky_kind: SkyKind::of(sky.basis, sky.measured_in.is_some()),
            swamp_factor: advice.swamp_factor?,
            highlight: advice
                .highlight
                .as_ref()
                .map(|highlight| RecommendedHighlight {
                    peak_e_per_s: highlight.peak_e_per_s,
                    basis: highlight.basis,
                    well_fill: highlight.well_fill,
                }),
            stars: advice.stars.as_ref().map(|stars| RecommendedStars {
                clipped_per_frame: stars.clipped_per_frame,
                kind: match stars.basis {
                    StarsBasis::Measured { .. } => StarsKind::Measured,
                    StarsBasis::Catalogue => StarsKind::Catalogue,
                },
            }),
            made_at,
        })
    }

    /// Whether `other` is of the same target and filter, so that the newer
    /// of the two is what the provider says.
    #[must_use]
    pub fn is_of_same(&self, other: &Self) -> bool {
        self.unique_id == other.unique_id
            && self.target == other.target
            && self.filter == other.filter
    }

    /// Whether `other` says the same, whenever it was made.
    #[must_use]
    pub fn repeats(&self, other: &Self) -> bool {
        Self {
            made_at: other.made_at,
            ..self.clone()
        } == *other
    }
}

/// A frame's sky against the fit's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkyScore {
    pub measured_e_per_s: ElectronsPerSecond,
    pub predicted_e_per_s: ElectronsPerSecond,
    /// The moonlight in what was predicted.
    pub moonlight_e_per_s: ElectronsPerSecond,
    pub airmass: f64,
    pub kind: SkyKind,
    pub fitted_at: Timestamp,
    /// Whether the frame is older than the fit, which may have been made
    /// from it.
    pub in_sample: bool,
}

/// A frame's sky against the one its recommendation was made for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendedSkyScore {
    pub measured_e_per_s: ElectronsPerSecond,
    pub predicted_e_per_s: ElectronsPerSecond,
    pub kind: SkyKind,
    pub made_at: Timestamp,
}

/// The highlight the target's earlier frames measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredBefore {
    pub predicted_e_per_s: ElectronsPerSecond,
    pub kind: MeasuredKind,
    /// Whether those frames clipped, so that it is a lower limit and no
    /// ratio is told.
    pub at_least: bool,
    pub made_at: Timestamp,
}

/// The highlight the target's catalogue row gives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ByCatalogue {
    pub predicted_e_per_s: ElectronsPerSecond,
    pub kind: TargetKind,
    /// Whether the estimate stood when the frame was taken, rather than
    /// being worked out when it was scored.
    pub given: bool,
}

/// A frame's highlight against what was known of the target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HighlightScore {
    pub measured_e_per_s: ElectronsPerSecond,
    /// What the target collects at the least, whatever the sky's part of a
    /// clipped peak.
    pub proven_e_per_s: ElectronsPerSecond,
    /// Whether the target clipped, so that it is at least this bright and
    /// no ratio is told.
    pub clipped: bool,
    /// Whether nothing is known to have dimmed the target: no ratio is told
    /// of a frame taken through cloud or in twilight.
    pub clear: bool,
    #[serde(default)]
    pub measured_before: Option<MeasuredBefore>,
    #[serde(default)]
    pub catalogue: Option<ByCatalogue>,
}

impl HighlightScore {
    /// Whether the frame tells how bright the target is: a target that
    /// clips through cloud is at least that bright, and one that does not
    /// may be brighter.
    #[must_use]
    pub const fn tells(&self) -> bool {
        self.clear || self.clipped
    }
}

/// What a frame says of its target's highlight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HighlightReading {
    Seen(HighlightScore),
    /// Why it says nothing.
    LeftOut(String),
}

impl HighlightReading {
    #[must_use]
    pub const fn seen(&self) -> Option<&HighlightScore> {
        match self {
            Self::Seen(score) => Some(score),
            Self::LeftOut(_) => None,
        }
    }
}

/// The stars a frame clipped against those said to clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StarsScore {
    pub counted: u32,
    pub predicted: u32,
    pub kind: StarsKind,
}

/// One frame against the predictions that stood when it was taken.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameScore {
    /// The camera's id in `rp`'s configuration when it was scored.
    pub camera_id: String,
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    pub document_id: String,
    pub night: Date,
    pub exposure_started_at: Timestamp,
    pub exposure_secs: f64,
    pub target: String,
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    #[serde(default)]
    pub sky: Option<SkyScore>,
    #[serde(default)]
    pub recommended_sky: Option<RecommendedSkyScore>,
    pub highlight: HighlightReading,
    #[serde(default)]
    pub stars: Option<StarsScore>,
}

/// A mode and a sub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChosenRung {
    #[serde(flatten)]
    pub mode: ModeKey,
    #[serde(with = "humantime_serde")]
    pub sub: Duration,
    pub swamp_factor: SwampFactor,
}

/// What a target would have been imaged at before its first frames, and
/// knowing how bright they measured it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Judgement {
    /// By the estimate, or by the ladder alone where there is none.
    pub unmeasured: ChosenRung,
    pub knowing: ChosenRung,
    pub rung_differs: bool,
    /// The first choice clips the target, and the other does not.
    pub would_clip: bool,
    /// The first choice stays short of the swamp target, and the other
    /// reaches it.
    pub would_miss_swamp: bool,
}

/// One sub the first night of a target took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakenSub {
    #[serde(flatten)]
    pub mode: ModeKey,
    #[serde(with = "humantime_serde")]
    pub sub: Duration,
    pub frames: u32,
    /// Of them, those that tell the target's highlight.
    pub seen: u32,
    /// Of those, the ones the target clipped in.
    pub clipped: u32,
    /// Whether a recommendation that stood then names this sub.
    pub recommended: bool,
}

/// What the first night that told a target's highlight measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstMeasured {
    pub night: Date,
    pub e_per_s: ElectronsPerSecond,
    /// How many of the night's frames it rests on.
    pub frames: u32,
    /// Whether they clipped, so that the target is at least this bright.
    pub at_least: bool,
}

/// A target's first frames, against what was known of it before them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FirstFrames {
    pub camera_id: String,
    pub unique_id: String,
    /// The target's own slug, a mosaic's for its panels.
    pub target: String,
    #[serde(default)]
    pub filter: Option<String>,
    pub binning: Binning,
    pub kind: TargetKind,
    /// The first night it was imaged, and the subs taken then.
    pub night: Date,
    pub subs: Vec<TakenSub>,
    /// `None` while no frame has told its highlight.
    #[serde(default)]
    pub measured: Option<FirstMeasured>,
    /// `None` for a target the catalogue gives none of.
    #[serde(default)]
    pub estimated_e_per_s: Option<ElectronsPerSecond>,
    #[serde(default)]
    pub ratio: Option<f64>,
    /// `None` without a measured highlight, and while the ladder, or the
    /// sky in one of the modes, is not known.
    #[serde(default, flatten)]
    pub judgement: Option<Judgement>,
}

/// `measured` over `predicted`; `None` where either is nothing.
#[must_use]
pub fn ratio(measured: f64, predicted: f64) -> Option<f64> {
    let ratio = measured / predicted;
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

// ---------------------------------------------------------------------------
// The summary
// ---------------------------------------------------------------------------

/// What a prediction rested on, of whichever sort it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(untagged)]
pub enum Kind {
    Sky(SkyKind),
    Measured(MeasuredKind),
    Target(TargetKind),
    Stars(StarsKind),
}

/// One ratio, and the frame it is of.
#[derive(Debug, Clone, Copy)]
struct Point<'a> {
    ratio: f64,
    kind: Kind,
    frame: &'a FrameScore,
}

/// The frame a prediction missed by most.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorstFrame {
    pub ratio: f64,
    pub document_id: String,
}

/// How a group's ratios lie.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Spread {
    pub frames: u32,
    pub median_ratio: f64,
    pub scatter_ln: f64,
    pub worst: WorstFrame,
}

/// The median of `ratios`, how far they scatter about it, and the place of
/// the one farthest from 1.
fn spread(ratios: &[f64]) -> Option<(f64, f64, usize)> {
    let logs: Vec<f64> = ratios.iter().map(|ratio| ratio.ln()).collect();
    let middle = median(logs.clone())?;
    let distances = logs.iter().map(|log| (log - middle).abs()).collect();
    let (worst, _) = logs
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))?;
    Some((middle.exp(), MAD_TO_SIGMA * median(distances)?, worst))
}

impl Spread {
    fn of(points: &[Point<'_>]) -> Option<Self> {
        let ratios: Vec<f64> = points.iter().map(|point| point.ratio).collect();
        let (median_ratio, scatter_ln, worst) = spread(&ratios)?;
        let worst = points.get(worst)?;
        Some(Self {
            frames: count(points.len()),
            median_ratio,
            scatter_ln,
            worst: WorstFrame {
                ratio: worst.ratio,
                document_id: worst.frame.document_id.clone(),
            },
        })
    }
}

/// The scores of one group, and what the group is.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group<K> {
    #[serde(flatten)]
    pub of: K,
    #[serde(flatten)]
    pub spread: Spread,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ByFilter {
    pub filter: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ByTarget {
    pub target: String,
    pub filter: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ByKind<K> {
    pub kind: K,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ByNight {
    pub night: Date,
    pub filter: Option<String>,
}

fn together<T: Copy, K: Ord>(items: &[T], of: impl Fn(T) -> K) -> BTreeMap<K, Vec<T>> {
    let mut groups: BTreeMap<K, Vec<T>> = BTreeMap::new();
    for item in items {
        groups.entry(of(*item)).or_default().push(*item);
    }
    groups
}

fn grouped<K: Ord>(points: &[Point<'_>], of: impl Fn(Point<'_>) -> K) -> Vec<Group<K>> {
    together(points, of)
        .into_iter()
        .filter_map(|(of, points)| Spread::of(&points).map(|spread| Group { of, spread }))
        .collect()
}

/// The scores of one sort of prediction.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Scores {
    pub all: Option<Spread>,
    pub by_filter: Vec<Group<ByFilter>>,
    pub by_target: Vec<Group<ByTarget>>,
    pub by_kind: Vec<Group<ByKind<Kind>>>,
    pub by_night: Vec<Group<ByNight>>,
}

impl Scores {
    /// The scores `of` finds on `frames`: a ratio, and what it rests on.
    fn of(frames: &[&FrameScore], of: impl Fn(&FrameScore) -> Option<(f64, Kind)>) -> Self {
        let points: Vec<Point<'_>> = frames
            .iter()
            .filter_map(|frame| of(frame).map(|(ratio, kind)| Point { ratio, kind, frame }))
            .collect();
        Self {
            all: Spread::of(&points),
            by_filter: grouped(&points, |point| ByFilter {
                filter: point.frame.filter.clone(),
            }),
            by_target: grouped(&points, |point| ByTarget {
                target: point.frame.target.clone(),
                filter: point.frame.filter.clone(),
            }),
            by_kind: grouped(&points, |point| ByKind { kind: point.kind }),
            by_night: grouped(&points, |point| ByNight {
                night: point.frame.night,
                filter: point.frame.filter.clone(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkyScores {
    pub out_of_sample: Scores,
    pub in_sample: Scores,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HighlightScores {
    pub measured: Scores,
    pub catalogue: Scores,
    /// The frames the target clipped in, which have no ratio.
    pub clipped_frames: u32,
    /// The frames taken through cloud or in twilight, which have none
    /// either.
    pub unclear_frames: u32,
    /// The frames that say nothing of their target, and why.
    pub left_out: Vec<LeftOut>,
    /// The targets no frame says anything of.
    pub never_measured: Vec<NeverMeasured>,
}

/// A target whose frames all say nothing of its highlight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NeverMeasured {
    #[serde(flatten)]
    pub of: ByTarget,
    pub frames: u32,
    pub left_out: Vec<LeftOut>,
}

/// Why an unclear frame that did not clip says nothing of its target.
const UNCLEAR: &str = "it was taken through cloud or in twilight";

/// Why `frames` say nothing of their targets' highlights.
fn left_out(frames: &[&FrameScore]) -> Vec<LeftOut> {
    let mut tally = Tally::default();
    for frame in frames {
        match &frame.highlight {
            HighlightReading::LeftOut(reason) => tally.add(reason.clone()),
            HighlightReading::Seen(seen) if !seen.tells() => tally.add(UNCLEAR.to_owned()),
            HighlightReading::Seen(_) => {}
        }
    }
    tally.0
}

fn never_measured(frames: &[&FrameScore]) -> Vec<NeverMeasured> {
    together(frames, |frame| ByTarget {
        target: frame.target.clone(),
        filter: frame.filter.clone(),
    })
    .into_iter()
    .filter(|(_, frames)| {
        let tells = |frame: &&FrameScore| frame.highlight.seen().is_some_and(HighlightScore::tells);
        !frames.iter().any(tells)
    })
    .map(|(of, frames)| NeverMeasured {
        of,
        frames: count(frames.len()),
        left_out: left_out(&frames),
    })
    .collect()
}

/// The target whose estimate missed by most.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorstTarget {
    pub ratio: f64,
    pub target: String,
}

/// How the first frames of a group of targets did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FirstFramesSpread {
    pub targets: u32,
    /// Those whose first night told their highlight.
    pub seen: u32,
    /// Of those, the ones that clipped in a frame of it.
    pub clipped: u32,
    /// Those seen in a sub a recommendation names.
    pub recommended: u32,
    /// Of those, the ones that clipped in one.
    pub recommended_clipped: u32,
    /// Those any night has told the highlight of.
    pub measured: u32,
    /// Of those, the ones known by a lower limit alone, whose ratio is
    /// left out.
    pub at_least: u32,
    pub median_ratio: Option<f64>,
    pub scatter_ln: Option<f64>,
    pub worst: Option<WorstTarget>,
    /// Those a rung could be chosen for with and without the measured
    /// highlight, and what became of it.
    pub judged: u32,
    pub rung_differs: u32,
    pub would_clip: u32,
    pub would_miss_swamp: u32,
}

impl FirstFramesSpread {
    fn of(scores: &[&FirstFrames]) -> Self {
        let at_least =
            |score: &FirstFrames| score.measured.as_ref().is_some_and(|first| first.at_least);
        let told: Vec<(f64, &str)> = scores
            .iter()
            .filter(|score| !at_least(score))
            .filter_map(|score| Some((score.ratio?, score.target.as_str())))
            .collect();
        let ratios: Vec<f64> = told.iter().map(|(ratio, _)| *ratio).collect();
        let lies = spread(&ratios);
        let number = |is: &dyn Fn(&FirstFrames) -> bool| {
            count(scores.iter().filter(|score| is(score)).count())
        };
        let took = |is: fn(&TakenSub) -> bool| number(&|score| score.subs.iter().any(is));
        let judged =
            |is: fn(&Judgement) -> bool| number(&|score| score.judgement.as_ref().is_some_and(is));
        Self {
            targets: count(scores.len()),
            seen: took(|sub| sub.seen > 0),
            clipped: took(|sub| sub.clipped > 0),
            recommended: took(|sub| sub.recommended && sub.seen > 0),
            recommended_clipped: took(|sub| sub.recommended && sub.clipped > 0),
            measured: number(&|score| score.measured.is_some()),
            at_least: number(&at_least),
            median_ratio: lies.map(|(median, ..)| median),
            scatter_ln: lies.map(|(_, scatter, _)| scatter),
            worst: lies
                .and_then(|(.., worst)| told.get(worst))
                .map(|(ratio, target)| WorstTarget {
                    ratio: *ratio,
                    target: (*target).to_owned(),
                }),
            judged: judged(|_| true),
            rung_differs: judged(|judgement| judgement.rung_differs),
            would_clip: judged(|judgement| judgement.would_clip),
            would_miss_swamp: judged(|judgement| judgement.would_miss_swamp),
        }
    }
}

/// Targets of one kind, or in one filter, with an estimate or without.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FirstFramesGroup<K> {
    #[serde(flatten)]
    pub of: K,
    pub estimated: bool,
    #[serde(flatten)]
    pub spread: FirstFramesSpread,
}

/// The targets' first frames, those with an estimate apart from those
/// without.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FirstFramesScores {
    pub estimated: Option<FirstFramesSpread>,
    pub not_estimated: Option<FirstFramesSpread>,
    pub by_kind: Vec<FirstFramesGroup<ByKind<TargetKind>>>,
    pub by_filter: Vec<FirstFramesGroup<ByFilter>>,
    pub targets: Vec<FirstFrames>,
}

/// `scores` in groups, each with an estimate or without.
fn first_frames_by<K: Ord>(
    scores: &[&FirstFrames],
    of: impl Fn(&FirstFrames) -> K,
) -> Vec<FirstFramesGroup<K>> {
    together(scores, |score| {
        (of(score), score.estimated_e_per_s.is_some())
    })
    .into_iter()
    .map(|((of, estimated), scores)| FirstFramesGroup {
        of,
        estimated,
        spread: FirstFramesSpread::of(&scores),
    })
    .collect()
}

impl FirstFramesScores {
    fn of(targets: Vec<FirstFrames>) -> Self {
        let scores: Vec<&FirstFrames> = targets.iter().collect();
        let of = |estimated: bool| {
            let scores: Vec<&FirstFrames> = scores
                .iter()
                .copied()
                .filter(|score| score.estimated_e_per_s.is_some() == estimated)
                .collect();
            (!scores.is_empty()).then(|| FirstFramesSpread::of(&scores))
        };
        Self {
            estimated: of(true),
            not_estimated: of(false),
            by_kind: first_frames_by(&scores, |score| ByKind { kind: score.kind }),
            by_filter: first_frames_by(&scores, |score| ByFilter {
                filter: score.filter.clone(),
            }),
            targets,
        }
    }
}

/// One camera's record.
#[derive(Debug, Clone, Serialize)]
pub struct CameraRecord {
    pub camera_id: String,
    pub unique_id: String,
    /// The nights of the frames the record is of; `None` without any.
    pub first_night: Option<Date>,
    pub last_night: Option<Date>,
    pub frames: u32,
    pub sky: SkyScores,
    pub recommended_sky: Scores,
    pub highlights: HighlightScores,
    pub stars: Scores,
    pub first_frames: FirstFramesScores,
    /// Each frame's scores, the newest first, when they were asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scores: Option<Vec<FrameScore>>,
    /// What was recommended, the newest first, when it was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommendations: Option<Vec<RecommendationRecord>>,
}

/// The `get_model_record` result.
#[derive(Debug, Clone, Serialize)]
pub struct ModelRecord {
    pub records: Vec<CameraRecord>,
}

/// What `get_model_record` is asked.
#[derive(Debug, Clone, Default)]
pub struct RecordParams {
    pub camera_id: Option<String>,
    pub target: Option<TargetSlug>,
    pub filter: Option<String>,
    pub first_night: Option<Date>,
    pub last_night: Option<Date>,
    pub frames: bool,
    pub recommendations: bool,
}

impl RecordParams {
    fn asks_for(&self, camera_id: &str, target: &str, filter: Option<&str>) -> bool {
        self.camera_id.as_deref().is_none_or(|id| id == camera_id)
            && self
                .target
                .as_ref()
                .is_none_or(|row| is_of(target, row.as_str()))
            && self.filter.as_deref().is_none_or(|of| filter == Some(of))
    }

    fn covers(&self, night: Date) -> bool {
        self.first_night.is_none_or(|first| night >= first)
            && self.last_night.is_none_or(|last| night <= last)
    }
}

fn summary(
    camera_id: String,
    unique_id: String,
    frames: &[FrameScore],
    first_frames: Vec<FirstFrames>,
) -> CameraRecord {
    let all: Vec<&FrameScore> = frames.iter().collect();
    let sky = |in_sample: bool| {
        Scores::of(&all, |frame| {
            let sky = frame.sky.as_ref().filter(|s| s.in_sample == in_sample)?;
            let ratio = ratio(sky.measured_e_per_s.get(), sky.predicted_e_per_s.get())?;
            Some((ratio, Kind::Sky(sky.kind)))
        })
    };
    let highlight = |of: fn(&HighlightScore) -> Option<(ElectronsPerSecond, Kind)>| {
        Scores::of(&all, |frame| {
            let is_fair = |seen: &&HighlightScore| seen.clear && !seen.clipped;
            let highlight = frame.highlight.seen().filter(is_fair)?;
            let (predicted, kind) = of(highlight)?;
            let ratio = ratio(highlight.measured_e_per_s.get(), predicted.get())?;
            Some((ratio, kind))
        })
    };
    let seen = |is: fn(&HighlightScore) -> bool| {
        count(
            frames
                .iter()
                .filter(|frame| frame.highlight.seen().is_some_and(is))
                .count(),
        )
    };
    CameraRecord {
        camera_id,
        unique_id,
        first_night: frames.iter().map(|frame| frame.night).min(),
        last_night: frames.iter().map(|frame| frame.night).max(),
        frames: count(frames.len()),
        sky: SkyScores {
            out_of_sample: sky(false),
            in_sample: sky(true),
        },
        recommended_sky: Scores::of(&all, |frame| {
            let sky = frame.recommended_sky.as_ref()?;
            let ratio = ratio(sky.measured_e_per_s.get(), sky.predicted_e_per_s.get())?;
            Some((ratio, Kind::Sky(sky.kind)))
        }),
        highlights: HighlightScores {
            measured: highlight(|highlight| {
                let before = highlight.measured_before.as_ref()?;
                if before.at_least {
                    return None;
                }
                Some((before.predicted_e_per_s, Kind::Measured(before.kind)))
            }),
            catalogue: highlight(|highlight| {
                let catalogue = highlight.catalogue.as_ref()?;
                Some((catalogue.predicted_e_per_s, Kind::Target(catalogue.kind)))
            }),
            clipped_frames: seen(|seen| seen.clipped),
            unclear_frames: seen(|seen| !seen.clear),
            left_out: left_out(&all),
            never_measured: never_measured(&all),
        },
        stars: Scores::of(&all, |frame| {
            let stars = frame.stars.as_ref()?;
            // One more of each, so that none against none is as predicted.
            let of = |stars: u32| f64::from(stars) + 1.0;
            let ratio = ratio(of(stars.counted), of(stars.predicted))?;
            Some((ratio, Kind::Stars(stars.kind)))
        }),
        first_frames: FirstFramesScores::of(first_frames),
        scores: None,
        recommendations: None,
    }
}

/// Read the scores and summarise them, camera by camera.
///
/// # Errors
///
/// [`ExposureModelError`](crate::error::ExposureModelError) for a store
/// that cannot be read.
pub async fn get_model_record(
    store: &ExposureModelStore,
    params: &RecordParams,
) -> Result<ModelRecord> {
    let mut frames = store.frame_scores().await?;
    frames.retain(|frame| {
        params.asks_for(&frame.camera_id, &frame.target, frame.filter.as_deref())
            && params.covers(frame.night)
    });
    let mut first_frames = store.first_frames().await?;
    first_frames.retain(|score| {
        params.asks_for(&score.camera_id, &score.target, score.filter.as_deref())
            && params.covers(score.night)
    });
    let mut recommendations = Vec::new();
    if params.recommendations {
        recommendations = store.recommendations().await?;
        recommendations
            .retain(|one| params.asks_for(&one.camera_id, &one.target, one.filter.as_deref()));
    }

    let mut seen = HashSet::new();
    let cameras: Vec<(String, String)> = frames
        .iter()
        .map(|frame| (&frame.unique_id, &frame.camera_id))
        .chain(recommendations.iter().map(|r| (&r.unique_id, &r.camera_id)))
        .filter(|(unique_id, _)| seen.insert((*unique_id).clone()))
        .map(|(unique_id, camera_id)| (unique_id.clone(), camera_id.clone()))
        .collect();
    let mut records = Vec::with_capacity(cameras.len());
    for (unique_id, camera_id) in cameras {
        let own = take_from(&mut frames, |frame| frame.unique_id == unique_id);
        let first = take_from(&mut first_frames, |score| score.unique_id == unique_id);
        let recommended = take_from(&mut recommendations, |one| one.unique_id == unique_id);
        let scores = params.frames.then(|| own.clone());
        records.push(CameraRecord {
            scores,
            recommendations: params.recommendations.then_some(recommended),
            ..summary(camera_id, unique_id, &own, first)
        });
    }
    Ok(ModelRecord { records })
}

/// Take the items that are `own` out of `items`, in their order.
fn take_from<T>(items: &mut Vec<T>, own: impl Fn(&T) -> bool) -> Vec<T> {
    let (taken, left) = std::mem::take(items)
        .into_iter()
        .partition(|item| own(item));
    *items = left;
    taken
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
