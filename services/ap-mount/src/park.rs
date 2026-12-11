//! The park poses, the test of a reading against one, and what the park
//! record is kept against.
//!
//! - **The poses** are Astro-Physics' Park 1 to 5, each an hour angle, a
//!   declination and the side `:pS#` reads there, from the configured
//!   latitude and the pole margin, mirrored in the southern hemisphere.
//! - **At the pose**: one reading whose declination, hour angle (around the
//!   24 h circle) and side all match the pose's within the tolerances.
//! - **The park record holds** only while its pose, its site and its
//!   transport endpoint are the configured ones.
//!
//! See `docs/services/ap-mount.md` § Park poses and § The park record.

use std::time::{Duration, SystemTime};

use ap_gto_protocol::{Declination, HourAngle, PierSide, RangeError};

use crate::config::{Config, ParkPosition, PoseTolerance};
use crate::controller::Readings;
use crate::state_record::{ParkRecord, ParkRecordState, RecordedReading, RecordedSite};

/// +11:59:59.80 in centiseconds of time: Park 1's hour angle, and Park 5's
/// negated.
const NEAR_HALF_DAY_CENTISECONDS: i32 = 4_319_980;

/// −06:00:00.00 in centiseconds of time: Park 2's and Park 3's hour angle.
const SIX_HOURS_CENTISECONDS: i32 = 2_160_000;

/// +00:00:00.20 in centiseconds of time: Park 4's hour angle.
const PARK_4_CENTISECONDS: i32 = 20;

/// How far two sites may differ and still be the same configured site, in
/// degrees: far below the arcsecond the controller is written to.
const SAME_SITE_DEGREES: f64 = 1e-7;

/// One of the park poses, as a goto reaches it and a reading confirms it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pose {
    pub position: ParkPosition,
    pub hour_angle: HourAngle,
    pub declination: Declination,
    /// The side the controller takes for a target in the pose's half of
    /// the sky: `West` east of the meridian, `East` on it or west of it.
    pub side: PierSide,
}

impl Pose {
    /// `position` at latitude `latitude_degrees`, Park 3 at
    /// `pole_margin_arcseconds` from the pole.
    ///
    /// # Errors
    ///
    /// [`RangeError`] for a latitude or margin outside what the
    /// configuration admits.
    pub fn of(
        position: ParkPosition,
        latitude_degrees: f64,
        pole_margin_arcseconds: f64,
    ) -> Result<Self, RangeError> {
        let hemisphere = if latitude_degrees < 0.0 { -1.0 } else { 1.0 };
        let horizon_pole = 90.0 - latitude_degrees.abs();
        let (centiseconds, declination) = match position {
            ParkPosition::Park1 => (NEAR_HALF_DAY_CENTISECONDS, hemisphere * horizon_pole),
            ParkPosition::Park2 => (-SIX_HOURS_CENTISECONDS, 0.0),
            ParkPosition::Park3 => (
                -SIX_HOURS_CENTISECONDS,
                hemisphere * (90.0 - pole_margin_arcseconds / 3_600.0),
            ),
            ParkPosition::Park4 => (PARK_4_CENTISECONDS, -hemisphere * horizon_pole),
            ParkPosition::Park5 => (-NEAR_HALF_DAY_CENTISECONDS, hemisphere * horizon_pole),
        };
        let side = if centiseconds < 0 {
            PierSide::West
        } else {
            PierSide::East
        };
        Ok(Self {
            position,
            hour_angle: HourAngle::from_centiseconds(centiseconds)?,
            declination: Declination::from_degrees(declination)?,
            side,
        })
    }

    /// Whether `reading` places the mount at the pose within `tolerance`.
    #[must_use]
    pub fn holds(&self, reading: &PoseReading, tolerance: &PoseTolerance) -> bool {
        let ddec = (reading.declination_degrees - self.declination.degrees()).abs();
        let dha = (reading.hour_angle_hours - self.hour_angle.hours())
            .abs()
            .rem_euclid(24.0);
        let dha = dha.min(24.0 - dha);
        ddec <= tolerance.declination_degrees
            && dha <= tolerance.hour_angle_minutes / 60.0
            && reading.side == self.side
    }
}

impl std::fmt::Display for Pose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (hour angle {}, declination {}, {:?} side)",
            self.position,
            self.hour_angle.format(ap_gto_protocol::Precision::High),
            self.declination.format(ap_gto_protocol::Precision::Long),
            self.side
        )
    }
}

/// Sidereal seconds per second of time: the rate the controller's sidereal
/// time advances at.
const SIDEREAL_RATIO: f64 = 1.002_737_909_35;

/// Where one reading places the mount: the hour angle as the controller's
/// sidereal time less its right ascension, folded into [−12 h, 12 h), the
/// declination and the side `:pS#` reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoseReading {
    pub hour_angle_hours: f64,
    pub declination_degrees: f64,
    pub side: PierSide,
}

impl PoseReading {
    /// The reading the controller's last replies make, once each of its
    /// four reads has one.
    ///
    /// A sidereal time read before the right ascension is advanced by the
    /// sidereal time elapsed between the two reads, so that the hour angle
    /// is the one at the right ascension's read. The controller's sidereal
    /// time is a clock, so a value kept from an earlier read, when `:GS#`
    /// does not decode, advanced so still gives the hour angle; kept as it
    /// was read, it would freeze the hour angle of a tracking mount, whose
    /// right ascension holds.
    #[must_use]
    pub fn from_readings(readings: &Readings) -> Option<Self> {
        let elapsed = match (
            readings.sidereal_time.read_at(),
            readings.right_ascension.read_at(),
        ) {
            (Some(lst_at), Some(ra_at)) => ra_at.saturating_duration_since(lst_at),
            _ => Duration::ZERO,
        };
        let lst = readings.sidereal_time.value()?.hours()
            + elapsed.as_secs_f64() * SIDEREAL_RATIO / 3_600.0;
        let ra = readings.right_ascension.value()?.hours();
        let dec = readings.declination.value()?.value.degrees();
        let side = readings.pier_side.value()?;
        Some(Self {
            hour_angle_hours: (lst - ra + 12.0).rem_euclid(24.0) - 12.0,
            declination_degrees: dec,
            side,
        })
    }
}

impl std::fmt::Display for PoseReading {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "hour angle {:+.5} h, declination {:+.5}°, {:?} side",
            self.hour_angle_hours, self.declination_degrees, self.side
        )
    }
}

/// What the park, the resume and the park record are kept against: the
/// configured pose and its tolerance, the configured site, the transport
/// endpoint and the key that lets a cut be resumed.
#[derive(Debug, Clone)]
pub struct ParkSettings {
    pub position: ParkPosition,
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
    pub pole_margin_arcseconds: f64,
    pub tolerance: PoseTolerance,
    pub endpoint: String,
    pub resume_after_power_cut: bool,
}

impl ParkSettings {
    #[must_use]
    pub fn from_config(config: &Config) -> Self {
        Self {
            position: config.mount.park.position,
            latitude_degrees: config.mount.site.latitude_degrees,
            longitude_degrees: config.mount.site.longitude_degrees,
            pole_margin_arcseconds: config.mount.pole_margin_arcseconds,
            tolerance: config.mount.park.pose_tolerance,
            endpoint: config.transport.link.to_string(),
            resume_after_power_cut: config.mount.park.resume_after_power_cut,
        }
    }

    /// `position` at the configured latitude and pole margin.
    ///
    /// # Errors
    ///
    /// [`RangeError`], which a loaded configuration does not give.
    pub fn pose(&self, position: ParkPosition) -> Result<Pose, RangeError> {
        Pose::of(position, self.latitude_degrees, self.pole_margin_arcseconds)
    }

    /// The configured pose.
    ///
    /// # Errors
    ///
    /// As [`Self::pose`].
    pub fn configured_pose(&self) -> Result<Pose, RangeError> {
        self.pose(self.position)
    }

    /// Whether `record` holds: it says so, and its pose, its site and its
    /// endpoint are the configured ones.
    #[must_use]
    pub fn record_holds(&self, record: &ParkRecord) -> bool {
        let same_site = record.site.is_some_and(|site| {
            (site.latitude_degrees - self.latitude_degrees).abs() <= SAME_SITE_DEGREES
                && (site.longitude_degrees - self.longitude_degrees).abs() <= SAME_SITE_DEGREES
        });
        record.state == ParkRecordState::Holds
            && record.pose == Some(self.position)
            && same_site
            && record.endpoint.as_deref() == Some(self.endpoint.as_str())
    }

    /// A holding record of a park at the configured pose that `reading`
    /// confirmed at `at`.
    #[must_use]
    pub fn holding_record(&self, reading: &PoseReading, at: SystemTime) -> ParkRecord {
        ParkRecord {
            state: ParkRecordState::Holds,
            pose: Some(self.position),
            site: Some(RecordedSite {
                latitude_degrees: self.latitude_degrees,
                longitude_degrees: self.longitude_degrees,
            }),
            endpoint: Some(self.endpoint.clone()),
            reading: Some(RecordedReading {
                hour_angle_hours: reading.hour_angle_hours,
                declination_degrees: reading.declination_degrees,
                pier_side: match reading.side {
                    PierSide::East => "east".to_owned(),
                    PierSide::West => "west".to_owned(),
                },
            }),
            confirmed_at: Some(chrono::DateTime::<chrono::Utc>::from(at).to_rfc3339()),
            void_reason: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    fn tolerance() -> PoseTolerance {
        PoseTolerance::default()
    }

    fn reading(ha: f64, dec: f64, side: PierSide) -> PoseReading {
        PoseReading {
            hour_angle_hours: ha,
            declination_degrees: dec,
            side,
        }
    }

    /// The four pose readings: a sidereal time of 6 h read at `lst_at` and
    /// a right ascension of 5 h read at `ra_at`, at declination 20°.
    fn readings_read_at(lst_at: Instant, ra_at: Instant) -> Readings {
        let mut readings = Readings::default();
        assert!(readings.sidereal_time.offer(
            ap_gto_protocol::SiderealTime::from_centiseconds(6 * 360_000).unwrap(),
            lst_at
        ));
        assert!(readings.right_ascension.offer(
            ap_gto_protocol::RightAscension::from_hours(5.0).unwrap(),
            ra_at
        ));
        assert!(readings.declination.offer(
            ap_gto_protocol::Reading {
                value: Declination::from_degrees(20.0).unwrap(),
                precision: ap_gto_protocol::Precision::Long,
            },
            ra_at
        ));
        assert!(readings.pier_side.offer(PierSide::West, ra_at));
        readings
    }

    #[test]
    fn test_sidereal_time_read_before_the_right_ascension_is_advanced_to_its_read() {
        let lst_at = Instant::now();
        let ra_at = lst_at + Duration::from_secs(600);
        let reading = PoseReading::from_readings(&readings_read_at(lst_at, ra_at)).unwrap();
        let advanced_hours = 600.0 * SIDEREAL_RATIO / 3_600.0;
        assert!(
            (reading.hour_angle_hours - (1.0 + advanced_hours)).abs() < 1e-9,
            "{reading:?}"
        );
    }

    #[test]
    fn test_sidereal_time_read_after_the_right_ascension_is_taken_as_read() {
        let ra_at = Instant::now();
        let lst_at = ra_at + Duration::from_secs(600);
        let reading = PoseReading::from_readings(&readings_read_at(lst_at, ra_at)).unwrap();
        assert!((reading.hour_angle_hours - 1.0).abs() < 1e-9, "{reading:?}");
    }

    #[test]
    fn test_pose_park_3_sits_at_the_pole_margin_on_the_west_side() {
        let pose = Pose::of(ParkPosition::Park3, 31.5, 60.0).unwrap();
        assert_eq!(pose.hour_angle.centiseconds(), -2_160_000);
        assert_eq!(
            pose.declination.format(ap_gto_protocol::Precision::High),
            "+89*59:00.0"
        );
        assert_eq!(pose.side, PierSide::West);
    }

    #[test]
    fn test_pose_south_mirrors_the_declinations_and_keeps_the_hour_angles() {
        let north = Pose::of(ParkPosition::Park4, 31.5, 60.0).unwrap();
        let south = Pose::of(ParkPosition::Park4, -31.5, 60.0).unwrap();
        assert_eq!(north.declination.degrees(), -58.5);
        assert_eq!(south.declination.degrees(), 58.5);
        assert_eq!(north.hour_angle, south.hour_angle);
    }

    #[test]
    fn test_pose_rig2s_apcc_park_3_reads_at_the_drivers() {
        let pose = Pose::of(ParkPosition::Park3, 31.5475, 60.0).unwrap();
        let apcc = reading(-6.0, 89.999_694, PierSide::West);
        assert!(pose.holds(&apcc, &tolerance()));
    }

    #[test]
    fn test_pose_park_1_and_park_5_are_told_apart_by_the_side_alone() {
        let park1 = Pose::of(ParkPosition::Park1, 31.5, 60.0).unwrap();
        let park5 = Pose::of(ParkPosition::Park5, 31.5, 60.0).unwrap();
        let west = reading(-11.999_95, 58.5, PierSide::West);
        assert!(park5.holds(&west, &tolerance()));
        assert!(!park1.holds(&west, &tolerance()), "the side parts them");
        let east = reading(11.999_95, 58.5, PierSide::East);
        assert!(park1.holds(&east, &tolerance()));
    }

    #[test]
    fn test_pose_hour_angle_is_compared_around_the_circle() {
        let park1 = Pose::of(ParkPosition::Park1, 31.5, 60.0).unwrap();
        let across = reading(-11.999_97, 58.5, PierSide::East);
        assert!(park1.holds(&across, &tolerance()));
    }

    #[test]
    fn test_pose_declination_outside_the_tolerance_is_away() {
        let pose = Pose::of(ParkPosition::Park2, 31.5, 60.0).unwrap();
        assert!(!pose.holds(&reading(-6.0, 0.3, PierSide::West), &tolerance()));
        assert!(pose.holds(&reading(-6.0, 0.2, PierSide::West), &tolerance()));
    }

    fn settings() -> ParkSettings {
        ParkSettings {
            position: ParkPosition::Park3,
            latitude_degrees: 31.5475,
            longitude_degrees: -99.3833,
            pole_margin_arcseconds: 60.0,
            tolerance: tolerance(),
            endpoint: "tcp://m:23".to_owned(),
            resume_after_power_cut: true,
        }
    }

    #[test]
    fn test_record_written_for_the_configuration_holds_for_it() {
        let s = settings();
        let record = s.holding_record(
            &reading(-6.0, 89.98, PierSide::West),
            SystemTime::UNIX_EPOCH,
        );
        assert!(s.record_holds(&record));
    }

    #[test]
    fn test_record_does_not_hold_for_another_pose_site_or_endpoint() {
        let s = settings();
        let record = s.holding_record(
            &reading(-6.0, 89.98, PierSide::West),
            SystemTime::UNIX_EPOCH,
        );
        let mut other = s.clone();
        other.position = ParkPosition::Park2;
        assert!(!other.record_holds(&record));
        let mut other = s.clone();
        other.latitude_degrees = 31.6;
        assert!(!other.record_holds(&record));
        let mut other = s;
        other.endpoint = "tcp://other:23".to_owned();
        assert!(!other.record_holds(&record));
    }

    #[test]
    fn test_record_without_its_site_does_not_hold() {
        let record = ParkRecord {
            state: ParkRecordState::Holds,
            pose: Some(ParkPosition::Park3),
            site: None,
            endpoint: Some("tcp://m:23".to_owned()),
            reading: None,
            confirmed_at: None,
            void_reason: None,
        };
        assert!(!settings().record_holds(&record));
    }
}
