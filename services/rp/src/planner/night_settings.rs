//! Which binnings and camera settings tonight's light frames could be
//! taken at (rp.md § Tonight's Settings).
//!
//! The answer is every goal the planner could recommend at some step of
//! the night's dark hours, grouped as `take_flats` takes them, one group
//! per binning, readout mode, gain and offset.
//!
//! Pure, like [`super::decision`]: the frames on disk, the camera and the
//! wheel are read at the tool boundary and arrive here as counts and
//! readings.

use jiff::{SignedDuration, Timestamp};
use rp_ephemeris::{Ephemeris, Site};
use rp_targets::Binning;
use serde::Serialize;

use super::decision::{altitude_after, ExposureSpec, PlannerTarget};
use super::moon::MoonSky;
use super::mosaic_blocks::{ForecastSky, FORECAST_STEP};
use super::progress::PlanProgress;

/// The binning `capture` takes a frame at when its call names none: a
/// target with no goals takes its frames at it.
const CAPTURE_DEFAULT_BINNING: Binning = Binning { x: 1, y: 1 };

fn step() -> SignedDuration {
    SignedDuration::from_secs(i64::try_from(FORECAST_STEP.as_secs()).unwrap_or(300))
}

/// The starts of the night's dark steps from `from` to `end`.
///
/// They are `from` and every whole number of [`FORECAST_STEP`]s after it,
/// before `end`, at which the Sun is not above `max_sun_altitude_deg` — as
/// `next_target` judges the Sun, so a Sun the ephemeris cannot place
/// leaves the step dark.
#[must_use]
pub fn dark_steps(
    eph: &impl Ephemeris,
    site: &Site,
    from: Timestamp,
    end: Timestamp,
    max_sun_altitude_deg: f64,
) -> Vec<Timestamp> {
    let mut steps = Vec::new();
    let mut at = from;
    while at < end {
        let bright = eph.sun_position(site, at).alt_az.altitude_degrees > max_sun_altitude_deg;
        if !bright {
            steps.push(at);
        }
        let Ok(next) = at.checked_add(step()) else {
            break;
        };
        at = next;
    }
    steps
}

/// One goal the planner could recommend tonight: its candidate, and its
/// plan entry, `None` for a target with no goals, whose frames are the
/// caller's fallback exposure.
#[derive(Debug, Clone, Copy)]
pub struct Reached<'a> {
    pub target: &'a PlannerTarget,
    pub exposure: Option<&'a ExposureSpec>,
}

impl Reached<'_> {
    /// The slug the answer names the goal's target by: a mosaic's own for
    /// one of its panels.
    #[must_use]
    pub fn slug(&self) -> &str {
        self.target
            .mosaic
            .as_ref()
            .map_or(self.target.slug.as_str(), |of| of.slug.as_str())
    }
}

/// What the walk over the night has found of one candidate so far.
struct Walk {
    /// The earlier steps at which the candidate stood at or above its
    /// floor.
    steps_above: u32,
    /// Per plan entry, whether the planner could recommend it at a step
    /// walked so far.
    goals: Vec<bool>,
    /// For a target with no goals, whether its fallback exposure could be
    /// taken at a step walked so far.
    plan_less: bool,
}

/// Every goal of `candidates` the planner could recommend at one of
/// `steps` (rp.md § Tonight's Settings, Which goals).
///
/// They come in candidate order and then plan order. A goal is reached at
/// a step when it is
/// incomplete, its candidate stands at or above its floor at the step and
/// at the end of the goal's exposure from it, the Moon allows it over that
/// window, and the goals the planner takes before it at the step need no
/// more exposure than the candidate could have had before the step.
#[must_use]
pub fn reachable<'a, E: Ephemeris>(
    sky: &ForecastSky<'_, E>,
    steps: &[Timestamp],
    candidates: &'a [PlannerTarget],
    progress: &PlanProgress,
) -> Vec<Reached<'a>> {
    let Some(&first) = steps.first() else {
        return Vec::new();
    };
    let mut moon = MoonSky::new(sky.eph, sky.site, first);
    let mut walks: Vec<Walk> = candidates
        .iter()
        .map(|t| Walk {
            steps_above: 0,
            goals: vec![false; t.exposures.len()],
            plan_less: false,
        })
        .collect();
    for &at in steps {
        moon.set_time(at);
        for (target, walk) in candidates.iter().zip(walks.iter_mut()) {
            if progress.is_exhausted(target) {
                continue;
            }
            walk_step(sky, &mut moon, at, target, progress, walk);
        }
    }
    let mut reached = Vec::new();
    for (target, walk) in candidates.iter().zip(&walks) {
        if target.exposures.is_empty() {
            if walk.plan_less {
                reached.push(Reached {
                    target,
                    exposure: None,
                });
            }
            continue;
        }
        reached.extend(
            target
                .exposures
                .iter()
                .zip(&walk.goals)
                .filter(|(_, reached)| **reached)
                .map(|(exposure, _)| Reached {
                    target,
                    exposure: Some(exposure),
                }),
        );
    }
    reached
}

/// The step at `at` for one candidate: the goals it reaches there, then
/// the step counted toward the time the candidate could have been imaged
/// when it stands at or above its floor.
fn walk_step<E: Ephemeris>(
    sky: &ForecastSky<'_, E>,
    moon: &mut MoonSky<'_, E>,
    at: Timestamp,
    target: &PlannerTarget,
    progress: &PlanProgress,
    walk: &mut Walk,
) {
    let floor = target
        .min_altitude_degrees
        .unwrap_or(sky.default_min_altitude_deg);
    let coords: rp_ephemeris::IcrsCoord = target.coord.into();
    let clears = |secs: f64| {
        let altitude = altitude_after(sky.eph, sky.site, at, coords, secs);
        altitude >= floor
    };
    if !clears(0.0) {
        return;
    }
    // The steps before this one at which the candidate stood above its
    // floor, a full step each, and one step more.
    let could_have_had =
        FORECAST_STEP.as_secs_f64() * f64::from(walk.steps_above.saturating_add(1));
    walk.steps_above = walk.steps_above.saturating_add(1);

    if target.exposures.is_empty() {
        if walk.plan_less {
            return;
        }
        let fallback = sky.moon.fallback_exposure;
        let secs = fallback.and_then(|f| f.duration_secs).unwrap_or(0.0);
        let filter = fallback.and_then(|f| f.filter.as_deref());
        walk.plan_less = clears(secs) && moon.frame(sky.moon, target, filter, secs).allowed;
        return;
    }

    // Each incomplete goal as the Moon judges it at this step: over its
    // exposure alone, the shortest window, for the goal itself, and over
    // its exposure plus the acquisition margin, the longest, for a goal
    // the planner takes before another.
    let margin = sky.acquisition_margin.as_secs_f64();
    let judged: Vec<Judged<'_>> = target
        .exposures
        .iter()
        .enumerate()
        .filter_map(|(index, exposure)| {
            let missing = progress.frames_missing(target, index);
            if missing == Some(0) {
                return None;
            }
            let filter = exposure.filter.as_deref();
            let shortest = moon.frame(sky.moon, target, filter, exposure.duration_secs);
            let longest = moon.frame(sky.moon, target, filter, exposure.duration_secs + margin);
            Some(Judged {
                index,
                exposure,
                missing,
                allowed: shortest.allowed,
                allowed_with_margin: longest.allowed,
                required_degrees: shortest.required_degrees,
            })
        })
        .collect();
    for goal in &judged {
        if walk.goals.get(goal.index).copied().unwrap_or(true) {
            continue;
        }
        if !goal.allowed || !clears(goal.exposure.duration_secs) {
            continue;
        }
        let needed = judged
            .iter()
            .filter(|before| before.taken_before(goal))
            .map(Judged::exposure_needed)
            .sum::<f64>();
        if needed <= could_have_had {
            if let Some(reached) = walk.goals.get_mut(goal.index) {
                *reached = true;
            }
        }
    }
}

/// One incomplete goal as the Moon judges it at a step.
struct Judged<'a> {
    index: usize,
    exposure: &'a ExposureSpec,
    /// Its good frames still to take; `None` without a `count`.
    missing: Option<u32>,
    /// Whether the Moon allows it over its exposure alone.
    allowed: bool,
    /// Whether the Moon allows it over its exposure plus the acquisition
    /// margin.
    allowed_with_margin: bool,
    /// The separation its rule requires at the step, 0 without a rule.
    required_degrees: f64,
}

impl Judged<'_> {
    /// Whether the planner takes this goal before `other` as the
    /// candidate's next exposure, whatever window it judges them over
    /// (rp.md § Moon Avoidance → What the planner does with it): the Moon
    /// allows it over the longest window, and its rule requires more
    /// separation than `other`'s, or as much and it comes first in plan
    /// order. Without a rule both require 0, so plan order decides.
    fn taken_before(&self, other: &Self) -> bool {
        self.index != other.index
            && self.allowed_with_margin
            && (self.required_degrees > other.required_degrees
                || (self
                    .required_degrees
                    .total_cmp(&other.required_degrees)
                    .is_eq()
                    && self.index < other.index))
    }

    /// The exposure its missing frames need, in seconds; unbounded for a
    /// goal without a `count`.
    fn exposure_needed(&self) -> f64 {
        self.missing.map_or(f64::INFINITY, |frames| {
            f64::from(frames) * self.exposure.duration_secs
        })
    }
}

/// A readout mode, gain and offset.
///
/// As the camera reads at the call, they are what a frame whose goal
/// leaves them unset is taken at, each `None` for a property the camera
/// does not have; as a goal names them, `None` for one it leaves unset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraSettings {
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
}

/// The imaging train's filter wheel, as the groups take it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wheel {
    /// The train has no sole filter wheel: its frames, and their flats,
    /// are taken through none.
    Absent,
    /// The train's sole filter wheel.
    Present {
        /// Its configured filter names, the ones `take_flats` takes.
        filters: Vec<String>,
        /// The filter it holds at the call, or why it could not be read.
        holds: Result<String, String>,
    },
}

/// One group of the answer: a binning and set of camera settings, the
/// filters taken at it (`None` on a train without a sole filter wheel),
/// and the targets whose goals the group holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsGroup {
    pub binning: Binning,
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub filters: Option<Vec<String>>,
    pub targets: Vec<String>,
}

/// A goal, or a target with no goals, whose settings could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unresolved {
    pub target: String,
    pub filter: Option<String>,
    pub binning: Binning,
    pub reason: String,
}

/// A frame's filter as it names it: `None` for an unfiltered one.
fn named(filter: Option<&str>) -> Option<&str> {
    filter.filter(|f| !f.is_empty())
}

/// Whether some goal of `reached` leaves a camera setting unset, so that
/// its group takes it from the camera.
#[must_use]
pub fn takes_the_camera(reached: &[Reached<'_>]) -> bool {
    reached.iter().any(|r| {
        r.exposure
            .is_none_or(|e| e.readout_mode.is_none() || e.gain.is_none() || e.offset.is_none())
    })
}

/// Whether some goal of `reached` is unfiltered, so that, on a train with
/// a sole filter wheel, its group takes the filter from the wheel. A
/// target with no goals takes `fallback_filter`.
#[must_use]
pub fn takes_the_wheel(reached: &[Reached<'_>], fallback_filter: Option<&str>) -> bool {
    reached
        .iter()
        .any(|r| named(r.exposure.map_or(fallback_filter, |e| e.filter.as_deref())).is_none())
}

/// Group `reached` by binning and camera settings (rp.md § Tonight's
/// Settings, Result).
///
/// The groups come in the order each one's first goal comes, each group's
/// filters and targets in the same order, but for the groups the flats end
/// with ([`end_where_the_call_found`]). A setting a goal leaves unset is
/// `camera`'s, and an unfiltered frame's filter `wheel`'s; a goal whose
/// setting could not be read, or whose filter the wheel does not have, is
/// in no group, and in the unresolved list with the reason, once.
#[must_use]
pub fn group(
    reached: &[Reached<'_>],
    fallback_filter: Option<&str>,
    camera: &Result<CameraSettings, String>,
    wheel: &Wheel,
) -> (Vec<SettingsGroup>, Vec<Unresolved>) {
    let mut groups: Vec<SettingsGroup> = Vec::new();
    let mut unresolved: Vec<Unresolved> = Vec::new();
    let mut took = Took::default();
    for r in reached {
        let (filter, binning, readout_mode, gain, offset) = r.exposure.map_or_else(
            || {
                (
                    named(fallback_filter),
                    CAPTURE_DEFAULT_BINNING,
                    None,
                    None,
                    None,
                )
            },
            |e| {
                (
                    named(e.filter.as_deref()),
                    e.binning,
                    e.readout_mode.clone(),
                    e.gain,
                    e.offset,
                )
            },
        );
        let mut unread = |reason: &str| {
            let entry = Unresolved {
                target: r.slug().to_string(),
                filter: filter.map(str::to_string),
                binning,
                reason: reason.to_string(),
            };
            if !unresolved.contains(&entry) {
                unresolved.push(entry);
            }
        };
        let named_settings = CameraSettings {
            readout_mode,
            gain,
            offset,
        };
        let CameraSettings {
            readout_mode,
            gain,
            offset,
        } = match settings_of(named_settings, camera, &mut took) {
            Ok(settings) => settings,
            Err(reason) => {
                unread(&reason);
                continue;
            }
        };
        let filter = match filter_of(filter, wheel, &mut took) {
            Ok(filter) => filter,
            Err(reason) => {
                unread(&reason);
                continue;
            }
        };
        let at = groups.iter().position(|g| {
            g.binning == binning
                && g.readout_mode == readout_mode
                && g.gain == gain
                && g.offset == offset
        });
        let at = at.unwrap_or_else(|| {
            let at = groups.len();
            groups.push(SettingsGroup {
                binning,
                readout_mode,
                gain,
                offset,
                filters: match wheel {
                    Wheel::Absent => None,
                    Wheel::Present { .. } => Some(Vec::new()),
                },
                targets: Vec::new(),
            });
            at
        });
        let Some(group) = groups.get_mut(at) else {
            continue;
        };
        if let (Some(filters), Some(filter)) = (group.filters.as_mut(), filter) {
            if !filters.contains(&filter) {
                filters.push(filter);
            }
        }
        if !group.targets.iter().any(|t| t == r.slug()) {
            group.targets.push(r.slug().to_string());
        }
    }
    end_where_the_call_found(&mut groups, took, camera, wheel);
    (groups, unresolved)
}

/// A frame's readout mode, gain and offset: each the one its goal
/// `named`, and one the goal leaves unset `camera`'s, which `took`
/// records; why not, when the camera could not be read for a setting the
/// goal leaves unset.
fn settings_of(
    named: CameraSettings,
    camera: &Result<CameraSettings, String>,
    took: &mut Took,
) -> Result<CameraSettings, String> {
    if named.readout_mode.is_some() && named.gain.is_some() && named.offset.is_some() {
        return Ok(named);
    }
    let now = camera.as_ref().map_err(Clone::clone)?;
    took.camera = true;
    Ok(CameraSettings {
        readout_mode: named.readout_mode.or_else(|| now.readout_mode.clone()),
        gain: named.gain.or(now.gain),
        offset: named.offset.or(now.offset),
    })
}

/// A frame's filter as its group takes it: none on a train without a sole
/// wheel, the one it names when the wheel has it, and for an unfiltered
/// frame the one the wheel holds, which `took` records; why not, when the
/// wheel lacks the named filter or could not be read for an unfiltered
/// frame.
fn filter_of(
    filter: Option<&str>,
    wheel: &Wheel,
    took: &mut Took,
) -> Result<Option<String>, String> {
    let Wheel::Present { filters, holds } = wheel else {
        return Ok(None);
    };
    match filter {
        Some(name) if filters.iter().any(|f| f == name) => Ok(Some(name.to_string())),
        Some(name) => Err(format!(
            "filter {name:?} is not in the train's filter wheel ({})",
            filters.join(", ")
        )),
        None => {
            let name = holds.clone()?;
            took.wheel = true;
            Ok(Some(name))
        }
    }
}

/// What some grouped frame took from the call's readings: a setting from
/// the camera, the filter from the wheel.
#[derive(Debug, Clone, Copy, Default)]
struct Took {
    camera: bool,
    wheel: bool,
}

/// Put last the groups whose readout mode, gain and offset are all
/// `camera`'s, the one holding the filter in `wheel` last of them, with
/// that filter last among its filters (rp.md § Tonight's Settings,
/// Result), as far as a grouped frame took them.
///
/// `take_flats` sets the camera's settings and turns the wheel, and nothing
/// puts them back, so the night's first frame that leaves a setting unset,
/// or names no filter, is taken at what the last flat left. Ending on the
/// camera's own settings and the wheel's own filter leaves both as the
/// call read them, which is what such a frame's group was taken at.
fn end_where_the_call_found(
    groups: &mut [SettingsGroup],
    took: Took,
    camera: &Result<CameraSettings, String>,
    wheel: &Wheel,
) {
    let at_camera = |g: &SettingsGroup| {
        took.camera
            && camera.as_ref().is_ok_and(|now| {
                g.readout_mode == now.readout_mode && g.gain == now.gain && g.offset == now.offset
            })
    };
    let in_wheel = match wheel {
        Wheel::Present {
            holds: Ok(name), ..
        } if took.wheel => Some(name.as_str()),
        _ => None,
    };
    let holds_it = |g: &SettingsGroup| {
        in_wheel.is_some_and(|name| {
            g.filters
                .as_ref()
                .is_some_and(|filters| filters.iter().any(|f| f == name))
        })
    };
    // A stable sort: the groups keep their order within each place.
    groups.sort_by_key(|g| (at_camera(g), holds_it(g)));
    if let (Some(last), Some(name)) = (groups.last_mut(), in_wheel) {
        if let Some(filters) = last.filters.as_mut() {
            if let Some(at) = filters.iter().position(|f| f == name) {
                let filter = filters.remove(at);
                filters.push(filter);
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::config::MoonAvoidanceConfig;
    use crate::planner::moon::{FallbackExposure, MoonInputs};
    use crate::planner::mosaic_blocks::PanelOf;
    use crate::planner::progress_scan::GoalProgress;
    use rp_targets::IcrsCoord;
    use std::time::Duration;

    fn t0() -> Timestamp {
        crate::test_time::utc(2026, 12, 21, 20, 0, 0)
    }

    fn after(minutes: i64) -> Timestamp {
        t0().checked_add(SignedDuration::from_mins(minutes))
            .unwrap()
    }

    /// The right ascension of a target always 50° up.
    const ALWAYS_UP: f64 = 0.0;
    /// The right ascension of a target 50° up for the first hour after
    /// [`t0`], then 0°: below every floor here.
    const SETS_AT_AN_HOUR: f64 = 6.0;
    /// The right ascension of a target always 10° below the horizon.
    const NEVER_UP: f64 = 12.0;

    /// A sky dark from [`t0`] for `dark_minutes`, the Sun 30° down then
    /// and 10° up otherwise; targets placed by their right ascension
    /// (above); the Moon full and `moon_altitude` up, `separation`
    /// degrees from every target.
    /// With `moonrise`, the Moon stands 10° below the horizon before it
    /// and 30° up from it, whatever `moon_altitude` says.
    struct Sky {
        dark_minutes: i64,
        moon_altitude: f64,
        moonrise: Option<Timestamp>,
        separation: f64,
    }

    impl Sky {
        fn dark_for(dark_minutes: i64) -> Self {
            Self {
                dark_minutes,
                moon_altitude: -10.0,
                moonrise: None,
                separation: 180.0,
            }
        }
    }

    impl Ephemeris for Sky {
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
            let altitude_degrees = if target.ra_hours == ALWAYS_UP {
                50.0
            } else if target.ra_hours == SETS_AT_AN_HOUR {
                if t < after(60) {
                    50.0
                } else {
                    0.0
                }
            } else {
                -10.0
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
            _date: jiff::civil::Date,
        ) -> Option<Timestamp> {
            None
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn rise_set(
            &self,
            _site: &Site,
            _target: rp_ephemeris::IcrsCoord,
            _date: jiff::civil::Date,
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
            let dark = t >= t0() && t < after(self.dark_minutes);
            rp_ephemeris::SunInfo {
                coords: rp_ephemeris::IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: rp_ephemeris::AltAz {
                    altitude_degrees: if dark { -30.0 } else { 10.0 },
                    azimuth_degrees: 0.0,
                },
            }
        }
        #[cfg_attr(coverage_nightly, coverage(off))]
        fn twilight(
            &self,
            _site: &Site,
            _date: jiff::civil::Date,
            _kind: rp_ephemeris::TwilightKind,
        ) -> rp_ephemeris::TwilightWindow {
            rp_ephemeris::TwilightWindow {
                begin_utc: None,
                end_utc: None,
            }
        }
        fn moon_position(&self, _site: &Site, t: Timestamp) -> rp_ephemeris::MoonInfo {
            let altitude_degrees =
                self.moonrise.map_or(
                    self.moon_altitude,
                    |rise| {
                        if t >= rise {
                            30.0
                        } else {
                            -10.0
                        }
                    },
                );
            rp_ephemeris::MoonInfo {
                coords: rp_ephemeris::IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: rp_ephemeris::AltAz {
                    altitude_degrees,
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

    fn site() -> Site {
        Site::new(47.6, -122.3).unwrap()
    }

    fn spec(filter: &str, duration_secs: f64, count: u32) -> ExposureSpec {
        ExposureSpec {
            filter: Some(filter.to_string()),
            duration_secs,
            binning: Binning { x: 1, y: 1 },
            readout_mode: Some("DSO".to_string()),
            gain: Some(30),
            offset: Some(10),
            count: Some(count),
        }
    }

    fn target(slug: &str, ra_hours: f64, exposures: Vec<ExposureSpec>) -> PlannerTarget {
        PlannerTarget {
            slug: slug.to_string(),
            display_name: slug.to_string(),
            coord: IcrsCoord::try_new(ra_hours, 0.0).unwrap(),
            min_altitude_degrees: None,
            position_angle_degrees: None,
            avoid_moon: None,
            exposures,
            mosaic: None,
        }
    }

    fn good(counts: &[u32]) -> Vec<GoalProgress> {
        counts
            .iter()
            .map(|&good| GoalProgress { good, total: good })
            .collect()
    }

    /// L, G and B take the broadband rule, Ha its looser one.
    fn rules() -> MoonAvoidanceConfig {
        serde_json::from_value(serde_json::json!({
            "default": {"distance_degrees": 120, "width_days": 14},
            "filters": { "Ha": {"distance_degrees": 60, "width_days": 7} }
        }))
        .unwrap()
    }

    /// The `(slug, filter)` of every goal `candidates` reach over `eph`'s
    /// whole dark sky, judged with `moon` and an acquisition margin of
    /// `margin`.
    fn reached_with(
        eph: &Sky,
        candidates: &[PlannerTarget],
        progress: &PlanProgress,
        moon: &MoonInputs<'_>,
        margin: Duration,
    ) -> Vec<(String, Option<String>)> {
        let site = site();
        let sky = ForecastSky {
            eph,
            site: &site,
            default_min_altitude_deg: 20.0,
            max_sun_altitude_deg: -18.0,
            moon,
            acquisition_margin: margin,
        };
        let steps = dark_steps(eph, &site, t0(), after(12 * 60), -18.0);
        reachable(&sky, &steps, candidates, progress)
            .iter()
            .map(|r| {
                (
                    r.slug().to_string(),
                    r.exposure.and_then(|e| e.filter.clone()),
                )
            })
            .collect()
    }

    fn reached(
        eph: &Sky,
        candidates: &[PlannerTarget],
        progress: &PlanProgress,
    ) -> Vec<(String, Option<String>)> {
        reached_with(
            eph,
            candidates,
            progress,
            &MoonInputs::default(),
            Duration::ZERO,
        )
    }

    fn goal(slug: &str, filter: &str) -> (String, Option<String>) {
        (slug.to_string(), Some(filter.to_string()))
    }

    #[test]
    fn the_dark_steps_are_the_steps_the_sun_leaves_dark() {
        let eph = Sky::dark_for(20);
        let steps = dark_steps(&eph, &site(), after(-10), after(60), -18.0);
        assert_eq!(steps, vec![t0(), after(5), after(10), after(15)]);
    }

    #[test]
    fn the_dark_steps_start_at_the_call_inside_the_dark_hours() {
        let eph = Sky::dark_for(20);
        let start = t0().checked_add(SignedDuration::from_secs(90)).unwrap();
        let steps = dark_steps(&eph, &site(), start, after(60), -18.0);
        assert_eq!(steps.first(), Some(&start));
        assert_eq!(steps.len(), 4);
    }

    #[test]
    fn a_call_after_the_dark_hours_finds_no_step() {
        let eph = Sky::dark_for(20);
        assert_eq!(
            dark_steps(&eph, &site(), after(30), after(60), -18.0),
            Vec::<Timestamp>::new()
        );
    }

    #[test]
    fn no_step_reaches_no_goal() {
        let eph = Sky::dark_for(60);
        let candidates = [target("m31", ALWAYS_UP, vec![spec("L", 60.0, 10)])];
        let site = site();
        let moon = MoonInputs::default();
        let sky = ForecastSky {
            eph: &eph,
            site: &site,
            default_min_altitude_deg: 20.0,
            max_sun_altitude_deg: -18.0,
            moon: &moon,
            acquisition_margin: Duration::ZERO,
        };
        assert_eq!(
            reachable(&sky, &[], &candidates, &PlanProgress::default()).len(),
            0
        );
    }

    #[test]
    fn an_incomplete_goal_of_a_target_above_its_floor_is_reached() {
        let eph = Sky::dark_for(60);
        let candidates = [target("m31", ALWAYS_UP, vec![spec("L", 60.0, 10)])];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("m31", "L")]
        );
    }

    #[test]
    fn a_goal_whose_frames_are_taken_is_not_reached() {
        let eph = Sky::dark_for(60);
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 60.0, 1), spec("R", 60.0, 1)],
        )];
        let mut progress = PlanProgress::default();
        progress.insert("m31", good(&[1, 0]));
        assert_eq!(
            reached(&eph, &candidates, &progress),
            vec![goal("m31", "R")]
        );
    }

    #[test]
    fn a_target_that_met_every_goal_reaches_nothing() {
        let eph = Sky::dark_for(60);
        let candidates = [target("m31", ALWAYS_UP, vec![spec("L", 60.0, 1)])];
        let mut progress = PlanProgress::default();
        progress.insert("m31", good(&[3]));
        assert_eq!(reached(&eph, &candidates, &progress), vec![]);
    }

    #[test]
    fn a_target_below_its_floor_all_night_reaches_nothing() {
        let eph = Sky::dark_for(60);
        let candidates = [target("m31", NEVER_UP, vec![spec("L", 60.0, 10)])];
        assert_eq!(reached(&eph, &candidates, &PlanProgress::default()), vec![]);
    }

    #[test]
    fn a_target_s_own_floor_judges_it() {
        let eph = Sky::dark_for(60);
        let candidates = [PlannerTarget {
            min_altitude_degrees: Some(-20.0),
            ..target("m31", NEVER_UP, vec![spec("L", 60.0, 10)])
        }];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("m31", "L")]
        );
    }

    /// Twenty hours of L stand before R, and the night holds two.
    #[test]
    fn a_goal_behind_more_exposure_than_the_night_holds_is_not_reached() {
        let eph = Sky::dark_for(120);
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 3600.0, 20), spec("R", 3600.0, 1)],
        )];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("m31", "L")]
        );
    }

    /// Ten minutes of L stand before R: two steps of the night.
    #[test]
    fn a_goal_behind_exposure_the_night_holds_is_reached() {
        let eph = Sky::dark_for(120);
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 60.0, 10), spec("R", 60.0, 10)],
        )];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("m31", "L"), goal("m31", "R")]
        );
    }

    /// The bound counts only the steps the target stands above its floor:
    /// an hour of them, then none, holds no 90 minutes of L.
    #[test]
    fn the_time_a_target_could_be_imaged_counts_only_its_steps_above_its_floor() {
        let eph = Sky::dark_for(240);
        let candidates = [target(
            "m31",
            SETS_AT_AN_HOUR,
            vec![spec("L", 60.0, 90), spec("R", 60.0, 1)],
        )];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("m31", "L")]
        );
    }

    /// The target sets an hour in: a 2-hour frame ends below its floor
    /// from every step, a 5-minute frame does not.
    #[test]
    fn a_goal_whose_frame_would_end_below_the_floor_at_every_step_is_not_reached() {
        let eph = Sky::dark_for(240);
        let candidates = [
            target("long", SETS_AT_AN_HOUR, vec![spec("L", 7200.0, 1)]),
            target("short", SETS_AT_AN_HOUR, vec![spec("L", 300.0, 1)]),
        ];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("short", "L")]
        );
    }

    #[test]
    fn a_goal_the_moon_holds_back_all_night_is_not_reached() {
        let eph = Sky {
            moon_altitude: 30.0,
            separation: 90.0,
            ..Sky::dark_for(60)
        };
        let rules = rules();
        let moon = MoonInputs {
            rules: Some(&rules),
            ..MoonInputs::default()
        };
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 60.0, 10), spec("Ha", 60.0, 10)],
        )];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![goal("m31", "Ha")]
        );
    }

    /// The Moon holds L back, so its long plan does not stand before Ha,
    /// as plan order alone would put it.
    #[test]
    fn a_goal_the_moon_holds_back_does_not_stand_before_another() {
        let eph = Sky {
            moon_altitude: 30.0,
            separation: 90.0,
            ..Sky::dark_for(60)
        };
        let rules = rules();
        let moon = MoonInputs {
            rules: Some(&rules),
            ..MoonInputs::default()
        };
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 3600.0, 40), spec("Ha", 60.0, 1)],
        )];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![goal("m31", "Ha")]
        );
    }

    /// With the Moon down, the planner takes L, whose rule requires more
    /// separation, before Ha whatever their plan order, and L's forty
    /// hours fill the night.
    #[test]
    fn under_the_moon_rules_a_stricter_goal_stands_before_a_laxer_one() {
        let eph = Sky::dark_for(60);
        let rules = rules();
        let moon = MoonInputs {
            rules: Some(&rules),
            ..MoonInputs::default()
        };
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("Ha", 60.0, 1), spec("L", 3600.0, 40)],
        )];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![goal("m31", "L")]
        );
    }

    /// One step of night, with the Moon rising three minutes into it, 90°
    /// from the target: L's minute ends before moonrise, but not with five
    /// minutes of acquisition before it, which a planner acquiring the
    /// target would judge, and then takes Ha first. So L's forty hours do
    /// not stand before Ha, as they would were the margin left out.
    #[test]
    fn a_goal_the_moon_allows_only_without_the_margin_does_not_stand_before_another() {
        let eph = Sky {
            moonrise: Some(t0().checked_add(SignedDuration::from_mins(3)).unwrap()),
            separation: 90.0,
            ..Sky::dark_for(5)
        };
        let rules = rules();
        let moon = MoonInputs {
            rules: Some(&rules),
            ..MoonInputs::default()
        };
        let candidates = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 60.0, 2400), spec("Ha", 60.0, 1)],
        )];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::from_mins(5)
            ),
            vec![goal("m31", "L"), goal("m31", "Ha")]
        );
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![goal("m31", "L")]
        );
    }

    #[test]
    fn a_target_that_opts_out_of_the_moon_rules_is_judged_in_plan_order() {
        let eph = Sky {
            moon_altitude: 30.0,
            separation: 90.0,
            ..Sky::dark_for(60)
        };
        let rules = rules();
        let moon = MoonInputs {
            rules: Some(&rules),
            ..MoonInputs::default()
        };
        let candidates = [PlannerTarget {
            avoid_moon: Some(false),
            ..target(
                "m31",
                ALWAYS_UP,
                vec![spec("L", 3600.0, 40), spec("Ha", 60.0, 1)],
            )
        }];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![goal("m31", "L")]
        );
    }

    #[test]
    fn a_target_with_no_goals_is_reached_when_its_fallback_exposure_could_be_taken() {
        let eph = Sky::dark_for(60);
        let fallback = FallbackExposure {
            filter: Some("R".to_string()),
            duration_secs: Some(300.0),
        };
        let moon = MoonInputs {
            fallback_exposure: Some(&fallback),
            ..MoonInputs::default()
        };
        let candidates = [
            target("up", ALWAYS_UP, vec![]),
            target("down", NEVER_UP, vec![]),
        ];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![("up".to_string(), None)]
        );
    }

    #[test]
    fn a_target_with_no_goals_is_not_reached_while_the_moon_holds_its_fallback_back() {
        let eph = Sky {
            moon_altitude: 30.0,
            separation: 90.0,
            ..Sky::dark_for(60)
        };
        let rules = rules();
        let fallback = FallbackExposure {
            filter: Some("L".to_string()),
            duration_secs: Some(300.0),
        };
        let moon = MoonInputs {
            rules: Some(&rules),
            fallback_exposure: Some(&fallback),
            ..MoonInputs::default()
        };
        let candidates = [target("up", ALWAYS_UP, vec![])];
        assert_eq!(
            reached_with(
                &eph,
                &candidates,
                &PlanProgress::default(),
                &moon,
                Duration::ZERO
            ),
            vec![]
        );
    }

    #[test]
    fn a_panel_is_named_by_its_mosaic() {
        let eph = Sky::dark_for(60);
        let panel = |number: u16| PlannerTarget {
            mosaic: Some(PanelOf {
                slug: "m31".to_string(),
                panel: number,
                panels: 2,
            }),
            ..target(
                &format!("m31--p{number}"),
                ALWAYS_UP,
                vec![spec("L", 60.0, 10)],
            )
        };
        let candidates = [panel(1), panel(2)];
        assert_eq!(
            reached(&eph, &candidates, &PlanProgress::default()),
            vec![goal("m31", "L"), goal("m31", "L")]
        );
    }

    // -----------------------------------------------------------------
    // Grouping
    // -----------------------------------------------------------------

    fn camera() -> CameraSettings {
        CameraSettings {
            readout_mode: Some("HGM".to_string()),
            gain: Some(56),
            offset: None,
        }
    }

    /// The wheel of slots L, R, G, B and Ha, holding `filter`.
    fn wheel_holding(filter: &str) -> Wheel {
        Wheel::Present {
            filters: ["L", "R", "G", "B", "Ha"].map(str::to_string).to_vec(),
            holds: Ok(filter.to_string()),
        }
    }

    fn unset(filter: &str) -> ExposureSpec {
        ExposureSpec {
            readout_mode: None,
            gain: None,
            offset: None,
            ..spec(filter, 60.0, 10)
        }
    }

    fn binned(filter: &str, x: u8) -> ExposureSpec {
        ExposureSpec {
            binning: Binning { x, y: x },
            ..spec(filter, 60.0, 10)
        }
    }

    fn all_reached(targets: &[PlannerTarget]) -> Vec<Reached<'_>> {
        targets
            .iter()
            .flat_map(|t| {
                if t.exposures.is_empty() {
                    vec![Reached {
                        target: t,
                        exposure: None,
                    }]
                } else {
                    t.exposures
                        .iter()
                        .map(|e| Reached {
                            target: t,
                            exposure: Some(e),
                        })
                        .collect()
                }
            })
            .collect()
    }

    fn group_of(
        binning: u8,
        readout_mode: Option<&str>,
        gain: Option<i32>,
        offset: Option<i32>,
        filters: Option<&[&str]>,
        targets: &[&str],
    ) -> SettingsGroup {
        SettingsGroup {
            binning: Binning {
                x: binning,
                y: binning,
            },
            readout_mode: readout_mode.map(str::to_string),
            gain,
            offset,
            filters: filters.map(|f| f.iter().map(|s| (*s).to_string()).collect()),
            targets: targets.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn goals_group_by_binning_and_settings_in_the_order_they_come() {
        let targets = [
            target(
                "m31",
                ALWAYS_UP,
                vec![spec("L", 60.0, 1), binned("B", 2), spec("R", 60.0, 1)],
            ),
            target(
                "m42",
                ALWAYS_UP,
                vec![spec("R", 60.0, 1), spec("Ha", 60.0, 1)],
            ),
        ];
        let (groups, unresolved) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("L"),
        );
        assert_eq!(
            groups,
            vec![
                group_of(
                    1,
                    Some("DSO"),
                    Some(30),
                    Some(10),
                    Some(&["L", "R", "Ha"]),
                    &["m31", "m42"]
                ),
                group_of(2, Some("DSO"), Some(30), Some(10), Some(&["B"]), &["m31"]),
            ]
        );
        assert_eq!(unresolved, vec![]);
    }

    #[test]
    fn a_setting_a_goal_leaves_unset_is_the_camera_s() {
        let targets = [target("m31", ALWAYS_UP, vec![unset("L")])];
        let (groups, _) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![group_of(
                1,
                Some("HGM"),
                Some(56),
                None,
                Some(&["L"]),
                &["m31"]
            )]
        );
    }

    #[test]
    fn a_goal_naming_some_settings_takes_only_the_rest_from_the_camera() {
        let targets = [target(
            "m31",
            ALWAYS_UP,
            vec![ExposureSpec {
                offset: None,
                ..spec("L", 60.0, 1)
            }],
        )];
        let (groups, _) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![group_of(
                1,
                Some("DSO"),
                Some(30),
                None,
                Some(&["L"]),
                &["m31"]
            )]
        );
    }

    #[test]
    fn a_goal_naming_every_setting_does_not_read_the_camera() {
        let targets = [target("m31", ALWAYS_UP, vec![spec("L", 60.0, 1)])];
        let (groups, unresolved) = group(
            &all_reached(&targets),
            None,
            &Err("camera not connected: main-cam".to_string()),
            &wheel_holding("R"),
        );
        assert_eq!(groups.len(), 1);
        assert_eq!(unresolved, vec![]);
    }

    #[test]
    fn a_goal_whose_unset_setting_cannot_be_read_is_unresolved_once() {
        let panel = |number: u16| PlannerTarget {
            mosaic: Some(PanelOf {
                slug: "m31".to_string(),
                panel: number,
                panels: 2,
            }),
            ..target(&format!("m31--p{number}"), ALWAYS_UP, vec![unset("L")])
        };
        let targets = [panel(1), panel(2)];
        let (groups, unresolved) = group(
            &all_reached(&targets),
            None,
            &Err("camera not connected: main-cam".to_string()),
            &wheel_holding("R"),
        );
        assert_eq!(groups, vec![]);
        assert_eq!(
            unresolved,
            vec![Unresolved {
                target: "m31".to_string(),
                filter: Some("L".to_string()),
                binning: Binning { x: 1, y: 1 },
                reason: "camera not connected: main-cam".to_string(),
            }]
        );
    }

    #[test]
    fn an_unfiltered_goal_takes_the_filter_in_the_wheel() {
        let targets = [target("m31", ALWAYS_UP, vec![spec("", 60.0, 1)])];
        let (groups, _) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![group_of(
                1,
                Some("DSO"),
                Some(30),
                Some(10),
                Some(&["R"]),
                &["m31"]
            )]
        );
    }

    #[test]
    fn an_unfiltered_goal_whose_wheel_cannot_be_read_is_unresolved() {
        let targets = [target("m31", ALWAYS_UP, vec![spec("", 60.0, 1)])];
        let (groups, unresolved) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &Wheel::Present {
                filters: vec!["L".to_string()],
                holds: Err("filter wheel not connected: main-fw".to_string()),
            },
        );
        assert_eq!(groups, vec![]);
        assert_eq!(
            unresolved,
            vec![Unresolved {
                target: "m31".to_string(),
                filter: None,
                binning: Binning { x: 1, y: 1 },
                reason: "filter wheel not connected: main-fw".to_string(),
            }]
        );
    }

    #[test]
    fn a_train_without_a_wheel_takes_its_flats_through_none() {
        let targets = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("", 60.0, 1), spec("L", 60.0, 1)],
        )];
        let (groups, _) = group(&all_reached(&targets), None, &Ok(camera()), &Wheel::Absent);
        assert_eq!(
            groups,
            vec![group_of(1, Some("DSO"), Some(30), Some(10), None, &["m31"])]
        );
    }

    #[test]
    fn a_target_with_no_goals_takes_the_fallback_filter_at_1x1_and_the_camera_s_settings() {
        let targets = [target("m31", ALWAYS_UP, vec![])];
        let (groups, _) = group(
            &all_reached(&targets),
            Some("B"),
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![group_of(
                1,
                Some("HGM"),
                Some(56),
                None,
                Some(&["B"]),
                &["m31"]
            )]
        );
    }

    #[test]
    fn a_target_with_no_goals_and_no_fallback_filter_takes_the_wheel_s() {
        let targets = [target("m31", ALWAYS_UP, vec![])];
        let (groups, _) = group(
            &all_reached(&targets),
            Some(""),
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![group_of(
                1,
                Some("HGM"),
                Some(56),
                None,
                Some(&["R"]),
                &["m31"]
            )]
        );
    }

    #[test]
    fn a_goal_whose_filter_the_wheel_does_not_have_is_unresolved() {
        let targets = [target(
            "m31",
            ALWAYS_UP,
            vec![spec("L", 60.0, 1), spec("OIII", 60.0, 1)],
        )];
        let (groups, unresolved) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![group_of(
                1,
                Some("DSO"),
                Some(30),
                Some(10),
                Some(&["L"]),
                &["m31"]
            )]
        );
        assert_eq!(
            unresolved,
            vec![Unresolved {
                target: "m31".to_string(),
                filter: Some("OIII".to_string()),
                binning: Binning { x: 1, y: 1 },
                reason: "filter \"OIII\" is not in the train's filter wheel (L, R, G, B, Ha)"
                    .to_string(),
            }]
        );
    }

    /// The goal leaving its settings unset comes first in plan order, but
    /// its group, at the camera's own settings, is taken last, so the
    /// flats leave the camera as the call read it.
    #[test]
    fn the_groups_end_on_the_camera_s_own_settings() {
        let targets = [target(
            "m31",
            ALWAYS_UP,
            vec![unset("G"), spec("L", 60.0, 1)],
        )];
        let (groups, _) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![
                group_of(1, Some("DSO"), Some(30), Some(10), Some(&["L"]), &["m31"]),
                group_of(1, Some("HGM"), Some(56), None, Some(&["G"]), &["m31"]),
            ]
        );
    }

    /// Two groups at the camera's settings; the one holding the wheel's R,
    /// which a target with no goals took, ends the flats, with R last.
    #[test]
    fn the_flats_end_on_the_filter_in_the_wheel_when_a_frame_took_it() {
        let targets = [
            target("a", ALWAYS_UP, vec![unset("L")]),
            target("b", ALWAYS_UP, vec![]),
            target("c", ALWAYS_UP, vec![unset("G")]),
            target(
                "d",
                ALWAYS_UP,
                vec![ExposureSpec {
                    binning: Binning { x: 2, y: 2 },
                    ..unset("B")
                }],
            ),
        ];
        let (groups, _) = group(
            &all_reached(&targets),
            None,
            &Ok(camera()),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups,
            vec![
                group_of(2, Some("HGM"), Some(56), None, Some(&["B"]), &["d"]),
                group_of(
                    1,
                    Some("HGM"),
                    Some(56),
                    None,
                    Some(&["L", "G", "R"]),
                    &["a", "b", "c"]
                ),
            ]
        );
    }

    /// No frame took a setting or the filter from the readings, so the
    /// order is the goals' own, whatever the camera and the wheel hold.
    #[test]
    fn groups_no_frame_took_a_reading_for_keep_the_goals_order() {
        let targets = [target(
            "m31",
            ALWAYS_UP,
            vec![
                ExposureSpec {
                    readout_mode: Some("HGM".to_string()),
                    gain: Some(56),
                    offset: Some(10),
                    ..spec("R", 60.0, 1)
                },
                spec("L", 60.0, 1),
            ],
        )];
        let camera_with_offset = CameraSettings {
            offset: Some(10),
            ..camera()
        };
        let (groups, _) = group(
            &all_reached(&targets),
            None,
            &Ok(camera_with_offset),
            &wheel_holding("R"),
        );
        assert_eq!(
            groups.iter().map(|g| g.filters.clone()).collect::<Vec<_>>(),
            vec![Some(vec!["R".to_string()]), Some(vec!["L".to_string()])]
        );
    }

    #[test]
    fn the_camera_is_read_only_for_a_goal_that_leaves_a_setting_unset() {
        let named = [target("m31", ALWAYS_UP, vec![spec("L", 60.0, 1)])];
        assert!(!takes_the_camera(&all_reached(&named)));
        let unset_goal = [target("m31", ALWAYS_UP, vec![unset("L")])];
        assert!(takes_the_camera(&all_reached(&unset_goal)));
        let plan_less = [target("m31", ALWAYS_UP, vec![])];
        assert!(takes_the_camera(&all_reached(&plan_less)));
    }

    #[test]
    fn the_wheel_is_read_only_for_an_unfiltered_frame() {
        let filtered = [target("m31", ALWAYS_UP, vec![spec("L", 60.0, 1)])];
        assert!(!takes_the_wheel(&all_reached(&filtered), None));
        let unfiltered = [target("m31", ALWAYS_UP, vec![spec("", 60.0, 1)])];
        assert!(takes_the_wheel(&all_reached(&unfiltered), None));
        let plan_less = [target("m31", ALWAYS_UP, vec![])];
        assert!(!takes_the_wheel(&all_reached(&plan_less), Some("B")));
        assert!(takes_the_wheel(&all_reached(&plan_less), None));
    }
}
