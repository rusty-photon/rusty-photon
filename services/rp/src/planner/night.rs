//! Every target's night (rp.md § The Night): when it stands above its
//! altitude floor in the dark, when it transits, how near the Moon comes
//! while up, and when the Moon holds back the goals it has left.
//!
//! Each target is judged alone, by the floor, the darkness and the Moon
//! rules `get_next_target` applies, at every step of the night, 5 minutes
//! apart from its local noon as the forecast steps
//! ([`super::mosaic_blocks::FORECAST_STEP`]). Every time the answer
//! carries is a step. The function is pure: the store, the progress and
//! the settings are read at the tool boundary.

use std::time::Duration;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use rp_ephemeris::{Ephemeris, Site};
use serde::Serialize;

use super::decision::{ExposureSpec, PlannerTarget};
use super::moon::{MoonInputs, MoonSky};
use super::mosaic_blocks::{Night, FORECAST_STEP};
use super::progress::PlanProgress;
use super::sub_length::{ChosenBy, ChosenSub};

/// What the night is judged with beyond the targets: the sky and the
/// planner's settings (rp.md § Decision Logic).
pub struct NightSky<'a, E: Ephemeris> {
    pub eph: &'a E,
    pub site: &'a Site,
    /// The floor of a target without its own: the store's default, then
    /// `planner.min_altitude_degrees`.
    pub default_min_altitude_deg: f64,
    /// `planner.max_sun_altitude_degrees`: the darkness the planner needs.
    pub max_sun_altitude_deg: f64,
    pub moon: &'a MoonInputs<'a>,
}

/// One target of the store as the night judges it: its decision view (a
/// mosaic's at its own centre) and whether it is active.
pub struct NightEntry<'a> {
    pub target: &'a PlannerTarget,
    pub active: bool,
}

/// A span of steps: its first and its last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Span {
    pub from: Timestamp,
    pub until: Timestamp,
}

/// The Moon over the night.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MoonNight {
    /// The Moon's lit fraction at the middle of the dark (of the night,
    /// without dark); `None` when the ephemeris cannot place it.
    pub illumination_fraction: Option<f64>,
    /// The spans of steps with the Moon above the horizon.
    pub up: Vec<Span>,
}

/// A target's upper culmination, to the step.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Transit {
    pub at: Timestamp,
    pub altitude_degrees: f64,
}

/// One goal's night: the spans the Moon holds it back, and for a time goal
/// the subs its passes would take, left out on the wire for want of any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GoalNight {
    pub moon_held: Vec<Span>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subs: Vec<SubSpan>,
}

/// A span of steps a time goal would be taken at one sub, and why at its
/// first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubSpan {
    #[serde(flatten)]
    pub span: Span,
    #[serde(with = "humantime_serde")]
    pub sub: Duration,
    pub chosen_by: ChosenBy,
    pub why: String,
}

/// One target's night.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TargetNight {
    pub slug: String,
    pub active: bool,
    pub floor_degrees: f64,
    pub windows: Vec<Span>,
    pub transit: Option<Transit>,
    pub moon_separation_degrees: Option<f64>,
    pub moon_held: Vec<Span>,
    pub goals: Vec<GoalNight>,
}

/// The night `get_night` answers (rp.md § The Night, The answer).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NightView {
    pub night: Date,
    pub sunset: Option<Timestamp>,
    pub dark_from: Option<Timestamp>,
    pub dark_until: Option<Timestamp>,
    pub sunrise: Option<Timestamp>,
    pub moon: MoonNight,
    pub targets: Vec<TargetNight>,
}

/// The steps of `night`, [`FORECAST_STEP`] apart from its start.
#[must_use]
pub fn steps(night: Night) -> Vec<Timestamp> {
    let step = SignedDuration::from_secs(i64::try_from(FORECAST_STEP.as_secs()).unwrap_or(300));
    let mut steps = Vec::new();
    let mut at = night.start;
    while at < night.end {
        steps.push(at);
        let Ok(next) = at.checked_add(step) else {
            break;
        };
        at = next;
    }
    steps
}

/// The first step of `night` with the Sun at or above the horizon after
/// a step with it below (rp.md § The Night): the night's sunrise.
#[must_use]
pub fn sunrise<E: Ephemeris>(eph: &E, site: &Site, night: Night) -> Option<Timestamp> {
    let mut set = false;
    for at in steps(night) {
        let below = eph.sun_position(site, at).alt_az.altitude_degrees < 0.0;
        if below {
            set = true;
        } else if set {
            return Some(at);
        }
    }
    None
}

/// The spans of consecutive steps `holds` marks, by step index.
fn spans(steps: &[Timestamp], holds: impl Fn(usize) -> bool) -> Vec<Span> {
    let mut found = Vec::new();
    let mut open: Option<usize> = None;
    for index in 0..=steps.len() {
        let held = index < steps.len() && holds(index);
        match (open, held) {
            (None, true) => open = Some(index),
            (Some(first), false) => {
                let last = index.checked_sub(1).and_then(|last| steps.get(last));
                if let (Some(&from), Some(&until)) = (steps.get(first), last) {
                    found.push(Span { from, until });
                }
                open = None;
            }
            _ => {}
        }
    }
    found
}

/// Whether `index` falls within one of `spans`, `steps` being the night's.
fn within(spans: &[Span], steps: &[Timestamp], index: usize) -> bool {
    steps.get(index).is_some_and(|at| {
        spans
            .iter()
            .any(|span| span.from <= *at && *at <= span.until)
    })
}

/// The spans of consecutive steps `subs` gives one length, by step index.
fn sub_spans(steps: &[Timestamp], subs: &[Option<ChosenSub>]) -> Vec<SubSpan> {
    let mut found: Vec<SubSpan> = Vec::new();
    let mut follows = false;
    for (at, chosen) in steps.iter().zip(subs) {
        let Some(chosen) = chosen else {
            follows = false;
            continue;
        };
        match found.last_mut() {
            Some(last) if follows && last.sub == chosen.length => last.span.until = *at,
            _ => found.push(SubSpan {
                span: Span {
                    from: *at,
                    until: *at,
                },
                sub: chosen.length,
                chosen_by: chosen.chosen_by,
                why: chosen.why.clone(),
            }),
        }
        follows = true;
    }
    found
}

/// Each target's night, and the night's own (rp.md § The Night). The
/// `progress` is each target's derived counts by its slug, a mosaic's
/// the least of its panels' per goal.
#[must_use]
pub fn night_view<E: Ephemeris>(
    sky: &NightSky<'_, E>,
    night_date: Date,
    night: Night,
    entries: &[NightEntry<'_>],
    progress: &PlanProgress,
) -> NightView {
    let steps = steps(night);
    let sun: Vec<f64> = steps
        .iter()
        .map(|at| sky.eph.sun_position(sky.site, *at).alt_az.altitude_degrees)
        .collect();
    let dark: Vec<bool> = sun
        .iter()
        .map(|altitude| *altitude < sky.max_sun_altitude_deg)
        .collect();
    let first_dark = dark.iter().position(|d| *d);
    let last_dark = dark.iter().rposition(|d| *d);
    let set_index = sun.iter().position(|altitude| *altitude < 0.0);
    let rise_index = set_index.and_then(|set| {
        sun.iter()
            .skip(set)
            .position(|altitude| *altitude >= 0.0)
            .map(|offset| set.saturating_add(offset))
    });
    let at = |index: Option<usize>| index.and_then(|index| steps.get(index).copied());

    let mut moons: Vec<MoonSky<'_, E>> = steps
        .iter()
        .map(|at| MoonSky::new(sky.eph, sky.site, *at))
        .collect();
    let moon_up: Vec<bool> = moons.iter_mut().map(MoonSky::is_up).collect();
    let middle = match (first_dark, last_dark) {
        (Some(first), Some(last)) => usize::midpoint(first, last),
        _ => steps.len() / 2,
    };
    let illumination_fraction = moons
        .get_mut(middle)
        .map(|moon| moon.at_now().illumination_fraction)
        .filter(|fraction| fraction.is_finite());

    let targets = entries
        .iter()
        .map(|entry| target_night(sky, &steps, &dark, &moon_up, &mut moons, entry, progress))
        .collect();

    NightView {
        night: night_date,
        sunset: at(set_index),
        dark_from: at(first_dark),
        dark_until: at(last_dark),
        sunrise: at(rise_index),
        moon: MoonNight {
            illumination_fraction,
            up: spans(&steps, |index| moon_up.get(index).copied().unwrap_or(false)),
        },
        targets,
    }
}

/// One target's night, judged alone.
fn target_night<E: Ephemeris>(
    sky: &NightSky<'_, E>,
    steps: &[Timestamp],
    dark: &[bool],
    moon_up: &[bool],
    moons: &mut [MoonSky<'_, E>],
    entry: &NightEntry<'_>,
    progress: &PlanProgress,
) -> TargetNight {
    let target = entry.target;
    let coord: rp_ephemeris::IcrsCoord = target.coord.into();
    let floor = target
        .min_altitude_degrees
        .unwrap_or(sky.default_min_altitude_deg);
    let altitude: Vec<f64> = steps
        .iter()
        .map(|at| {
            sky.eph
                .alt_az(sky.site, coord, *at)
                .map_or(f64::NAN, |alt_az| alt_az.altitude_degrees)
        })
        .collect();
    let is_dark = |index: usize| dark.get(index).copied().unwrap_or(false);
    let windows = spans(steps, |index| {
        is_dark(index) && altitude.get(index).is_some_and(|a| *a >= floor)
    });
    let transit = altitude
        .iter()
        .enumerate()
        .filter(|(_, a)| a.is_finite())
        .fold(None, |best: Option<(usize, f64)>, (index, a)| match best {
            Some((_, top)) if top >= *a => best,
            _ => Some((index, *a)),
        })
        .and_then(|(index, a)| {
            steps.get(index).map(|at| Transit {
                at: *at,
                altitude_degrees: a,
            })
        });

    // The Moon's nearest approach while up, over the windows, or over the
    // dark for a target with none.
    let judged = |index: usize| {
        if windows.is_empty() {
            is_dark(index)
        } else {
            within(&windows, steps, index)
        }
    };
    let moon_separation_degrees = (0..steps.len())
        .filter(|index| judged(*index) && moon_up.get(*index).copied().unwrap_or(false))
        .filter_map(|index| steps.get(index))
        .map(|at| sky.eph.moon_separation(coord, *at))
        .filter(|separation| separation.is_finite())
        .reduce(f64::min);

    let (moon_held, goals) = moon_holds(sky, steps, &windows, moons, target, progress);

    TargetNight {
        slug: target.slug.clone(),
        active: entry.active,
        floor_degrees: floor,
        windows,
        transit,
        moon_separation_degrees,
        moon_held,
        goals,
    }
}

/// The spans of `target`'s `windows` the Moon holds back every goal it
/// has left, and each goal's (rp.md § The Night, Held): nothing for a
/// target with all its frames or a goal with its frames, and a plan-less
/// target by its fallback exposure's filter's rule. A time goal is judged
/// at the sub each step would take it at, from the published model alone.
fn moon_holds<E: Ephemeris>(
    sky: &NightSky<'_, E>,
    steps: &[Timestamp],
    windows: &[Span],
    moons: &mut [MoonSky<'_, E>],
    target: &PlannerTarget,
    progress: &PlanProgress,
) -> (Vec<Span>, Vec<GoalNight>) {
    // The goals the target has left, as the frames on disk now have it.
    let counts = progress.counts(&target.slug);
    let left: Vec<bool> = target
        .exposures
        .iter()
        .enumerate()
        .map(|(index, entry)| !entry.is_met(counts.get(index).copied().unwrap_or_default()))
        .collect();
    let complete = !target.exposures.is_empty() && !left.contains(&true);

    let mut held_goals = vec![vec![false; steps.len()]; target.exposures.len()];
    // Each goal as the step would take it, a time goal at the sub the step
    // chooses, and the sub of each step it could be taken at.
    let mut exposures: Vec<ExposureSpec> = target.exposures.clone();
    let mut subs: Vec<Vec<Option<ChosenSub>>> = vec![vec![None; steps.len()]; exposures.len()];
    let mut in_use: Vec<Option<Duration>> = vec![None; exposures.len()];
    let mut held_target = vec![false; steps.len()];
    if !complete {
        for (index, moon) in moons.iter_mut().enumerate() {
            if !within(windows, steps, index) {
                continue;
            }
            if target.exposures.is_empty() {
                if let Some(held) = held_target.get_mut(index) {
                    *held = moon.holds(sky.moon, target, None);
                }
                continue;
            }
            let mut every = true;
            let geometry = moon.geometry(target.coord.into());
            for (goal, ((entry, subs), in_use)) in exposures
                .iter_mut()
                .zip(&mut subs)
                .zip(&mut in_use)
                .enumerate()
            {
                if !left.get(goal).copied().unwrap_or(false) {
                    continue;
                }
                entry.choose_sub(geometry.as_ref(), &[], *in_use);
                let held = moon.holds(sky.moon, target, Some(entry));
                if let (false, Some(sub), Some(slot)) = (held, &entry.sub, subs.get_mut(index)) {
                    *in_use = Some(sub.chosen.length);
                    *slot = Some(sub.chosen.clone());
                }
                if let Some(slot) = held_goals.get_mut(goal).and_then(|g| g.get_mut(index)) {
                    *slot = held;
                }
                every &= held;
            }
            if let Some(slot) = held_target.get_mut(index) {
                *slot = every;
            }
        }
    }
    let goals = held_goals
        .iter()
        .zip(&subs)
        .map(|(held, subs)| GoalNight {
            moon_held: spans(steps, |index| held.get(index).copied().unwrap_or(false)),
            subs: sub_spans(steps, subs),
        })
        .collect();
    (
        spans(steps, |index| {
            held_target.get(index).copied().unwrap_or(false)
        }),
        goals,
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::config::MoonAvoidanceConfig;
    use crate::planner::decision::{Ask, ExposureSpec};
    use crate::planner::moon::FallbackExposure;
    use crate::planner::moon_cost::tests::frame_sky;
    use crate::planner::progress_scan::GoalProgress;
    use crate::planner::sub_length::tests::catalogued;
    use crate::planner::sub_length::TimeSub;
    use rp_exposure_model::SkyGeometry;

    /// 12:00 on the night's date, the night's first step.
    fn noon() -> Timestamp {
        crate::test_time::utc(2026, 1, 2, 12, 0, 0)
    }

    /// `minutes` after noon.
    fn at(minutes: i64) -> Timestamp {
        noon()
            .checked_add(SignedDuration::from_mins(minutes))
            .unwrap()
    }

    fn night() -> Night {
        Night {
            start: noon(),
            end: at(24 * 60),
        }
    }

    /// A scripted sky: the Sun below the horizon from 16:00 to 08:00 and
    /// 30° down from 18:00 to 06:00; a target at Dec 0 40° up from 20:00
    /// to 01:00, highest at 22:30, and 10° up otherwise, a target at Dec
    /// 60 always 70° up; a full Moon up from 14:00 to 03:00, the target's
    /// separation from it `separation` degrees.
    struct Scripted {
        separation: f64,
    }

    impl Ephemeris for Scripted {
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn sidereal_time(&self, _site: &Site, _t: Timestamp) -> rp_ephemeris::LocalSiderealTime {
            rp_ephemeris::LocalSiderealTime { lst_hours: 0.0 }
        }
        fn alt_az(
            &self,
            _site: &Site,
            target: rp_ephemeris::IcrsCoord,
            t: Timestamp,
        ) -> Result<rp_ephemeris::AltAz, rp_ephemeris::EphemerisError> {
            let altitude_degrees = if target.dec_degrees > 30.0 {
                70.0
            } else if t >= at(8 * 60) && t <= at(13 * 60) {
                40.0 - (t.duration_since(at(630)).as_secs_f64() / 3600.0).abs()
            } else {
                10.0
            };
            Ok(rp_ephemeris::AltAz {
                altitude_degrees,
                azimuth_degrees: 0.0,
            })
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn transit(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _date: Date,
        ) -> Option<Timestamp> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn rise_set(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _date: Date,
            _min: f64,
        ) -> Option<rp_ephemeris::RiseSet> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn meridian_flip(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _t: Timestamp,
            _side: rp_ephemeris::SideOfPier,
        ) -> Option<SignedDuration> {
            None
        }
        fn sun_position(&self, _site: &Site, t: Timestamp) -> rp_ephemeris::SunInfo {
            let altitude_degrees = if t >= at(6 * 60) && t < at(18 * 60) {
                -30.0
            } else if t >= at(4 * 60) && t < at(20 * 60) {
                -5.0
            } else {
                10.0
            };
            rp_ephemeris::SunInfo {
                coords: rp_ephemeris::IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: rp_ephemeris::AltAz {
                    altitude_degrees,
                    azimuth_degrees: 0.0,
                },
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn twilight(
            &self,
            _site: &Site,
            _date: Date,
            _kind: rp_ephemeris::TwilightKind,
        ) -> rp_ephemeris::TwilightWindow {
            rp_ephemeris::TwilightWindow {
                begin_utc: None,
                end_utc: None,
            }
        }
        fn moon_position(&self, _site: &Site, t: Timestamp) -> rp_ephemeris::MoonInfo {
            let up = t >= at(2 * 60) && t < at(15 * 60);
            rp_ephemeris::MoonInfo {
                coords: rp_ephemeris::IcrsCoord {
                    ra_hours: 6.0,
                    dec_degrees: 28.0,
                },
                alt_az: rp_ephemeris::AltAz {
                    altitude_degrees: if up { 40.0 } else { -10.0 },
                    azimuth_degrees: 0.0,
                },
                phase_degrees: 180.0,
                illumination_fraction: 1.0,
            }
        }
        fn moon_separation(&self, _target: rp_ephemeris::IcrsCoord, _t: Timestamp) -> f64 {
            self.separation
        }
    }

    fn rules() -> MoonAvoidanceConfig {
        serde_json::from_value(serde_json::json!({
            "default": {"distance_degrees": 120, "width_days": 14},
            "filters": {"Ha": {"distance_degrees": 60, "width_days": 7}}
        }))
        .unwrap()
    }

    fn goal(filter: &str, count: u32) -> ExposureSpec {
        ExposureSpec {
            filter: Some(filter.to_string()),
            duration_secs: 300.0,
            binning: "1x1".parse().unwrap(),
            readout_mode: None,
            gain: None,
            offset: None,
            ask: Some(Ask::Frames(count)),
            sky: None,
            sub: None,
        }
    }

    fn target(slug: &str, dec: f64, exposures: Vec<ExposureSpec>) -> PlannerTarget {
        PlannerTarget {
            slug: slug.to_string(),
            display_name: slug.to_string(),
            coord: rp_targets::IcrsCoord::try_new(5.5, dec).unwrap(),
            min_altitude_degrees: Some(30.0),
            position_angle_degrees: None,
            avoid_moon: None,
            exposures,
            mosaic: None,
        }
    }

    /// The night of `targets` under the scripted sky, the target's
    /// separation from the Moon `separation`.
    fn view(
        separation: f64,
        targets: &[PlannerTarget],
        progress: &PlanProgress,
        fallback: Option<&FallbackExposure>,
    ) -> NightView {
        view_under(&rules(), separation, targets, progress, fallback)
    }

    fn view_under(
        rules: &MoonAvoidanceConfig,
        separation: f64,
        targets: &[PlannerTarget],
        progress: &PlanProgress,
        fallback: Option<&FallbackExposure>,
    ) -> NightView {
        let eph = Scripted { separation };
        let site = Site::new(51.0786, -0.2944).unwrap();
        let moon = MoonInputs {
            rules: Some(rules),
            default_avoid_moon: None,
            fallback_exposure: fallback,
            reference_costs: None,
        };
        let sky = NightSky {
            eph: &eph,
            site: &site,
            default_min_altitude_deg: 30.0,
            max_sun_altitude_deg: -18.0,
            moon: &moon,
        };
        let entries: Vec<NightEntry<'_>> = targets
            .iter()
            .map(|target| NightEntry {
                target,
                active: true,
            })
            .collect();
        night_view(
            &sky,
            "2026-01-02".parse().unwrap(),
            night(),
            &entries,
            progress,
        )
    }

    fn span(from: i64, until: i64) -> Span {
        Span {
            from: at(from),
            until: at(until),
        }
    }

    #[test]
    fn spans_run_over_consecutive_steps() {
        let steps: Vec<Timestamp> = (0..6).map(|i| at(i * 5)).collect();
        let marked = [false, true, true, false, true, false];
        assert_eq!(spans(&steps, |i| marked[i]), [span(5, 10), span(20, 20)]);
        assert_eq!(spans(&steps, |_| true), [span(0, 25)]);
        assert_eq!(spans(&steps, |_| false), Vec::<Span>::new());
    }

    #[test]
    fn the_night_marks_its_sunset_dark_and_sunrise_at_the_steps_past_them() {
        let view = view(90.0, &[], &PlanProgress::default(), None);
        assert_eq!(view.sunset, Some(at(4 * 60)));
        assert_eq!(view.dark_from, Some(at(6 * 60)));
        assert_eq!(view.dark_until, Some(at(18 * 60 - 5)));
        assert_eq!(view.sunrise, Some(at(20 * 60)));
        assert_eq!(view.moon.up, [span(2 * 60, 15 * 60 - 5)]);
        assert_eq!(view.moon.illumination_fraction, Some(1.0));
        assert_eq!(
            sunrise(
                &Scripted { separation: 0.0 },
                &Site::new(51.0, 0.0).unwrap(),
                night()
            ),
            Some(at(20 * 60))
        );
    }

    #[test]
    fn a_window_is_the_dark_steps_at_or_above_the_floor_and_the_transit_the_highest_step() {
        let view = view(
            90.0,
            &[target("belt", 0.0, vec![])],
            &PlanProgress::default(),
            None,
        );
        let belt = &view.targets[0];
        // 40° at 22:30 and a degree less an hour away: above 30° across
        // the scripted 20:00–01:00 rise, all of it dark.
        assert_eq!(belt.windows, [span(8 * 60, 13 * 60)]);
        assert_eq!(belt.transit.map(|t| t.at), Some(at(630)));
        assert_eq!(belt.floor_degrees, 30.0);
    }

    #[test]
    fn a_goal_is_held_where_the_moon_is_up_and_too_near_and_the_target_where_every_goal_left_is() {
        let progress = PlanProgress::default();
        let near = view(
            50.0,
            &[target("t", 60.0, vec![goal("L", 10), goal("Ha", 10)])],
            &progress,
            None,
        );
        let t = &near.targets[0];
        // Windows: the whole dark (the target always 70° up); the Moon
        // up until 03:00.
        assert_eq!(t.windows, [span(6 * 60, 18 * 60 - 5)]);
        assert_eq!(t.goals[0].moon_held, [span(6 * 60, 15 * 60 - 5)]);
        assert_eq!(t.goals[1].moon_held, [span(6 * 60, 15 * 60 - 5)]);
        assert_eq!(t.moon_held, [span(6 * 60, 15 * 60 - 5)]);
        assert_eq!(t.moon_separation_degrees, Some(50.0));
        let far = view(
            75.0,
            &[target("t", 60.0, vec![goal("L", 10), goal("Ha", 10)])],
            &progress,
            None,
        );
        let t = &far.targets[0];
        assert_eq!(t.goals[0].moon_held, [span(6 * 60, 15 * 60 - 5)]);
        assert_eq!(t.goals[1].moon_held, Vec::<Span>::new());
        assert_eq!(t.moon_held, Vec::<Span>::new());
    }

    #[test]
    fn nothing_is_held_for_a_goal_with_its_frames_a_complete_target_or_one_that_opts_out() {
        let mut progress = PlanProgress::default();
        progress.insert(
            "half",
            vec![
                GoalProgress::of_frames(10, 10, Duration::from_mins(5)),
                GoalProgress::default(),
            ],
        );
        progress.insert(
            "done",
            vec![GoalProgress::of_frames(10, 10, Duration::from_mins(5))],
        );
        let mut opted = target("opted", 60.0, vec![goal("L", 10)]);
        opted.avoid_moon = Some(false);
        let targets = [
            target("half", 60.0, vec![goal("L", 10), goal("Ha", 10)]),
            target("done", 60.0, vec![goal("L", 10)]),
            opted,
        ];
        let view = view(50.0, &targets, &progress, None);
        let [half, done, opted] = &view.targets[..] else {
            panic!("three targets");
        };
        assert!(half.goals[0].moon_held.is_empty(), "a goal with its frames");
        assert_eq!(half.goals[1].moon_held, [span(6 * 60, 15 * 60 - 5)]);
        assert_eq!(
            half.moon_held, half.goals[1].moon_held,
            "the target, by the goal it has left"
        );
        assert_eq!(done.goals[0].moon_held, Vec::<Span>::new());
        assert_eq!(done.moon_held, Vec::<Span>::new());
        assert_eq!(opted.goals[0].moon_held, Vec::<Span>::new());
        assert_eq!(opted.moon_held, Vec::<Span>::new());
    }

    #[test]
    fn a_plan_less_target_is_held_by_the_default_rule_or_its_fallback_exposures_filter() {
        let bare = [target("bare", 60.0, vec![])];
        let progress = PlanProgress::default();
        let by_default = view(75.0, &bare, &progress, None);
        assert_eq!(by_default.targets[0].moon_held, [span(6 * 60, 15 * 60 - 5)]);
        assert_eq!(by_default.targets[0].goals, Vec::<GoalNight>::new());
        let ha = FallbackExposure {
            filter: Some("Ha".to_string()),
            duration_secs: None,
        };
        let by_ha = view(75.0, &bare, &progress, Some(&ha));
        assert_eq!(by_ha.targets[0].moon_held, Vec::<Span>::new());
    }

    #[test]
    fn a_target_with_no_window_holds_nothing_and_is_measured_over_the_dark() {
        let mut low = target("low", 0.0, vec![goal("L", 10)]);
        low.min_altitude_degrees = Some(80.0);
        let view = view(50.0, &[low], &PlanProgress::default(), None);
        let low = &view.targets[0];
        assert_eq!(low.windows, Vec::<Span>::new());
        assert_eq!(low.moon_held, Vec::<Span>::new());
        assert_eq!(low.goals[0].moon_held, Vec::<Span>::new());
        assert_eq!(low.moon_separation_degrees, Some(50.0));
    }

    /// A target 70° up all night with a time goal in Ha, on a sky the full
    /// Moon brightens.
    fn timed(sub: TimeSub) -> PlannerTarget {
        let entry = ExposureSpec {
            sky: Some(frame_sky(Some(0.001), 0.2)),
            sub: Some(sub),
            ..goal("Ha", 10)
        };
        target("vdb-34", 60.0, vec![entry])
    }

    /// Each span of the first goal's subs: when it starts and ends, the
    /// sub, and what chose it.
    fn subs(night: &NightView) -> Vec<(Timestamp, Timestamp, u64, ChosenBy)> {
        night.targets[0].goals[0]
            .subs
            .iter()
            .map(|span| {
                (
                    span.span.from,
                    span.span.until,
                    span.sub.as_secs(),
                    span.chosen_by,
                )
            })
            .collect()
    }

    #[test]
    fn a_time_goals_subs_follow_the_sky_through_the_night() {
        let sub = catalogued(&[30, 60, 120, 300], 1.0);
        let night = view(120.0, &[timed(sub)], &PlanProgress::default(), None);
        let found = subs(&night);
        // The Moon sets at 03:00.
        let set = at(15 * 60);
        let [(from, before, moonlit, by), (after, until, dark, _)] = found[..] else {
            panic!("{found:?}");
        };
        assert!(before < set && after >= set, "{found:?}");
        assert_eq!(by, ChosenBy::SwampTarget);
        assert!(moonlit < dark, "{found:?}");
        assert_eq!(dark, 120);
        let window = night.targets[0].windows[0];
        assert_eq!((from, until), (window.from, window.until));
    }

    #[test]
    fn a_step_keeps_the_sub_of_the_one_before_it() {
        let sub = catalogued(&[120, 300], 1.0);
        let mut dark = timed(sub);
        if let Some(sky) = &mut dark.exposures[0].sky {
            // 2 minutes swamp the read noise 10 times but not 12.
            sky.filter.scale_e_per_s_per_nl = None;
            sky.dark_level.rate = 0.143_f64.try_into().unwrap();
        }
        let night = view(120.0, &[dark], &PlanProgress::default(), None);
        let found = subs(&night);
        // Without a moonlight scale there is no sky to choose by until the
        // Moon has set. The 5 minutes of the fallback are then in use, and
        // stay where a first pass would take 2.
        let taken: Vec<(u64, ChosenBy)> = found.iter().map(|span| (span.2, span.3)).collect();
        assert_eq!(taken, [(300, ChosenBy::FallbackSub)], "{found:?}");
    }

    #[test]
    fn a_goal_is_held_by_what_its_chosen_sub_costs() {
        let budget = |factor: f64| -> MoonAvoidanceConfig {
            serde_json::from_value(serde_json::json!({
                "default": {"distance_degrees": 120, "width_days": 14, "max_time_factor": factor}
            }))
            .unwrap()
        };
        let moon = Scripted { separation: 90.0 };
        let site = Site::new(51.0786, -0.2944).unwrap();
        let timed = |rungs: &[u64]| {
            let mut target = timed(catalogued(rungs, 1.0));
            if let Some(sky) = &mut target.exposures[0].sky {
                sky.dark_level.rate = 0.02_f64.try_into().unwrap();
            }
            target
        };
        let (short, long) = (timed(&[30, 60, 120, 300]), timed(&[300]));
        let moonlit = SkyGeometry::at(&moon, &site, short.coord.into(), at(12 * 60)).unwrap();
        let sky = short.exposures[0].sky.clone().unwrap();
        let night = view(
            90.0,
            std::slice::from_ref(&short),
            &PlanProgress::default(),
            None,
        );
        let moonlit_sub = Duration::from_secs(subs(&night)[0].2);
        assert!(moonlit_sub < Duration::from_mins(5));
        let cost = |sub| sky.time_factor(sub, &moonlit).unwrap().get();
        let between = budget(f64::midpoint(
            cost(moonlit_sub),
            cost(Duration::from_mins(5)),
        ));
        let held = |target: &PlannerTarget| {
            let targets = std::slice::from_ref(target);
            let night = view_under(&between, 90.0, targets, &PlanProgress::default(), None);
            !night.targets[0].goals[0].moon_held.is_empty()
        };
        assert!(!held(&short));
        assert!(held(&long));
    }

    #[test]
    fn only_a_time_goal_says_its_subs() {
        let fixed = target("m31", 60.0, vec![goal("Ha", 10)]);
        let night = view(120.0, &[fixed], &PlanProgress::default(), None);
        let wire = serde_json::to_value(&night.targets[0].goals[0]).unwrap();
        assert!(wire.get("subs").is_none(), "{wire}");

        let timed = timed(catalogued(&[120], 1.0));
        let night = view(120.0, &[timed], &PlanProgress::default(), None);
        let wire = serde_json::to_value(&night.targets[0].goals[0]).unwrap();
        assert_eq!(wire["subs"][0]["sub"], "2m");
        assert!(wire["subs"][0]["from"].is_string(), "{wire}");
    }
}
