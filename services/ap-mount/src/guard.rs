//! The guard's limits and its grace.
//!
//! The guard holds two limits from `mount.guard`: the counterweight-up
//! excursion (`west_limit_hours`), in the mechanical hour angle, whose zone
//! is (`west_limit_hours`, 12 − `west_limit_hours`), and the altitude floor
//! (`min_altitude_degrees`), against the controller's `:GA#`. The safety
//! work judges them at every tick and stops tracking with `:RT9#`
//! (`crate::manager`); this module says whether the readings are past a
//! limit, and keeps the grace that `Tracking = true` past a limit opens.
//! See `docs/services/ap-mount.md` § The guard.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ap_gto_protocol::PierSide;
use tokio::time::Instant;
use tracing::debug;

use crate::config::GuardConfig;
use crate::controller::Readings;
use crate::park::PoseReading;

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

/// A limit the readings are past, with the reading and the value
/// configured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Breach {
    /// The mechanical hour angle inside the counterweight-up zone.
    WestLimit {
        mechanical_hours: f64,
        limit_hours: f64,
    },
    /// The altitude below the floor.
    Floor {
        altitude_degrees: f64,
        floor_degrees: f64,
    },
}

impl std::fmt::Display for Breach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WestLimit {
                mechanical_hours,
                limit_hours,
            } => write!(
                f,
                "the mechanical hour angle {mechanical_hours:+.4} h is past \
                 mount.guard.west_limit_hours ({limit_hours} h) into the counterweight-up zone"
            ),
            Self::Floor {
                altitude_degrees,
                floor_degrees,
            } => write!(
                f,
                "the altitude {altitude_degrees:+.4}° is below mount.guard.min_altitude_degrees \
                 ({floor_degrees}°)"
            ),
        }
    }
}

/// The guard's limits and its grace's length, from `mount.guard`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardLimits {
    pub west_limit_hours: f64,
    pub min_altitude_degrees: f64,
    pub tracking_grace: Duration,
}

impl From<GuardConfig> for GuardLimits {
    fn from(config: GuardConfig) -> Self {
        Self {
            west_limit_hours: config.west_limit_hours,
            min_altitude_degrees: config.min_altitude_degrees,
            tracking_grace: config.tracking_grace,
        }
    }
}

impl GuardLimits {
    /// Whether a mechanical hour angle lies in the zone
    /// (`west_limit_hours`, 12 − `west_limit_hours`).
    #[must_use]
    pub fn in_zone(&self, mechanical_hours: f64) -> bool {
        mechanical_hours > self.west_limit_hours && mechanical_hours < 12.0 - self.west_limit_hours
    }

    /// The limit `reading` and `altitude_degrees` are past, the west limit
    /// judged first; `None` while they clear both, or have not been read.
    #[must_use]
    pub fn breach(
        &self,
        reading: Option<&PoseReading>,
        altitude_degrees: Option<f64>,
    ) -> Option<Breach> {
        if let Some(r) = reading {
            let mechanical_hours = mechanical_hour_angle(r.hour_angle_hours, r.side);
            if self.in_zone(mechanical_hours) {
                return Some(Breach::WestLimit {
                    mechanical_hours,
                    limit_hours: self.west_limit_hours,
                });
            }
        }
        altitude_degrees
            .filter(|alt| *alt < self.min_altitude_degrees)
            .map(|altitude_degrees| Breach::Floor {
                altitude_degrees,
                floor_degrees: self.min_altitude_degrees,
            })
    }

    /// The limit the controller's last readings are past.
    #[must_use]
    pub fn breach_of(&self, readings: &Readings) -> Option<Breach> {
        self.breach(
            PoseReading::from_readings(readings).as_ref(),
            readings
                .altitude
                .value()
                .map(ap_gto_protocol::Altitude::degrees),
        )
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
        GuardLimits {
            west_limit_hours: 0.5,
            min_altitude_degrees: 0.0,
            tracking_grace: Duration::from_secs(60),
        }
    }

    fn reading(ha: f64, side: PierSide) -> PoseReading {
        PoseReading {
            hour_angle_hours: ha,
            declination_degrees: 20.0,
            side,
        }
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
        let l = limits();
        assert!(!l.in_zone(0.5));
        assert!(l.in_zone(0.5001));
        assert!(l.in_zone(6.0));
        assert!(l.in_zone(11.4999));
        assert!(!l.in_zone(11.5));
        assert!(!l.in_zone(-6.0));
    }

    #[test]
    fn test_west_side_past_the_meridian_by_more_than_the_limit_is_a_breach() {
        let breach = limits()
            .breach(Some(&reading(0.6, PierSide::West)), Some(40.0))
            .unwrap();
        assert!(matches!(breach, Breach::WestLimit { .. }), "{breach:?}");
        assert!(breach.to_string().contains("west_limit_hours"), "{breach}");
    }

    #[test]
    fn test_east_side_west_of_the_meridian_is_counterweight_down() {
        assert_eq!(
            limits().breach(Some(&reading(0.6, PierSide::East)), Some(40.0)),
            None
        );
    }

    #[test]
    fn test_altitude_below_the_floor_is_a_breach_naming_the_floor() {
        let breach = limits()
            .breach(Some(&reading(-6.0, PierSide::West)), Some(-0.5))
            .unwrap();
        assert!(matches!(breach, Breach::Floor { .. }), "{breach:?}");
        assert!(
            breach.to_string().contains("min_altitude_degrees"),
            "{breach}"
        );
    }

    #[test]
    fn test_altitude_on_the_floor_is_no_breach() {
        assert_eq!(limits().breach(None, Some(0.0)), None);
    }

    #[test]
    fn test_nothing_read_is_no_breach() {
        assert_eq!(limits().breach(None, None), None);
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
