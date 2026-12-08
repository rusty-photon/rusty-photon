//! The power-up signature: what an uninitialized controller reads.

use crate::units::{DateReading, Declination};

const POLE: i32 = 3_240_000;

/// True when the controller reads as uninitialized: its declination is
/// exactly +90° or −90°, in whatever precision it was read, **or** its date
/// reads not set (`0/0/0`, or `1/1/0`).
///
/// rig2's VCP4-P02-22, powered up and not yet initialized (APCC's log,
/// 2026-11-29), answers `:GD#` with `+90*00:00#` and, until a date is
/// written, `:GC#` with `0/0/0#`; the AP1100's VCP4-P02-08 in the same
/// state (read over serial and TCP, 2026-12-08) answers `+90*00:00#` and
/// `1/1/0#`; [V2M] names right ascension 0 and declination 90. Either half
/// alone decides, since the date stays unset only until the first `:SC` and
/// the declination stays at the pole only until the first sync or slew. The
/// right ascension is not consulted,
/// since whether it stays 0 once such a controller's tracking stops is not
/// recorded, and either pole counts, since no southern controller's reading
/// is. It states the fact; how much a match weighs, and the margin near the
/// pole, are the service's: in [CMD]'s short format a declination within
/// 30″ of the pole reads `+90*00`.
#[must_use]
pub const fn is_power_up_signature(dec: Declination, date: DateReading) -> bool {
    dec.deciarcseconds().unsigned_abs() == POLE.unsigned_abs() || date.is_not_set()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::CalendarDate;

    fn set() -> DateReading {
        DateReading::Set(CalendarDate::from_ymd(2026, 11, 29).unwrap())
    }

    #[test]
    fn test_signature_at_either_pole_with_a_date() {
        assert!(is_power_up_signature(
            Declination::from_degrees(90.0).unwrap(),
            set()
        ));
        assert!(is_power_up_signature(
            Declination::from_degrees(-90.0).unwrap(),
            set()
        ));
    }

    #[test]
    fn test_signature_date_not_set_alone() {
        let dec = Declination::from_degrees(45.0).unwrap();
        assert!(is_power_up_signature(dec, DateReading::NotSet));
    }

    #[test]
    fn test_signature_not_a_tenth_of_an_arcsecond_off() {
        let dec = Declination::from_deciarcseconds(POLE - 1).unwrap();
        assert!(!is_power_up_signature(dec, set()));
    }

    #[test]
    fn test_signature_not_rig2_at_park_3() {
        // rig2's mount parked at Park 3 reads +89*59:59.0 (G7a).
        let dec = Declination::from_deciarcseconds(POLE - 10).unwrap();
        assert!(!is_power_up_signature(dec, set()));
    }
}
