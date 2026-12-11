//! The guard's limits and its grace.
//!
//! The guard holds two limits from `mount.guard`, each a single value or a
//! table that takes its place: the counterweight-up excursion, in the
//! mechanical hour angle, whose zone is (W, 12 − W) with W the west limit
//! (`west_limit_hours`, or `meridian_limits` interpolated by declination
//! where `:pS#` reads `West` and its smallest west limit where it reads
//! `East`), and the horizon (`min_altitude_degrees`, or `horizon`
//! interpolated by azimuth), against the controller's `:GA#` at its `:GZ#`.
//! The safety work judges them at every tick and stops tracking with
//! `:RT9#` (`crate::manager`); this module says whether the readings are
//! past a limit, and keeps the grace that `Tracking = true` past a limit
//! opens. See `docs/services/ap-mount.md` § The guard.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ap_gto_protocol::PierSide;
use tokio::time::Instant;
use tracing::debug;

use crate::config::{GuardConfig, HorizonPoint, MeridianRow};
use crate::controller::Readings;
use crate::park::PoseReading;

/// The field a single west limit is written in.
const WEST_LIMIT: &str = "mount.guard.west_limit_hours";
/// The field a meridian table is written in.
const MERIDIAN_LIMITS: &str = "mount.guard.meridian_limits";
/// The field a single altitude floor is written in.
const MIN_ALTITUDE: &str = "mount.guard.min_altitude_degrees";
/// The field a horizon profile is written in.
const HORIZON: &str = "mount.guard.horizon";

/// How long the guard trusts a sidereal time it advances.
///
/// Past it with no `:GS#` reply that decodes, the guard stops tracking: a
/// clock someone re-set in the meantime moves the controller's sidereal
/// time where the advanced value (`crate::park::PoseReading`) does not
/// follow.
pub const SIDEREAL_TIME_TRUSTED_FOR: Duration = Duration::from_mins(5);

/// Folds hours into [−12, +12).
fn fold12(hours: f64) -> f64 {
    (hours + 12.0).rem_euclid(24.0) - 12.0
}

/// The mechanical hour angle of ADR-006's convention.
///
/// The controller's hour angle on the side it takes for a target east of the meridian
/// (`:pS#` reading `West`), and that plus 12 h on the other side, folded
/// into [−12, +12); 0 is the counterweight shaft level, +6 h straight up.
#[must_use]
pub fn mechanical_hour_angle(hour_angle_hours: f64, side: PierSide) -> f64 {
    match side {
        PierSide::West => fold12(hour_angle_hours),
        PierSide::East => fold12(hour_angle_hours + 12.0),
    }
}

/// `value` rounded to `decimals` places for a message.
///
/// An interpolated limit would otherwise print its binary residue
/// (`11.666666666666666`), while a value written with no more than
/// `decimals` places prints as written. A negative zero prints as `0`.
#[must_use]
pub fn shown(value: f64, decimals: i32) -> f64 {
    let scale = 10_f64.powi(decimals);
    (value * scale).round() / scale + 0.0
}

/// `y` at `x` on the line through `(x0, y0)` and `(x1, y1)`.
fn interpolate(x: f64, (x0, y0): (f64, f64), (x1, y1): (f64, f64)) -> f64 {
    (x - x0).mul_add((y1 - y0) / (x1 - x0), y0)
}

/// `value` of the rows at `declination`: interpolated linearly between two
/// rows, and beyond the first or last row that row's. An empty table,
/// which the configuration refuses, reads 0 h, the tightest limit.
fn row_value(rows: &[MeridianRow], declination: f64, value: fn(&MeridianRow) -> f64) -> f64 {
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return 0.0;
    };
    if declination <= first.declination_degrees {
        return value(first);
    }
    if declination >= last.declination_degrees {
        return value(last);
    }
    rows.iter()
        .zip(rows.iter().skip(1))
        .find(|(_, after)| declination < after.declination_degrees)
        .map_or_else(
            || value(last),
            |(before, after)| {
                interpolate(
                    declination,
                    (before.declination_degrees, value(before)),
                    (after.declination_degrees, value(after)),
                )
            },
        )
}

/// The profile's altitude at `azimuth`: interpolated linearly between two
/// points, and across north between the last point and the first. An
/// empty profile, which the configuration refuses, reads 90°, the tightest
/// horizon.
fn profile_altitude(points: &[HorizonPoint], azimuth: f64) -> f64 {
    let azimuth = azimuth.rem_euclid(360.0);
    if let Some((before, after)) =
        points
            .iter()
            .zip(points.iter().skip(1))
            .find(|(before, after)| {
                before.azimuth_degrees <= azimuth && azimuth < after.azimuth_degrees
            })
    {
        return interpolate(
            azimuth,
            (before.azimuth_degrees, before.altitude_degrees),
            (after.azimuth_degrees, after.altitude_degrees),
        );
    }
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return 90.0;
    };
    if points.len() == 1 {
        return first.altitude_degrees;
    }
    let azimuth = if azimuth < first.azimuth_degrees {
        azimuth + 360.0
    } else {
        azimuth
    };
    interpolate(
        azimuth,
        (last.azimuth_degrees, last.altitude_degrees),
        (first.azimuth_degrees + 360.0, first.altitude_degrees),
    )
}

/// A limit the readings are past, with the reading, the limit's value
/// there and the field it is written in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Breach {
    /// The mechanical hour angle inside the counterweight-up zone.
    WestLimit {
        mechanical_hours: f64,
        limit_hours: f64,
        field: &'static str,
    },
    /// The altitude below the horizon.
    Floor {
        altitude_degrees: f64,
        floor_degrees: f64,
        field: &'static str,
    },
    /// No sidereal time that decodes for longer than the guard trusts the
    /// one it advances, which leaves the meridian limits unjudged.
    SiderealTimeUnread { unread_for: Duration },
}

impl std::fmt::Display for Breach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WestLimit {
                mechanical_hours,
                limit_hours,
                field,
            } => write!(
                f,
                "the mechanical hour angle {mechanical_hours:+.6} h is past the west limit \
                 {} h of {field} into the counterweight-up zone",
                shown(*limit_hours, 6)
            ),
            Self::Floor {
                altitude_degrees,
                floor_degrees,
                field,
            } => write!(
                f,
                "the altitude {altitude_degrees:+.6}° is below the horizon {}° of {field}",
                shown(*floor_degrees, 6)
            ),
            Self::SiderealTimeUnread { unread_for } => write!(
                f,
                "the sidereal time has not decoded for {} s, longer than the {} s the \
                 guard advances a kept one, so the meridian limits cannot be judged",
                unread_for.as_secs(),
                SIDEREAL_TIME_TRUSTED_FOR.as_secs()
            ),
        }
    }
}

/// The meridian limits: a single value, W and E at every declination, or
/// a table by declination.
#[derive(Debug, Clone, PartialEq)]
enum MeridianLimits {
    Single(f64),
    Table(Vec<MeridianRow>),
}

/// The horizon: a floor at every azimuth, or a profile by azimuth.
#[derive(Debug, Clone, PartialEq)]
enum HorizonLimit {
    Floor(f64),
    Profile(Vec<HorizonPoint>),
}

/// The guard's limits and its grace's length, from `mount.guard`.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardLimits {
    meridian: MeridianLimits,
    horizon: HorizonLimit,
    pub tracking_grace: Duration,
}

impl From<GuardConfig> for GuardLimits {
    fn from(config: GuardConfig) -> Self {
        Self {
            meridian: config.meridian_limits.map_or(
                MeridianLimits::Single(config.west_limit_hours),
                MeridianLimits::Table,
            ),
            horizon: config.horizon.map_or(
                HorizonLimit::Floor(config.min_altitude_degrees),
                HorizonLimit::Profile,
            ),
            tracking_grace: config.tracking_grace,
        }
    }
}

impl GuardLimits {
    /// The west limit W at `declination` on `side`, with the field it is
    /// written in. A table's rows hold where `:pS#` reads `West`; where it
    /// reads `East`, W is the table's smallest west limit.
    #[must_use]
    pub fn west_limit(&self, declination: f64, side: PierSide) -> (f64, &'static str) {
        match (&self.meridian, side) {
            (MeridianLimits::Single(w), _) => (*w, WEST_LIMIT),
            (MeridianLimits::Table(rows), PierSide::West) => (
                row_value(rows, declination, |r| r.west_hours),
                MERIDIAN_LIMITS,
            ),
            (MeridianLimits::Table(rows), PierSide::East) => (
                rows.iter()
                    .map(|r| r.west_hours)
                    .fold(f64::INFINITY, f64::min),
                MERIDIAN_LIMITS,
            ),
        }
    }

    /// The east limit E at `declination`, with the field it is written in:
    /// the bound of a slew under a meridian delay, never a tracking limit.
    #[must_use]
    pub fn east_limit(&self, declination: f64) -> (f64, &'static str) {
        match &self.meridian {
            MeridianLimits::Single(e) => (*e, WEST_LIMIT),
            MeridianLimits::Table(rows) => (
                row_value(rows, declination, |r| r.east_hours),
                MERIDIAN_LIMITS,
            ),
        }
    }

    /// The horizon's altitude at `azimuth`, with the field it is written in.
    #[must_use]
    pub fn horizon_at(&self, azimuth: f64) -> (f64, &'static str) {
        match &self.horizon {
            HorizonLimit::Floor(floor) => (*floor, MIN_ALTITUDE),
            HorizonLimit::Profile(points) => (profile_altitude(points, azimuth), HORIZON),
        }
    }

    /// Whether the horizon is judged at an azimuth: a profile's is, a
    /// floor's is not.
    #[must_use]
    pub const fn judges_azimuth(&self) -> bool {
        matches!(self.horizon, HorizonLimit::Profile(_))
    }

    /// The single values a table leaves unused, by their fields.
    #[must_use]
    pub fn unused_single_values(&self) -> Vec<&'static str> {
        let mut unused = Vec::new();
        if matches!(self.meridian, MeridianLimits::Table(_)) {
            unused.push(WEST_LIMIT);
        }
        if matches!(self.horizon, HorizonLimit::Profile(_)) {
            unused.push(MIN_ALTITUDE);
        }
        unused
    }

    /// The horizon's lowest altitude: the floor, or the profile's lowest
    /// point.
    #[must_use]
    pub fn lowest_horizon(&self) -> f64 {
        match &self.horizon {
            HorizonLimit::Floor(floor) => *floor,
            HorizonLimit::Profile(points) => points
                .iter()
                .map(|p| p.altitude_degrees)
                .fold(f64::INFINITY, f64::min),
        }
    }

    /// Whether a mechanical hour angle lies in the zone (W, 12 − W).
    #[must_use]
    pub fn in_zone(mechanical_hours: f64, west_limit_hours: f64) -> bool {
        mechanical_hours > west_limit_hours && mechanical_hours < 12.0 - west_limit_hours
    }

    /// The limit `reading`, `altitude_degrees` and `azimuth_degrees` are
    /// past, the west limit judged first; `None` while they clear both, or
    /// have not been read. A floor needs no azimuth; a profile without one
    /// judges nothing.
    #[must_use]
    pub fn breach(
        &self,
        reading: Option<&PoseReading>,
        altitude_degrees: Option<f64>,
        azimuth_degrees: Option<f64>,
    ) -> Option<Breach> {
        if let Some(r) = reading {
            let mechanical_hours = mechanical_hour_angle(r.hour_angle_hours, r.side);
            let (limit_hours, field) = self.west_limit(r.declination_degrees, r.side);
            if Self::in_zone(mechanical_hours, limit_hours) {
                return Some(Breach::WestLimit {
                    mechanical_hours,
                    limit_hours,
                    field,
                });
            }
        }
        let altitude_degrees = altitude_degrees?;
        let (floor_degrees, field) = match (&self.horizon, azimuth_degrees) {
            (HorizonLimit::Floor(_), _) => self.horizon_at(0.0),
            (HorizonLimit::Profile(_), Some(azimuth)) => self.horizon_at(azimuth),
            (HorizonLimit::Profile(_), None) => return None,
        };
        (altitude_degrees < floor_degrees).then_some(Breach::Floor {
            altitude_degrees,
            floor_degrees,
            field,
        })
    }

    /// The limit the controller's last readings are past, or, once they
    /// clear both, a sidereal time with no reply that decodes for longer
    /// than [`SIDEREAL_TIME_TRUSTED_FOR`] at `now`.
    #[must_use]
    pub fn breach_of(&self, readings: &Readings, now: Instant) -> Option<Breach> {
        self.breach(
            PoseReading::from_readings(readings).as_ref(),
            readings
                .altitude
                .value()
                .map(ap_gto_protocol::Altitude::degrees),
            readings
                .azimuth
                .value()
                .map(ap_gto_protocol::Azimuth::degrees),
        )
        .or_else(|| {
            let unread_for = now.saturating_duration_since(readings.sidereal_time.read_at()?);
            (unread_for > SIDEREAL_TIME_TRUSTED_FOR)
                .then_some(Breach::SiderealTimeUnread { unread_for })
        })
    }
}

/// The grace `Tracking = true` past a limit opens: the guard holds off
/// until a slew starts or the grace ends. One grace follows each
/// `Tracking = true`.
#[derive(Debug, Default)]
pub struct Grace {
    until: Mutex<Option<Instant>>,
}

impl Grace {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            until: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<Instant>> {
        self.until.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Opens a grace that ends `length` from now.
    pub fn open(&self, length: Duration) {
        *self.lock() = Instant::now().checked_add(length);
        debug!(?length, "the guard's grace opens");
    }

    /// Ends the grace: a slew has started.
    pub fn close(&self) {
        if self.lock().take().is_some() {
            debug!("the guard's grace ends: a slew started");
        }
    }

    /// Whether the grace holds the guard off at `now`.
    #[must_use]
    pub fn is_open(&self, now: Instant) -> bool {
        self.lock().is_some_and(|until| now < until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> GuardLimits {
        GuardLimits::from(GuardConfig::default())
    }

    fn row(declination_degrees: f64, west_hours: f64, east_hours: f64) -> MeridianRow {
        MeridianRow {
            declination_degrees,
            west_hours,
            east_hours,
        }
    }

    fn point(azimuth_degrees: f64, altitude_degrees: f64) -> HorizonPoint {
        HorizonPoint {
            azimuth_degrees,
            altitude_degrees,
        }
    }

    fn with_table(rows: Vec<MeridianRow>) -> GuardLimits {
        GuardLimits::from(GuardConfig {
            meridian_limits: Some(rows),
            ..GuardConfig::default()
        })
    }

    fn with_profile(points: Vec<HorizonPoint>) -> GuardLimits {
        GuardLimits::from(GuardConfig {
            horizon: Some(points),
            ..GuardConfig::default()
        })
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn reading(ha: f64, side: PierSide) -> PoseReading {
        PoseReading {
            hour_angle_hours: ha,
            declination_degrees: 20.0,
            side,
        }
    }

    /// The pose readings, all read at `at`: a sidereal time of 6 h less
    /// `hour_angle_hours` of right ascension, at declination 20° on the
    /// west side, and no altitude.
    fn readings_at(at: Instant, hour_angle_hours: f64) -> Readings {
        let mut readings = Readings::default();
        assert!(readings.sidereal_time.offer(
            ap_gto_protocol::SiderealTime::from_centiseconds(6 * 360_000).unwrap(),
            at
        ));
        assert!(readings.right_ascension.offer(
            ap_gto_protocol::RightAscension::from_hours(6.0 - hour_angle_hours).unwrap(),
            at
        ));
        assert!(readings.declination.offer(
            ap_gto_protocol::Reading {
                value: ap_gto_protocol::Declination::from_degrees(20.0).unwrap(),
                precision: ap_gto_protocol::Precision::Long,
            },
            at
        ));
        assert!(readings.pier_side.offer(PierSide::West, at));
        readings
    }

    #[test]
    fn test_sidereal_time_unread_past_its_trust_is_a_breach() {
        let read_at = Instant::now();
        let now = read_at + SIDEREAL_TIME_TRUSTED_FOR + Duration::from_secs(1);
        let breach = limits()
            .breach_of(&readings_at(read_at, -1.0), now)
            .unwrap();
        assert!(
            matches!(breach, Breach::SiderealTimeUnread { .. }),
            "{breach:?}"
        );
        assert!(breach.to_string().contains("sidereal time"), "{breach}");
    }

    #[test]
    fn test_sidereal_time_unread_within_its_trust_is_no_breach() {
        let read_at = Instant::now();
        let now = read_at + SIDEREAL_TIME_TRUSTED_FOR - Duration::from_secs(1);
        assert_eq!(limits().breach_of(&readings_at(read_at, -1.0), now), None);
    }

    #[test]
    fn test_limit_the_readings_are_past_is_named_before_an_unread_sidereal_time() {
        let read_at = Instant::now();
        let now = read_at + SIDEREAL_TIME_TRUSTED_FOR + Duration::from_secs(1);
        let breach = limits().breach_of(&readings_at(read_at, 0.6), now).unwrap();
        assert!(matches!(breach, Breach::WestLimit { .. }), "{breach:?}");
    }

    #[test]
    fn test_mechanical_hour_angle_on_the_west_side_is_the_hour_angle() {
        assert!((mechanical_hour_angle(0.6, PierSide::West) - 0.6).abs() < 1e-12);
    }

    #[test]
    fn test_mechanical_hour_angle_on_the_east_side_adds_twelve_hours_folded() {
        assert!((mechanical_hour_angle(0.6, PierSide::East) + 11.4).abs() < 1e-12);
        assert!((mechanical_hour_angle(-1.0, PierSide::East) - 11.0).abs() < 1e-12);
    }

    #[test]
    fn test_zone_excludes_its_edges() {
        assert!(!GuardLimits::in_zone(0.5, 0.5));
        assert!(GuardLimits::in_zone(0.5001, 0.5));
        assert!(GuardLimits::in_zone(6.0, 0.5));
        assert!(GuardLimits::in_zone(11.4999, 0.5));
        assert!(!GuardLimits::in_zone(11.5, 0.5));
        assert!(!GuardLimits::in_zone(-6.0, 0.5));
    }

    #[test]
    fn test_west_side_past_the_meridian_by_more_than_the_limit_is_a_breach() {
        let breach = limits()
            .breach(Some(&reading(0.6, PierSide::West)), Some(40.0), None)
            .unwrap();
        assert!(matches!(breach, Breach::WestLimit { .. }), "{breach:?}");
        assert!(breach.to_string().contains("west_limit_hours"), "{breach}");
    }

    #[test]
    fn test_east_side_west_of_the_meridian_is_counterweight_down() {
        assert_eq!(
            limits().breach(Some(&reading(0.6, PierSide::East)), Some(40.0), None),
            None
        );
    }

    #[test]
    fn test_altitude_below_the_floor_is_a_breach_naming_the_floor() {
        let breach = limits()
            .breach(Some(&reading(-6.0, PierSide::West)), Some(-0.5), None)
            .unwrap();
        assert!(matches!(breach, Breach::Floor { .. }), "{breach:?}");
        assert!(
            breach.to_string().contains("min_altitude_degrees"),
            "{breach}"
        );
    }

    #[test]
    fn test_altitude_on_the_floor_is_no_breach() {
        assert_eq!(limits().breach(None, Some(0.0), None), None);
    }

    #[test]
    fn test_nothing_read_is_no_breach() {
        assert_eq!(limits().breach(None, None, None), None);
    }

    #[test]
    fn test_west_limit_is_interpolated_between_rows() {
        let l = with_table(vec![row(0.0, 0.5, 0.25), row(40.0, 1.5, 0.25)]);
        let (w, field) = l.west_limit(20.0, PierSide::West);
        assert!(close(w, 1.0), "{w}");
        assert_eq!(field, "mount.guard.meridian_limits");
    }

    #[test]
    fn test_west_limit_beyond_the_rows_is_the_end_rows() {
        let l = with_table(vec![row(0.0, 0.5, 0.25), row(40.0, 1.5, 0.25)]);
        assert!(close(l.west_limit(60.0, PierSide::West).0, 1.5));
        assert!(close(l.west_limit(-30.0, PierSide::West).0, 0.5));
    }

    #[test]
    fn test_west_limit_where_pier_side_reads_east_is_the_smallest() {
        let l = with_table(vec![
            row(0.0, 1.5, 0.25),
            row(20.0, 0.75, 0.25),
            row(40.0, 2.0, 0.25),
        ]);
        assert!(close(l.west_limit(40.0, PierSide::East).0, 0.75));
        assert!(close(l.west_limit(40.0, PierSide::West).0, 2.0));
    }

    #[test]
    fn test_single_row_is_a_single_value_with_its_own_east_limit() {
        let l = with_table(vec![row(10.0, 1.0, 0.25)]);
        assert!(close(l.west_limit(-80.0, PierSide::West).0, 1.0));
        assert!(close(l.east_limit(80.0).0, 0.25));
    }

    #[test]
    fn test_single_value_is_both_limits_everywhere() {
        let l = limits();
        assert_eq!(
            l.west_limit(45.0, PierSide::East),
            (0.5, "mount.guard.west_limit_hours")
        );
        assert_eq!(l.east_limit(-45.0), (0.5, "mount.guard.west_limit_hours"));
    }

    #[test]
    fn test_east_excursion_is_judged_against_the_west_limit_not_the_east() {
        let l = with_table(vec![row(0.0, 1.0, 0.25)]);
        // −0.5 h on the East side: mechanical 11.5 h, an east excursion of
        // 0.5 h, past E and within W.
        assert_eq!(
            l.breach(Some(&reading(-0.5, PierSide::East)), Some(60.0), Some(90.0)),
            None
        );
        let deeper = l.breach(Some(&reading(-1.5, PierSide::East)), Some(60.0), Some(90.0));
        assert!(
            matches!(deeper, Some(Breach::WestLimit { .. })),
            "{deeper:?}"
        );
    }

    #[test]
    fn test_mount_past_straight_up_is_inside_the_zone() {
        let breach = limits().breach(Some(&reading(6.2, PierSide::West)), Some(10.0), None);
        assert!(
            matches!(breach, Some(Breach::WestLimit { .. })),
            "{breach:?}"
        );
    }

    #[test]
    fn test_profile_is_interpolated_between_points() {
        let l = with_profile(vec![point(0.0, 10.0), point(180.0, 30.0)]);
        let (alt, field) = l.horizon_at(90.0);
        assert!(close(alt, 20.0), "{alt}");
        assert_eq!(field, "mount.guard.horizon");
    }

    #[test]
    fn test_profile_wraps_across_north() {
        let l = with_profile(vec![point(90.0, 5.0), point(270.0, 25.0)]);
        assert!(close(l.horizon_at(0.0).0, 15.0));
        assert!(close(l.horizon_at(10.0).0, 25.0 - 20.0 * 100.0 / 180.0));
        assert!(close(l.horizon_at(300.0).0, 25.0 - 20.0 * 30.0 / 180.0));
    }

    #[test]
    fn test_single_point_profile_is_a_floor() {
        let l = with_profile(vec![point(200.0, 12.0)]);
        assert!(close(l.horizon_at(0.0).0, 12.0));
        assert!(close(l.horizon_at(359.0).0, 12.0));
    }

    #[test]
    fn test_profile_breach_names_the_profile() {
        let l = with_profile(vec![point(0.0, 10.0), point(180.0, 30.0)]);
        let breach = l.breach(None, Some(15.0), Some(90.0)).unwrap();
        assert!(
            breach.to_string().contains("mount.guard.horizon"),
            "{breach}"
        );
        assert_eq!(l.breach(None, Some(25.0), Some(90.0)), None);
    }

    #[test]
    fn test_profile_without_an_azimuth_judges_nothing() {
        let l = with_profile(vec![point(0.0, 10.0)]);
        assert_eq!(l.breach(None, Some(-5.0), None), None);
    }

    #[test]
    fn test_only_a_profile_judges_the_azimuth() {
        assert!(!limits().judges_azimuth());
        assert!(with_profile(vec![point(0.0, 10.0)]).judges_azimuth());
    }

    #[test]
    fn test_unused_single_values_are_the_ones_a_table_replaces() {
        assert_eq!(limits().unused_single_values(), Vec::<&str>::new());
        let both = GuardLimits::from(GuardConfig {
            meridian_limits: Some(vec![row(0.0, 1.0, 0.25)]),
            horizon: Some(vec![point(0.0, 0.0)]),
            ..GuardConfig::default()
        });
        assert_eq!(
            both.unused_single_values(),
            vec![
                "mount.guard.west_limit_hours",
                "mount.guard.min_altitude_degrees"
            ]
        );
    }

    #[test]
    fn test_lowest_horizon_is_the_floor_or_the_profiles_lowest_point() {
        assert!(close(limits().lowest_horizon(), 0.0));
        let l = with_profile(vec![point(0.0, 10.0), point(90.0, -3.0)]);
        assert!(close(l.lowest_horizon(), -3.0));
    }

    #[test]
    fn test_shown_rounds_an_interpolated_value_and_keeps_a_written_one() {
        assert_eq!(shown(35.0 / 3.0, 2).to_string(), "11.67");
        assert_eq!(shown(0.5, 4).to_string(), "0.5");
        assert_eq!(shown(-0.0001, 2).to_string(), "0");
    }

    #[test]
    fn test_breach_names_an_interpolated_limit_rounded() {
        let l = with_profile(vec![point(0.0, 10.0), point(90.0, 15.0)]);
        let breach = l.breach(None, Some(5.0), Some(30.0)).unwrap();
        assert!(
            breach.to_string().contains("horizon 11.666667° of"),
            "{breach}"
        );
        let t = with_table(vec![row(0.0, 0.5, 0.25), row(30.0, 1.5, 0.25)]);
        let breach = t
            .breach(Some(&reading(1.5, PierSide::West)), Some(40.0), None)
            .unwrap();
        assert!(
            breach.to_string().contains("west limit 1.166667 h of"),
            "{breach}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn test_grace_holds_until_its_length_has_passed() {
        let grace = Grace::new();
        assert!(!grace.is_open(Instant::now()));
        grace.open(Duration::from_secs(5));
        assert!(grace.is_open(Instant::now()));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(!grace.is_open(Instant::now()));
    }

    #[tokio::test(start_paused = true)]
    async fn test_grace_closed_by_a_slew_no_longer_holds() {
        let grace = Grace::new();
        grace.open(Duration::from_secs(60));
        grace.close();
        assert!(!grace.is_open(Instant::now()));
    }
}
