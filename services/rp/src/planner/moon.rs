//! Moon avoidance (rp.md § Moon Avoidance): which of a target's goals
//! the Moon allows, and which of those goes next.
//!
//! A goal takes its filter's rule from `planner.moon_avoidance`, and is
//! allowed when its filter has no rule or when, at the call's time and at
//! the end of its window — its exposure, plus the acquisition margin for
//! a target the caller is to acquire or refocus for — the Moon is down or
//! far enough from the target. Of the allowed goals the one whose rule requires the most
//! separation now goes first, so the dark hours go to the filters the
//! Moon hurts most, and with the Moon below the horizon that separation
//! ranks the targets in the transit tie band and those near the zenith
//! too. A target that opts out
//! (`scheduling.avoid_moon: false`) has no rule for any goal.

use jiff::{SignedDuration, Timestamp};
use rp_ephemeris::{Ephemeris, MoonInfo, Site};

use super::decision::{ExposureSpec, PlannerTarget};
use super::progress::PlanProgress;
use crate::config::{MoonAvoidanceConfig, MoonRule};

/// The Moon's mean synodic month, in days: the rate at which the
/// Sun–Moon elongation turns into days from full Moon.
pub const SYNODIC_MONTH_DAYS: f64 = 29.530_589;

/// Days from full Moon for a Sun–Moon elongation in degrees (180° at
/// full): 0 at full, about 14.8 at new, at the mean synodic rate.
#[must_use]
pub fn days_from_full(elongation_degrees: f64) -> f64 {
    (180.0 - elongation_degrees) / (360.0 / SYNODIC_MONTH_DAYS)
}

/// The exposure the caller takes for a plan-less target.
///
/// `get_next_target`'s `fallback_exposure`: its filter (`None` or `""`
/// for unfiltered) and its duration in seconds (`None` when the caller
/// did not say, which leaves the exposure out of its window).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FallbackExposure {
    pub filter: Option<String>,
    pub duration_secs: Option<f64>,
}

/// What a call of the planner knows about the Moon beyond the sky: the
/// rules, a target's fallback opt-out and the caller's exposure for a
/// plan-less target.
#[derive(Debug, Clone, Copy, Default)]
pub struct MoonInputs<'a> {
    /// `planner.moon_avoidance`; `None` ⇒ no goal has a rule.
    pub rules: Option<&'a MoonAvoidanceConfig>,
    /// `target_store.default_scheduling.avoid_moon`, what a target that
    /// leaves `avoid_moon` unset takes; `None` ⇒ `true`.
    pub default_avoid_moon: Option<bool>,
    /// The caller's exposure for a plan-less target.
    pub fallback_exposure: Option<&'a FallbackExposure>,
}

/// What the Moon makes of one target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TargetMoon<'t> {
    /// At least one goal is allowed (or the target is plan-less and its
    /// fallback exposure is): `next` is the goal to take next, `None`
    /// for a plan-less target, and `required_degrees` the separation its
    /// rule (a plan-less target's, its fallback exposure's) requires at
    /// the call's time, 0 without a rule.
    Allowed {
        next: Option<&'t ExposureSpec>,
        required_degrees: f64,
    },
    /// The Moon holds back every goal the target has left.
    HeldBack,
}

/// What the Moon makes of one frame through one filter.
///
/// Whether it allows the frame over its window, and the separation the
/// filter's rule requires at the sky's time, 0 without a rule: what
/// [`MoonSky::judge`] weighs each goal a target has left by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameMoon {
    pub allowed: bool,
    pub required_degrees: f64,
}

/// One check of one rule against the Moon.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Verdict {
    Allowed,
    /// The Moon is up and nearer the target than the rule allows.
    HeldBack {
        separation_degrees: f64,
        required_degrees: f64,
        moon_altitude_degrees: f64,
    },
    /// The ephemeris could not place the Moon (a NaN reading).
    Unplaced,
}

/// The Moon as one call of the planner sees it: positions read once per
/// instant, and the days from full Moon read at the call's time.
pub struct MoonSky<'a, E: Ephemeris> {
    eph: &'a E,
    site: &'a Site,
    now: Timestamp,
    positions: Vec<(Timestamp, MoonInfo)>,
    unplaced_logged: bool,
}

impl<'a, E: Ephemeris> MoonSky<'a, E> {
    #[must_use]
    pub const fn new(eph: &'a E, site: &'a Site, now: Timestamp) -> Self {
        Self {
            eph,
            site,
            now,
            positions: Vec::new(),
            unplaced_logged: false,
        }
    }

    /// Move the sky to `now`, as a step of a walk over the night: the
    /// positions read for the earlier time are let go, and a Moon the
    /// ephemeris could not place stays said once.
    pub fn set_time(&mut self, now: Timestamp) {
        self.now = now;
        self.positions.clear();
    }

    /// The Moon at `t`, read from the ephemeris once per instant.
    fn moon_at(&mut self, t: Timestamp) -> MoonInfo {
        if let Some((_, info)) = self.positions.iter().find(|(at, _)| *at == t) {
            return *info;
        }
        let info = self.eph.moon_position(self.site, t);
        self.positions.push((t, info));
        info
    }

    /// Whether the Moon is below the horizon at the call's time; a Moon
    /// the ephemeris cannot place is not.
    pub fn is_down(&mut self) -> bool {
        self.moon_at(self.now).alt_az.altitude_degrees < 0.0
    }

    /// The separation `rule` requires at the call's time (NaN when the
    /// Moon's phase cannot be read).
    fn required(&mut self, rule: &MoonRule) -> f64 {
        let phase = self.moon_at(self.now).phase_degrees;
        rule.required_separation_degrees(days_from_full(phase))
    }

    /// Check `rule` for a frame at `coord` whose window — from the call
    /// to the end of the frame, a new target's acquisition included —
    /// lasts `window_secs` (the call's time alone when 0).
    fn check(
        &mut self,
        coord: rp_ephemeris::IcrsCoord,
        rule: &MoonRule,
        window_secs: f64,
    ) -> Verdict {
        let required = self.required(rule);
        let end = Some(window_secs)
            .filter(|secs| *secs > 0.0)
            .and_then(|secs| SignedDuration::try_from_secs_f64(secs).ok())
            .and_then(|d| self.now.checked_add(d).ok());
        for t in std::iter::once(self.now).chain(end) {
            let moon_altitude = self.moon_at(t).alt_az.altitude_degrees;
            if moon_altitude.is_nan() {
                return self.unplaced();
            }
            if moon_altitude < 0.0 {
                continue;
            }
            let separation = self.eph.moon_separation(coord, t);
            if separation.is_nan() || required.is_nan() {
                return self.unplaced();
            }
            if separation < required {
                return Verdict::HeldBack {
                    separation_degrees: separation,
                    required_degrees: required,
                    moon_altitude_degrees: moon_altitude,
                };
            }
        }
        Verdict::Allowed
    }

    /// A Moon the ephemeris cannot place holds back every goal with a
    /// rule, so it is said at `warn!`, once per call: left unplaced all
    /// night it holds those goals back until dawn, and the answers alone
    /// would look like a bright-Moon night.
    fn unplaced(&mut self) -> Verdict {
        if !self.unplaced_logged {
            self.unplaced_logged = true;
            tracing::warn!(
                time = %self.now,
                "the ephemeris cannot place the Moon; every goal with a Moon rule is held back"
            );
        }
        Verdict::Unplaced
    }

    /// What the Moon makes of `target`: whether any goal it has left is
    /// allowed, and which goes next (rp.md § Moon Avoidance → What the
    /// planner does with it). The target has goals left or is
    /// plan-less; an exhausted one never gets here. `window_secs` maps a
    /// frame's filter (`None` or `""` unfiltered) and exposure seconds to
    /// the seconds from the call to the frame's end — the window bullet 1
    /// judges the target's altitude over, the acquisition margin included
    /// for a target the caller is to acquire or refocus for.
    pub fn judge<'t>(
        &mut self,
        inputs: &MoonInputs<'_>,
        target: &'t PlannerTarget,
        progress: &PlanProgress,
        window_secs: impl Fn(Option<&str>, f64) -> f64,
    ) -> TargetMoon<'t> {
        if rules_for(inputs, target).is_none() {
            return TargetMoon::Allowed {
                next: progress.next_incomplete_entry(target),
                required_degrees: 0.0,
            };
        }
        if target.exposures.is_empty() {
            let fallback = inputs.fallback_exposure;
            let filter = fallback.and_then(|f| f.filter.as_deref());
            let window = window_secs(
                filter,
                fallback.and_then(|f| f.duration_secs).unwrap_or(0.0),
            );
            let frame = self.judge_frame(inputs, target, filter, window, Logged::HeldBack);
            return if frame.allowed {
                TargetMoon::Allowed {
                    next: None,
                    required_degrees: frame.required_degrees,
                }
            } else {
                TargetMoon::HeldBack
            };
        }
        let mut best: Option<(&'t ExposureSpec, f64)> = None;
        for entry in progress.incomplete_entries(target) {
            let frame = self.judge_frame(
                inputs,
                target,
                entry.filter.as_deref(),
                window_secs(entry.filter.as_deref(), entry.duration_secs),
                Logged::HeldBack,
            );
            if !frame.allowed {
                continue;
            }
            // Strictly more: between goals that require the same, the
            // first in plan order keeps the place.
            if best.is_none_or(|(_, most)| frame.required_degrees > most) {
                best = Some((entry, frame.required_degrees));
            }
        }
        best.map_or(TargetMoon::HeldBack, |(entry, required)| {
            TargetMoon::Allowed {
                next: Some(entry),
                required_degrees: required,
            }
        })
    }

    /// What the Moon makes of a frame of `target` through `filter` (`None`
    /// or `""` unfiltered) whose window — from the sky's time to the end of
    /// the frame — lasts `window_secs` (rp.md § Moon Avoidance → The
    /// rule): allowed without a rule, a target that opts out included,
    /// and otherwise as the rule's check at both ends of the window finds.
    /// A frame held back is not logged: a walk over the night asks this of
    /// every goal at every step.
    pub fn frame(
        &mut self,
        inputs: &MoonInputs<'_>,
        target: &PlannerTarget,
        filter: Option<&str>,
        window_secs: f64,
    ) -> FrameMoon {
        self.judge_frame(inputs, target, filter, window_secs, Logged::Nothing)
    }

    /// [`Self::frame`], logging a frame held back at `debug!` when `logged`
    /// says so, as one call of the planner does.
    fn judge_frame(
        &mut self,
        inputs: &MoonInputs<'_>,
        target: &PlannerTarget,
        filter: Option<&str>,
        window_secs: f64,
        logged: Logged,
    ) -> FrameMoon {
        let no_rule = FrameMoon {
            allowed: true,
            required_degrees: 0.0,
        };
        let Some(rules) = rules_for(inputs, target) else {
            return no_rule;
        };
        let Some((rule, listed)) = rules.rule_for(filter).filter(|(r, _)| !r.is_off()) else {
            return no_rule;
        };
        match self.check(target.coord.into(), rule, window_secs) {
            Verdict::Allowed => FrameMoon {
                allowed: true,
                required_degrees: self.required(rule),
            },
            verdict => {
                if logged == Logged::HeldBack {
                    log_held_back(target, filter, listed, verdict);
                }
                FrameMoon {
                    allowed: false,
                    required_degrees: self.required(rule),
                }
            }
        }
    }
}

/// Whether a check logs the frame it holds back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Logged {
    HeldBack,
    Nothing,
}

/// The Moon rules that apply to `target`: none without a
/// `moon_avoidance` block, or for a target that opts out, by its own
/// `scheduling.avoid_moon` or by the store's default.
fn rules_for<'a>(
    inputs: &MoonInputs<'a>,
    target: &PlannerTarget,
) -> Option<&'a MoonAvoidanceConfig> {
    let opted_in = target
        .avoid_moon
        .or(inputs.default_avoid_moon)
        .unwrap_or(true);
    inputs.rules.filter(|_| opted_in)
}

/// The `debug!` line for a goal held back: the target, the filter, the
/// rule it took, and the numbers that held it.
fn log_held_back(target: &PlannerTarget, filter: Option<&str>, listed: bool, verdict: Verdict) {
    let filter = filter.unwrap_or("");
    let rule = if listed {
        format!("filters.{filter}")
    } else {
        "default".to_string()
    };
    match verdict {
        Verdict::HeldBack {
            separation_degrees,
            required_degrees,
            moon_altitude_degrees,
        } => tracing::debug!(
            target = %target.slug,
            filter,
            rule = %rule,
            separation_degrees,
            required_degrees,
            moon_altitude_degrees,
            "the Moon holds the goal back"
        ),
        Verdict::Unplaced => tracing::debug!(
            target = %target.slug,
            filter,
            rule = %rule,
            "the Moon cannot be placed; the goal is held back"
        ),
        Verdict::Allowed => {}
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn full_moon_is_zero_days_from_full() {
        assert_eq!(days_from_full(180.0), 0.0);
    }

    #[test]
    fn new_moon_is_half_a_synodic_month_from_full() {
        assert!((days_from_full(0.0) - SYNODIC_MONTH_DAYS / 2.0).abs() < 1e-12);
    }

    #[test]
    fn a_quarter_moon_is_a_quarter_month_from_full() {
        assert!((days_from_full(90.0) - SYNODIC_MONTH_DAYS / 4.0).abs() < 1e-12);
    }
}
