//! Convenience-tool body helpers: `get_target_status` and
//! `get_meridian_status`.
//!
//! Each produces a JSON `Value` from typed
//! inputs through a derived `Serialize` projection — there is no
//! hand-built JSON here. (`get_next_target` has no helper at all: its
//! wire type is `super::decision::NextTargetRecommendation`, whose own
//! derived `Serialize` the tool body serializes directly.) The MCP tool
//! body in `crate::mcp` handles parameter parsing, equipment lookup,
//! deriving progress, and `CallToolResult` shaping.
//!
//! No progress view is built here: every progress surface emits the
//! per-goal rows `crate::mcp::built_in::targets::progress_rows` builds
//! from the on-disk scan (rp.md § Progress derivation), so there is one
//! definition of a target's progress rather than two shapes that could
//! drift.

use jiff::Timestamp;
use rp_ephemeris::{Ephemeris, ErfarsEphemeris, IcrsCoord, SideOfPier, Site};
use serde::Serialize;
use serde_json::Value;

use super::decision::signed_hour_angle;

/// The `get_target_status` result: sky position for one named target
/// plus the caller-supplied `progress` (the per-goal rows when the
/// name matches an active store target, `null` otherwise).
#[derive(Serialize)]
struct TargetStatusView<'a> {
    target_name: &'a str,
    altitude_degrees: f64,
    azimuth_degrees: f64,
    hour_angle_hours: f64,
    /// `null` when the target is circumpolar above `min_altitude` or
    /// never reaches it on the supplied date.
    time_to_set_seconds: Option<i64>,
    progress: Value,
}

/// Status of a single named target: alt, az, hour-angle, time-to-set,
/// plus the caller-supplied `progress` (passed through verbatim).
///
/// # Errors
///
/// Returns a message if the alt/az transform fails (invalid site or
/// target inputs); a missing rise/set solution is not an error — it
/// reports as a `null` time-to-set.
pub fn target_status_view(
    site: &Site,
    target: IcrsCoord,
    target_name: &str,
    now: Timestamp,
    min_altitude_degrees: f64,
    progress: Value,
) -> Result<Value, String> {
    let eph = ErfarsEphemeris::new();
    let aa = eph
        .alt_az(site, target, now)
        .map_err(|e| format!("alt/az transform failed: {e}"))?;
    let lst = eph.sidereal_time(site, now).lst_hours;
    let ha = signed_hour_angle(lst, target.ra_hours);

    // `rise_set` answers for transits within a single UTC date. A
    // target that was up at the start of the UTC day (transit happened
    // late on the previous calendar day) reports a `set_utc` that may
    // already be in the past for *today's* date — what the caller
    // actually wants is "the next set, possibly from yesterday's
    // visibility window". Try today; if its set is in the past or
    // missing, look at the previous UTC date too.
    let today = jiff::tz::Offset::UTC.to_datetime(now).date();
    let yesterday = today.yesterday().ok();
    let pick_set = |rs: Option<rp_ephemeris::RiseSet>| {
        rs.and_then(|r| {
            if r.set_utc > now {
                Some(r.set_utc.duration_since(now).as_secs())
            } else {
                None
            }
        })
    };
    let today_rs = eph.rise_set(site, target, today, min_altitude_degrees);
    let time_to_set_seconds = pick_set(today_rs).or_else(|| {
        yesterday.and_then(|d| pick_set(eph.rise_set(site, target, d, min_altitude_degrees)))
    });

    let view = TargetStatusView {
        target_name,
        altitude_degrees: aa.altitude_degrees,
        azimuth_degrees: aa.azimuth_degrees,
        hour_angle_hours: ha,
        time_to_set_seconds,
        progress,
    };
    Ok(serde_json::to_value(view).unwrap_or(Value::Null))
}

/// The `get_meridian_status` result: time-to-flip from the mount's
/// current pointing for the side it reports, the side of pier
/// (`SideOfPier`'s own kebab-case `Serialize` gives `"east"` / `"west"`
/// / `"unknown"`), and the Meridian Flip Watch's state.
#[derive(Serialize)]
struct MeridianStatusView {
    time_to_flip_seconds: Option<i64>,
    side_of_pier: SideOfPier,
    mount_ra_hours: f64,
    mount_dec_degrees: f64,
    crossing: bool,
    flip_state: Option<&'static str>,
    ack_by: Option<String>,
    last_flip: Option<crate::meridian_flip::LastFlip>,
}

/// Status of the meridian flip.
///
/// Time-to-flip from the mount's current pointing for the side it
/// reports, the side of pier, whether that pointing would cross the
/// meridian while it is acquired (`crossing`, bullet 5's rule, which the
/// tool applies), and the Meridian Flip Watch's state and last
/// acknowledged flip (`None` with the watch off).
#[must_use]
pub fn meridian_status_view(
    site: &Site,
    mount_ra_hours: f64,
    mount_dec_degrees: f64,
    now: Timestamp,
    pier_side: SideOfPier,
    crossing: bool,
    flip: Option<&crate::meridian_flip::FlipStatus>,
) -> Value {
    let eph = ErfarsEphemeris::new();
    let target = IcrsCoord {
        ra_hours: mount_ra_hours,
        dec_degrees: mount_dec_degrees,
    };
    let dur = eph.meridian_flip(site, target, now, pier_side);
    let ack_by = match flip.map(|status| &status.state) {
        Some(crate::meridian_flip::FlipState::Due { ack_by, .. }) => Some(format!("{ack_by:.0}")),
        _ => None,
    };
    let view = MeridianStatusView {
        time_to_flip_seconds: dur.map(|d| d.as_secs()),
        side_of_pier: pier_side,
        mount_ra_hours,
        mount_dec_degrees,
        crossing,
        flip_state: flip.map(|status| status.state.name()),
        ack_by,
        last_flip: flip.and_then(|status| status.last_flip.clone()),
    };
    serde_json::to_value(view).unwrap_or(Value::Null)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn site() -> Site {
        Site::new(47.6062, -122.3321).unwrap()
    }

    #[test]
    fn target_status_for_polaris_emits_expected_fields() {
        let polaris = IcrsCoord {
            ra_hours: 2.530_194_4,
            dec_degrees: 89.264_111_1,
        };
        let now = crate::test_time::utc(2026, 11, 1, 6, 0, 0);
        let v = target_status_view(&site(), polaris, "Polaris", now, 20.0, Value::Null).unwrap();
        assert_eq!(v["target_name"], "Polaris");
        assert!(v["altitude_degrees"].as_f64().is_some());
        assert!(v["azimuth_degrees"].as_f64().is_some());
        assert!(v["hour_angle_hours"].as_f64().is_some());
        // Polaris is circumpolar at Seattle, so time_to_set_seconds
        // is null.
        assert!(v["time_to_set_seconds"].is_null());
        // The progress argument passes through verbatim (null here —
        // Polaris is not a stored target).
        assert!(v["progress"].is_null());
    }

    #[test]
    fn meridian_status_view_includes_side_of_pier() {
        let now = crate::test_time::utc(2026, 11, 1, 6, 0, 0);
        let v = meridian_status_view(&site(), 12.0, 0.0, now, SideOfPier::East, true, None);
        assert_eq!(v["side_of_pier"], "east");
        assert_eq!(v["crossing"], true);
        assert!(v["time_to_flip_seconds"].as_i64().is_some());
        assert!(v["flip_state"].is_null());
        assert!(v["ack_by"].is_null());
        assert!(v["last_flip"].is_null());
    }

    #[test]
    fn meridian_status_view_reports_a_due_flip_and_its_deadline() {
        let now = crate::test_time::utc(2026, 11, 1, 6, 0, 0);
        let ack_by = crate::test_time::utc(2026, 11, 1, 6, 15, 0);
        let due = crate::meridian_flip::FlipStatus {
            state: crate::meridian_flip::FlipState::Due {
                side: crate::meridian_flip::Side::West,
                ack_by,
            },
            last_flip: None,
        };
        let v = meridian_status_view(&site(), 12.0, 0.0, now, SideOfPier::West, true, Some(&due));
        assert_eq!(v["flip_state"], "due");
        assert_eq!(v["ack_by"], "2026-11-01T06:15:00Z");
    }

    #[test]
    fn meridian_status_view_names_the_state_and_the_last_flip_without_a_deadline_when_not_due() {
        let now = crate::test_time::utc(2026, 11, 1, 6, 0, 0);
        let idle = crate::meridian_flip::FlipStatus {
            state: crate::meridian_flip::FlipState::Idle,
            last_flip: Some(crate::meridian_flip::LastFlip {
                operation_id: "op-3".to_owned(),
                outcome: crate::meridian_flip::Outcome::Complete,
            }),
        };
        let v = meridian_status_view(
            &site(),
            12.0,
            0.0,
            now,
            SideOfPier::East,
            false,
            Some(&idle),
        );
        assert_eq!(v["flip_state"], "idle");
        assert!(v["ack_by"].is_null());
        assert_eq!(
            v["last_flip"],
            serde_json::json!({ "operation_id": "op-3", "outcome": "complete" })
        );
    }
}
