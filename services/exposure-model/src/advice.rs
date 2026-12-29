//! `recommend_exposures` (docs/services/exposure-model.md § The
//! recommendation): what it reads of `rp` and of the store, and its answer.
//!
//! It writes no goal. It keeps and publishes the target's highlights, which
//! `rp`'s planner chooses each pass's sub by.

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::civil::Date;
use jiff::Timestamp;
use rp_catalog::FieldStar;
use rp_exposure_model::{
    CameraMode, ElectronsPerSecond, ExposureModel, FilterSky, HighlightBasis, ModeKey, SwampFactor,
    TargetHighlight, UnitError,
};
use rp_targets::TargetSlug;
use rp_vocabulary::Binning;
use serde::Serialize;
use tracing::debug;

use crate::config::Recommend;
use crate::error::{ExposureModelError, Result};
use crate::flux::{self, FluxScale, StarPeaks};
use crate::highlights::{self, Camera, Estimate, Evidence, HighlightRecord};
use crate::recommend::{choose, overhead, star_core, Candidate, Choice, Overhead, StarCore, Why};
use crate::record::RecommendationRecord;
use crate::sky::{
    all_frames, camera_of, measured_camera, publish, refused, subject, FilterFit, FitParams,
    FrameRecord, SkyFitRecord, SkySource, TargetRow, TrainOptics,
};
use crate::sky_fit::median;
use crate::store::ExposureModelStore;

/// One filter of the ratio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub filter: String,
    pub parts: u32,
}

/// What `recommend_exposures` is asked.
#[derive(Debug, Clone)]
pub struct AdviceParams {
    pub train_id: String,
    pub target: TargetSlug,
    pub total: Duration,
    pub ratio: Vec<Part>,
    pub binning: Binning,
    pub first_night: Option<Date>,
}

/// What a goal asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Quota {
    /// Time on the target, in subs of whatever length the planner chooses.
    Time {
        integration: String,
        fallback_sub: String,
    },
    /// So many frames of one length.
    Frames {
        exposure_duration: String,
        desired_count: u32,
    },
}

/// A goal as `rp`'s `set_goals` takes it. A setting the camera does not
/// have is left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Goal {
    pub filter: String,
    pub binning: Binning,
    #[serde(flatten)]
    pub quota: Quota,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readout_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
}

/// Whose dark level a sky stands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "basis", rename_all = "lowercase")]
pub enum SkyBasis {
    /// The target's own, from this many of its frames.
    Target { frames: u32 },
    /// The filter's typical one, over this many targets.
    Typical { targets: u32 },
}

/// The sky a recommendation is made for.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SkyAdvice {
    pub e_per_s: ElectronsPerSecond,
    #[serde(flatten)]
    pub basis: SkyBasis,
    /// The mode the dark level was measured in, when it is another.
    pub measured_in: Option<String>,
    pub airmass: f64,
    pub moonlight_nl: f64,
}

/// The target's brightest region, in the mode and sub recommended.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HighlightAdvice {
    pub peak_e_per_s: ElectronsPerSecond,
    #[serde(flatten)]
    pub basis: HighlightBasis,
    /// The mode it was measured in, when it is another.
    pub measured_in: Option<String>,
    /// What it and the sky fill of the usable well in one frame.
    pub well_fill: f64,
    /// The exposure that fills the well.
    pub clips_after: String,
}

/// Where a count of clipped stars came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "basis", rename_all = "lowercase")]
pub enum StarsBasis {
    /// `rp`'s count on this many of the target's own frames.
    Measured { frames: u32 },
    /// The catalogue's stars in the field: a lower limit where the sub
    /// clips stars too faint for it.
    Catalogue,
}

/// A catalogue star.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Star {
    pub name: String,
    pub v: f64,
}

/// The stars one frame of the recommended sub clips.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StarsAdvice {
    pub clipped_per_frame: u32,
    #[serde(flatten)]
    pub basis: StarsBasis,
    /// The magnitude a star has to be brighter than; `None` without a flux
    /// scale.
    pub clips_brighter_than_v: Option<f64>,
    /// The brightest catalogue star in the field that clips.
    pub brightest: Option<Star>,
}

/// What one filter is recommended.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendation {
    pub filter: String,
    /// Its part of the total.
    pub share: String,
    /// Empty when no mode and sub can be chosen.
    pub goals: Vec<Goal>,
    pub sky: Option<SkyAdvice>,
    pub swamp_factor: Option<SwampFactor>,
    pub read_noise_adds: Option<f64>,
    pub highlight: Option<HighlightAdvice>,
    pub stars: Option<StarsAdvice>,
    pub overhead: Option<Overhead>,
    pub reasons: Vec<String>,
}

/// The `recommend_exposures` result.
#[derive(Debug, Clone, Serialize)]
pub struct Advice {
    pub target: String,
    pub train_id: String,
    pub camera_id: String,
    pub unique_id: String,
    pub total: String,
    pub swamp_target: SwampFactor,
    pub recommendations: Vec<Recommendation>,
    pub published: bool,
    pub warnings: Vec<String>,
}

fn text(duration: Duration) -> String {
    humantime::format_duration(duration).to_string()
}

/// `well` over `rate` as a duration, to the second below, or the
/// millisecond when it is under 10 s.
fn filled_after(well: f64, rate: f64) -> String {
    let Ok(exact) = Duration::try_from_secs_f64(well / rate) else {
        return "never".to_owned();
    };
    let millis = if exact.as_secs() < 10 {
        Duration::from_millis(u64::from(exact.subsec_millis()))
    } else {
        Duration::ZERO
    };
    text(Duration::from_secs(exact.as_secs()).saturating_add(millis))
}

/// `High Gain Mode 16BIT, gain 56, offset 30`.
fn settings(key: &ModeKey) -> String {
    let parts: Vec<String> = [
        key.readout_mode.clone(),
        key.gain.map(|gain| format!("gain {gain}")),
        key.offset.map(|offset| format!("offset {offset}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "the camera's one mode".to_owned()
    } else {
        parts.join(", ")
    }
}

/// Whether `slug` is `row`'s own or one of its mosaic's panels'.
pub(crate) fn is_of(slug: &str, row: &str) -> bool {
    slug == row
        || TargetSlug::new(slug)
            .ok()
            .and_then(|slug| slug.as_panel())
            .is_some_and(|(of, _)| of.as_str() == row)
}

// ---------------------------------------------------------------------------
// The request
// ---------------------------------------------------------------------------

/// Each filter's part of `total`, in whole minutes.
fn shares(total: Duration, ratio: &[Part]) -> Result<Vec<Duration>> {
    let sum = ratio
        .iter()
        .fold(0_u64, |sum, part| sum.saturating_add(part.parts.into()));
    ratio
        .iter()
        .map(|part| {
            // Rounded to the nearest: half a minute is added before the
            // division leaves the rest out.
            let minutes = total
                .as_secs()
                .saturating_mul(part.parts.into())
                .saturating_add(sum.saturating_mul(30))
                .checked_div(sum.saturating_mul(60))
                .unwrap_or_default();
            if minutes == 0 {
                return Err(refused(format!(
                    "ratio: the share of filter '{}' rounds to 0 minutes",
                    part.filter
                )));
            }
            Ok(Duration::from_secs(minutes.saturating_mul(60)))
        })
        .collect()
}

/// Refuse a ratio of no filter, of one the train does not have, or of one
/// twice.
fn check_ratio(train_id: &str, ratio: &[Part], filters: &[String]) -> Result<()> {
    if ratio.is_empty() {
        return Err(refused("ratio: name at least one filter"));
    }
    for (index, part) in ratio.iter().enumerate() {
        if !filters.contains(&part.filter) {
            return Err(refused(format!(
                "ratio: train '{train_id}' has no filter '{}' ({})",
                part.filter,
                filters.join(", ")
            )));
        }
        if ratio.iter().take(index).any(|b| b.filter == part.filter) {
            return Err(refused(format!(
                "ratio: filter '{}' is named twice",
                part.filter
            )));
        }
    }
    Ok(())
}

/// The camera's `dark_exposures`, which the subs are chosen from.
pub(crate) fn ladder(optics: &TrainOptics, camera_id: &str) -> Result<Vec<Duration>> {
    if optics.dark_exposures.is_empty() {
        return Err(refused(format!(
            "camera '{camera_id}' lists no dark_exposures; the sub lengths are chosen from them"
        )));
    }
    optics
        .dark_exposures
        .iter()
        .map(|text| {
            humantime::parse_duration(text).map_err(|e| {
                ExposureModelError::Rp(format!("get_target_context: dark_exposures '{text}': {e}"))
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The sky
// ---------------------------------------------------------------------------

/// A dark level, per output pixel at a mode's binning.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Level {
    pub(crate) e_per_s: f64,
    pub(crate) basis: SkyBasis,
    /// The mode it was measured in.
    pub(crate) mode: ModeKey,
}

fn pixels(binning: Binning) -> f64 {
    f64::from(binning.x) * f64::from(binning.y)
}

/// One mode's levels of the target: their rates and their frames.
type ByMode<'a> = Vec<(&'a ModeKey, Vec<f64>, u32)>;

/// The dark level of `target` through `filter` for a frame in `mode`: its
/// own in the mode, its own in another, the typical one in the mode, the
/// typical one in another. A mosaic's own is the median of its panels'.
pub(crate) fn dark_level(
    model: &ExposureModel,
    unique_id: &str,
    target: &str,
    filter: Option<&str>,
    mode: &ModeKey,
) -> Option<Level> {
    let mut own: ByMode<'_> = Vec::new();
    for level in &model.target_dark_levels {
        if level.unique_id != unique_id
            || level.filter.as_deref() != filter
            || !is_of(&level.target, target)
        {
            continue;
        }
        let rate = level.rate_e_per_s.get();
        match own.iter_mut().find(|(key, ..)| **key == level.mode) {
            Some((_, rates, frames)) => {
                rates.push(rate);
                *frames = frames.saturating_add(level.frames);
            }
            None => own.push((&level.mode, vec![rate], level.frames)),
        }
    }
    let own = own
        .into_iter()
        .max_by_key(|(key, _, frames)| (*key == mode, *frames));
    let (e_per_s, basis, measured_in) = if let Some((key, rates, frames)) = own {
        (median(rates)?, SkyBasis::Target { frames }, key)
    } else {
        let typical = model
            .typical_dark_levels
            .iter()
            .filter(|level| level.unique_id == unique_id && level.filter.as_deref() == filter)
            .max_by_key(|level| (level.mode == *mode, level.targets))?;
        (
            typical.rate_e_per_s.get(),
            SkyBasis::Typical {
                targets: typical.targets,
            },
            &typical.mode,
        )
    };
    Some(Level {
        e_per_s: e_per_s * pixels(mode.binning) / pixels(measured_in.binning),
        basis,
        mode: measured_in.clone(),
    })
}

/// The sky over `level` that `filter` is typically imaged under.
pub(crate) fn typical_sky(
    level: &Level,
    sky: &FilterSky,
    filter: &FilterFit,
    mode: &ModeKey,
) -> std::result::Result<SkyAdvice, UnitError> {
    let dark = level.e_per_s * sky.airmass_term.brightening(filter.typical_airmass);
    let moonlight = match sky.scale_e_per_s_per_nl {
        Some(scale) => scale.rate(filter.typical_moonlight_nl, mode.binning)?.get(),
        None => 0.0,
    };
    Ok(SkyAdvice {
        e_per_s: ElectronsPerSecond::try_from(dark + moonlight)?,
        basis: level.basis,
        measured_in: (level.mode != *mode).then(|| level.mode.to_string()),
        airmass: filter.typical_airmass.get(),
        moonlight_nl: filter.typical_moonlight_nl.get(),
    })
}

// ---------------------------------------------------------------------------
// One filter
// ---------------------------------------------------------------------------

/// What every filter of a request is judged with.
struct Judge<'a> {
    camera_id: &'a str,
    unique_id: &'a str,
    /// The target's slug.
    target: &'a str,
    row: &'a TargetRow,
    optics: &'a TrainOptics,
    ladder: &'a [Duration],
    /// The camera's modes at the binning asked for.
    modes: &'a [CameraMode],
    model: &'a ExposureModel,
    fit: Option<&'a SkyFitRecord>,
    scales: &'a [FluxScale],
    /// The target's light frames.
    frames: &'a [FrameRecord],
    /// The catalogue stars of each frame of the target; `None` while the
    /// field is not known.
    fields: Option<&'a [Vec<FieldStar>]>,
    config: &'a Recommend,
    now: Timestamp,
}

/// How bright the target is in a mode, and what says so.
#[derive(Debug, Clone)]
struct Bright {
    peak: ElectronsPerSecond,
    basis: HighlightBasis,
    mode: Option<ModeKey>,
}

/// A filter's recommendation, the estimate it rests on if it does, and what
/// to look at before it is taken.
struct Judged {
    recommendation: Recommendation,
    estimate: Option<HighlightRecord>,
    warning: Option<String>,
}

impl Judge<'_> {
    /// The target's measured highlight for a frame in `mode`.
    fn measured(&self, filter: &str, mode: &ModeKey) -> Option<Bright> {
        let highlight = self
            .model
            .highlight(self.unique_id, self.target, Some(filter), mode)?;
        matches!(highlight.basis, HighlightBasis::Measured { .. }).then(|| Bright {
            peak: highlight.peak_e_per_s,
            basis: highlight.basis,
            mode: Some(highlight.mode.clone()),
        })
    }

    fn estimate(
        &self,
        filter: &str,
        fit: &FilterFit,
        binning: Binning,
    ) -> Option<(ElectronsPerSecond, Estimate)> {
        flux::estimate(
            self.row,
            Some(filter),
            self.scales,
            self.optics.pixel_scale_arcsec?,
            fit.typical_hfr_px,
            binning,
        )
    }

    fn judge(&self, filter: &str, share: Duration) -> Result<Judged> {
        let failed = |e: UnitError| refused(e.to_string());
        let sky = self.model.filter_sky(self.unique_id, Some(filter));
        let fit = self.fit.and_then(|fit| {
            fit.filters
                .iter()
                .find(|fit| fit.filter.as_deref() == Some(filter))
        });
        let (Some(sky), Some(fit)) = (sky, fit) else {
            return Ok(no_sky(filter, share));
        };
        let mut skies = Vec::with_capacity(self.modes.len());
        for mode in self.modes {
            let key = mode.key();
            let Some(level) =
                dark_level(self.model, self.unique_id, self.target, Some(filter), &key)
            else {
                return Ok(no_sky(filter, share));
            };
            skies.push(typical_sky(&level, sky, fit, &key).map_err(failed)?);
        }
        let binning = self.modes.first().map(|mode| mode.binning);
        let mut estimated = None;
        let mut brights = Vec::with_capacity(self.modes.len());
        for mode in self.modes {
            let bright = self.measured(filter, &mode.key());
            if bright.is_none() && estimated.is_none() {
                estimated = binning.and_then(|binning| self.estimate(filter, fit, binning));
            }
            brights.push(bright.or_else(|| {
                estimated.as_ref().map(|(peak, _)| Bright {
                    peak: *peak,
                    basis: HighlightBasis::Catalogue,
                    mode: None,
                })
            }));
        }
        let candidates: Vec<Candidate<'_>> = self
            .modes
            .iter()
            .zip(&skies)
            .zip(&brights)
            .map(|((mode, sky), bright)| Candidate {
                mode,
                sky: sky.e_per_s,
                peak: bright.as_ref().map(|bright| bright.peak),
            })
            .collect();
        let choice =
            choose(&candidates, self.ladder, self.config.swamp_target()).map_err(failed)?;
        let chosen = choice.as_ref().and_then(|choice| {
            let at = choice.index;
            Some((
                choice,
                candidates.get(at)?,
                skies.get(at)?,
                brights.get(at)?,
            ))
        });
        let Some((choice, candidate, sky, bright)) = chosen else {
            return Ok(no_sky(filter, share));
        };
        let estimate = estimated
            .filter(|_| {
                bright
                    .as_ref()
                    .is_some_and(|bright| bright.basis == HighlightBasis::Catalogue)
            })
            .map(|(peak, estimate)| HighlightRecord {
                camera_id: self.camera_id.to_owned(),
                unique_id: self.unique_id.to_owned(),
                target: self.target.to_owned(),
                filter: Some(filter.to_owned()),
                mode: candidate.mode.key(),
                peak_e_per_s: peak,
                evidence: Evidence::Catalogue { estimate },
                made_at: self.now,
            });
        let picked = Picked {
            choice,
            candidate,
            candidates: &candidates,
            sky,
            bright: bright.as_ref(),
        };
        Ok(Judged {
            recommendation: self.recommend(filter, share, fit, &picked),
            estimate,
            warning: self.unknown_stars(filter, fit),
        })
    }

    fn recommend(
        &self,
        filter: &str,
        share: Duration,
        fit: &FilterFit,
        picked: &Picked<'_>,
    ) -> Recommendation {
        let Picked {
            choice, candidate, ..
        } = picked;
        let mode = candidate.mode;
        let key = mode.key();
        let sub = choice.rung.sub;
        let goal = |quota| Goal {
            filter: filter.to_owned(),
            binning: key.binning,
            quota,
            readout_mode: key.readout_mode.clone(),
            gain: key.gain,
            offset: key.offset,
        };
        let mut goals = vec![goal(Quota::Time {
            integration: text(share),
            fallback_sub: text(sub),
        })];
        let mut reasons = picked.reasons(self.config.swamp_target());

        let peaks = self.star_peaks(filter, fit, key.binning);
        let stars = self.stars(filter, &key, sub, candidate, peaks);
        let brightest = stars.as_ref().and_then(|stars| stars.brightest.as_ref());
        let core = brightest.zip(peaks).and_then(|(star, peaks)| {
            let shortest = self.ladder.iter().min().copied()?;
            let core = star_core(mode, candidate.sky, peaks.of(star.v), sub, shortest)?;
            Some((star, core))
        });
        if let Some(stars) = &stars {
            reasons.extend(star_reasons(stars, core));
        }
        let mut darks = vec![text(sub)];
        if let Some((_, core)) = core {
            darks.push(text(core.exposure));
            goals.push(goal(Quota::Frames {
                exposure_duration: text(core.exposure),
                desired_count: core.count,
            }));
        }
        reasons.push(format!(
            "needs dark masters of {} at {}; rp does not say which exist",
            darks.join(" and "),
            settings(&key)
        ));
        Recommendation {
            filter: filter.to_owned(),
            share: text(share),
            goals,
            sky: Some(picked.sky.clone()),
            swamp_factor: Some(choice.rung.swamp_factor),
            read_noise_adds: Some(choice.rung.swamp_factor.read_noise_adds()),
            highlight: picked.highlight(),
            stars,
            overhead: Some(overhead(sub, self.config)),
            reasons,
        }
    }

    fn star_peaks(&self, filter: &str, fit: &FilterFit, binning: Binning) -> Option<StarPeaks> {
        self.scales
            .iter()
            .find(|flux| flux.filter.as_deref() == Some(filter))
            .zip(fit.typical_hfr_px)
            .map(|(flux, hfr)| StarPeaks::new(flux, hfr, binning))
    }

    /// What to tell when the target's frames hold more clipped regions with
    /// the shape of a star than the catalogue has stars that clip there: `rp`
    /// takes them for stars, and one may be a knot of the target. Of the
    /// frame that holds the most past the catalogue's.
    fn unknown_stars(&self, filter: &str, fit: &FilterFit) -> Option<String> {
        let radius = self.row.size_arcmin? / 2.0;
        let stars = flux::stars_about(self.row.coord, radius);
        let (_, regions, known, exposure) = self
            .frames
            .iter()
            .filter_map(|frame| {
                let highlight = frame.image_analysis.as_ref()?.target_highlight.as_ref()?;
                let regions = highlight.star_like_regions.len();
                let (of, exposure) = subject(frame, true).ok()?;
                if of.filter.as_deref() != Some(filter) {
                    return None;
                }
                let mode = self.modes.iter().find(|mode| mode.key() == of.mode)?;
                let limit = mode.usable_well_e.get() / exposure.as_secs_f64();
                let peaks = self.star_peaks(filter, fit, of.mode.binning)?;
                let known = stars
                    .iter()
                    .filter(|star| peaks.of(star.magnitude) > limit)
                    .count();
                let unknown = regions.checked_sub(known).filter(|unknown| *unknown > 0)?;
                Some((unknown, regions, known, exposure))
            })
            .max_by_key(|(unknown, ..)| *unknown)?;
        Some(format!(
            "in {filter}, the target's frames hold clipped regions with the shape of a star, \
             taken for stars, up to {regions} in one, where the catalogue has {known} that clip: \
             if one is a bright knot of the target, it clips in subs as long as {}",
            text(exposure.unsigned_abs())
        ))
    }

    /// The stars a frame of `sub` clips: `rp`'s count on the target's own
    /// frames like it, else the catalogue's.
    fn stars(
        &self,
        filter: &str,
        key: &ModeKey,
        sub: Duration,
        candidate: &Candidate<'_>,
        peaks: Option<StarPeaks>,
    ) -> Option<StarsAdvice> {
        // What a pixel over the sky needs to fill the well.
        let limit = candidate.mode.usable_well_e.get() / sub.as_secs_f64() - candidate.sky.get();
        let from_catalogue = self.fields.zip(peaks).map(|(fields, peaks)| {
            let clipping = |star: &&FieldStar| peaks.of(star.magnitude) > limit;
            let most = fields
                .iter()
                .map(|stars| stars.iter().filter(clipping).count())
                .max()
                .unwrap_or_default();
            let brightest = fields
                .iter()
                .filter_map(|stars| stars.first())
                .filter(clipping)
                .min_by(|a, b| a.magnitude.total_cmp(&b.magnitude))
                .map(|star| Star {
                    name: star.name.clone(),
                    v: star.magnitude,
                });
            (crate::sky::count(most), brightest)
        });
        let measured = self.stars_measured(filter, key, sub);
        let (clipped_per_frame, basis) = match (measured, &from_catalogue) {
            (Some((stars, frames)), _) => (stars, StarsBasis::Measured { frames }),
            (None, Some((stars, _))) => (*stars, StarsBasis::Catalogue),
            (None, None) => return None,
        };
        Some(StarsAdvice {
            clipped_per_frame,
            basis,
            clips_brighter_than_v: peaks
                .map(|peaks| peaks.magnitude(limit))
                .filter(|magnitude| magnitude.is_finite()),
            brightest: from_catalogue.and_then(|(_, brightest)| brightest),
        })
    }

    /// The median of the clipped stars `rp` counted on the target's frames
    /// of `sub` in `key`, and how many frames it is of: of the panel with
    /// the most.
    fn stars_measured(&self, filter: &str, key: &ModeKey, sub: Duration) -> Option<(u32, u32)> {
        let mut counts: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for frame in self.frames {
            let Ok((of, exposure)) = subject(frame, true) else {
                continue;
            };
            let is_sub = (exposure.as_secs_f64() - sub.as_secs_f64()).abs() < 0.01;
            if !is_sub || of.filter.as_deref() != Some(filter) || of.mode != *key {
                continue;
            }
            let stars = frame
                .image_analysis
                .as_ref()
                .and_then(|analysis| analysis.saturated_star_count);
            counts.entry(of.target).or_default().extend(stars);
        }
        counts
            .into_values()
            .filter_map(|mut stars| {
                stars.sort_unstable();
                let middle = stars.get(stars.len() / 2).copied()?;
                Some((middle, crate::sky::count(stars.len())))
            })
            .max()
    }
}

/// The share alone, of a filter no mode and sub can be chosen for.
fn no_sky(filter: &str, share: Duration) -> Judged {
    Judged {
        recommendation: Recommendation {
            filter: filter.to_owned(),
            share: text(share),
            goals: Vec::new(),
            sky: None,
            swamp_factor: None,
            read_noise_adds: None,
            highlight: None,
            stars: None,
            overhead: None,
            reasons: vec![
                "the model has no sky for it, so no camera mode and sub can be chosen: set them \
                 by hand, and fit_sky_model learns its sky from the frames"
                    .to_owned(),
            ],
        },
        estimate: None,
        warning: None,
    }
}

/// The mode and sub taken for a filter, and what they were judged by.
struct Picked<'a> {
    choice: &'a Choice,
    candidate: &'a Candidate<'a>,
    candidates: &'a [Candidate<'a>],
    sky: &'a SkyAdvice,
    bright: Option<&'a Bright>,
}

impl Picked<'_> {
    fn highlight(&self) -> Option<HighlightAdvice> {
        let bright = self.bright?;
        let Candidate { mode, sky, .. } = self.candidate;
        let key = mode.key();
        Some(HighlightAdvice {
            peak_e_per_s: bright.peak,
            basis: bright.basis,
            measured_in: bright
                .mode
                .as_ref()
                .filter(|measured| **measured != key)
                .map(ToString::to_string),
            well_fill: mode.well_fill(bright.peak, *sky, self.choice.rung.sub),
            clips_after: filled_after(mode.usable_well_e.get(), bright.peak.get() + sky.get()),
        })
    }

    /// Why this mode, this sub and this sky, and what the target's
    /// brightness rests on.
    fn reasons(&self, target: SwampFactor) -> Vec<String> {
        let mode = self.candidate.mode;
        let name = settings(&mode.key());
        let sub = text(self.choice.rung.sub);
        let mut reasons = Vec::new();
        for index in &self.choice.clipping {
            let Some(passed) = self.candidates.get(*index) else {
                continue;
            };
            let rate = passed.peak.map_or(0.0, ElectronsPerSecond::get) + passed.sky.get();
            reasons.push(format!(
                "{} would clip the target after {}, before its sub swamps the read noise",
                settings(&passed.mode.key()),
                filled_after(passed.mode.usable_well_e.get(), rate)
            ));
        }
        let noise = mode.read_noise_e.get();
        reasons.push(match self.choice.why {
            Why::Quietest if self.choice.clipping.is_empty() => {
                format!("{name}: the lowest read noise, {noise} e⁻")
            }
            Why::Quietest => {
                format!("{name}: {noise} e⁻, the lowest read noise that keeps the target unclipped")
            }
            Why::SwampsMostUnclipped => {
                format!("{name}: it swamps its read noise the most before the target clips")
            }
            Why::ClipsLeast => format!(
                "{name}: the target clips in every mode at {sub}, the shortest sub there is, and \
                 in this one the least"
            ),
        });
        let factor = self.choice.rung.swamp_factor;
        let adds = 100.0 * factor.read_noise_adds();
        let times = target.get();
        let reached = match self.choice.why {
            Why::Quietest if factor >= target => {
                format!("{sub} is the shortest sub whose sky swamps the read noise")
            }
            Why::Quietest => format!("no sub allowed swamps the read noise {times} times"),
            Why::SwampsMostUnclipped => {
                format!(
                    "no sub that keeps the target unclipped swamps the read noise {times} times"
                )
            }
            Why::ClipsLeast => "its sky over the square of its read noise".to_owned(),
        };
        reasons.push(format!(
            "{reached}: {:.1} times at {sub}, where the read noise adds {adds:.0} % to the noise",
            factor.get()
        ));
        let from = match self.sky.basis {
            SkyBasis::Target { frames } => format!("the target's own from {frames} frames"),
            SkyBasis::Typical { targets } => {
                format!("the filter's typical one of {targets} targets")
            }
        };
        reasons.push(format!(
            "for a sky of {:.2} e⁻/min, {from}, at the airmass and in the moonlight the filter is \
             typically imaged under",
            self.sky.e_per_s.get() * 60.0
        ));
        reasons.push(
            match self.bright.map(|bright| bright.basis) {
                None => "nothing says how bright the target is, so only the ladder limits the sub",
                Some(HighlightBasis::Catalogue) => {
                    "how bright the target is, is an estimate from the catalogue until its own \
                     frames are measured"
                }
                Some(HighlightBasis::Measured { at_least: true, .. }) => {
                    "the target clipped in every frame measured, so it may be brighter still"
                }
                Some(HighlightBasis::Measured { .. }) => {
                    "how bright the target is was measured on its frames"
                }
            }
            .to_owned(),
        );
        reasons
    }
}

fn star_reasons(stars: &StarsAdvice, core: Option<(&Star, StarCore)>) -> Vec<String> {
    let mut reasons = vec![match stars.basis {
        StarsBasis::Measured { frames } => format!(
            "{} stars clip in a frame, by the target's {frames} frames like it",
            stars.clipped_per_frame
        ),
        StarsBasis::Catalogue => format!(
            "{} catalogue stars clip in a frame; the catalogue thins out below V 8.5",
            stars.clipped_per_frame
        ),
    }];
    if let Some((star, core)) = core {
        let exposure = text(core.exposure);
        reasons.push(format!(
            "{} frames of {exposure} hold {}, V {:.1}, the brightest of them: their stack reaches \
             a signal-to-noise of {:.0} where the long sub clips",
            core.count, star.name, star.v, core.snr
        ));
        if core.clips {
            reasons.push(format!("{} still clips at {exposure}", star.name));
        }
    }
    reasons
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

/// The catalogue stars on each frame of the target, or `None` while the
/// train's field or a mosaic's panels are not known.
fn fields(row: &TargetRow, optics: &TrainOptics) -> Option<Vec<Vec<FieldStar>>> {
    let field = optics.field_of_view_degrees?;
    let angle = row
        .position_angle_degrees
        .or(optics.default_position_angle_degrees)
        .unwrap_or_default();
    let centres: Vec<_> = if row.mosaic.is_some() {
        row.panels.iter().map(|panel| panel.coord).collect()
    } else {
        vec![row.coord]
    };
    (!centres.is_empty()).then(|| {
        centres
            .into_iter()
            .map(|centre| flux::stars_in(centre, field, angle))
            .collect()
    })
}

/// Keep `estimates`, and what `recommendations` say of a camera and target.
async fn keep(
    store: &ExposureModelStore,
    of: (&str, &str, &str),
    estimates: Vec<HighlightRecord>,
    recommendations: &[Recommendation],
    now: Timestamp,
) -> Result<()> {
    store.put_highlights(estimates).await?;
    let records = recommendations
        .iter()
        .filter_map(|advice| RecommendationRecord::of(of, advice, now))
        .collect();
    store.put_recommendations(records).await?;
    Ok(())
}

/// Keep `taken`, and answer what is known at `now`: of the targets, only
/// what `taken` says when a `first_night` rules the frames before it out,
/// which the store may hold highlights of.
async fn known(
    store: &ExposureModelStore,
    taken: Vec<HighlightRecord>,
    first_night: Option<Date>,
    now: Timestamp,
) -> Result<ExposureModel> {
    let since: Vec<TargetHighlight> = taken.iter().map(HighlightRecord::published).collect();
    store.put_highlights(taken).await?;
    let mut model = store.publication(now).await?;
    if first_night.is_some() {
        model.target_highlights = since;
    }
    Ok(model)
}

/// What to tell of a fit that holds frames from before `first`; `None` when
/// it holds none.
fn older_sky(fit: Option<&SkyFitRecord>, first: Option<Date>) -> Option<String> {
    let first = first?;
    let reaches_back = fit?.first_night.is_none_or(|fitted| fitted < first);
    reaches_back.then(|| {
        format!(
            "the sky is of a fit whose frames go back before {first}; run fit_sky_model with the \
             same first_night"
        )
    })
}

/// Recommend the goals of a target, and keep and publish its highlights.
///
/// # Errors
///
/// [`ExposureModelError`] for a request that names a filter the train does
/// not have or a target `rp` does not, for a camera without a measured mode
/// at the binning or without dark exposures, and for a call to `rp` or the
/// store that failed.
pub async fn recommend_exposures(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    config: &Recommend,
    params: AdviceParams,
) -> Result<Advice> {
    let train = source.train(&params.train_id).await?;
    let camera_id = camera_of(&params.train_id, &train)?;
    let filters = train.filters.unwrap_or_default();
    check_ratio(&params.train_id, &params.ratio, &filters)?;
    let shares = shares(params.total, &params.ratio)?;

    let mut measured = store.current().await?;
    let unique_id = measured_camera(&measured, &camera_id)?;
    measured.retain(|record| record.unique_id == unique_id);
    let candidates: Vec<CameraMode> = measured
        .iter()
        .filter(|record| record.binning == params.binning)
        .map(crate::store::CameraModeRecord::published)
        .collect();
    if candidates.is_empty() {
        return Err(refused(format!(
            "camera '{camera_id}' has no measured mode at {}; run characterize_mode first",
            params.binning
        )));
    }
    let optics = source.optics(&params.train_id).await?;
    let ladder = ladder(&optics, &camera_id)?;
    let row = source.target_row(params.target.as_str()).await?;

    let mut frames = all_frames(
        source,
        &FitParams {
            train_id: params.train_id.clone(),
            first_night: params.first_night,
            last_night: None,
        },
    )
    .await?;
    frames.retain(|frame| {
        let of = frame.target.as_ref();
        of.is_some_and(|of| is_of(&of.slug, params.target.as_str()))
    });
    let now = Timestamp::now();
    let camera = Camera {
        camera_id: &camera_id,
        unique_id: &unique_id,
        has_wheel: true,
        modes: &measured,
    };
    let taken = highlights::take(camera, &frames, now);
    let model = known(store, taken.highlights, params.first_night, now).await?;
    let fits = store.current_sky_fits().await?;
    let fit = fits.iter().find(|fit| fit.unique_id == unique_id);
    let scales = fit
        .zip(optics.pixel_scale_arcsec)
        .map_or_else(Vec::new, |(fit, scale)| flux::flux_scales(fit, scale));
    let fields = fields(&row, &optics);
    let judge = Judge {
        camera_id: &camera_id,
        unique_id: &unique_id,
        target: params.target.as_str(),
        row: &row,
        optics: &optics,
        ladder: &ladder,
        modes: &candidates,
        model: &model,
        fit,
        scales: &scales,
        frames: &frames,
        fields: fields.as_deref(),
        config,
        now,
    };
    let mut recommendations = Vec::with_capacity(params.ratio.len());
    let mut estimates = Vec::new();
    let mut unknown_stars = Vec::new();
    for (part, share) in params.ratio.iter().zip(shares) {
        let judged = judge.judge(&part.filter, share)?;
        recommendations.push(judged.recommendation);
        estimates.extend(judged.estimate);
        unknown_stars.extend(judged.warning);
    }
    debug!(
        target = %params.target,
        frames = frames.len(),
        estimates = estimates.len(),
        "recommended exposures"
    );
    let of = (camera_id.as_str(), unique_id.as_str(), judge.target);
    keep(store, of, estimates, &recommendations, now).await?;
    let (published, mut warnings) = publish(source, store, "the target's highlights were").await;
    warnings.extend(older_sky(fit, params.first_night));
    warnings.extend(unknown_stars);
    Ok(Advice {
        target: params.target.to_string(),
        train_id: params.train_id,
        camera_id,
        unique_id,
        total: text(params.total),
        swamp_target: config.swamp_target(),
        recommendations,
        published,
        warnings,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod tests;
