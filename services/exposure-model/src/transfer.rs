//! From flat levels to figures
//! (docs/services/exposure-model.md § The measurement): the line the
//! response follows, the level where it leaves it, and the conversion gain
//! by photon transfer.

use std::time::Duration;

use crate::error::{ExposureModelError, Result};

/// The levels the line starts from.
const FIRST_LEVELS: usize = 3;

/// The conversion gain comes from levels below this share of the
/// saturation level, where no pixel's noise is cut off.
const GAIN_LEVELS_BELOW: f64 = 0.85;

/// The fewest levels a conversion gain is taken from.
const MIN_GAIN_LEVELS: usize = 4;

/// The response past its line rises at no more than this share of the
/// line's slope. A light that dims by a step leaves a slope as much less
/// as the light, so this tells the steps [`check_steady`] admits, and
/// more, from a response that bends.
const BENT_SLOPE: f64 = 0.9;

/// The other cause of a binning whose levels do not fit the response,
/// beside the panel (docs/services/exposure-model.md § Modes that end
/// early).
pub const ENDS_EARLY: &str =
    "the mode's response may end below about half the camera's range, where it is not measured";

/// One flat level as measured: a pair of flats at one exposure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    pub exposure: Duration,
    /// The mean of the two flats, less the bias.
    pub signal_adu: f64,
    /// Half the variance of their difference.
    pub variance_adu2: f64,
}

/// A level and where it lies against the line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    pub level: Level,
    /// The distance from the line, as a fraction of it.
    pub departure: f64,
    pub in_line: bool,
}

/// What the levels say of a camera's response.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    /// Electrons per ADU.
    pub conversion_gain: f64,
    /// The signal where the response leaves its line, in ADU above bias.
    pub saturation_signal_adu: f64,
    pub levels: Vec<Placed>,
}

impl Response {
    /// The longest level on the line.
    #[must_use]
    pub fn last_in_line(&self) -> Option<Level> {
        self.levels
            .iter()
            .rfind(|placed| placed.in_line)
            .map(|placed| placed.level)
    }
}

/// Check that `repeated_adu`, the signal of `reference`'s exposure taken
/// again after the levels, is `reference`'s within `tolerance`.
///
/// # Errors
///
/// [`ExposureModelError::Workflow`] when it is not: the light changed
/// while the levels were taken.
pub fn check_steady(reference: &Level, repeated_adu: f64, tolerance: f64) -> Result<()> {
    let change = (repeated_adu - reference.signal_adu) / reference.signal_adu;
    if change.abs() <= tolerance {
        return Ok(());
    }
    Err(unfit(format!(
        "the flat at {} repeated after the levels differs by {:.1} % from the first: the panel's light is not steady",
        exposure_text(reference),
        change * 100.0
    )))
}

/// Signal against exposure.
#[derive(Debug, Clone, Copy)]
struct Line {
    intercept: f64,
    slope: f64,
}

impl Line {
    const fn at(self, seconds: f64) -> f64 {
        self.slope.mul_add(seconds, self.intercept)
    }

    /// The least squares line through `levels`, each weighted by the
    /// inverse of its exposure squared, so that a level counts by its
    /// distance as a fraction. `None` for levels at one exposure.
    fn through(levels: &[Level]) -> Option<Self> {
        // With a weight of 1/x², the sum of weight times x is the sum of
        // 1/x, and that of weight times x² the number of levels.
        let (mut w, mut wx, mut wxx) = (0.0_f64, 0.0_f64, 0.0_f64);
        let (mut wy, mut wxy) = (0.0_f64, 0.0_f64);
        for level in levels {
            let x = level.exposure.as_secs_f64();
            w += 1.0 / (x * x);
            wx += 1.0 / x;
            wxx += 1.0;
            wy += level.signal_adu / (x * x);
            wxy += level.signal_adu / x;
        }
        let determinant = w.mul_add(wxx, -(wx * wx));
        let line = Self {
            intercept: wxx.mul_add(wy, -(wx * wxy)) / determinant,
            slope: w.mul_add(wxy, -(wx * wy)) / determinant,
        };
        (line.intercept.is_finite() && line.slope.is_finite() && line.slope > 0.0).then_some(line)
    }

    /// How far `level` lies from the line, as a fraction of it.
    fn departure(self, level: &Level) -> f64 {
        let expected = self.at(level.exposure.as_secs_f64());
        (level.signal_adu - expected) / expected
    }
}

fn unfit(message: impl Into<String>) -> ExposureModelError {
    ExposureModelError::Workflow(message.into())
}

fn exposure_text(level: &Level) -> String {
    humantime::format_duration(level.exposure).to_string()
}

/// Fit the response to `levels`, the shortest exposure first.
/// `bias_variance` is the variance between bias frames, in ADU squared,
/// and `tolerance` how far a level may lie from the line, as a fraction.
///
/// # Errors
///
/// [`ExposureModelError::Workflow`] for levels that are on no line, that
/// never leave it, that leave it as a dimming light does, or that leave
/// it too early to take a gain from.
pub fn fit(levels: &[Level], bias_variance: f64, tolerance: f64) -> Result<Response> {
    let not_on_a_line = || {
        unfit(format!(
            "the {FIRST_LEVELS} shortest flats are not on one line within {tolerance}: the panel's light or the shutter is not steady enough, or {ENDS_EARLY}"
        ))
    };
    let mut line = levels
        .get(..FIRST_LEVELS)
        .and_then(Line::through)
        .ok_or_else(not_on_a_line)?;
    let mut taken = FIRST_LEVELS;
    if levels
        .iter()
        .take(FIRST_LEVELS)
        .any(|level| line.departure(level).abs() > tolerance)
    {
        return Err(not_on_a_line());
    }
    while let Some(next) = levels.get(taken) {
        let departure = line.departure(next);
        if departure < -tolerance {
            break;
        }
        if departure > tolerance {
            return Err(unfit(format!(
                "the flat at {} lies {:.1} % above the response line: the panel's light is not steady",
                exposure_text(next),
                departure * 100.0
            )));
        }
        taken = taken.saturating_add(1);
        if let Some(extended) = levels.get(..taken).and_then(Line::through) {
            line = extended;
        }
    }
    let (in_line, past) = levels.split_at_checked(taken).ok_or_else(not_on_a_line)?;
    let (Some(last_in), Some(first_past)) = (in_line.last(), past.first()) else {
        let reached = levels.last().map_or(0.0, |level| level.signal_adu);
        return Err(unfit(format!(
            "the response never leaves its line: the longest flat reached {reached:.0} ADU above bias; {ENDS_EARLY}"
        )));
    };
    check_bend(line, first_past, past, tolerance)?;
    let saturation_signal_adu = saturation(line, last_in, first_past, past.get(1));

    let inverse_gains: Vec<f64> = in_line
        .iter()
        .filter(|level| level.signal_adu < GAIN_LEVELS_BELOW * saturation_signal_adu)
        .map(|level| (level.variance_adu2 - bias_variance) / level.signal_adu)
        .collect();
    if inverse_gains.len() < MIN_GAIN_LEVELS {
        return Err(unfit(format!(
            "the response leaves its line at {saturation_signal_adu:.0} ADU above bias, with {} flats below to take the conversion gain from; it takes {MIN_GAIN_LEVELS}: {ENDS_EARLY}",
            inverse_gains.len()
        )));
    }
    let count = inverse_gains.iter().fold(0.0, |count, _| count + 1.0);
    let conversion_gain = count / inverse_gains.iter().sum::<f64>();
    if !(conversion_gain.is_finite() && conversion_gain > 0.0) {
        return Err(unfit(
            "the flats' noise does not grow with their light, so it gives no conversion gain",
        ));
    }

    Ok(Response {
        conversion_gain,
        saturation_signal_adu,
        levels: levels
            .iter()
            .enumerate()
            .map(|(index, level)| Placed {
                level: *level,
                departure: line.departure(level),
                in_line: index < taken,
            })
            .collect(),
    })
}

/// Check that the response past `line` bends as a saturating camera's does:
/// it rises more slowly than the line from its first level past it, and
/// never comes back towards it. A light that dims leaves the levels on a
/// lower line instead, or lets them come back.
fn check_bend(line: Line, first_past: &Level, past: &[Level], tolerance: f64) -> Result<()> {
    let bends = past.get(1).map_or_else(
        // With no slope to go by, the level must lie further off than the
        // light can have changed: `tolerance` for a level still in line,
        // and as much again for what `check_steady` admits.
        || line.departure(first_past) < -2.0 * tolerance,
        |second| slope(first_past, second) <= BENT_SLOPE * line.slope,
    );
    let mut departures = past.iter().map(|level| line.departure(level));
    let mut lowest = f64::INFINITY;
    let comes_back = departures.any(|departure| {
        lowest = lowest.min(departure);
        departure > lowest + tolerance
    });
    if bends && !comes_back {
        return Ok(());
    }
    Err(unfit(format!(
        "the flat at {} lies {:.1} % below the response line, but the response does not bend there as a camera's does at saturation: the panel's light is not steady",
        exposure_text(first_past),
        line.departure(first_past).abs() * 100.0
    )))
}

/// The slope from one level to a longer one, in ADU a second.
fn slope(from: &Level, to: &Level) -> f64 {
    (to.signal_adu - from.signal_adu) / (to.exposure.as_secs_f64() - from.exposure.as_secs_f64())
}

/// The signal where the response leaves `line`: where the slope of the
/// first two levels past it meets it, kept between the last level in line
/// and the first past it. With one level past, that level's.
fn saturation(line: Line, last_in: &Level, first_past: &Level, second_past: Option<&Level>) -> f64 {
    let meeting = second_past.and_then(|second| {
        let x = first_past.exposure.as_secs_f64();
        let slope = slope(first_past, second);
        let meets_at =
            (slope.mul_add(-x, first_past.signal_adu) - line.intercept) / (line.slope - slope);
        let signal = line.at(meets_at);
        (slope < line.slope && signal.is_finite()).then_some(signal)
    });
    let (low, high) = (
        last_in.signal_adu.min(first_past.signal_adu),
        last_in.signal_adu.max(first_past.signal_adu),
    );
    meeting.unwrap_or(first_past.signal_adu).max(low).min(high)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const BIAS_VARIANCE: f64 = 16.0;
    const GAIN: f64 = 0.5;

    /// `count` levels evenly spaced up to `longest` seconds, of a camera
    /// collecting `rate` ADU a second and answering `respond` of it.
    fn levels(count: u32, longest: f64, respond: impl Fn(f64) -> f64) -> Vec<Level> {
        (1..=count)
            .map(|index| {
                let seconds = longest * f64::from(index) / f64::from(count);
                let signal = respond(seconds);
                Level {
                    exposure: Duration::from_secs_f64(seconds),
                    signal_adu: signal,
                    variance_adu2: BIAS_VARIANCE + signal / GAIN,
                }
            })
            .collect()
    }

    fn hard_limit(seconds: f64) -> f64 {
        (10_000.0 * seconds).min(65_000.0)
    }

    fn compressing(seconds: f64) -> f64 {
        let linear = 10_000.0 * seconds;
        if linear > 44_500.0 {
            44_500.0 + (linear - 44_500.0) * 0.4
        } else {
            linear
        }
    }

    fn assert_within(found: f64, expected: f64, fraction: f64) {
        assert!(
            (found - expected).abs() <= expected * fraction,
            "{found} is not within {fraction} of {expected}"
        );
    }

    #[test]
    fn a_hard_limit_is_the_saturation_level() {
        let response = fit(&levels(12, 7.8, hard_limit), BIAS_VARIANCE, 0.02).unwrap();
        assert_within(response.saturation_signal_adu, 65_000.0, 1e-6);
        assert_within(response.conversion_gain, GAIN, 1e-6);
        let in_line: Vec<bool> = response
            .levels
            .iter()
            .map(|placed| placed.in_line)
            .collect();
        assert_eq!(in_line.iter().filter(|in_line| **in_line).count(), 10);
        assert!(response.levels[11].departure < -0.1);
    }

    #[test]
    fn a_compressing_response_saturates_where_it_bends() {
        let response = fit(&levels(12, 7.8, compressing), BIAS_VARIANCE, 0.02).unwrap();
        assert_within(response.saturation_signal_adu, 44_500.0, 0.03);
        assert_within(response.conversion_gain, GAIN, 1e-6);
    }

    /// A shutter that opens for 40 ms longer than it is asked to moves
    /// every level by one amount, which the intercept takes.
    #[test]
    fn a_shutters_constant_time_does_not_bend_the_line() {
        let late = |seconds: f64| hard_limit(seconds + 0.04);
        let response = fit(&levels(12, 7.8, late), BIAS_VARIANCE, 0.02).unwrap();
        assert_within(response.saturation_signal_adu, 65_000.0, 1e-6);
    }

    #[test]
    fn one_level_past_the_line_is_the_saturation_level() {
        let response = fit(&levels(12, 6.9, hard_limit), BIAS_VARIANCE, 0.02).unwrap();
        assert!(response.levels[10].in_line);
        assert_eq!(response.saturation_signal_adu, 65_000.0);
    }

    #[test]
    fn a_response_that_never_leaves_its_line_is_refused() {
        let err = fit(&levels(12, 5.0, hard_limit), BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("never leaves its line"), "{err}");
        assert!(err.to_string().contains(ENDS_EARLY), "{err}");
    }

    #[test]
    fn first_levels_on_no_line_are_refused() {
        let mut flickering = levels(12, 7.8, hard_limit);
        flickering[1].signal_adu *= 1.2;
        let err = fit(&flickering, BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("not on one line"), "{err}");
        assert!(err.to_string().contains(ENDS_EARLY), "{err}");
        let err = fit(&levels(2, 1.0, hard_limit), BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("not on one line"), "{err}");
    }

    #[test]
    fn a_level_above_the_line_is_refused_naming_it() {
        let mut brightened = levels(12, 7.8, hard_limit);
        brightened[6].signal_adu *= 1.1;
        let err = fit(&brightened, BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("above the response line"), "{err}");
    }

    fn dimmed(levels: &mut [Level], share: f64) {
        for level in levels {
            level.signal_adu *= share;
        }
    }

    /// A panel that dims by a step leaves the levels after it on a line of
    /// their own, whatever the step.
    #[test]
    fn a_panel_that_dims_is_no_saturation() {
        for share in [0.975, 0.95, 0.92] {
            let mut levels = levels(12, 7.8, hard_limit);
            dimmed(&mut levels[5..], share);
            let err = fit(&levels, BIAS_VARIANCE, 0.02).unwrap_err();
            assert!(err.to_string().contains("panel's light"), "{share}: {err}");
        }
    }

    #[test]
    fn a_dip_that_recovers_is_no_saturation() {
        let mut dipped = levels(12, 7.8, hard_limit);
        dimmed(&mut dipped[5..6], 0.9);
        dimmed(&mut dipped[6..7], 0.8);
        let err = fit(&dipped, BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("panel's light"), "{err}");
    }

    /// One level just past the tolerance can be the panel's drift.
    #[test]
    fn a_last_level_just_off_the_line_is_no_saturation() {
        let mut levels = levels(12, 6.0, hard_limit);
        dimmed(&mut levels[11..], 0.97);
        let err = fit(&levels, BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("panel's light"), "{err}");
    }

    /// A response that bends over a third of its range, not at a point.
    #[test]
    fn a_gradual_compression_is_a_saturation() {
        let gradual = |seconds: f64| {
            let linear = 10_000.0 * seconds;
            let past = (linear - 44_500.0).max(0.0);
            linear - past * past / 60_000.0
        };
        let response = fit(&levels(12, 7.8, gradual), BIAS_VARIANCE, 0.02).unwrap();
        assert!(response.saturation_signal_adu > 44_500.0);
        assert!(response.saturation_signal_adu < 60_000.0);
    }

    #[test]
    fn a_repeated_level_must_come_back_as_it_was() {
        let response = fit(&levels(12, 7.8, hard_limit), BIAS_VARIANCE, 0.02).unwrap();
        let reference = response.last_in_line().unwrap();
        assert_within(reference.signal_adu, 65_000.0, 1e-6);
        for share in [0.985, 1.015] {
            check_steady(&reference, reference.signal_adu * share, 0.02).unwrap();
        }
        for share in [0.97, 1.03] {
            let err = check_steady(&reference, reference.signal_adu * share, 0.02).unwrap_err();
            assert!(err.to_string().contains("panel's light"), "{err}");
        }
    }

    #[test]
    fn a_response_that_bends_at_once_has_too_few_levels_for_a_gain() {
        let early = |seconds: f64| (10_000.0 * seconds).min(26_500.0);
        let err = fit(&levels(12, 7.8, early), BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("it takes 4"), "{err}");
        assert!(err.to_string().contains(ENDS_EARLY), "{err}");
    }

    #[test]
    fn noise_that_does_not_grow_gives_no_gain() {
        let mut quiet = levels(12, 7.8, hard_limit);
        for level in &mut quiet {
            level.variance_adu2 = 1.0;
        }
        let err = fit(&quiet, BIAS_VARIANCE, 0.02).unwrap_err();
        assert!(err.to_string().contains("no conversion gain"), "{err}");
    }
}
