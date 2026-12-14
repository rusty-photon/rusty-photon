//! The night's clock: dusk and dawn from `rp`'s civil twilight and the
//! configured offsets (design § Night Schedule → A night).

use jiff::tz::Offset;
use jiff::{Span, Timestamp};
use serde_json::Value;

use super::config::SignedDuration;
use jiff::civil::Date;

/// One night's dusk and dawn, offsets applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightWindow {
    /// The date `get_twilight` reads the night for.
    pub night: Date,
    pub dusk: Timestamp,
    pub dawn: Timestamp,
}

/// A night's two civil-twilight ends: the evening end, then the morning
/// end.
pub type CivilEnds = (Timestamp, Timestamp);

/// The two ends of a `get_twilight` answer: the evening end
/// (`begin_utc`) and the morning end (`end_utc`). `None` when the window
/// lacks either, at a site with no civil darkness that night.
///
/// # Errors
///
/// A message when the answer carries no such fields or a time that does
/// not parse.
pub fn civil_ends(answer: &Value) -> Result<Option<CivilEnds>, String> {
    let end = |key: &str| -> Result<Option<Timestamp>, String> {
        match answer.get(key) {
            Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => text
                .parse()
                .map(Some)
                .map_err(|e| format!("get_twilight's {key} `{text}` is not a time: {e}")),
            _ => Err(format!("get_twilight answered without {key}: {answer}")),
        }
    };
    Ok(end("begin_utc")?.zip(end("end_utc")?))
}

/// The night's window: dusk and dawn are the civil ends plus their
/// offsets. `None` only past jiff's range of years -9999 to 9999.
#[must_use]
pub fn window(
    night: Date,
    (evening, morning): CivilEnds,
    dusk_offset: SignedDuration,
    dawn_offset: SignedDuration,
) -> Option<NightWindow> {
    Some(NightWindow {
        night,
        dusk: evening.checked_add(dusk_offset.0).ok()?,
        dawn: morning.checked_add(dawn_offset.0).ok()?,
    })
}

/// The nights to read for `now`, earliest first.
///
/// A night's window lies
/// between the local noons either side of it, at most half a day from
/// the date's UTC midnight at any longitude, and the offsets move each
/// end by at most 6 h, so the night whose dawn is the first still ahead
/// is among these five.
#[must_use]
pub fn candidate_nights(now: Timestamp) -> Vec<Date> {
    let today = Offset::UTC.to_datetime(now).date();
    let Ok(first) = today.checked_sub(Span::new().days(2)) else {
        return Vec::new();
    };
    first.series(Span::new().days(1)).take(5).collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::test_time::utc;
    use serde_json::json;

    #[test]
    fn the_civil_ends_read_from_the_answer() {
        let ends = civil_ends(&json!({
            "kind": "civil",
            "begin_utc": "2026-11-24T01:28:00+00:00",
            "end_utc": "2026-11-24T14:31:00+00:00"
        }))
        .unwrap();
        assert_eq!(
            ends,
            Some((utc(2026, 11, 24, 1, 28, 0), utc(2026, 11, 24, 14, 31, 0)))
        );
    }

    #[test]
    fn a_window_lacking_an_end_reads_as_none() {
        let ends = civil_ends(&json!({ "kind": "civil", "begin_utc": null,
                                       "end_utc": "2026-06-21T02:00:00+00:00" }))
        .unwrap();
        assert_eq!(ends, None);
    }

    #[test]
    fn an_answer_without_the_fields_is_an_error() {
        let err = civil_ends(&json!({ "kind": "civil" })).unwrap_err();
        assert!(err.contains("begin_utc"), "{err}");
        let err = civil_ends(&json!({ "begin_utc": "soon", "end_utc": null })).unwrap_err();
        assert!(err.contains("soon"), "{err}");
    }

    #[test]
    fn the_offsets_move_dusk_and_dawn() {
        let night = jiff::civil::date(2026, 11, 23);
        let evening = utc(2026, 11, 24, 1, 28, 0);
        let morning = utc(2026, 11, 24, 14, 31, 0);
        let w = window(
            night,
            (evening, morning),
            SignedDuration(jiff::SignedDuration::from_mins(-30)),
            SignedDuration(jiff::SignedDuration::from_mins(10)),
        )
        .unwrap();
        assert_eq!(w.night, night);
        assert_eq!(w.dusk, evening - jiff::SignedDuration::from_mins(30));
        assert_eq!(w.dawn, morning + jiff::SignedDuration::from_mins(10));
    }

    #[test]
    fn five_nights_around_now_are_read() {
        let now = utc(2026, 11, 24, 3, 0, 0);
        let nights: Vec<String> = candidate_nights(now)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            nights,
            [
                "2026-11-22",
                "2026-11-23",
                "2026-11-24",
                "2026-11-25",
                "2026-11-26"
            ]
        );
    }
}
