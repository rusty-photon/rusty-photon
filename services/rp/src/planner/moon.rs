//! Moon avoidance (rp.md § Moon Avoidance): which of a target's goals
//! the Moon allows, and which of those goes next.
//!
//! A goal takes its filter's rule from `planner.moon_avoidance`, and is
//! allowed when its filter has no rule or when, at the call's time and at
//! the end of its window — its exposure, plus the acquisition margin for
//! a target the caller is to acquire or refocus for — the Moon is down or
//! far enough from the target. A rule with a budget holds the goal to that
//! instead, where the published sky model says what moonlight costs it
//! ([`super::moon_cost`]). Of the allowed goals the one that needs the
//! darkest sky goes first, so the dark hours go to the filters the Moon
//! hurts most, and with the Moon below the horizon that need ranks the
//! targets in the transit tie band and those near the zenith too. A target
//! that opts out (`scheduling.avoid_moon: false`) has no rule for any
//! goal.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use rp_ephemeris::{Ephemeris, MoonInfo, Site};
use rp_exposure_model::{DarkLevelBasis, SkyGeometry};

use super::decision::{ExposureSpec, PlannerTarget};
use super::moon_cost::{FrameSky, ReferenceCosts, TimeFactor};
use super::progress::PlanProgress;
use crate::config::{MaxTimeFactor, MoonAvoidanceConfig, MoonRule};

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
    /// What each filter in play costs under the reference Moon, which
    /// orders the goals the Moon allows; `None` orders them by the
    /// separation their rules require.
    pub reference_costs: Option<&'a ReferenceCosts>,
}

impl MoonInputs<'_> {
    /// Whether the rules hold for `target`: it, or the store's default
    /// when it leaves `avoid_moon` unset, does not opt out.
    fn hold_for(&self, target: &PlannerTarget) -> bool {
        target
            .avoid_moon
            .or(self.default_avoid_moon)
            .unwrap_or(true)
    }

    /// The caller's exposure for a plan-less target, as the frame it
    /// takes. The caller names no camera mode, so the published model
    /// knows nothing of it.
    fn fallback_frame(&self) -> Frame<'_> {
        Frame {
            filter: self.fallback_exposure.and_then(|f| f.filter.as_deref()),
            exposure_secs: self
                .fallback_exposure
                .and_then(|f| f.duration_secs)
                .unwrap_or(0.0),
            sky: None,
        }
    }
}

/// The frame the Moon is checked for.
#[derive(Debug, Clone, Copy)]
struct Frame<'a> {
    /// `None` or `""` unfiltered.
    filter: Option<&'a str>,
    exposure_secs: f64,
    /// What the published model knows of it.
    sky: Option<&'a FrameSky>,
}

impl<'a> From<&'a ExposureSpec> for Frame<'a> {
    fn from(entry: &'a ExposureSpec) -> Self {
        Self {
            filter: entry.filter.as_deref(),
            exposure_secs: entry.duration_secs,
            sky: entry.sky.as_ref(),
        }
    }
}

/// What the Moon makes of one target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TargetMoon<'t> {
    /// At least one goal is allowed (or the target is plan-less and its
    /// fallback exposure is): `next` is the goal to take next, `None`
    /// for a plan-less target, and `dark_need` how dark a sky it (a
    /// plan-less target's fallback exposure) needs, 0 without a rule: its
    /// filter's reference cost, or without one the separation its rule
    /// requires at the call's time. One call compares only one of the two.
    Allowed {
        next: Option<&'t ExposureSpec>,
        dark_need: f64,
    },
    /// The Moon holds back every goal the target has left.
    HeldBack {
        /// Whether tonight's correction alone holds back one of its goals.
        haze: bool,
    },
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
    /// The Moon is up and costs the frame more than its filter's budget.
    OverBudget {
        time_factor: TimeFactor,
        max_time_factor: MaxTimeFactor,
        separation_degrees: f64,
        moon_altitude_degrees: f64,
        dark_level: DarkLevelBasis,
    },
    /// The prediction is within the budget, and the sky tonight's frame
    /// measured costs the frame more.
    Hazy {
        time_factor: TimeFactor,
        corrected_time_factor: TimeFactor,
        max_time_factor: MaxTimeFactor,
        until: Timestamp,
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

    /// How dark a sky a frame through `filter`, held to `rule`, needs:
    /// the filter's reference cost when the goals are ordered by it, else
    /// the separation `rule` requires at the call's time.
    fn dark_need(&mut self, inputs: &MoonInputs<'_>, filter: Option<&str>, rule: &MoonRule) -> f64 {
        inputs.reference_costs.map_or_else(
            || self.required(rule),
            |costs| costs.of(filter).map_or(0.0, TimeFactor::get),
        )
    }

    /// Check `frame` at `coord` against `rule`, over a window — from the
    /// call to the end of the frame, a new target's acquisition included —
    /// of `window_secs` (the call's time alone when 0): against the rule's
    /// budget where the published model says what the frame costs, else
    /// against the separation it requires.
    fn check(
        &mut self,
        coord: rp_ephemeris::IcrsCoord,
        rule: &MoonRule,
        frame: Frame<'_>,
        window_secs: f64,
        haze_hold: Duration,
    ) -> Verdict {
        if let (Some(budget), Some(sky)) = (rule.max_time_factor, frame.sky) {
            let exposure = Duration::try_from_secs_f64(frame.exposure_secs).unwrap_or_default();
            if let Some(verdict) =
                self.check_cost(coord, budget, sky, exposure, window_secs, haze_hold)
            {
                return verdict;
            }
        }
        if rule.is_off() {
            return Verdict::Allowed;
        }
        self.check_separation(coord, rule, window_secs)
    }

    /// The instants a frame is judged at: the call's time, and the end of
    /// its window of `window_secs`.
    fn instants(&self, window_secs: f64) -> impl Iterator<Item = Timestamp> {
        let end = Some(window_secs)
            .filter(|secs| *secs > 0.0)
            .and_then(|secs| SignedDuration::try_from_secs_f64(secs).ok())
            .and_then(|d| self.now.checked_add(d).ok());
        std::iter::once(self.now).chain(end)
    }

    /// Check what moonlight costs a frame of `exposure` under `sky` against
    /// `budget`. `None` when the model cannot say at either instant: the
    /// target is below the horizon, or the Moon is up and the filter has
    /// no moonlight scale. What the prediction alone holds back is over
    /// budget, and what only tonight's correction does is hazy.
    fn check_cost(
        &mut self,
        coord: rp_ephemeris::IcrsCoord,
        budget: MaxTimeFactor,
        sky: &FrameSky,
        exposure: Duration,
        window_secs: f64,
        haze_hold: Duration,
    ) -> Option<Verdict> {
        let mut verdict = Verdict::Allowed;
        for t in self.instants(window_secs) {
            let moon = self.moon_at(t);
            let moon_altitude = moon.alt_az.altitude_degrees;
            if moon_altitude.is_nan() {
                return Some(self.unplaced());
            }
            // Without moonlight a frame costs what it does in the dark.
            if moon_altitude < 0.0 {
                continue;
            }
            let separation = self.eph.moon_separation(coord, t);
            if separation.is_nan() || moon.phase_degrees.is_nan() {
                return Some(self.unplaced());
            }
            let target = self.eph.alt_az(self.site, coord, t).ok()?;
            let geometry = SkyGeometry::from_positions(target, &moon, separation).ok()?;
            let pass = sky.pass_sky(&geometry).ok()?;
            let read_noise = sky.mode.read_noise_e;
            let time_factor = pass.time_factor(exposure, read_noise)?;
            if !time_factor.is_within(budget) {
                if !matches!(verdict, Verdict::OverBudget { .. }) {
                    verdict = Verdict::OverBudget {
                        time_factor,
                        max_time_factor: budget,
                        separation_degrees: separation,
                        moon_altitude_degrees: moon_altitude,
                        dark_level: sky.dark_level.basis,
                    };
                }
            } else if let Some((corrected_time_factor, until)) = pass
                .hazy_time_factor(exposure, read_noise, self.now, haze_hold)
                .filter(|(corrected, _)| !corrected.is_within(budget))
            {
                if verdict == Verdict::Allowed {
                    verdict = Verdict::Hazy {
                        time_factor,
                        corrected_time_factor,
                        max_time_factor: budget,
                        until,
                    };
                }
            }
        }
        Some(verdict)
    }

    /// Check the separation `rule` requires of a frame at `coord`.
    fn check_separation(
        &mut self,
        coord: rp_ephemeris::IcrsCoord,
        rule: &MoonRule,
        window_secs: f64,
    ) -> Verdict {
        let required = self.required(rule);
        for t in self.instants(window_secs) {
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

    /// Whether the Moon holds back a frame of `target`'s `entry`, or of
    /// the caller's fallback exposure for a plan-less target's `None`, at
    /// the call's time alone (rp.md § The Night, Held): the target opts
    /// in, the filter has a rule or a budget, and the Moon is up and the
    /// one that judges the frame does not allow it, or cannot be placed.
    pub fn holds(
        &mut self,
        inputs: &MoonInputs<'_>,
        target: &PlannerTarget,
        entry: Option<&ExposureSpec>,
    ) -> bool {
        let frame = entry.map_or_else(|| inputs.fallback_frame(), Frame::from);
        let Some(rules) = inputs.rules.filter(|_| inputs.hold_for(target)) else {
            return false;
        };
        let Some((rule, _)) = rules
            .rule_for(frame.filter)
            .filter(|(rule, _)| !rule.holds_nothing())
        else {
            return false;
        };
        self.check(target.coord.into(), rule, frame, 0.0, rules.haze_hold()) != Verdict::Allowed
    }

    /// Whether the Moon stands above the horizon at the call's time: up
    /// as the rules read it (rp.md § Moon Avoidance → The rule), so a
    /// Moon the ephemeris cannot place is not.
    pub fn is_up(&mut self) -> bool {
        self.moon_at(self.now).alt_az.altitude_degrees >= 0.0
    }

    /// Where `target` and the Moon stand at the call's time; `None` for a
    /// target below the horizon and for a body the ephemeris cannot place.
    pub fn geometry(&mut self, target: rp_ephemeris::IcrsCoord) -> Option<SkyGeometry> {
        let at = self.eph.alt_az(self.site, target, self.now).ok()?;
        let separation = self.eph.moon_separation(target, self.now);
        SkyGeometry::from_positions(at, &self.at_now(), separation).ok()
    }

    /// The Moon as the ephemeris places it at the call's time.
    pub fn at_now(&mut self) -> MoonInfo {
        self.moon_at(self.now)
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
        let Some(rules) = inputs.rules.filter(|_| inputs.hold_for(target)) else {
            return TargetMoon::Allowed {
                next: progress.next_incomplete_entry(target),
                dark_need: 0.0,
            };
        };
        let coord: rp_ephemeris::IcrsCoord = target.coord.into();
        let mut haze = false;
        // How dark a sky `frame` needs, or `None` while the Moon holds it
        // back.
        let mut need = |frame: Frame<'_>| {
            let Some((rule, listed)) = rules
                .rule_for(frame.filter)
                .filter(|(rule, _)| !rule.holds_nothing())
            else {
                return Some(0.0);
            };
            let window = window_secs(frame.filter, frame.exposure_secs);
            match self.check(coord, rule, frame, window, rules.haze_hold()) {
                Verdict::Allowed => Some(self.dark_need(inputs, frame.filter, rule)),
                verdict => {
                    haze |= matches!(verdict, Verdict::Hazy { .. });
                    log_held_back(target, frame.filter, listed, verdict);
                    None
                }
            }
        };
        if target.exposures.is_empty() {
            return need(inputs.fallback_frame()).map_or(
                TargetMoon::HeldBack { haze: false },
                |dark_need| TargetMoon::Allowed {
                    next: None,
                    dark_need,
                },
            );
        }
        let mut best: Option<(&'t ExposureSpec, f64)> = None;
        for entry in progress.incomplete_entries(target) {
            let Some(dark_need) = need(Frame::from(entry)) else {
                continue;
            };
            // Strictly more: between goals that need the same, the first
            // in plan order keeps the place.
            if best.is_none_or(|(_, most)| dark_need > most) {
                best = Some((entry, dark_need));
            }
        }
        best.map_or(TargetMoon::HeldBack { haze }, |(entry, dark_need)| {
            TargetMoon::Allowed {
                next: Some(entry),
                dark_need,
            }
        })
    }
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
        Verdict::OverBudget {
            time_factor,
            max_time_factor,
            separation_degrees,
            moon_altitude_degrees,
            dark_level,
        } => tracing::debug!(
            target = %target.slug,
            filter,
            rule = %rule,
            time_factor = time_factor.get(),
            max_time_factor = max_time_factor.value(),
            separation_degrees,
            moon_altitude_degrees,
            ?dark_level,
            "the Moon costs the goal more than its budget; it is held back"
        ),
        Verdict::Hazy {
            time_factor,
            corrected_time_factor,
            max_time_factor,
            until,
        } => tracing::debug!(
            target = %target.slug,
            filter,
            rule = %rule,
            time_factor = time_factor.get(),
            corrected_time_factor = corrected_time_factor.get(),
            max_time_factor = max_time_factor.value(),
            %until,
            "the sky tonight's newest frame measured costs the goal more than its budget; it is held for haze"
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
