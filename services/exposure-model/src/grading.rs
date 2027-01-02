//! `grade_frames` (docs/services/exposure-model.md § The grade).
//!
//! It hands a train's light frames to the grading crate, which measures each
//! against the others, and records the grades through `rp`, which judges
//! them. Everything here is arithmetic on what `rp` recorded. Nothing moves.

use std::collections::BTreeSet;

use jiff::civil::Date;
use rp_frame_grading::{Frame, Grade, GuideFlux, NoTransparency, Settings, Solution};
use serde::Serialize;
use tracing::{debug, info, warn};

use crate::config::Grading;
use crate::error::Result;
use crate::sky::{
    all_frames, camera_of, count, measured_at, measured_camera, refused, FitParams, FrameRecord,
    HeaderStatus, Judged, LeftOut, SkySource, Tally, Verdict,
};
use crate::store::{CameraModeRecord, ExposureModelStore};
use crate::workflow::Progress;

/// What `rp` calls the two metrics that read cloud frame by frame.
const TRANSPARENCY: &str = "transparency";
const BACKGROUND_RISE: &str = "background_rise";

/// What `grade_frames` is asked.
#[derive(Debug, Clone, Default)]
pub struct GradeParams {
    pub train_id: String,
    pub first_night: Option<Date>,
    pub last_night: Option<Date>,
    /// Leave out the nights that are graded already.
    pub only_new: bool,
}

impl GradeParams {
    fn asks_for(&self, night: Date) -> bool {
        self.first_night.is_none_or(|first| night >= first)
            && self.last_night.is_none_or(|last| night <= last)
    }
}

/// What became of the light frames of the nights asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GradedFrames {
    pub read: u32,
    /// Those of the nights passed over, because only new ones were asked
    /// for.
    pub held: u32,
    /// Those whose grade `rp` stored.
    pub graded: u32,
    /// Those whose record lacks what a grade needs.
    pub left_out: Vec<LeftOut>,
    /// Those whose grade `rp` did not store.
    pub failed: Vec<LeftOut>,
}

/// What the grades came to at `rp`'s thresholds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Verdicts {
    pub good: u32,
    pub rejected: u32,
}

/// The graded frames that fail a metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailingMetric {
    pub metric: String,
    pub frames: u32,
}

/// The graded frames by whether their FITS header took the grade.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FitsHeaders {
    pub written: u32,
    /// Those whose file could not be written. They make their night one to
    /// grade for `only_new`.
    pub behind: u32,
    /// Those captured without cards for a grade.
    pub unreserved: u32,
    /// Those no file is confirmed to be of.
    pub unconfirmed: u32,
}

/// How many of the graded frames lack each figure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Without {
    /// By why, in the words of the grade's `no_transparency`.
    pub transparency: Vec<LeftOut>,
    pub background_rise: u32,
    pub hfr_ratio: u32,
    pub star_count_ratio: u32,
    pub worth: u32,
}

/// The `grade_frames` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GradeOutcome {
    pub train_id: String,
    pub camera_id: String,
    /// The nights graded, the earliest first.
    pub nights: Vec<Date>,
    pub frames: GradedFrames,
    pub verdicts: Verdicts,
    pub fits_headers: FitsHeaders,
    pub failing: Vec<FailingMetric>,
    pub without: Without,
    /// The graded frames that fail on their background's rise while their
    /// transparency passes.
    pub background_against_transparency: u32,
}

/// How many reasons `failed` names. A refusal can name a file that differs
/// from frame to frame, and each would be a reason of its own.
const MOST_REASONS: usize = 5;
/// What the frames of every further reason are counted under.
const ANOTHER_REASON: &str = "another reason";

/// One more.
const fn add(counter: &mut u32) {
    *counter = counter.saturating_add(1);
}

/// The grade's word for why there is no transparency.
const fn name_of(reason: NoTransparency) -> &'static str {
    match reason {
        NoTransparency::NoGuideFlux => "no_guide_flux",
        NoTransparency::Unsolved => "unsolved",
        NoTransparency::NoAirmass => "no_airmass",
        NoTransparency::ShortRun => "short_run",
    }
}

/// The transparency and the background rise of a frame that fails on the
/// second while the first passes.
fn background_against_transparency(grade: &Grade, judged: &Judged) -> Option<(f64, f64)> {
    let fails = |metric: &str| judged.failing.iter().any(|failing| failing == metric);
    let figures = grade.transparency.ok().zip(grade.background_rise)?;
    (fails(BACKGROUND_RISE) && !fails(TRANSPARENCY)).then_some(figures)
}

// ---------------------------------------------------------------------------
// What is graded
// ---------------------------------------------------------------------------

/// The frame `record` is to the grading crate, and its night, or what its
/// record lacks for that.
fn frame_of(
    record: &FrameRecord,
    bias_adu: Option<f64>,
) -> std::result::Result<(Frame, Date), String> {
    let (Some(document_id), Some(night)) = (&record.document_id, record.night) else {
        return Err("it records no document id or night".to_owned());
    };
    let exposure = record.exposure_secs.filter(|secs| *secs > 0.0);
    let (Some(exposure_secs), Some(binning)) = (exposure, record.binning) else {
        return Err("it records no exposure or binning".to_owned());
    };
    let analysis = record.image_analysis.as_ref();
    let guiding = record.guiding.as_ref();
    let solution = record.solution.as_ref();
    let frame = Frame {
        document_id: document_id.clone(),
        night: night.to_string(),
        exposure_started_at: record.exposure_started_at,
        target: record.target.as_ref().map(|target| target.slug.clone()),
        filter: record.filter.clone(),
        exposure_secs,
        // Frames in two modes are two runs, whether the modes are named.
        readout_mode: record
            .readout_mode_name
            .clone()
            .or_else(|| record.readout_mode.map(|index| index.to_string())),
        gain: record.gain.map(i64::from),
        offset: record.offset.map(i64::from),
        binning: binning.to_string(),
        airmass: record.airmass,
        hfr: analysis.and_then(|analysis| analysis.hfr),
        star_count: analysis.and_then(|analysis| analysis.star_count),
        background_adu: analysis.and_then(|analysis| analysis.background_mean),
        bias_adu,
        guide_flux: guiding.and_then(|guiding| {
            let selection = guiding.selection.as_ref()?;
            Some(GuideFlux {
                relative_flux: guiding.relative_flux?,
                epoch: selection.epoch.clone(),
                selections: selection.selections,
            })
        }),
        solution: solution.map(|solution| Solution {
            ra_degrees: solution.ra_degrees,
            dec_degrees: solution.dec_degrees,
        }),
        offset_arcsec: solution.and_then(|solution| solution.offset_arcsec),
        guided_throughout: guiding.and_then(|guiding| guiding.guided_throughout),
    };
    Ok((frame, night))
}

/// The bias of `record`'s camera setting, where it has been measured.
fn bias_of(record: &FrameRecord, modes: &[CameraModeRecord]) -> Option<f64> {
    let mode = measured_at(modes, &record.mode_key()?).ok()?;
    Some(mode.bias_adu.get())
}

/// A frame as it is handed to the crate, and what its grade waits for.
#[derive(Debug)]
struct Gradable {
    frame: Frame,
    night: Date,
    /// Whether it has no grade yet, one without the bias that there is by
    /// now, or one its FITS header was left behind.
    is_due: bool,
}

/// What a call grades.
#[derive(Debug, Default)]
struct Plan {
    /// Every frame of the train a grade can be made of.
    frames: Vec<Gradable>,
    nights: BTreeSet<Date>,
    counts: GradedFrames,
}

/// Sort out of a train's `records` what `params` asks for.
fn plan(records: &[FrameRecord], modes: &[CameraModeRecord], params: &GradeParams) -> Plan {
    let mut frames = Vec::with_capacity(records.len());
    let mut left_out = Tally::default();
    for record in records {
        let bias = bias_of(record, modes);
        match frame_of(record, bias) {
            Ok((frame, night)) => frames.push(Gradable {
                frame,
                night,
                is_due: record.grading.as_ref().is_none_or(|grade| {
                    (grade.bias_adu.is_none() && bias.is_some())
                        || grade.fits_header == Some(HeaderStatus::Behind)
                }),
            }),
            Err(reason) if record.night.is_none_or(|night| params.asks_for(night)) => {
                left_out.add(reason);
            }
            Err(_) => {}
        }
    }
    let asked = || frames.iter().filter(|one| params.asks_for(one.night));
    let nights: BTreeSet<Date> = asked()
        .filter(|one| one.is_due || !params.only_new)
        .map(|one| one.night)
        .collect();
    let held = asked().filter(|one| !nights.contains(&one.night)).count();
    let read = count(asked().count()).saturating_add(left_out.total());
    Plan {
        counts: GradedFrames {
            read,
            held: count(held),
            left_out: left_out.0,
            ..GradedFrames::default()
        },
        frames,
        nights,
    }
}

/// A grade to record.
#[derive(Debug)]
struct Made {
    document_id: String,
    grade: Grade,
}

/// Grade the frames of `nights` among `frames`, those taken before
/// `reference` apart from the others. A star count is held against every
/// night handed to the crate, so all of them are.
///
/// Of a night the frames whose grade is due come last, so that a night
/// `only_new` takes, whose recording is broken off, still has one and is
/// taken again. A night graded again that has none is not: the call made
/// again grades it whole.
fn graded(
    frames: Vec<Gradable>,
    nights: &BTreeSet<Date>,
    reference: Option<Date>,
    settings: &Settings,
) -> Vec<Made> {
    let (before, since): (Vec<_>, Vec<_>) = frames
        .into_iter()
        .partition(|one| reference.is_some_and(|first| one.night < first));
    let grade_side = |side: Vec<Gradable>| -> Vec<_> {
        let (side, places): (Vec<Frame>, Vec<(Date, bool)>) = side
            .into_iter()
            .map(|one| (one.frame, (one.night, one.is_due)))
            .unzip();
        let grades = rp_frame_grading::grade(&side, settings);
        let asked = grades
            .into_iter()
            .zip(places)
            .filter(|(_, (night, _))| nights.contains(night));
        asked
            .map(|(graded, place)| {
                let made = Made {
                    document_id: graded.frame.document_id.clone(),
                    grade: graded.grade,
                };
                ((place, graded.frame.exposure_started_at), made)
            })
            .collect()
    };
    let mut made = grade_side(before);
    made.extend(grade_side(since));
    made.sort_by_key(|(order, _)| *order);
    made.into_iter().map(|(_, made)| made).collect()
}

// ---------------------------------------------------------------------------
// The tool
// ---------------------------------------------------------------------------

/// What the recorded grades came to.
#[derive(Debug, Default)]
struct Sum {
    graded: u32,
    failed: Tally,
    verdicts: Verdicts,
    fits_headers: FitsHeaders,
    failing: Tally,
    no_transparency: Tally,
    without: Without,
    background_against_transparency: u32,
}

impl Sum {
    fn add(&mut self, document_id: &str, grade: &Grade, judged: Judged) {
        add(&mut self.graded);
        add(match judged.verdict {
            Verdict::Good => &mut self.verdicts.good,
            Verdict::Rejected => &mut self.verdicts.rejected,
        });
        add(match judged.fits_header {
            HeaderStatus::Written => &mut self.fits_headers.written,
            HeaderStatus::Behind => &mut self.fits_headers.behind,
            HeaderStatus::Unreserved => &mut self.fits_headers.unreserved,
            HeaderStatus::Unconfirmed => &mut self.fits_headers.unconfirmed,
        });
        if let Err(reason) = grade.transparency {
            self.no_transparency.add(name_of(reason).to_owned());
        }
        for (figure, without) in [
            (grade.background_rise, &mut self.without.background_rise),
            (grade.hfr_ratio, &mut self.without.hfr_ratio),
            (grade.star_count_ratio, &mut self.without.star_count_ratio),
            (grade.worth, &mut self.without.worth),
        ] {
            if figure.is_none() {
                add(without);
            }
        }
        if let Some((transparency, background_rise)) =
            background_against_transparency(grade, &judged)
        {
            add(&mut self.background_against_transparency);
            info!(
                document_id,
                transparency,
                background_rise,
                "the background rejects a frame whose transparency passes"
            );
        }
        for metric in judged.failing {
            self.failing.add(metric);
        }
    }

    /// Count a grade `rp` did not store under its `reason`, and past
    /// [`MOST_REASONS`] of them with those of every further one.
    fn fail(&mut self, reason: String) {
        let is_named = self.failed.0.iter().any(|entry| entry.reason == reason);
        let reason = if is_named || self.failed.0.len() < MOST_REASONS {
            reason
        } else {
            ANOTHER_REASON.to_owned()
        };
        self.failed.add(reason);
    }
}

/// Measure the train's light frames against each other and record the
/// grades of the nights asked for.
///
/// # Errors
///
/// [`ExposureModelError`](crate::error::ExposureModelError) for a train
/// without a camera, for a call to `rp` or the store that failed, for a
/// cancelled call, and where `rp` stored none of the grades. A grade
/// recorded before the error stays. One grade `rp` does not store is
/// counted and leaves the others.
pub async fn grade_frames(
    source: &dyn SkySource,
    store: &ExposureModelStore,
    config: &Grading,
    params: GradeParams,
    progress: &dyn Progress,
) -> Result<GradeOutcome> {
    let train = source.train(&params.train_id).await?;
    let camera_id = camera_of(&params.train_id, &train)?;
    let mut modes = store.current().await?;
    // A camera without a measured mode has frames without a bias.
    let unique_id = measured_camera(&modes, &camera_id).ok();
    modes.retain(|record| unique_id.as_deref() == Some(record.unique_id.as_str()));
    let every_night = FitParams {
        train_id: params.train_id.clone(),
        ..FitParams::default()
    };
    let records = all_frames(source, &every_night).await?;
    let Plan {
        frames,
        nights,
        mut counts,
    } = plan(&records, &modes, &params);
    let reference = config.reference_first_night(&params.train_id);
    debug!(train_id = %params.train_id, frames = frames.len(), ?nights, ?reference, "grading the frames");

    let settings = *config.settings();
    let of = nights.clone();
    // Each frame of a few thousand is held against those around it.
    let made = tokio::task::spawn_blocking(move || graded(frames, &of, reference, &settings))
        .await
        .map_err(|e| refused(format!("grading the frames failed: {e}")))?;

    let mut sum = Sum::default();
    let total = made.len();
    for (done, Made { document_id, grade }) in (1_u32..).zip(&made) {
        match source.record_grading(document_id, grade).await {
            Ok(judged) => sum.add(document_id, grade, judged),
            Err(e) if e.ends_run() => return Err(e),
            Err(e) => {
                warn!(document_id, error = %e, "a frame's grade was not recorded");
                // The same refusal of many frames is one reason.
                sum.fail(e.to_string().replace(document_id, "<document_id>"));
            }
        }
        let message = format!("frame {done} of {total}");
        progress.tick(f64::from(done), message).await;
    }
    if sum.graded == 0 && !sum.failed.0.is_empty() {
        return Err(refused(format!("rp stored no grade: {}", sum.failed)));
    }
    counts.graded = sum.graded;
    counts.failed = sum.failed.0;
    Ok(GradeOutcome {
        train_id: params.train_id,
        camera_id,
        nights: nights.into_iter().collect(),
        frames: counts,
        verdicts: sum.verdicts,
        fits_headers: sum.fits_headers,
        failing: sum
            .failing
            .0
            .into_iter()
            .map(|entry| FailingMetric {
                metric: entry.reason,
                frames: entry.frames,
            })
            .collect(),
        without: Without {
            transparency: sum.no_transparency.0,
            ..sum.without
        },
        background_against_transparency: sum.background_against_transparency,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
