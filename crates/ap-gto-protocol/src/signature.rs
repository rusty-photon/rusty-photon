//! The power-up signature: what an uninitialized controller reads.

use crate::units::Declination;

const POLE: i32 = 3_240_000;

/// True when `dec` is exactly +90° or −90°, in whatever precision it was
/// read.
///
/// [V2M] names right ascension 0 and declination 90 as an uninitialized
/// controller's reading. The predicate takes the declination alone, since
/// whether the right ascension stays 0 once such a controller's tracking
/// stops is not recorded, and either pole, since no southern controller's
/// reading is. It states the fact; how much a match weighs, and the margin
/// near the pole, are the service's: in [CMD]'s short format a declination
/// within 30″ of the pole reads `+90*00`.
#[must_use]
pub const fn is_power_up_signature(dec: Declination) -> bool {
    dec.deciarcseconds().unsigned_abs() == POLE.unsigned_abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_signature_at_either_pole() {
        assert!(is_power_up_signature(
            Declination::from_degrees(90.0).unwrap()
        ));
        assert!(is_power_up_signature(
            Declination::from_degrees(-90.0).unwrap()
        ));
    }

    #[test]
    fn test_signature_not_a_tenth_of_an_arcsecond_off() {
        let dec = Declination::from_deciarcseconds(POLE - 1).unwrap();
        assert!(!is_power_up_signature(dec));
    }

    #[test]
    fn test_signature_not_rig2_at_park_3() {
        // rig2's mount parked at Park 3 reads +89*59:59.0 (G7a).
        let dec = Declination::from_deciarcseconds(POLE - 10).unwrap();
        assert!(!is_power_up_signature(dec));
    }
}
