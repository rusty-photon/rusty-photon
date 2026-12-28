//! The temperature fit (docs/services/focus-model.md §
//! `calibrate_temperature`).
//!
//! How far the focuser moves per degree, fitted by least squares over
//! the runs the train has already recorded. Nothing here moves, takes
//! a frame or reads a probe: the measurements were made on the nights
//! the runs were, and this reads them back.
//!
//! Filters are put on one scale before the fit, because two filters
//! focus in different places and a line drawn through both would read
//! that difference as temperature. The offset is only needed when the
//! runs mix filters: a constant shifts the line without tilting it.
//!
//! A cut-off leaves out the runs from before a mechanical change to
//! the train, which moved focus at the same temperature: a line
//! through both sides of the change reads its step as temperature.
//!
//! Short focuses are fitted beside the sweeps, about an intercept of
//! their own: a short focus reads a constant few steps from the sweeps
//! around it, which a line through both kinds would read as temperature
//! wherever the two sit at different temperatures.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::Serialize;
use tracing::debug;

use crate::config::Config;
use crate::error::{FocusModelError, Result};
use crate::store::{FocusRecord, FocusStore};
use crate::sweep::SweepMethod;
use crate::workflow::{resolve_train, stale_fields, FocusRig};

/// Recorded runs the fit left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnusedRuns {
    /// What those runs did instead, in the past tense so the count
    /// reads in front of it: "7 did not confirm".
    pub why: String,
    pub runs: usize,
}

/// The `calibrate_temperature` result.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CalibrationView {
    pub train_id: String,
    /// The slope of the fitted line: focuser steps per °C.
    pub coefficient_steps_per_c: f64,
    /// How many runs the fit used.
    pub runs: usize,
    /// How many of those runs were short focuses.
    pub short_runs: usize,
    /// The temperature range those runs cover: the wider of the ranges
    /// the sweeps and the short runs each cover when both were fitted,
    /// the one each kind's slope stands on.
    pub span_c: f64,
    /// The root mean square of those runs about the fitted line — the
    /// night-to-night scatter, in focuser steps.
    pub residual_steps: f64,
    /// How far the short runs' line sits from the sweeps', in steps;
    /// `None` unless both kinds were fitted.
    pub short_offset_steps: Option<f64>,
    /// The filters the fitted runs were taken through, in name order;
    /// empty on a train with no wheel.
    pub filters: Vec<String>,
    /// The offsets the fit subtracted to put those filters on one
    /// scale, and what the coefficient stands or falls with: a later
    /// write that moves one of them drops the coefficient. Empty when
    /// the fit needed none.
    pub offsets_used: BTreeMap<String, i32>,
    /// The cut-off the call named, in UTC: the runs recorded before it
    /// are counted in `unused` rather than fitted. `None` when the fit
    /// judged every run the record holds.
    pub since: Option<String>,
    /// The recorded runs the fit left out, by reason.
    pub unused: Vec<UnusedRuns>,
}

/// One run the fit can use.
#[derive(Debug, Clone)]
struct Candidate {
    temperature_c: f64,
    position: i32,
    filter: Option<String>,
    short: bool,
}

/// One run on the reference scale: what it measured, at what
/// temperature, and whether a short focus measured it.
#[derive(Debug, Clone, Copy)]
struct Sample {
    temperature_c: f64,
    position: f64,
    short: bool,
}

/// The candidate runs on one scale: the samples, the filters they
/// came through, and the offsets that put them there.
#[derive(Debug, Default)]
struct Scaled {
    samples: Vec<Sample>,
    filters: Vec<String>,
    offsets_used: BTreeMap<String, i32>,
}

/// A fitted line.
#[derive(Debug, Clone, Copy)]
struct Fit {
    coefficient: f64,
    residual: f64,
    /// The short runs' intercept less the sweeps', when both were
    /// fitted.
    short_offset: Option<f64>,
}

/// The runs the fit could not use, counted by reason. The fixed
/// reasons come first in the order a run is judged by them; the
/// missing offsets follow, sorted by their own text, so the same
/// record always accounts for itself the same way.
#[derive(Debug, Default)]
struct Excluded {
    /// The cut-off the runs were judged against, which the reason
    /// for the ones before it names.
    since: Option<Timestamp>,
    no_time: usize,
    before_since: usize,
    unconfirmed: usize,
    no_position: usize,
    no_temperature: usize,
    no_offset: BTreeMap<String, usize>,
    flat_sweeps: usize,
    flat_short: usize,
}

impl Excluded {
    /// Count a run whose filter the record has no offset for.
    fn no_offset_for(&mut self, filter: &str) {
        self.count(format!("had no offset for '{filter}'"));
    }

    /// Count a run the wheel named no filter for. On a train with a
    /// wheel that is an unknown filter rather than the absence of
    /// one, and nothing says two such runs went through the same
    /// glass.
    fn no_filter(&mut self) {
        self.count("carried no filter".to_owned());
    }

    fn count(&mut self, why: String) {
        let count = self.no_offset.entry(why).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// The reasons as the result reports them, empty ones dropped.
    fn into_unused(self) -> Vec<UnusedRuns> {
        let mut unused: Vec<UnusedRuns> = Vec::new();
        push_reason(
            &mut unused,
            "recorded no readable time".to_owned(),
            self.no_time,
        );
        if let Some(since) = self.since {
            push_reason(
                &mut unused,
                format!("ran before {since}"),
                self.before_since,
            );
        }
        push_reason(&mut unused, "did not confirm".to_owned(), self.unconfirmed);
        push_reason(
            &mut unused,
            "recorded no position".to_owned(),
            self.no_position,
        );
        push_reason(
            &mut unused,
            "carried no temperature reading".to_owned(),
            self.no_temperature,
        );
        for (why, runs) in self.no_offset {
            push_reason(&mut unused, why, runs);
        }
        push_reason(
            &mut unused,
            "came from the sweeps, which span no temperature".to_owned(),
            self.flat_sweeps,
        );
        push_reason(
            &mut unused,
            "came from the short focuses, which span no temperature".to_owned(),
            self.flat_short,
        );
        unused
    }
}

fn push_reason(unused: &mut Vec<UnusedRuns>, why: String, runs: usize) {
    if runs > 0 {
        unused.push(UnusedRuns { why, runs });
    }
}

/// One more run left out.
const fn one_more(count: &mut usize) {
    *count = count.saturating_add(1);
}

/// The runs a coefficient can be fitted from: the sweeps and short
/// focuses that confirmed, carrying both a position and the temperature
/// they were measured at, recorded at or after the cut-off when there
/// is one.
///
/// A run whose time does not read as a timestamp is left out under a
/// cut-off, because nothing places it after one. Without a cut-off no
/// run's time is read.
fn candidates(record: &FocusRecord, since: Option<Timestamp>) -> (Vec<Candidate>, Excluded) {
    let mut candidates = Vec::new();
    let mut excluded = Excluded {
        since,
        ..Excluded::default()
    };
    for run in &record.runs {
        if let Some(cutoff) = since {
            match run.at.parse::<Timestamp>() {
                Err(_) => {
                    one_more(&mut excluded.no_time);
                    continue;
                }
                Ok(at) if at < cutoff => {
                    one_more(&mut excluded.before_since);
                    continue;
                }
                Ok(_) => {}
            }
        }
        if !run.outcome.is_confirmed() {
            one_more(&mut excluded.unconfirmed);
            continue;
        }
        let Some(position) = run.position else {
            one_more(&mut excluded.no_position);
            continue;
        };
        let Some(temperature_c) = run.temperature_c else {
            one_more(&mut excluded.no_temperature);
            continue;
        };
        candidates.push(Candidate {
            temperature_c,
            position,
            filter: run.filter.clone(),
            short: run.method == SweepMethod::Short,
        });
    }
    (candidates, excluded)
}

/// The candidates less a kind of run whose runs all sit at one
/// temperature beside a kind that spans some: fitted about an intercept
/// of its own, such a kind adds nothing to the slope, and would only
/// pad the run count the threshold is held against and the residual it
/// fits exactly. Two kinds that both span nothing, or one alone, are
/// left for the span threshold to refuse.
fn without_a_flat_kind(candidates: Vec<Candidate>, excluded: &mut Excluded) -> Vec<Candidate> {
    let span = |short: bool| {
        let mut temperatures = candidates
            .iter()
            .filter(|candidate| candidate.short == short)
            .map(|candidate| candidate.temperature_c)
            .peekable();
        temperatures.peek().is_some().then(|| span_of(temperatures))
    };
    let flat = match (span(true), span(false)) {
        (Some(short), Some(sweeps)) if short <= 0.0 && sweeps > 0.0 => true,
        (Some(short), Some(sweeps)) if sweeps <= 0.0 && short > 0.0 => false,
        _ => return candidates,
    };
    let (left_out, kept): (Vec<Candidate>, Vec<Candidate>) = candidates
        .into_iter()
        .partition(|candidate| candidate.short == flat);
    if flat {
        excluded.flat_short = left_out.len();
    } else {
        excluded.flat_sweeps = left_out.len();
    }
    kept
}

/// Put the candidates on one scale, and name the filters they came
/// through.
///
/// Runs that all came through one filter need no offset at all: the
/// filter's own distance from the reference is a constant, and a
/// constant shifts the line without tilting it, so a train whose
/// offsets were never measured still has a coefficient. Once the runs
/// mix filters each needs its own offset, and one whose filter the
/// record has no offset for cannot be placed against the rest.
///
/// A run the wheel named no filter for is dropped before any of that.
/// On a train with a wheel, no filter recorded means an unknown one
/// rather than none, and two unknowns are not one scale. On a train
/// without a wheel every run is that way and they are all the same
/// scale, which is why the record's own wheel decides.
///
/// Whether the runs mix filters is asked again after the unplaceable
/// ones are dropped: what is left may be one filter after all, and a
/// fit that rests on no offset is one no later offset can move.
fn on_one_scale(
    record: &FocusRecord,
    candidates: Vec<Candidate>,
    excluded: &mut Excluded,
) -> Scaled {
    let wheel = record.filters.is_some();
    let mut kept: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        if wheel && candidate.filter.is_none() {
            excluded.no_filter();
        } else {
            kept.push(candidate);
        }
    }
    if distinct_filters(&kept).len() > 1 {
        let mut placeable = Vec::new();
        for candidate in kept {
            match candidate
                .filter
                .as_deref()
                .map(|name| (name, record.offset_for(Some(name))))
            {
                Some((name, None)) => excluded.no_offset_for(name),
                _ => placeable.push(candidate),
            }
        }
        kept = placeable;
    }
    let mixed = distinct_filters(&kept).len() > 1;
    let mut samples = Vec::new();
    let mut filters = BTreeSet::new();
    let mut offsets_used = BTreeMap::new();
    for candidate in kept {
        // Every run still here has an offset when one is needed: the
        // ones without were dropped when the filters were counted.
        let offset = if mixed {
            candidate
                .filter
                .as_deref()
                .and_then(|name| record.offset_for(Some(name)))
                .unwrap_or_default()
        } else {
            0
        };
        if let Some(name) = candidate.filter {
            if mixed {
                offsets_used.insert(name.clone(), offset);
            }
            filters.insert(name);
        }
        samples.push(Sample {
            temperature_c: candidate.temperature_c,
            position: f64::from(candidate.position) - f64::from(offset),
            short: candidate.short,
        });
    }
    Scaled {
        samples,
        filters: filters.into_iter().collect(),
        offsets_used,
    }
}

/// The distinct filters a set of runs came through, a run with none
/// counting as its own.
fn distinct_filters(candidates: &[Candidate]) -> BTreeSet<Option<&str>> {
    candidates
        .iter()
        .map(|candidate| candidate.filter.as_deref())
        .collect()
}

/// Thousandths of a degree in a degree: the resolution a span is
/// measured to.
const THOUSANDTHS_PER_C: f64 = 1000.0;

/// The temperature range the samples cover, to a thousandth of a
/// degree. Not finite when the readings are far enough apart to
/// overflow the subtraction or its count of thousandths, which no
/// probe reports and a hand-written record can still hold.
///
/// A reading is a short decimal — tenths of a degree, or an `f32`
/// widened to `f64` — that binary floating point carries inexactly,
/// so the difference of two carries a residue: 5.1 − 2.1 is
/// 2.9999999999999996, and two widened `f32`s 3.00 apart are up to a
/// few millionths of a degree off it. To the thousandth, a span is the
/// one the readings show, so a span that is the threshold in their
/// decimals meets the threshold, and that is the span written.
fn span_c(samples: &[Sample]) -> f64 {
    span_of(samples.iter().map(|sample| sample.temperature_c))
}

/// [`span_c`] over the readings themselves.
fn span_of(temperatures: impl Iterator<Item = f64>) -> f64 {
    let mut lowest = f64::INFINITY;
    let mut highest = f64::NEG_INFINITY;
    for temperature in temperatures {
        lowest = lowest.min(temperature);
        highest = highest.max(temperature);
    }
    ((highest - lowest) * THOUSANDTHS_PER_C).round() / THOUSANDTHS_PER_C
}

/// The span a fit with an intercept for each kind of run stands on: the
/// wider of the [`span_c`]s the sweeps and the short runs each cover,
/// a kind with no run spanning nothing. Each kind's slope comes from the
/// temperatures within it, so two kinds that each span a degree, ten
/// degrees apart, give a degree's slope between them, not ten.
fn span_within_kinds(samples: &[Sample]) -> f64 {
    [true, false]
        .into_iter()
        .map(|short| -> Vec<Sample> {
            samples
                .iter()
                .filter(|sample| sample.short == short)
                .copied()
                .collect()
        })
        .filter(|kind| !kind.is_empty())
        .map(|kind| span_c(&kind))
        .fold(f64::NEG_INFINITY, f64::max)
}

/// The least-squares line through the samples, the sweeps and the short
/// runs each about an intercept of their own: the slope in steps per
/// °C the two kinds share, the root mean square of the samples about
/// their kind's line, and the distance between the two lines when both
/// kinds are there. With one kind it is the one line through them all.
///
/// The error is the clause a refusal finishes "their temperatures …"
/// with. Readings far enough apart overflow the sums the slope is
/// built from, and readings close enough together underflow the one
/// it divides by; neither leaves a slope worth writing. The span
/// check ahead of this rules out the second, readings less than half
/// a thousandth apart spanning 0 °C, and the fit refuses it all the
/// same rather than trust its caller for a finite slope.
fn fit(samples: &[Sample]) -> std::result::Result<Fit, &'static str> {
    let short = Means::of(samples.iter().filter(|sample| sample.short));
    let sweeps = Means::of(samples.iter().filter(|sample| !sample.short));
    let means = |sample: &Sample| if sample.short { short } else { sweeps };
    let mut stt = 0.0_f64;
    let mut stp = 0.0_f64;
    for sample in samples {
        let kind = means(sample);
        let dt = sample.temperature_c - kind.temperature_c;
        stt = dt.mul_add(dt, stt);
        stp = dt.mul_add(sample.position - kind.position, stp);
    }
    if !stt.is_finite() || !stp.is_finite() {
        return Err("lie too far apart for the sums a line is fitted from");
    }
    let coefficient = stp / stt;
    if !coefficient.is_finite() {
        return Err("lie too close together to give a finite coefficient");
    }
    let intercept = |kind: Means| coefficient.mul_add(-kind.temperature_c, kind.position);
    let mut squares = 0.0_f64;
    let mut n = 0.0_f64;
    for sample in samples {
        let line = intercept(means(sample));
        let residual = sample.position - coefficient.mul_add(sample.temperature_c, line);
        squares = residual.mul_add(residual, squares);
        n += 1.0;
    }
    let short_offset =
        (short.runs > 0 && sweeps.runs > 0).then(|| intercept(short) - intercept(sweeps));
    Ok(Fit {
        coefficient,
        residual: (squares / n).sqrt(),
        short_offset,
    })
}

/// The mean temperature and position of one kind of run, and how many
/// there are.
#[derive(Debug, Clone, Copy)]
struct Means {
    runs: usize,
    temperature_c: f64,
    position: f64,
}

impl Means {
    fn of<'a>(samples: impl Iterator<Item = &'a Sample>) -> Self {
        let mut runs = 0_usize;
        let mut sum_t = 0.0_f64;
        let mut sum_p = 0.0_f64;
        for sample in samples {
            runs = runs.saturating_add(1);
            sum_t += sample.temperature_c;
            sum_p += sample.position;
        }
        let n = f64::from(u32::try_from(runs).unwrap_or(u32::MAX));
        Self {
            runs,
            temperature_c: sum_t / n,
            position: sum_p / n,
        }
    }
}

/// The account a refusal gives of the runs it could not use: ": of
/// the 12 recorded, 7 did not confirm and 2 carried no temperature
/// reading", and nothing at all when it used every run there was.
fn left_out(recorded: usize, unused: &[UnusedRuns]) -> String {
    let mut parts: Vec<String> = unused
        .iter()
        .map(|entry| format!("{} {}", entry.runs, entry.why))
        .collect();
    let Some(last) = parts.pop() else {
        return String::new();
    };
    let counted = if parts.is_empty() {
        last
    } else {
        format!("{} and {last}", parts.join(", "))
    };
    format!(": of the {recorded} recorded, {counted}")
}

/// A refusal for readings no line can be drawn through, `why`
/// finishing "their temperatures ...".
fn no_line(runs: usize, train_id: &str, why: &str) -> FocusModelError {
    FocusModelError::Workflow(format!(
        "the {runs} runs of train '{train_id}' do not fit a line: their temperatures {why}"
    ))
}

/// Fit the record, or refuse naming the threshold it fell short of.
fn fit_record(
    record: &FocusRecord,
    config: &Config,
    train_id: &str,
    since: Option<Timestamp>,
) -> Result<CalibrationView> {
    let recorded = record.runs.len();
    let (candidates, mut excluded) = candidates(record, since);
    let candidates = without_a_flat_kind(candidates, &mut excluded);
    let scaled = on_one_scale(record, candidates, &mut excluded);
    let samples = scaled.samples;
    let runs = samples.len();

    let needed = config.min_calibration_runs.get();
    if runs < needed {
        let account = left_out(recorded, &excluded.into_unused());
        return Err(FocusModelError::Workflow(format!(
            "a coefficient needs {needed} runs (min_calibration_runs) \
             and train '{train_id}' has {runs}{account}"
        )));
    }

    let span = span_within_kinds(&samples);
    if !span.is_finite() {
        return Err(no_line(runs, train_id, "span no finite range"));
    }
    let narrowest = config.min_calibration_span_c.get();
    if span < narrowest {
        let both =
            samples.iter().any(|sample| sample.short) && samples.iter().any(|sample| !sample.short);
        let within = if both {
            format!(" within one kind of run, {} °C together", span_c(&samples))
        } else {
            String::new()
        };
        return Err(FocusModelError::Workflow(format!(
            "a coefficient needs a temperature span of {narrowest} °C \
             (min_calibration_span_c) and the {runs} runs of train '{train_id}' span {span} °C{within}"
        )));
    }

    let fitted = fit(&samples).map_err(|why| no_line(runs, train_id, why))?;

    Ok(CalibrationView {
        train_id: train_id.to_owned(),
        coefficient_steps_per_c: fitted.coefficient,
        runs,
        short_runs: samples.iter().filter(|sample| sample.short).count(),
        span_c: span,
        residual_steps: fitted.residual,
        short_offset_steps: fitted.short_offset,
        filters: scaled.filters,
        offsets_used: scaled.offsets_used,
        since: since.map(|cutoff| cutoff.to_string()),
        unused: excluded.into_unused(),
    })
}

/// The cut-off a call names, as an instant. An RFC 3339 timestamp
/// carries its offset; a date alone, or a time without one, names a
/// different instant in every time zone, and is refused rather than
/// guessed at.
fn parse_since(since: &str) -> Result<Timestamp> {
    since.parse().map_err(|e| {
        FocusModelError::Workflow(format!(
            "since '{since}' is not an RFC 3339 timestamp such as 2026-11-30T00:00:00Z: {e}"
        ))
    })
}

/// The `calibrate_temperature` body: fit the record's own runs, those
/// recorded since `since` when the call names it, and write the
/// coefficient with the cut-off it was fitted from.
///
/// The fit and the write are one critical section of the store, so the
/// coefficient describes the record it lands on. A stale record is
/// refused rather than fitted: no run measured through another camera
/// or focuser describes this rig, and a fit is exactly the place that
/// would launder them into one number.
///
/// # Errors
///
/// Returns a [`FocusModelError::Workflow`] for a `since` that is not
/// an RFC 3339 timestamp, the resolution errors of [`resolve_train`],
/// a [`FocusModelError::Workflow`] for a train with no record, a stale
/// record, too few runs, too narrow a span or runs no line fits, and
/// the store's.
pub async fn calibrate_temperature(
    rig: &dyn FocusRig,
    store: &FocusStore,
    config: &Config,
    train_id: &str,
    since: Option<&str>,
) -> Result<CalibrationView> {
    let since = since.map(parse_since).transpose()?;
    let ctx = resolve_train(rig, config, train_id).await?;
    let (_, view) = store
        .update(train_id, move |held| {
            let Some(mut record) = held else {
                return Err(FocusModelError::Workflow(format!(
                    "train '{train_id}' has no focus model"
                )));
            };
            let stale = stale_fields(Some(&record), &ctx);
            if !stale.is_empty() {
                return Err(FocusModelError::Workflow(format!(
                    "train '{train_id}' has a stale focus model: {}; no run measured \
                     through the old rig fits this one",
                    stale.join("; ")
                )));
            }
            let view = fit_record(&record, config, train_id, since)?;
            record.set_temperature_coefficient(
                Some(view.coefficient_steps_per_c),
                view.runs,
                view.span_c,
                view.offsets_used.clone(),
                view.since.clone(),
            );
            Ok::<_, FocusModelError>((record, view))
        })
        .await?;
    debug!(
        train_id,
        coefficient = view.coefficient_steps_per_c,
        runs = view.runs,
        short_runs = view.short_runs,
        short_offset_steps = view.short_offset_steps,
        span_c = view.span_c,
        since = view.since.as_deref(),
        "the temperature coefficient was fitted"
    );
    Ok(view)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::sizing::SweepSource;
    use crate::store::{FocusRun, RunOutcome};
    use crate::workflow::{MockFocusRig, TrainInfo};

    /// The defaults: five runs over three degrees.
    const DEFAULTS: &str = r#"{ "mcp_server_url": "http://127.0.0.1:1/mcp" }"#;
    /// Three runs is enough, so a test can say what it means with
    /// three of them.
    const THREE_RUNS: &str = r#"{
        "mcp_server_url": "http://127.0.0.1:1/mcp", "min_calibration_runs": 3
    }"#;

    fn config(json: &str) -> Config {
        crate::config::parse_config(json, "test").unwrap()
    }

    fn wheel_filters() -> Vec<String> {
        ["Luminance", "Ha", "OIII"]
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    fn train_info(wheel: bool) -> TrainInfo {
        TrainInfo {
            camera_id: Some("main-cam".to_owned()),
            filter_wheel_id: wheel.then(|| "main-fw".to_owned()),
            filters: wheel.then(wheel_filters),
            terminal_focuser_id: Some("main-focuser".to_owned()),
            ..TrainInfo::default()
        }
    }

    /// A rig that answers `get_train_info` for the reference train and
    /// nothing else: the fit reads the store, not the sky.
    fn rig(wheel: bool) -> MockFocusRig {
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(move |_| Box::pin(async move { Ok(train_info(wheel)) }));
        rig
    }

    /// A run that confirmed at `position`, measured at `temperature_c`.
    fn confirmed(day: u32, filter: Option<&str>, temperature_c: f64, position: i32) -> FocusRun {
        let mut run = FocusRun::new(
            format!("2026-09-{day:02}T20:00:00Z"),
            filter.map(str::to_owned),
            RunOutcome::Confirmed,
            17,
            68,
            SweepSource::Derived,
        );
        run.position = Some(position);
        run.temperature_c = Some(temperature_c);
        run.hfr = Some(1.2);
        run
    }

    /// A run that measured nothing.
    fn failed(day: u32) -> FocusRun {
        FocusRun::new(
            format!("2026-09-{day:02}T20:00:00Z"),
            Some("Luminance".to_owned()),
            RunOutcome::NotEnoughStars,
            17,
            68,
            SweepSource::Derived,
        )
    }

    fn record_of(runs: Vec<FocusRun>, wheel: bool) -> FocusRecord {
        let mut record = FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            wheel.then(wheel_filters),
        );
        for run in runs {
            record.push_run(run, 500);
        }
        record
    }

    /// Five nights three degrees apart, sixty steps lower each time.
    fn a_line_of_five() -> Vec<FocusRun> {
        vec![
            confirmed(1, Some("Luminance"), 5.0, 24_950),
            confirmed(2, Some("Luminance"), 8.0, 24_890),
            confirmed(3, Some("Luminance"), 11.0, 24_830),
            confirmed(4, Some("Luminance"), 14.0, 24_770),
            confirmed(5, Some("Luminance"), 17.0, 24_710),
        ]
    }

    async fn stored(runs: Vec<FocusRun>) -> FocusStore {
        let store = FocusStore::in_memory();
        store.put(record_of(runs, true)).await.unwrap();
        store
    }

    #[tokio::test]
    async fn a_line_through_the_recorded_runs_is_the_coefficient() {
        let store = stored(a_line_of_five()).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!(view.runs, 5);
        assert_eq!(view.span_c, 12.0);
        assert_eq!(view.residual_steps, 0.0);
        assert_eq!(view.filters, ["Luminance"]);
        assert_eq!(view.unused, Vec::new());
        // One filter's own distance from the reference is a constant
        // the slope never saw, so the fit rests on no offset.
        assert_eq!(view.offsets_used, BTreeMap::new());
    }

    /// `run` recorded as a short focus.
    fn short(mut run: FocusRun) -> FocusRun {
        run.method = SweepMethod::Short;
        run
    }

    #[tokio::test]
    async fn short_runs_fit_about_an_intercept_of_their_own() {
        // Three short runs on colder nights, 2 steps below the sweeps'
        // line: one line through all eight would read that step as
        // temperature and tilt.
        let mut runs = a_line_of_five();
        for (day, temperature_c, position) in
            [(6, -4.0, 25_128), (7, -1.0, 25_068), (8, 2.0, 25_008)]
        {
            runs.push(short(confirmed(
                day,
                Some("Luminance"),
                temperature_c,
                position,
            )));
        }
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!((view.runs, view.short_runs), (8, 3));
        assert_eq!(view.short_offset_steps, Some(-2.0));
        assert_eq!(view.residual_steps, 0.0);
        assert_eq!(view.span_c, 12.0, "the sweeps' span, the wider of the two");
        assert_eq!(view.unused, Vec::new());
    }

    #[tokio::test]
    async fn short_runs_alone_fit_one_line() {
        let runs: Vec<FocusRun> = a_line_of_five().into_iter().map(short).collect();
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!((view.runs, view.short_runs), (5, 5));
        assert_eq!(view.short_offset_steps, None);
        assert_eq!(view.span_c, 12.0);
    }

    #[tokio::test]
    async fn a_lone_short_run_beside_the_sweeps_is_left_out_and_counted() {
        // Its own intercept would fit it exactly: it adds no slope.
        let mut runs = a_line_of_five();
        runs.push(short(confirmed(6, Some("Luminance"), 9.0, 25_400)));
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!((view.runs, view.short_runs), (5, 0));
        assert_eq!(view.short_offset_steps, None);
        assert_eq!(
            view.unused,
            vec![UnusedRuns {
                why: "came from the short focuses, which span no temperature".to_owned(),
                runs: 1
            }]
        );
    }

    #[tokio::test]
    async fn a_lone_sweep_beside_the_short_runs_is_left_out_and_counted() {
        let mut runs: Vec<FocusRun> = a_line_of_five().into_iter().map(short).collect();
        runs.push(confirmed(6, Some("Luminance"), 9.0, 24_868));
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!((view.runs, view.short_runs), (5, 5));
        assert_eq!(
            view.unused,
            vec![UnusedRuns {
                why: "came from the sweeps, which span no temperature".to_owned(),
                runs: 1
            }]
        );
    }

    #[tokio::test]
    async fn short_runs_at_one_temperature_do_not_count_toward_the_runs_a_slope_needs() {
        // Two sweeps carry the slope; three short runs at 5 °C carry none.
        let store = stored(vec![
            confirmed(1, Some("Luminance"), 0.0, 25_050),
            confirmed(2, Some("Luminance"), 12.0, 24_810),
            short(confirmed(3, Some("Luminance"), 5.0, 24_948)),
            short(confirmed(4, Some("Luminance"), 5.0, 24_950)),
            short(confirmed(5, Some("Luminance"), 5.0, 24_952)),
        ])
        .await;

        let error = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs 5 runs (min_calibration_runs) and train 'main' has 2: \
             of the 5 recorded, 3 came from the short focuses, which span no temperature"
        );
    }

    #[tokio::test]
    async fn the_span_a_slope_stands_on_is_the_one_within_a_kind() {
        // Each kind spans 2 °C, ten degrees apart: 12 °C between them,
        // and 2 °C of slope.
        let mut runs = Vec::new();
        for (day, temperature_c, position) in [(1, 0.0, 25_050), (2, 1.0, 25_030), (3, 2.0, 25_010)]
        {
            runs.push(confirmed(day, Some("Luminance"), temperature_c, position));
        }
        for (day, temperature_c, position) in
            [(4, 10.0, 24_848), (5, 11.0, 24_828), (6, 12.0, 24_808)]
        {
            runs.push(short(confirmed(
                day,
                Some("Luminance"),
                temperature_c,
                position,
            )));
        }
        let store = stored(runs).await;

        let error = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs a temperature span of 3 °C (min_calibration_span_c) \
             and the 6 runs of train 'main' span 2 °C within one kind of run, 12 °C together"
        );
    }

    #[tokio::test]
    async fn the_coefficient_reaches_the_record_with_its_run_count_and_span() {
        let store = stored(a_line_of_five()).await;

        calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, Some(-20.0));
        assert_eq!(record.coefficient_runs, Some(5));
        assert_eq!(record.coefficient_span_c, Some(12.0));
        // The coefficient and nothing else: the runs it was fitted
        // from stay where they are.
        assert_eq!(record.runs.len(), 5);
    }

    /// The scatter about the line, not the scatter of the runs: five
    /// runs a step either side of a -10.2 line sit 0.85 steps from it.
    #[tokio::test]
    async fn the_residual_is_the_spread_about_the_fitted_line() {
        let store = stored(vec![
            confirmed(1, Some("Luminance"), 0.0, 101),
            confirmed(2, Some("Luminance"), 1.0, 89),
            confirmed(3, Some("Luminance"), 2.0, 81),
            confirmed(4, Some("Luminance"), 3.0, 69),
            confirmed(5, Some("Luminance"), 4.0, 60),
        ])
        .await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert!(
            (view.coefficient_steps_per_c - -10.2).abs() < 1e-9,
            "{view:?}"
        );
        assert!(
            (view.residual_steps - 0.848_528_137_423_857).abs() < 1e-9,
            "{view:?}"
        );
    }

    /// Two filters focus in different places, and the offsets are what
    /// put them on one scale: the Ha runs sit 46 steps out and fit the
    /// same line once that is taken off.
    #[tokio::test]
    async fn the_offsets_put_two_filters_on_one_scale() {
        let mut record = record_of(
            vec![
                confirmed(1, Some("Luminance"), 5.0, 24_950),
                confirmed(2, Some("Ha"), 8.0, 24_936),
                confirmed(3, Some("Luminance"), 11.0, 24_830),
                confirmed(4, Some("Ha"), 14.0, 24_816),
                confirmed(5, Some("Luminance"), 17.0, 24_710),
            ],
            true,
        );
        record.set_offsets(Some("Luminance"), [("Ha".to_owned(), 46)].into());
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!(view.residual_steps, 0.0);
        assert_eq!(view.filters, ["Ha", "Luminance"]);
        // What the fit subtracted is what it stands on: moving either
        // of these drops the coefficient.
        assert_eq!(
            view.offsets_used,
            [("Ha".to_owned(), 46), ("Luminance".to_owned(), 0)].into()
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.coefficient_offsets, view.offsets_used);
    }

    /// One filter needs no offset at all: its own distance from the
    /// reference is a constant, and a constant shifts the line without
    /// tilting it. A train that never measured an offset still
    /// calibrates.
    #[tokio::test]
    async fn runs_all_on_one_unmeasured_filter_need_no_offset() {
        let store = stored(vec![
            confirmed(1, Some("OIII"), 5.0, 25_150),
            confirmed(2, Some("OIII"), 11.0, 25_030),
            confirmed(3, Some("OIII"), 17.0, 24_910),
        ])
        .await;

        let view = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!(view.filters, ["OIII"]);
        assert_eq!(view.unused, Vec::new());
    }

    /// Once the runs mix filters, one the record cannot place against
    /// the others is left out and named.
    #[tokio::test]
    async fn a_filter_with_no_offset_is_left_out_of_a_mixed_fit() {
        let mut record = record_of(
            vec![
                confirmed(1, Some("Luminance"), 5.0, 24_950),
                confirmed(2, Some("Luminance"), 11.0, 24_830),
                confirmed(3, Some("Luminance"), 17.0, 24_710),
                confirmed(4, Some("OIII"), 8.0, 25_090),
            ],
            true,
        );
        record.set_offsets(Some("Luminance"), BTreeMap::new());
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        let view = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.runs, 3);
        assert_eq!(view.filters, ["Luminance"]);
        assert_eq!(
            view.unused,
            vec![UnusedRuns {
                why: "had no offset for 'OIII'".to_owned(),
                runs: 1,
            }]
        );
        // What is left is one filter, so the fit rests on no offset
        // and no later offset can move it.
        assert_eq!(view.offsets_used, BTreeMap::new());
    }

    /// A run taken with no filter at all, among runs that had one, has
    /// nothing to take an offset from either.
    #[tokio::test]
    async fn a_filterless_run_among_filtered_ones_is_left_out() {
        let mut record = record_of(
            vec![
                confirmed(1, Some("Luminance"), 5.0, 24_950),
                confirmed(2, Some("Luminance"), 11.0, 24_830),
                confirmed(3, Some("Luminance"), 17.0, 24_710),
                confirmed(4, None, 8.0, 24_890),
            ],
            true,
        );
        record.set_offsets(Some("Luminance"), BTreeMap::new());
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        let view = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap();

        assert_eq!(
            view.unused,
            vec![UnusedRuns {
                why: "carried no filter".to_owned(),
                runs: 1,
            }]
        );
    }

    /// A train with no wheel has no filters to report and no offsets
    /// to need.
    #[tokio::test]
    async fn a_train_without_a_wheel_fits_its_filterless_runs() {
        let store = FocusStore::in_memory();
        store
            .put(record_of(
                vec![
                    confirmed(1, None, 5.0, 24_950),
                    confirmed(2, None, 11.0, 24_830),
                    confirmed(3, None, 17.0, 24_710),
                ],
                false,
            ))
            .await
            .unwrap();

        let view = calibrate_temperature(&rig(false), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!(view.filters, Vec::<String>::new());
    }

    /// A fallback run measured a position but not a trusted fit, and a
    /// failed one measured nothing: neither teaches the model where
    /// focus is, so neither is fitted.
    #[tokio::test]
    async fn a_run_that_did_not_confirm_is_counted_rather_than_fitted() {
        let mut fallback = confirmed(4, Some("Luminance"), 20.0, 24_650);
        fallback.outcome = RunOutcome::Fallback;
        let mut runs = vec![
            confirmed(1, Some("Luminance"), 5.0, 24_950),
            confirmed(2, Some("Luminance"), 11.0, 24_830),
            confirmed(3, Some("Luminance"), 17.0, 24_710),
        ];
        runs.push(fallback);
        runs.push(failed(5));
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.runs, 3);
        assert_eq!(
            view.unused,
            vec![UnusedRuns {
                why: "did not confirm".to_owned(),
                runs: 2,
            }]
        );
    }

    /// A focuser with no probe records the run without a temperature,
    /// and a coefficient is exactly what such a run cannot inform.
    #[tokio::test]
    async fn a_run_without_a_reading_or_a_position_is_counted_rather_than_fitted() {
        let mut unread = confirmed(4, Some("Luminance"), 20.0, 24_650);
        unread.temperature_c = None;
        let mut unplaced = confirmed(5, Some("Luminance"), 23.0, 24_590);
        unplaced.position = None;
        let mut runs = vec![
            confirmed(1, Some("Luminance"), 5.0, 24_950),
            confirmed(2, Some("Luminance"), 11.0, 24_830),
            confirmed(3, Some("Luminance"), 17.0, 24_710),
        ];
        runs.push(unread);
        runs.push(unplaced);
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.runs, 3);
        assert_eq!(
            view.unused,
            vec![
                UnusedRuns {
                    why: "recorded no position".to_owned(),
                    runs: 1,
                },
                UnusedRuns {
                    why: "carried no temperature reading".to_owned(),
                    runs: 1,
                },
            ]
        );
    }

    /// The refusal names the threshold and accounts for every run the
    /// record does hold, so an operator reads what the history is
    /// short of rather than a bare number.
    #[tokio::test]
    async fn too_few_runs_names_the_threshold_and_the_runs_it_could_not_use() {
        let mut runs = vec![
            confirmed(1, Some("Luminance"), 5.0, 24_950),
            confirmed(2, Some("Luminance"), 11.0, 24_830),
            confirmed(3, Some("Luminance"), 17.0, 24_710),
        ];
        for day in 4..=10 {
            runs.push(failed(day));
        }
        for day in 11..=12 {
            let mut unread = confirmed(day, Some("Luminance"), 20.0, 24_650);
            unread.temperature_c = None;
            runs.push(unread);
        }
        let store = stored(runs).await;

        let error = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs 5 runs (min_calibration_runs) and train 'main' has 3: \
             of the 12 recorded, 7 did not confirm and 2 carried no temperature reading"
        );
    }

    #[tokio::test]
    async fn a_history_that_never_left_one_temperature_names_the_span_it_needs() {
        let store = stored(vec![
            confirmed(1, Some("Luminance"), 10.0, 24_950),
            confirmed(2, Some("Luminance"), 11.0, 24_930),
            confirmed(3, Some("Luminance"), 12.0, 24_910),
        ])
        .await;

        let error = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs a temperature span of 3 °C (min_calibration_span_c) \
             and the 3 runs of train 'main' span 2 °C"
        );
    }

    /// On a train with a wheel, a run the wheel named no filter for
    /// is a run through an unknown filter, not through none. Several
    /// of them are not one scale just because they are all unknown,
    /// so they are counted rather than fitted — even when they are
    /// every run there is.
    #[tokio::test]
    async fn unknown_filters_on_a_wheel_are_not_one_scale() {
        let store = stored(vec![
            confirmed(1, None, 5.0, 24_950),
            confirmed(2, None, 11.0, 24_830),
            confirmed(3, None, 17.0, 24_710),
        ])
        .await;

        let error = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs 3 runs (min_calibration_runs) and train 'main' has 0: \
             of the 3 recorded, 3 carried no filter"
        );
    }

    /// Readings far enough apart overflow the sum of squares the
    /// slope divides by, which leaves a slope of zero that looks
    /// finite and describes nothing.
    #[tokio::test]
    async fn readings_that_overflow_the_sums_fit_no_line() {
        let store = stored(vec![
            confirmed(1, Some("Luminance"), -1e200, 0),
            confirmed(2, Some("Luminance"), 0.0, 1),
            confirmed(3, Some("Luminance"), 1e200, 2),
        ])
        .await;

        let error = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "the 3 runs of train 'main' do not fit a line: their temperatures \
             lie too far apart for the sums a line is fitted from"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, None);
    }

    /// Readings far enough apart overflow the subtraction that
    /// measures the span, and an infinite span passes any threshold.
    /// A coefficient is only worth writing when every number in it is
    /// one: the span reaches the record and the caller, and a
    /// non-finite float reaches JSON as null.
    #[tokio::test]
    async fn readings_whose_span_is_not_a_number_fit_no_line() {
        // Equal positions, so the slope through them is 0.0 — finite,
        // and past the fit's own guard.
        let store = stored(vec![
            confirmed(1, Some("Luminance"), -f64::MAX, 24_950),
            confirmed(2, Some("Luminance"), 0.0, 24_950),
            confirmed(3, Some("Luminance"), f64::MAX, 24_950),
        ])
        .await;

        let error = calibrate_temperature(&rig(true), &store, &config(THREE_RUNS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "the 3 runs of train 'main' do not fit a line: their temperatures \
             span no finite range"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, None);
        assert_eq!(record.coefficient_span_c, None);
    }

    /// The span check is the one that keeps a line fittable: runs
    /// less than half a thousandth of a degree apart span 0 °C, which
    /// a threshold finer than the thousandth still refuses.
    #[tokio::test]
    async fn temperatures_a_hair_apart_span_nothing_under_any_threshold() {
        let lenient = r#"{
            "mcp_server_url": "http://127.0.0.1:1/mcp",
            "min_calibration_runs": 3, "min_calibration_span_c": 0.0001
        }"#;
        let store = stored(vec![
            confirmed(1, Some("Luminance"), 0.0, 1000),
            confirmed(2, Some("Luminance"), 0.0002, 990),
            confirmed(3, Some("Luminance"), 0.0004, 980),
        ])
        .await;

        let error = calibrate_temperature(&rig(true), &store, &config(lenient), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs a temperature span of 0.0001 °C (min_calibration_span_c) \
             and the 3 runs of train 'main' span 0 °C"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, None);
    }

    /// The fit stands on its own as well: samples a hair apart leave a
    /// slope nothing can divide, which it reports rather than return.
    #[test]
    fn a_line_through_temperatures_a_hair_apart_has_no_finite_slope() {
        let samples = [
            Sample {
                temperature_c: 0.0,
                position: 1000.0,
                short: false,
            },
            Sample {
                temperature_c: 1e-300,
                position: 990.0,
                short: false,
            },
            Sample {
                temperature_c: 2e-300,
                position: 980.0,
                short: false,
            },
        ];

        let error = fit(&samples).unwrap_err();

        assert_eq!(error, "lie too close together to give a finite coefficient");
    }

    /// Five runs read in tenths of a degree, 2.1 to 5.1: exactly the
    /// 3 °C threshold in their own decimals, and 2.9999999999999996
    /// apart in binary floating point.
    fn a_span_of_three_in_tenths() -> Vec<FocusRun> {
        vec![
            confirmed(1, Some("Luminance"), 2.1, 25_000),
            confirmed(2, Some("Luminance"), 2.9, 24_984),
            confirmed(3, Some("Luminance"), 3.6, 24_970),
            confirmed(4, Some("Luminance"), 4.4, 24_954),
            confirmed(5, Some("Luminance"), 5.1, 24_940),
        ]
    }

    #[tokio::test]
    async fn readings_in_tenths_that_span_exactly_the_threshold_fit() {
        let store = stored(a_span_of_three_in_tenths()).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.runs, 5);
        assert_eq!(view.span_c, 3.0);
    }

    #[tokio::test]
    async fn the_span_a_record_keeps_is_the_one_the_readings_show() {
        let store = stored(a_span_of_three_in_tenths()).await;

        calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.coefficient_span_c, Some(3.0));
    }

    /// A ZWO EAF reports an `f32`, which reaches the record widened:
    /// 5.03 is 5.03000020980835 and 8.03 is 8.029999732971191, half a
    /// millionth of a degree short of 3 apart.
    #[tokio::test]
    async fn widened_f32_readings_that_span_exactly_the_threshold_fit() {
        let store = stored(vec![
            confirmed(1, Some("Luminance"), f64::from(5.03_f32), 25_000),
            confirmed(2, Some("Luminance"), f64::from(5.83_f32), 24_984),
            confirmed(3, Some("Luminance"), f64::from(6.53_f32), 24_970),
            confirmed(4, Some("Luminance"), f64::from(7.33_f32), 24_954),
            confirmed(5, Some("Luminance"), f64::from(8.03_f32), 24_940),
        ])
        .await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.span_c, 3.0);
    }

    /// Tenet 6: a record whose camera moved on predicts nothing, and a
    /// fit is exactly the place that would launder its runs into one
    /// number.
    #[tokio::test]
    async fn a_stale_record_is_refused_and_keeps_the_coefficient_it_had() {
        let mut record = record_of(a_line_of_five(), true);
        record.camera_id = Some("retired-cam".to_owned());
        record.set_temperature_coefficient(Some(-15.0), 9, 7.0, BTreeMap::new(), None);
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        let error = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "train 'main' has a stale focus model: camera_id changed from retired-cam \
             to main-cam; no run measured through the old rig fits this one"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, Some(-15.0));
    }

    #[tokio::test]
    async fn a_refusal_leaves_the_coefficient_the_record_already_had() {
        let mut record = record_of(vec![confirmed(1, Some("Luminance"), 5.0, 24_950)], true);
        record.set_temperature_coefficient(Some(-15.0), 9, 7.0, BTreeMap::new(), None);
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, Some(-15.0));
        assert_eq!(record.coefficient_runs, Some(9));
        assert_eq!(record.coefficient_span_c, Some(7.0));
    }

    #[tokio::test]
    async fn a_train_with_no_record_is_refused_naming_it() {
        let store = FocusStore::in_memory();

        let error = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(error.tool_message(), "train 'main' has no focus model");
    }

    #[tokio::test]
    async fn a_train_the_rig_cannot_resolve_is_the_rigs_error() {
        let store = FocusStore::in_memory();
        let mut rig = MockFocusRig::new();
        rig.expect_get_train_info()
            .returning(|_| Box::pin(async { Ok(TrainInfo::default()) }));

        let error = calibrate_temperature(&rig, &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap_err();

        assert_eq!(error.tool_message(), "train 'main' has no terminal focuser");
    }

    /// Three nights from before a mechanical shift, 60 steps out from
    /// the five after it at the same temperature, and the five on a
    /// -20 line: days 1 to 3, then 4 to 8.
    fn a_shift_then_a_line_of_five() -> Vec<FocusRun> {
        let mut runs = vec![
            confirmed(1, Some("Luminance"), 11.0, 24_890),
            confirmed(2, Some("Luminance"), 14.0, 24_830),
            confirmed(3, Some("Luminance"), 17.0, 24_770),
        ];
        for (day, run) in (4..).zip(a_line_of_five()) {
            runs.push(FocusRun {
                at: format!("2026-09-{day:02}T20:00:00Z"),
                ..run
            });
        }
        runs
    }

    /// A line through both sides of the shift reads the step as
    /// temperature: the warm pre-shift runs sit high, and the slope
    /// flattens towards them.
    #[tokio::test]
    async fn runs_from_both_sides_of_a_shift_tilt_the_line() {
        let store = stored(a_shift_then_a_line_of_five()).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.runs, 8);
        assert!(view.coefficient_steps_per_c > -20.0, "{view:?}");
        assert!(view.residual_steps > 0.0, "{view:?}");
        assert_eq!(view.since, None);
    }

    #[tokio::test]
    async fn a_cut_off_fits_only_the_runs_recorded_since_it() {
        let store = stored(a_shift_then_a_line_of_five()).await;

        let view = calibrate_temperature(
            &rig(true),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-04T00:00:00Z"),
        )
        .await
        .unwrap();

        assert_eq!(view.coefficient_steps_per_c, -20.0);
        assert_eq!(view.runs, 5);
        assert_eq!(view.residual_steps, 0.0);
        assert_eq!(view.since.as_deref(), Some("2026-09-04T00:00:00Z"));
        assert_eq!(
            view.unused,
            vec![UnusedRuns {
                why: "ran before 2026-09-04T00:00:00Z".to_owned(),
                runs: 3,
            }]
        );
    }

    /// The cut-off reaches the record beside the coefficient, and the
    /// runs it left out stay there.
    #[tokio::test]
    async fn the_record_keeps_the_cut_off_and_every_run() {
        let store = stored(a_shift_then_a_line_of_five()).await;

        calibrate_temperature(
            &rig(true),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-04T00:00:00Z"),
        )
        .await
        .unwrap();

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, Some(-20.0));
        assert_eq!(
            record.coefficient_since.as_deref(),
            Some("2026-09-04T00:00:00Z")
        );
        assert_eq!(record.runs.len(), 8);
    }

    /// A fit over the whole record says so: the cut-off of the fit
    /// before it goes with the coefficient it replaces.
    #[tokio::test]
    async fn a_fit_without_a_cut_off_clears_the_one_before_it() {
        let mut record = record_of(a_line_of_five(), true);
        record.set_temperature_coefficient(
            Some(-15.0),
            9,
            7.0,
            BTreeMap::new(),
            Some("2026-08-01T00:00:00Z".to_owned()),
        );
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, Some(-20.0));
        assert_eq!(record.coefficient_since, None);
    }

    /// The cut-off is inclusive: a run recorded at the very instant
    /// is one of the runs since it.
    #[tokio::test]
    async fn a_run_recorded_at_the_cut_off_is_fitted() {
        let store = stored(a_shift_then_a_line_of_five()).await;

        let view = calibrate_temperature(
            &rig(true),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-04T20:00:00Z"),
        )
        .await
        .unwrap();

        assert_eq!(view.runs, 5);
    }

    /// A cut-off is an instant wherever the caller writes it from, and
    /// it is reported, written and named in UTC, as every time in the
    /// record is.
    #[tokio::test]
    async fn a_cut_off_with_an_offset_is_the_same_instant_in_utc() {
        let store = stored(a_shift_then_a_line_of_five()).await;

        let view = calibrate_temperature(
            &rig(true),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-03T18:00:00-06:00"),
        )
        .await
        .unwrap();

        assert_eq!(view.runs, 5);
        assert_eq!(view.since.as_deref(), Some("2026-09-04T00:00:00Z"));
        assert_eq!(view.unused[0].why, "ran before 2026-09-04T00:00:00Z");
    }

    /// Nothing places a run whose time does not read after the
    /// cut-off, so under one it is counted rather than fitted.
    #[tokio::test]
    async fn a_run_whose_time_does_not_read_is_left_out_under_a_cut_off() {
        let mut runs = a_shift_then_a_line_of_five();
        runs.push(FocusRun {
            at: "the night of the 9th".to_owned(),
            ..confirmed(9, Some("Luminance"), 20.0, 24_650)
        });
        let store = stored(runs).await;

        let view = calibrate_temperature(
            &rig(true),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-04T00:00:00Z"),
        )
        .await
        .unwrap();

        assert_eq!(view.runs, 5);
        assert_eq!(
            view.unused,
            vec![
                UnusedRuns {
                    why: "recorded no readable time".to_owned(),
                    runs: 1,
                },
                UnusedRuns {
                    why: "ran before 2026-09-04T00:00:00Z".to_owned(),
                    runs: 3,
                },
            ]
        );
    }

    /// Without a cut-off no run's time is read, so one that does not
    /// read is fitted like any other.
    #[tokio::test]
    async fn without_a_cut_off_a_run_whose_time_does_not_read_is_fitted() {
        let mut runs = a_line_of_five();
        runs.push(FocusRun {
            at: "the night of the 6th".to_owned(),
            ..confirmed(6, Some("Luminance"), 20.0, 24_650)
        });
        let store = stored(runs).await;

        let view = calibrate_temperature(&rig(true), &store, &config(DEFAULTS), "main", None)
            .await
            .unwrap();

        assert_eq!(view.runs, 6);
        assert_eq!(view.unused, Vec::new());
    }

    /// The cut-off is judged first: a run before it is counted there
    /// whatever else it did, and the refusal accounts for it with the
    /// rest.
    #[tokio::test]
    async fn too_few_runs_since_the_cut_off_counts_the_ones_before_it() {
        let mut runs = a_shift_then_a_line_of_five();
        runs.insert(0, failed(1));
        let store = stored(runs).await;

        let error = calibrate_temperature(
            &rig(true),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-07T00:00:00Z"),
        )
        .await
        .unwrap_err();

        assert_eq!(
            error.tool_message(),
            "a coefficient needs 5 runs (min_calibration_runs) and train 'main' has 2: \
             of the 9 recorded, 7 ran before 2026-09-07T00:00:00Z"
        );
    }

    /// A date alone names a different instant in every time zone, and
    /// the call refuses it before reading the rig or the record: the
    /// rig here answers nothing.
    #[tokio::test]
    async fn a_cut_off_that_names_no_instant_is_refused_before_anything_is_read() {
        let mut record = record_of(a_line_of_five(), true);
        record.set_temperature_coefficient(Some(-15.0), 9, 7.0, BTreeMap::new(), None);
        let store = FocusStore::in_memory();
        store.put(record).await.unwrap();

        let error = calibrate_temperature(
            &MockFocusRig::new(),
            &store,
            &config(DEFAULTS),
            "main",
            Some("2026-09-04"),
        )
        .await
        .unwrap_err();

        let message = error.tool_message();
        assert!(
            message.starts_with(
                "since '2026-09-04' is not an RFC 3339 timestamp such as 2026-11-30T00:00:00Z: "
            ),
            "{message}"
        );
        let record = store.get("main").await.unwrap().unwrap();
        assert_eq!(record.temperature_coefficient, Some(-15.0));
    }

    /// A time without its offset is no instant either.
    #[test]
    fn a_time_without_its_offset_is_no_cut_off() {
        let error = parse_since("2026-09-04T00:00:00").unwrap_err();

        assert!(
            error
                .tool_message()
                .starts_with("since '2026-09-04T00:00:00' is not an RFC 3339 timestamp"),
            "{}",
            error.tool_message()
        );
    }
}
