//! UTC instants and dates for the unit tests.

use jiff::{civil, tz::Offset, Timestamp};

/// The instant `year-month-day hour:minute:second` UTC.
pub fn utc(year: i16, month: i8, day: i8, hour: i8, minute: i8, second: i8) -> Timestamp {
    Offset::UTC
        .to_timestamp(civil::datetime(year, month, day, hour, minute, second, 0))
        .unwrap()
}
