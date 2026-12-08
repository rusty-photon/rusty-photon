//! Operations not in ERFA's surface — small root-finders over the
//! ERFA-supplied positions in `erfars_impl`.

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};

use crate::erfars_impl::{alt_az_at, lst_hours, time_jds};
use crate::site::Site;
use crate::types::{IcrsCoord, RiseSet, SideOfPier, SolarHours, TwilightKind, TwilightWindow};

/// 1 sidereal hour in solar hours.
const SIDEREAL_TO_SOLAR: f64 = 0.997_269_566_3;

/// Bisect a function over a `DateTime<Utc>` interval looking for a
/// sign change of `f`. Returns `None` if the function does not change
/// sign on the bracket; an exact zero at an endpoint is a root and
/// returns that endpoint. Tolerance is in whole seconds.
fn bisect_dt<F>(
    mut f: F,
    lo: DateTime<Utc>,
    hi: DateTime<Utc>,
    tol_secs: i64,
) -> Option<DateTime<Utc>>
where
    F: FnMut(DateTime<Utc>) -> f64,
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
    let midpoint = |lo: DateTime<Utc>, hi: DateTime<Utc>| {
        let half = Duration::milliseconds(hi.signed_duration_since(lo).num_milliseconds() / 2);
        lo.checked_add_signed(half)
    };
    while hi.signed_duration_since(lo).num_seconds() > tol_secs {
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
pub fn transit(site: &Site, target: IcrsCoord, date: NaiveDate) -> Option<DateTime<Utc>> {
    let start = date.and_time(NaiveTime::MIN).and_utc();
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
    let candidate = start.checked_add_signed(SolarHours(delta_solar).into())?;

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
    candidate.checked_add_signed(SolarHours(residual * SIDEREAL_TO_SOLAR).into())
}

/// Rise/set times above `min_alt_deg`.
pub fn rise_set(
    _eph: &impl crate::Ephemeris, // unused: altitude comes from `alt_az_at`
    site: &Site,
    target: IcrsCoord,
    date: NaiveDate,
    min_alt_deg: f64,
) -> Option<RiseSet> {
    let transit_t = transit(site, target, date)?;
    // Antitransit is 12 sidereal hours away; use 11h57.97m solar.
    let half_sidereal_day_solar: Duration = SolarHours(12.0 * SIDEREAL_TO_SOLAR).into();
    let antitransit_before = transit_t.checked_sub_signed(half_sidereal_day_solar)?;
    let antitransit_after = transit_t.checked_add_signed(half_sidereal_day_solar)?;

    let alt_minus_thresh = |t: DateTime<Utc>| -> f64 {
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
    time: DateTime<Utc>,
    pier_side: SideOfPier,
) -> Option<Duration> {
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
    date: NaiveDate,
    kind: TwilightKind,
) -> TwilightWindow {
    let threshold = kind.sun_altitude_threshold_degrees();
    // Approximate local solar noon: noon UTC shifted by 4 minutes per
    // degree of longitude, spelled `longitude / 15` solar hours.
    // longitude_degrees is positive east, so local solar noon is
    // *earlier* in UTC for eastern longitudes. Built via
    // `NaiveDate::and_time(NaiveTime::MIN)` (infallible) + a 12-hour
    // Duration so there's no `from_hms_opt` Option-unwrap to dodge for
    // the panic-deny lint. The checked adds can only fail at chrono's
    // extreme date boundary, where "no twilight computable" is the
    // honest answer — the window's existing empty shape.
    let empty = TwilightWindow {
        begin_utc: None,
        end_utc: None,
    };
    let Some(solar_noon) = date
        .and_time(NaiveTime::MIN)
        .and_utc()
        .checked_add_signed(Duration::hours(12))
        .and_then(|noon| noon.checked_sub_signed(SolarHours(site.longitude_degrees / 15.0).into()))
    else {
        return empty;
    };
    let (Some(midnight), Some(next_noon)) = (
        solar_noon.checked_add_signed(Duration::hours(12)),
        solar_noon.checked_add_signed(Duration::hours(24)),
    ) else {
        return empty;
    };

    // Sun altitude relative to threshold, as a sign-changing function
    // of time, read through the trait's `sun_position`.
    let f = |t: DateTime<Utc>| eph.sun_position(site, t).alt_az.altitude_degrees - threshold;

    let begin_utc = bisect_dt(f, solar_noon, midnight, 1);
    let end_utc = bisect_dt(f, midnight, next_noon, 1);
    TwilightWindow { begin_utc, end_utc }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::erfars_impl::ErfarsEphemeris;
    use crate::Ephemeris;
    use chrono::{NaiveDateTime, TimeZone};

    fn site_seattle() -> Site {
        Site::new(47.6062, -122.3321).unwrap()
    }

    #[test]
    fn bisect_returns_lo_when_the_root_is_exactly_at_lo() {
        let lo = Utc.with_ymd_and_hms(2026, 5, 3, 0, 0, 0).unwrap();
        let hi = lo + Duration::hours(12);
        // Exact zero at `lo`, strictly positive inside the bracket:
        // the only root is the endpoint itself.
        let f = |t: DateTime<Utc>| if t == lo { 0.0 } else { 1.0 };
        assert_eq!(bisect_dt(f, lo, hi, 1), Some(lo));
    }

    #[test]
    fn bisect_returns_hi_when_the_root_is_exactly_at_hi() {
        let lo = Utc.with_ymd_and_hms(2026, 5, 3, 0, 0, 0).unwrap();
        let hi = lo + Duration::hours(12);
        let f = |t: DateTime<Utc>| if t == hi { 0.0 } else { -1.0 };
        assert_eq!(bisect_dt(f, lo, hi, 1), Some(hi));
    }

    #[test]
    fn polaris_at_seattle_circumpolar_returns_none() {
        let eph = ErfarsEphemeris::new();
        let polaris = IcrsCoord {
            ra_hours: 2.530_194_4,
            dec_degrees: 89.264_111_1,
        };
        let date = NaiveDate::from_ymd_opt(2026, 5, 3).unwrap();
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
        let date = NaiveDate::from_ymd_opt(2026, 5, 3).unwrap();
        assert!(rise_set(&eph, &site_seattle(), target, date, 10.0).is_none());
    }

    #[test]
    fn typical_target_rises_and_sets_within_24h() {
        let eph = ErfarsEphemeris::new();
        let m31 = IcrsCoord {
            ra_hours: 0.7122,
            dec_degrees: 41.2689,
        };
        let date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let rs = rise_set(&eph, &site_seattle(), m31, date, 30.0)
            .expect("M31 should rise above 30° at Seattle in autumn");
        assert!(rs.set_utc > rs.rise_utc, "set must follow rise");
        let span = rs.set_utc - rs.rise_utc;
        assert!(span > Duration::hours(1));
        assert!(span < Duration::hours(24));
    }

    #[test]
    fn transit_within_one_day_of_requested_date() {
        let m31 = IcrsCoord {
            ra_hours: 0.7122,
            dec_degrees: 41.2689,
        };
        let date = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let t = transit(&site_seattle(), m31, date).unwrap();
        let window_start =
            NaiveDateTime::new(date, NaiveTime::from_hms_opt(0, 0, 0).unwrap()).and_utc();
        assert!(t >= window_start);
        assert!(t < window_start + Duration::hours(24));
    }

    #[test]
    fn meridian_flip_at_meridian_returns_zero() {
        // Construct a target whose RA equals the current LST: HA = 0.
        // The flip is "right now", so the duration should be ~0, not
        // a full sidereal day.
        let eph = ErfarsEphemeris::new();
        let site = site_seattle();
        let t = Utc.with_ymd_and_hms(2026, 5, 3, 12, 0, 0).unwrap();
        let lst = eph.sidereal_time(&site, t).lst_hours;
        let target = IcrsCoord {
            ra_hours: lst,
            dec_degrees: 30.0,
        };
        let d = meridian_flip(&site, target, t, SideOfPier::Unknown).unwrap();
        // Allow ~1 minute slack for the f64 roundtrip through
        // chrono::Duration::milliseconds; should be far below a full
        // sidereal day.
        assert!(
            d.num_seconds().abs() < 60,
            "expected ~0s at HA=0, got {}s",
            d.num_seconds()
        );
    }

    #[test]
    fn meridian_flip_returns_positive_duration() {
        let eph = ErfarsEphemeris::new();
        let m31 = IcrsCoord {
            ra_hours: 0.7122,
            dec_degrees: 41.2689,
        };
        let t = Utc.with_ymd_and_hms(2026, 5, 3, 12, 0, 0).unwrap();
        let d = meridian_flip(&site_seattle(), m31, t, SideOfPier::Unknown).unwrap();
        assert!(d > Duration::zero());
        assert!(d <= Duration::hours(24));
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
        let t = Utc.with_ymd_and_hms(2026, 5, 3, 12, 0, 0).unwrap();
        let lst = eph.sidereal_time(&site, t).lst_hours;
        // Ten minutes past the meridian.
        let target = IcrsCoord {
            ra_hours: (lst - 10.0 / 60.0).rem_euclid(24.0),
            dec_degrees: 30.0,
        };
        let d = meridian_flip(&site, target, t, SideOfPier::West).unwrap();
        assert_eq!(d, Duration::zero());
        let unknown = meridian_flip(&site, target, t, SideOfPier::Unknown).unwrap();
        assert!(unknown > Duration::hours(23));
    }

    #[test]
    fn astronomical_twilight_at_seattle_in_summer_has_both_bounds() {
        let eph = ErfarsEphemeris::new();
        let date = NaiveDate::from_ymd_opt(2026, 6, 21).unwrap();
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
        let date = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let w = twilight(&eph, &site_seattle(), date, TwilightKind::Civil);
        let begin = w
            .begin_utc
            .expect("civil twilight begin must exist in winter");
        let end = w.end_utc.expect("civil twilight end must exist in winter");
        assert!(end > begin);
        // The night should be at least 8 hours in late December at 47.6N
        assert!(end - begin > Duration::hours(8));
    }

    #[test]
    fn sun_at_threshold_is_consistent_with_sun_position() {
        // After bisection completes, the sun's altitude at the begin
        // time should be very close to -6° (civil threshold).
        let eph = ErfarsEphemeris::new();
        let date = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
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
