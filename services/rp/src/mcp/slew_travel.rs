//! How far a slew turns a German equatorial mount's axes: the travel
//! `slew`'s deadline is sized from (rp.md § Slew Tool Details).
//!
//! The distance on the sky bounds the axis travel only while the mount
//! stays on its side of the pier. A slew that changes pier side turns the
//! right ascension axis through half a turn less the difference in hour
//! angle and carries the declination axis over the pole, so two targets
//! 15° apart on either side of the meridian can be 160° of travel.

use crate::meridian_flip::Side;

/// Which way round the pier a slew goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// The mount stays on its side of the pier.
    SameSide,
    /// The mount can change pier side: sized for the flip.
    AcrossPier,
}

/// The pole a flip carries the declination axis over: the one above the
/// site's horizon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pole {
    North,
    South,
    /// No site is configured, so it may be either.
    Either,
}

impl Pole {
    /// The pole above the horizon of a site at `latitude_degrees`, the
    /// north on the equator; [`Self::Either`] with no site.
    pub fn above(latitude_degrees: Option<f64>) -> Self {
        match latitude_degrees {
            Some(latitude) if latitude >= 0.0 => Self::North,
            Some(_) => Self::South,
            None => Self::Either,
        }
    }
}

/// The side a target at `hour_angle` hours is imaged from: west of the
/// meridian, `[0 h, 12 h)`, from pier East, and east of it from pier
/// West.
fn imaged_from(hour_angle: f64) -> Side {
    if hour_angle.rem_euclid(24.0) < 12.0 {
        Side::East
    } else {
        Side::West
    }
}

/// Which way round the pier a slew goes, from the side the mount reports
/// (`SideOfPier`), the target's hour angle in hours (`SiderealTime − α`)
/// and the side the driver predicts for the target
/// (`DestinationSideOfPier`); each `None` when the mount cannot say.
///
/// Across the pier when either the hour angle or the prediction puts the
/// target on the other side: a deadline sized for a flip the mount does
/// not make is only longer. `None` when the mount reports no side, or
/// reports one but neither the hour angle nor a prediction is known.
pub fn path(
    side: Option<Side>,
    target_hour_angle: Option<f64>,
    predicted: Option<Side>,
) -> Option<Path> {
    let side = side?;
    let by_hour_angle = target_hour_angle
        .filter(|hour_angle| hour_angle.is_finite())
        .map(imaged_from);
    if by_hour_angle.is_none() && predicted.is_none() {
        return None;
    }
    let other = side.other();
    if by_hour_angle == Some(other) || predicted == Some(other) {
        Some(Path::AcrossPier)
    } else {
        Some(Path::SameSide)
    }
}

/// The axis travel in degrees of a slew from `from` to `to`, each
/// `(right ascension in hours, declination in degrees)`: the larger of
/// the two axes' turns, since both move at once.
pub fn travel_deg(from: (f64, f64), to: (f64, f64), path: Path, pole: Pole) -> f64 {
    let (from_ra, from_dec) = from;
    let (to_ra, to_dec) = to;
    // The difference in hour angle, which is the difference in right
    // ascension at one sidereal time, folded into [0°, 180°].
    let turn = (15.0 * (to_ra - from_ra)).rem_euclid(360.0);
    let hour_angle_move = turn.min(360.0 - turn);
    match path {
        Path::SameSide => hour_angle_move.max((to_dec - from_dec).abs()),
        Path::AcrossPier => {
            let sum = from_dec + to_dec;
            let over_pole = match pole {
                Pole::North => 180.0 - sum,
                Pole::South => 180.0 + sum,
                Pole::Either => 180.0 + sum.abs(),
            };
            (180.0 - hour_angle_move).max(over_pole)
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// A short slew across the meridian: the California Nebula at hour
    /// angle +0.44 h to vdB 34 at −0.81 h, 1.25 h of right ascension and
    /// 15.5° on the sky apart.
    const CALIFORNIA: (f64, f64) = (4.02, 36.5);
    const VDB_34: (f64, f64) = (5.27, 34.3);

    fn assert_deg(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}°, got {actual}°"
        );
    }

    #[test]
    fn test_path_same_side_when_hour_angle_and_prediction_agree() {
        assert_eq!(
            path(Some(Side::East), Some(0.5), Some(Side::East)),
            Some(Path::SameSide)
        );
    }

    #[test]
    fn test_path_across_pier_when_target_hour_angle_is_on_the_other_side() {
        assert_eq!(
            path(Some(Side::East), Some(-0.81), None),
            Some(Path::AcrossPier)
        );
    }

    #[test]
    fn test_path_across_pier_west_of_the_meridian_from_pier_west() {
        assert_eq!(
            path(Some(Side::West), Some(0.44), None),
            Some(Path::AcrossPier)
        );
    }

    #[test]
    fn test_path_across_pier_when_driver_predicts_the_other_side() {
        // A driver that flips before the meridian: the hour angle still
        // puts the target on the mount's side.
        assert_eq!(
            path(Some(Side::West), Some(23.9), Some(Side::East)),
            Some(Path::AcrossPier)
        );
    }

    #[test]
    fn test_path_across_pier_when_hour_angle_disagrees_with_the_prediction() {
        // A driver that keeps its side past the meridian: either signal
        // is enough.
        assert_eq!(
            path(Some(Side::West), Some(0.2), Some(Side::West)),
            Some(Path::AcrossPier)
        );
    }

    #[test]
    fn test_path_uses_prediction_without_sidereal_time() {
        assert_eq!(
            path(Some(Side::East), None, Some(Side::East)),
            Some(Path::SameSide)
        );
    }

    #[test]
    fn test_path_uses_hour_angle_without_prediction() {
        assert_eq!(
            path(Some(Side::West), Some(13.0), None),
            Some(Path::SameSide)
        );
    }

    #[test]
    fn test_path_unknown_without_a_reported_side() {
        assert_eq!(path(None, Some(-0.81), Some(Side::West)), None);
    }

    #[test]
    fn test_path_unknown_without_hour_angle_or_prediction() {
        assert_eq!(path(Some(Side::East), None, None), None);
    }

    #[test]
    fn test_path_ignores_a_non_finite_hour_angle() {
        assert_eq!(path(Some(Side::East), Some(f64::NAN), None), None);
    }

    #[test]
    fn test_pole_follows_the_site_latitude() {
        assert_eq!(Pole::above(Some(30.0)), Pole::North);
        assert_eq!(Pole::above(Some(0.0)), Pole::North);
        assert_eq!(Pole::above(Some(-33.9)), Pole::South);
        assert_eq!(Pole::above(None), Pole::Either);
    }

    #[test]
    fn test_travel_same_side_is_the_larger_axis_move() {
        // 1 h of right ascension (15°) and 10° of declination.
        assert_deg(
            travel_deg((2.0, 20.0), (3.0, 30.0), Path::SameSide, Pole::North),
            15.0,
        );
        assert_deg(
            travel_deg((2.0, 20.0), (2.5, 50.0), Path::SameSide, Pole::North),
            30.0,
        );
    }

    #[test]
    fn test_travel_same_side_takes_the_short_way_round_zero_hours() {
        // 23.5 h to 0.5 h is 1 h of right ascension, not 23 h.
        assert_deg(
            travel_deg((23.5, 0.0), (0.5, 0.0), Path::SameSide, Pole::North),
            15.0,
        );
    }

    #[test]
    fn test_travel_across_pier_of_a_short_slew_is_nearly_a_half_turn() {
        // 1.25 h = 18.75° of hour angle: the right ascension axis turns
        // 180° − 18.75° = 161.25°, the declination axis 180° − 70.8° =
        // 109.2° over the north pole.
        assert_deg(
            travel_deg(CALIFORNIA, VDB_34, Path::AcrossPier, Pole::North),
            161.25,
        );
    }

    #[test]
    fn test_travel_across_pier_can_be_led_by_the_declination_axis() {
        // Counterweight down on both sides: the right ascension axis
        // stays put, the declination axis turns 180° over the pole.
        assert_deg(
            travel_deg((0.0, 0.0), (12.0, 0.0), Path::AcrossPier, Pole::North),
            180.0,
        );
    }

    #[test]
    fn test_travel_across_pier_goes_over_the_pole_above_the_horizon() {
        // Two targets at −30°, 2 h apart: 180° + 60° = 240° over the north
        // pole, 180° − 60° = 120° over the south, against 150° of right
        // ascension.
        let from = (1.0, -30.0);
        let to = (3.0, -30.0);
        assert_deg(travel_deg(from, to, Path::AcrossPier, Pole::North), 240.0);
        assert_deg(travel_deg(from, to, Path::AcrossPier, Pole::South), 150.0);
    }

    #[test]
    fn test_travel_across_pier_without_a_site_takes_the_longer_way_over_a_pole() {
        assert_deg(
            travel_deg(CALIFORNIA, VDB_34, Path::AcrossPier, Pole::Either),
            250.8,
        );
    }
}
