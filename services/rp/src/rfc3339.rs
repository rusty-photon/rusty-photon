//! The RFC 3339 form rp's planner answers and frame records carry.

use jiff::tz::Offset;
use jiff::Timestamp;

/// `at` with a `+00:00` offset and its fraction of a second in 0, 3, 6
/// or 9 digits, the fewest of those that hold it exactly
/// (`2026-05-03T22:00:00+00:00`, `…:13.412987+00:00`).
#[must_use]
pub fn utc(at: Timestamp) -> String {
    let nanos = at.subsec_nanosecond();
    let digits = if nanos == 0 {
        0
    } else if nanos % 1_000_000 == 0 {
        3
    } else if nanos % 1_000 == 0 {
        6
    } else {
        9
    };
    format!("{:.*}", digits, at.display_with_offset(Offset::UTC))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_fraction_takes_the_fewest_of_three_six_or_nine_digits() {
        let at = |text: &str| utc(text.parse().unwrap());
        assert_eq!(at("2026-05-03T22:00:00Z"), "2026-05-03T22:00:00+00:00");
        assert_eq!(
            at("2026-05-03T22:00:00.5Z"),
            "2026-05-03T22:00:00.500+00:00"
        );
        assert_eq!(
            at("2026-05-03T22:00:00.412Z"),
            "2026-05-03T22:00:00.412+00:00"
        );
        assert_eq!(
            at("2026-05-03T22:00:00.412987Z"),
            "2026-05-03T22:00:00.412987+00:00"
        );
        assert_eq!(
            at("2026-05-03T22:00:00.412987654Z"),
            "2026-05-03T22:00:00.412987654+00:00"
        );
        assert_eq!(at("2026-05-03T23:00:00+01:00"), "2026-05-03T22:00:00+00:00");
    }
}
