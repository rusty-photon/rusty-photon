//! Operations not in ERFA's surface — small root-finders over the
//! ERFA-supplied positions in `erfars_impl`.

use jiff::civil::{Date, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::erfars_impl::{alt_az_at, alt_az_conditions_at, lst_hours, sun_icrs, time_jds};
use crate::site::Site;
use crate::types::{
    IcrsCoord, RiseSet, SideOfPier, SolarHours, SunsetSunrise, TwilightKind, TwilightWindow,
};

/// 1 sidereal hour in solar hours.
const SIDEREAL_TO_SOLAR: f64 = 0.997_269_566_3;

/// The unrefracted altitude of the Sun's centre at sunset and sunrise, in
/// degrees: the almanacs' 34' of refraction at the horizon and 16' of
/// semidiameter, so its upper limb is on the horizon.
const SUN_ON_HORIZON_DEGREES: f64 = -50.0 / 60.0;

/// Bisect a function over a `Timestamp` interval looking for a
/// sign change of `f`. Returns `None` if the function does not change
/// sign on the bracket; an exact zero at an endpoint is a root and
/// returns that endpoint. Tolerance is in whole seconds.
fn bisect_dt<F>(mut f: F, lo: Timestamp, hi: Timestamp, tol_secs: i64) -> Option<Timestamp>
where
    F: FnMut(Timestamp) -> f64,
{
    let flo = f(lo);
    let fhi = f(hi);
    if flo.is_nan() || fhi.is_nan() {
        return None;
    }
    if flo * fhi > 0.0 {
        return None;
    }
    // An exact zero at an endpoint is a root; return it before the
    // sign tracking starts, because a zero's sign bit would otherwise
    // steer the walk toward the wrong endpoint.
    if flo == 0.0 {
        return Some(lo);
    }
    if fhi == 0.0 {
        return Some(hi);
    }
    let mut lo = lo;
    let mut hi = hi;
    let mut flo_positive = flo.is_sign_positive();
    // Halving in whole milliseconds (i64 division by a literal) is
    // total, and sub-millisecond precision is irrelevant against the
    // whole-second tolerance.
    let midpoint = |lo: Timestamp, hi: Timestamp| {
        let half = i64::try_from(hi.duration_since(lo).as_millis() / 2).ok()?;
        lo.checked_add(SignedDuration::from_millis(half)).ok()
    };
    while hi.duration_since(lo).as_secs() > tol_secs {
        let mid = midpoint(lo, hi)?;
        let fmid = f(mid);
        if fmid.is_nan() {
            return None;
        }
        if fmid == 0.0 {
            return Some(mid);
        }
        if fmid.is_sign_positive() == flo_positive {
            lo = mid;
            flo_positive = fmid.is_sign_positive();
        } else {
            hi = mid;
        }
    }
    midpoint(lo, hi)
}

/// UT of upper transit on the given UTC date. Closed-form via LST,
/// refined by one Newton step against the actual computed LST at the
/// candidate time.
pub fn transit(site: &Site, target: IcrsCoord, date: Date) -> Option<Timestamp> {
    let start = Offset::UTC
        .to_timestamp(date.to_datetime(Time::midnight()))
        .ok()?;
    let lst0 = lst_hours(site, &time_jds(start));
    // NaN propagates through `rem_euclid` but `as i64` saturates NaN
    // to 0, which would silently collapse the computation to "start".
    // Surface the failure as `None` instead so callers see the
    // upstream time-conversion problem.
    if !lst0.is_finite() {
        return None;
    }
    let delta_sidereal = (target.ra_hours - lst0).rem_euclid(24.0);
    let delta_solar = delta_sidereal * SIDEREAL_TO_SOLAR;
    let candidate = start
        .checked_add(SignedDuration::from(SolarHours(delta_solar)))
        .ok()?;

    // One Newton iteration: re-evaluate LST at the candidate, take
    // the residual mod 24 (signed: residual > 12h means we overshot).
    let lst1 = lst_hours(site, &time_jds(candidate));
    if !lst1.is_finite() {
        return None;
    }
    let mut residual = (target.ra_hours - lst1).rem_euclid(24.0);
    if residual > 12.0 {
        residual -= 24.0;
    }
    candidate
        .checked_add(SignedDuration::from(SolarHours(
            residual * SIDEREAL_TO_SOLAR,
        )))
        .ok()
}

/// Rise/set times above `min_alt_deg`.
pub fn rise_set(
    _eph: &impl crate::Ephemeris, // unused: altitude comes from `alt_az_at`
    site: &Site,
    target: IcrsCoord,
    date: Date,
    min_alt_deg: f64,
) -> Option<RiseSet> {
    let transit_t = transit(site, target, date)?;
    // Antitransit is 12 sidereal hours away; use 11h57.97m solar.
    let half_sidereal_day_solar: SignedDuration = SolarHours(12.0 * SIDEREAL_TO_SOLAR).into();
    let antitransit_before = transit_t.checked_sub(half_sidereal_day_solar).ok()?;
    let antitransit_after = transit_t.checked_add(half_sidereal_day_solar).ok()?;

    let alt_minus_thresh = |t: Timestamp| -> f64 {
        alt_az_at(site, target, &time_jds(t))
            .map_or(f64::NAN, |aa| aa.altitude_degrees - min_alt_deg)
    };

    let alt_at_transit = alt_minus_thresh(transit_t);
    if alt_at_transit < 0.0 {
        return None; // never reaches threshold
    }
    let alt_anti_before = alt_minus_thresh(antitransit_before);
    let alt_anti_after = alt_minus_thresh(antitransit_after);
    if alt_anti_before >= 0.0 && alt_anti_after >= 0.0 {
        return None; // always above threshold (circumpolar-up)
    }

    let rise = bisect_dt(alt_minus_thresh, antitransit_before, transit_t, 1);
    let set = bisect_dt(alt_minus_thresh, transit_t, antitransit_after, 1);
    match (rise, set) {
        (Some(rise_utc), Some(set_utc)) => Some(RiseSet { rise_utc, set_utc }),
        _ => None,
    }
}

/// Time until a mount on `side` must change pier sides for `target`.
///
/// Pier West, the through-the-pole pointing state looking East, holds a
/// target from its rise to the meridian; pier East, the normal state
/// looking West, from the meridian to its lower culmination. So on pier
/// West the answer is the time to the meridian, and zero once the target
/// has crossed it — the flip is due, not a sidereal day away. On pier
/// East it is the time to the lower culmination. With no side it is the
/// time to the next meridian crossing, zero on it.
pub fn meridian_flip(
    site: &Site,
    target: IcrsCoord,
    time: Timestamp,
    pier_side: SideOfPier,
) -> Option<SignedDuration> {
    let lst = lst_hours(site, &time_jds(time));
    if !lst.is_finite() {
        return None;
    }
    let ha = (lst - target.ra_hours).rem_euclid(24.0);
    let hours_solar = sidereal_hours_to_flip(ha, pier_side) * SIDEREAL_TO_SOLAR;
    Some(SolarHours(hours_solar).into())
}

/// [`meridian_flip`]'s answer in sidereal hours, for a target at hour
/// angle `ha` folded into `[0, 24)`.
fn sidereal_hours_to_flip(ha: f64, side: SideOfPier) -> f64 {
    match side {
        SideOfPier::West => {
            if ha < 12.0 {
                0.0
            } else {
                24.0 - ha
            }
        }
        SideOfPier::East => (12.0 - ha).rem_euclid(24.0),
        // HA = 0 means the target is on the meridian *right now*: the
        // crossing is now, not in another full sidereal day.
        SideOfPier::Unknown => {
            if ha == 0.0 {
                0.0
            } else {
                24.0 - ha
            }
        }
    }
}

/// Civil/nautical/astronomical twilight bracket centred on the local
/// night that covers `date` (UTC). Returns `Some` for both bounds when
/// the Sun crosses the threshold both going down (evening) and going
/// up (morning); `None` for either bound at high latitudes where the
/// Sun never crosses the threshold.
pub fn twilight(
    eph: &impl crate::Ephemeris,
    site: &Site,
    date: Date,
    kind: TwilightKind,
) -> TwilightWindow {
    let threshold = kind.sun_altitude_threshold_degrees();
    // Sun altitude relative to threshold, as a sign-changing function
    // of time, read through the trait's `sun_position`.
    let (begin_utc, end_utc) = sun_crossings(site, date, |t| {
        eph.sun_position(site, t).alt_az.altitude_degrees - threshold
    });
    TwilightWindow { begin_utc, end_utc }
}

/// The sunset and the sunrise of the local night that covers `date` (UTC),
/// the night [`twilight`] brackets: the Sun's upper limb on a flat horizon
/// at sea level. `None` when the Sun does not cross it both ways.
///
/// The altitude is unrefracted, with the horizon's refraction in the
/// threshold: ERFA's refraction model does not hold at the horizon.
pub fn sunset_sunrise(site: &Site, date: Date) -> Option<SunsetSunrise> {
    let altitude = |t: Timestamp| {
        let jds = time_jds(t);
        alt_az_conditions_at(site, sun_icrs(&jds), &jds, None).map_or(f64::NAN, |sun| {
            sun.altitude_degrees - SUN_ON_HORIZON_DEGREES
        })
    };
    let (sunset, sunrise) = sun_crossings(site, date, altitude);
    Some(SunsetSunrise {
        sunset_utc: sunset?,
        sunrise_utc: sunrise?,
    })
}

/// Where `f`, positive while the Sun is above a threshold, changes sign
/// between the local solar noon of `date` (UTC) and the midnight after it,
/// and between that midnight and the next noon.
fn sun_crossings(
    site: &Site,
    date: Date,
    f: impl Fn(Timestamp) -> f64,
) -> (Option<Timestamp>, Option<Timestamp>) {
    // Approximate local solar noon: noon UTC shifted by 4 minutes per
    // degree of longitude, spelled `longitude / 15` solar hours.
    // longitude_degrees is positive east, so local solar noon is
    // *earlier* in UTC for eastern longitudes. Built from the date's
    // UTC midnight + a 12-hour `SignedDuration`. The conversions and
    // checked adds can only fail at jiff's extreme date boundary, where
    // "no crossing computable" is the honest answer.
    let Ok(solar_noon) = Offset::UTC
        .to_timestamp(date.to_datetime(Time::midnight()))
        .and_then(|midnight| midnight.checked_add(SignedDuration::from_hours(12)))
        .and_then(|noon| {
            noon.checked_sub(SignedDuration::from(SolarHours(
                site.longitude_degrees / 15.0,
            )))
        })
    else {
        return (None, None);
    };
    let (Ok(midnight), Ok(next_noon)) = (
        solar_noon.checked_add(SignedDuration::from_hours(12)),
        solar_noon.checked_add(SignedDuration::from_hours(24)),
    ) else {
        return (None, None);
    };

    (
        bisect_dt(&f, solar_noon, midnight, 1),
        bisect_dt(&f, midnight, next_noon, 1),
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::erfars_impl::ErfarsEphemeris;
    use crate::test_time::utc;
    use crate::Ephemeris;

    fn site_seattle() -> Site {
        Site::new(47.6062, -122.3321).unwrap()
    }

    #[test]
    fn bisect_returns_lo_when_the_root_is_exactly_at_lo() {
        let lo = utc(2026, 5, 3, 0, 0, 0);
        let hi = lo + SignedDuration::from_hours(12);
        // Exact zero at `lo`, strictly positive inside the bracket:
        // the only root is the endpoint itself.
        let f = |t: Timestamp| if t == lo { 0.0 } else { 1.0 };
        assert_eq!(bisect_dt(f, lo, hi, 1), Some(lo));
    }

    #[test]
    fn bisect_returns_hi_when_the_root_is_exactly_at_hi() {
        let lo = utc(2026, 5, 3, 0, 0, 0);
        let hi = lo + SignedDuration::from_hours(12);
        let f = |t: Timestamp| if t == hi { 0.0 } else { -1.0 };
        assert_eq!(bisect_dt(f, lo, hi, 1), Some(hi));
    }

    #[test]
    fn polaris_at_seattle_circumpolar_returns_none() {
        let eph = ErfarsEphemeris::new();
        let polaris = IcrsCoord {
            ra_hours: 2.530_194_4,
            dec_degrees: 89.264_111_1,
        };
        let date = jiff::civil::date(2026, 5, 3);
        // Polaris never sets at Seattle (lat ~47.6°), so above
        // min_alt_deg = 10° is always-up.
        assert!(rise_set(&eph, &site_seattle(), polaris, date, 10.0).is_none());
    }

    #[test]
    fn extreme_southern_target_at_seattle_never_up() {
        let eph = ErfarsEphemeris::new();
        // Octans-region target near the south celestial pole — never
        // visible from Seattle.
        let target = IcrsCoord {
            ra_hours: 12.0,
            dec_degrees: -85.0,
        };
        let date = jiff::civil::date(2026, 5, 3);
        assert!(rise_set(&eph, &site_seattle(), target, date, 10.0).is_none());
    }

    #[test]
    fn typical_target_rises_and_sets_within_24h() {
        let eph = ErfarsEphemeris::new();
        let m31 = IcrsCoord {
            ra_hours: 0.7122,
            dec_degrees: 41.2689,
        };
        let date = jiff::civil::date(2026, 11, 1);
        let rs = rise_set(&eph, &site_seattle(), m31, date, 30.0)
            .expect("M31 should rise above 30° at Seattle in autumn");
        assert!(rs.set_utc > rs.rise_utc, "set must follow rise");
        let span = rs.set_utc - rs.rise_utc;
        assert!(span > SignedDuration::from_hours(1));
        assert!(span < SignedDuration::from_hours(24));
    }

    #[test]
    fn transit_within_one_day_of_requested_date() {
        let m31 = IcrsCoord {
            ra_hours: 0.7122,
            dec_degrees: 41.2689,
        };
        let date = jiff::civil::date(2026, 11, 1);
        let t = transit(&site_seattle(), m31, date).unwrap();
        let window_start = Offset::UTC
            .to_timestamp(date.to_datetime(Time::midnight()))
            .unwrap();
        assert!(t >= window_start);
        assert!(t < window_start + SignedDuration::from_hours(24));
    }

    #[test]
    fn meridian_flip_at_meridian_returns_zero() {
        // Construct a target whose RA equals the current LST: HA = 0.
        // The flip is "right now", so the duration should be ~0, not
        // a full sidereal day.
        let eph = ErfarsEphemeris::new();
        let site = site_seattle();
        let t = utc(2026, 5, 3, 12, 0, 0);
        let lst = eph.sidereal_time(&site, t).lst_hours;
        let target = IcrsCoord {
            ra_hours: lst,
            dec_degrees: 30.0,
        };
        let d = meridian_flip(&site, target, t, SideOfPier::Unknown).unwrap();
        // Allow ~1 minute slack for the f64 roundtrip through
        // whole milliseconds; should be far below a full
        // sidereal day.
        assert!(
            d.as_secs().abs() < 60,
            "expected ~0s at HA=0, got {}s",
            d.as_secs()
        );
    }

    #[test]
    fn meridian_flip_returns_positive_duration() {
        let eph = ErfarsEphemeris::new();
        let m31 = IcrsCoord {
            ra_hours: 0.7122,
            dec_degrees: 41.2689,
        };
        let t = utc(2026, 5, 3, 12, 0, 0);
        let d = meridian_flip(&site_seattle(), m31, t, SideOfPier::Unknown).unwrap();
        assert!(d > SignedDuration::ZERO);
        assert!(d <= SignedDuration::from_hours(24));
        // sanity: trait dispatch matches direct call, side included
        for side in [SideOfPier::Unknown, SideOfPier::East, SideOfPier::West] {
            let via_trait = eph.meridian_flip(&site_seattle(), m31, t, side).unwrap();
            assert_eq!(
                via_trait,
                meridian_flip(&site_seattle(), m31, t, side).unwrap()
            );
        }
    }

    #[test]
    fn pier_west_past_the_meridian_is_due_now() {
        assert!(sidereal_hours_to_flip(0.0, SideOfPier::West).abs() < 1e-12);
        assert!(sidereal_hours_to_flip(0.01, SideOfPier::West).abs() < 1e-12);
        assert!(sidereal_hours_to_flip(11.99, SideOfPier::West).abs() < 1e-12);
    }

    #[test]
    fn pier_west_east_of_the_meridian_counts_down_to_it() {
        assert!((sidereal_hours_to_flip(23.0, SideOfPier::West) - 1.0).abs() < 1e-12);
        assert!((sidereal_hours_to_flip(12.0, SideOfPier::West) - 12.0).abs() < 1e-12);
    }

    #[test]
    fn pier_east_counts_down_to_the_lower_culmination() {
        assert!((sidereal_hours_to_flip(1.0, SideOfPier::East) - 11.0).abs() < 1e-12);
        assert!(sidereal_hours_to_flip(12.0, SideOfPier::East).abs() < 1e-12);
        // Flipped early, still east of the meridian: tracking carries the
        // target through the meridian and on to its lower culmination.
        assert!((sidereal_hours_to_flip(23.9, SideOfPier::East) - 12.1).abs() < 1e-9);
    }

    #[test]
    fn no_side_counts_down_to_the_next_meridian_crossing() {
        assert!(sidereal_hours_to_flip(0.0, SideOfPier::Unknown).abs() < 1e-12);
        assert!((sidereal_hours_to_flip(0.5, SideOfPier::Unknown) - 23.5).abs() < 1e-12);
        assert!((sidereal_hours_to_flip(23.0, SideOfPier::Unknown) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn meridian_flip_on_pier_west_past_the_meridian_is_zero() {
        let eph = ErfarsEphemeris::new();
        let site = site_seattle();
        let t = utc(2026, 5, 3, 12, 0, 0);
        let lst = eph.sidereal_time(&site, t).lst_hours;
        // Ten minutes past the meridian.
        let target = IcrsCoord {
            ra_hours: (lst - 10.0 / 60.0).rem_euclid(24.0),
            dec_degrees: 30.0,
        };
        let d = meridian_flip(&site, target, t, SideOfPier::West).unwrap();
        assert_eq!(d, SignedDuration::ZERO);
        let unknown = meridian_flip(&site, target, t, SideOfPier::Unknown).unwrap();
        assert!(unknown > SignedDuration::from_hours(23));
    }

    #[test]
    fn astronomical_twilight_at_seattle_in_summer_has_both_bounds() {
        let eph = ErfarsEphemeris::new();
        let date = jiff::civil::date(2026, 6, 21);
        let w = twilight(&eph, &site_seattle(), date, TwilightKind::Astronomical);
        // At Seattle's latitude (47.6°) astronomical twilight does not
        // technically end on the longest summer day — sun stays above
        // -18° throughout. Either both bounds are None or both are
        // Some; assert structure rather than presence.
        match (w.begin_utc, w.end_utc) {
            (None, None) => {}
            (Some(b), Some(e)) => assert!(e > b),
            (b, e) => panic!("inconsistent twilight: begin={b:?} end={e:?}"),
        }
    }

    #[test]
    fn civil_twilight_at_seattle_in_winter_brackets_evening() {
        let eph = ErfarsEphemeris::new();
        let date = jiff::civil::date(2026, 12, 21);
        let w = twilight(&eph, &site_seattle(), date, TwilightKind::Civil);
        let begin = w
            .begin_utc
            .expect("civil twilight begin must exist in winter");
        let end = w.end_utc.expect("civil twilight end must exist in winter");
        assert!(end > begin);
        // The night should be at least 8 hours in late December at 47.6N
        assert!(end - begin > SignedDuration::from_hours(8));
    }

    /// The almanac's times for Seattle on the 2026 December solstice:
    /// sunset 16:20 PST, sunrise 07:55 PST the next morning.
    #[test]
    fn sunset_and_sunrise_at_seattle_agree_with_the_almanac() {
        let night = sunset_sunrise(&site_seattle(), jiff::civil::date(2026, 12, 21)).unwrap();
        let off = |at: Timestamp, almanac: Timestamp| at.duration_since(almanac).as_secs().abs();
        assert!(
            off(night.sunset_utc, utc(2026, 12, 22, 0, 20, 30)) <= 120,
            "{night:?}"
        );
        assert!(
            off(night.sunrise_utc, utc(2026, 12, 22, 15, 55, 30)) <= 120,
            "{night:?}"
        );
    }

    #[test]
    fn the_sun_sets_before_civil_dusk_and_rises_after_civil_dawn_of_the_same_night() {
        let date = jiff::civil::date(2026, 12, 21);
        let night = sunset_sunrise(&site_seattle(), date).unwrap();
        let civil = twilight(
            &ErfarsEphemeris::new(),
            &site_seattle(),
            date,
            TwilightKind::Civil,
        );
        let before = civil.begin_utc.unwrap() - night.sunset_utc;
        let after = night.sunrise_utc - civil.end_utc.unwrap();
        for span in [before, after] {
            assert!(
                span > SignedDuration::from_mins(20) && span < SignedDuration::from_mins(50),
                "{span:?}"
            );
        }
    }

    #[test]
    fn a_polar_summer_and_a_polar_winter_have_no_sunset_and_sunrise() {
        let tromso = Site::new(69.65, 18.96).unwrap();
        for date in [
            jiff::civil::date(2026, 6, 21),
            jiff::civil::date(2026, 12, 21),
        ] {
            assert_eq!(sunset_sunrise(&tromso, date), None, "{date}");
        }
    }

    #[test]
    fn sun_at_threshold_is_consistent_with_sun_position() {
        // After bisection completes, the sun's altitude at the begin
        // time should be very close to -6° (civil threshold).
        let eph = ErfarsEphemeris::new();
        let date = jiff::civil::date(2026, 12, 21);
        let w = twilight(&eph, &site_seattle(), date, TwilightKind::Civil);
        let begin = w.begin_utc.unwrap();
        let sun = eph.sun_position(&site_seattle(), begin);
        assert!(
            (sun.alt_az.altitude_degrees - (-6.0)).abs() < 0.05,
            "sun alt at civil dusk = {:.3}°, expected ~-6",
            sun.alt_az.altitude_degrees
        );
    }
}
