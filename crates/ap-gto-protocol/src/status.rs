//! `:GOS#`, the status string, field by field.
//!
//! Every field keeps a character no source names as `Unrecognised`, so a
//! firmware that adds a value does not stop the driver reading its mount;
//! the predicates answer for it on the restrictive side.

use crate::command::ParkState;
use crate::error::FieldError;

/// A: the park state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParkStatus {
    /// `P`.
    Parked,
    /// `0`.
    Unparked,
    /// `1`: not parked, the servo's Auto-Park on.
    UnparkedAutoParkOn,
    Unrecognised(u8),
}

/// B: the RA tracking rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RaTracking {
    /// `0`.
    Lunar,
    /// `1`.
    Solar,
    /// `2`.
    Sidereal,
    /// `T` (INDIGO).
    King,
    /// `C`, or `c` (INDIGO); read it with `:Rr#`.
    Custom,
    /// `9`.
    Stopped,
    Unrecognised(u8),
}

/// C: the Dec tracking rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecTracking {
    /// `9`.
    NoMotion,
    /// `C`; read it with `:Rd#`.
    Custom,
    Unrecognised(u8),
}

/// D: whether a goto is in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlewState {
    /// `0`.
    NotSlewing,
    /// `S`.
    Slewing,
    Unrecognised(u8),
}

/// E: RA axis motion, by a move, a slew or the ST-4 port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RaMotion {
    /// `0`.
    None,
    /// `E`.
    East,
    /// `W`.
    West,
    Unrecognised(u8),
}

/// F: Dec axis motion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecMotion {
    /// `0`.
    None,
    /// `N`, counter-clockwise.
    North,
    /// `S`, clockwise.
    South,
    Unrecognised(u8),
}

/// G: the guide rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuideRate {
    /// `0`: 0.25×.
    Quarter,
    /// `1`: 0.5×.
    Half,
    /// `2`: 1.0×.
    One,
    Unrecognised(u8),
}

/// H: the centering rate, by the P02 table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CenteringRate {
    /// `0`: 12×.
    Times12,
    /// `1`: 64×.
    Times64,
    /// `2`: 200×.
    Times200,
    /// `3`: 400–600×.
    Times400To600,
    /// `4`: 600–1200×.
    Times600To1200,
    /// `5`: 0.25×.
    Quarter,
    /// `6`: 0.5×.
    Half,
    /// `7`: 1.0×.
    One,
    /// `C`; read it with `:Rc#`.
    Custom,
    Unrecognised(u8),
}

/// I: the slew rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlewRate {
    /// `0`: 600×.
    Times600,
    /// `1`: 900×.
    Times900,
    /// `2`: 1200×.
    Times1200,
    /// `C`; read it with `:Rs#`.
    Custom,
    Unrecognised(u8),
}

/// J: periodic error correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PemState {
    /// `O`.
    Off,
    /// `P`.
    Playback,
    /// `R`.
    Recording,
    /// `E`.
    Encoder,
    Unrecognised(u8),
}

/// A limit the mount reached, or its AE limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Limit {
    /// `N`: the counter-clockwise Dec limit.
    DecCounterClockwise,
    /// `S`: the clockwise Dec limit.
    DecClockwise,
    /// `E`: the east RA limit.
    RaEast,
    /// `W`: the west RA limit.
    RaWest,
}

/// K: the mount's condition, by the P02 letters; the GTOCP3's digits read as
/// the letters' meanings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MountCondition {
    /// `0`.
    Normal,
    /// `Z`, or the GTOCP3's `1`.
    Stalled,
    /// `Y`, or the GTOCP3's `2`.
    LowVoltage,
    /// `X`, or the GTOCP3's `4`.
    ServoFault,
    /// `N`, `S`, `E`, `W`.
    Limit(Limit),
    /// `z`: the kill function was issued.
    Killed,
    Unrecognised(u8),
}

/// L and M: whether a pair of hand-controller buttons is reversed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reversal {
    /// `0`.
    Normal,
    /// `1`.
    Reversed,
    Unrecognised(u8),
}

/// N: the button and slew rate table (P02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RateTable {
    /// `0`.
    Normal,
    /// `1`: about 75% slower.
    Slower75Percent,
    /// `2`: about 50% slower.
    Slower50Percent,
    /// `3`: the `Mach2GTO`'s high speed.
    Mach2GtoHighSpeed,
    Unrecognised(u8),
}

/// The characters past the fourteenth, verbatim, with no meaning attached:
/// no source explains them (rig2's VCP4-P02-17 answers `39`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Unpublished(String);

impl Unpublished {
    /// The characters as they came.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The `:GOS#` status string in its 13-character (GTOCP3 Rev T through
/// VCP4-P01-14), 14-character (P02) and longer forms, up to 32 characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StatusString {
    pub park: ParkStatus,
    pub ra_tracking: RaTracking,
    pub dec_tracking: DecTracking,
    pub slewing: SlewState,
    pub ra_motion: RaMotion,
    pub dec_motion: DecMotion,
    pub guide_rate: GuideRate,
    pub centering_rate: CenteringRate,
    pub slew_rate: SlewRate,
    pub pem: PemState,
    pub condition: MountCondition,
    pub ew_reversed: Reversal,
    pub ns_reversed: Reversal,
    /// `None` in a 13-character string.
    pub rate_table: Option<RateTable>,
    pub unpublished: Unpublished,
}

const FIELD: &str = "status string";

impl StatusString {
    /// The shortest form parsed; the GTOCP3 Rev S's 11 characters belong to a
    /// controller the gate refuses.
    pub const MIN_LEN: usize = 13;
    /// The longest form parsed.
    pub const MAX_LEN: usize = 32;

    /// Parses the string without its `#`: 13 to 32 printable ASCII
    /// characters, none of them `#`.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, FieldError> {
        if !(Self::MIN_LEN..=Self::MAX_LEN).contains(&text.len())
            || !text
                .iter()
                .all(|&b| (0x20..=0x7E).contains(&b) && b != b'#')
        {
            return Err(FieldError::Malformed(FIELD));
        }
        let Some((
            &[park_c, ra_tracking_c, dec_tracking_c, slewing_c, ra_motion_c, dec_motion_c, guide_c, centering_c, slew_rate_c, pem_c, condition_c, ew_c, ns_c],
            rest,
        )) = text.split_first_chunk::<13>()
        else {
            return Err(FieldError::Malformed(FIELD));
        };
        let (rate_table, unpublished) = match rest.split_first() {
            Some((&n, tail)) => (
                Some(rate_table(n)),
                Unpublished(String::from_utf8_lossy(tail).into_owned()),
            ),
            None => (None, Unpublished::default()),
        };
        Ok(Self {
            park: park(park_c),
            ra_tracking: ra_tracking(ra_tracking_c),
            dec_tracking: dec_tracking(dec_tracking_c),
            slewing: slewing(slewing_c),
            ra_motion: ra_motion(ra_motion_c),
            dec_motion: dec_motion(dec_motion_c),
            guide_rate: guide_rate(guide_c),
            centering_rate: centering_rate(centering_c),
            slew_rate: slew_rate(slew_rate_c),
            pem: pem(pem_c),
            condition: condition(condition_c),
            ew_reversed: reversal(ew_c),
            ns_reversed: reversal(ns_c),
            rate_table,
            unpublished,
        })
    }

    /// The park state the classification's `is_stop_class_on` takes:
    /// `Parked` for `P` and for an unrecognised A, so a status nobody can
    /// read is judged parked and is sent no quit.
    #[must_use]
    pub const fn park_state(&self) -> ParkState {
        match self.park {
            ParkStatus::Unparked | ParkStatus::UnparkedAutoParkOn => ParkState::Unparked,
            ParkStatus::Parked | ParkStatus::Unrecognised(_) => ParkState::Parked,
        }
    }

    /// True for every D but `0`, as INDI reads it: a character nobody named
    /// counts as a slew.
    #[must_use]
    pub const fn is_slewing(&self) -> bool {
        !matches!(self.slewing, SlewState::NotSlewing)
    }

    /// True for every E and F but `0`.
    #[must_use]
    pub const fn is_moving(&self) -> bool {
        !matches!(self.ra_motion, RaMotion::None) || !matches!(self.dec_motion, DecMotion::None)
    }

    /// True for every B but `9`.
    #[must_use]
    pub const fn is_tracking(&self) -> bool {
        !matches!(self.ra_tracking, RaTracking::Stopped)
    }

    /// The condition when it is not `Normal`.
    #[must_use]
    pub const fn fault(&self) -> Option<MountCondition> {
        match self.condition {
            MountCondition::Normal => None,
            other => Some(other),
        }
    }
}

const fn park(b: u8) -> ParkStatus {
    match b {
        b'P' => ParkStatus::Parked,
        b'0' => ParkStatus::Unparked,
        b'1' => ParkStatus::UnparkedAutoParkOn,
        other => ParkStatus::Unrecognised(other),
    }
}

const fn ra_tracking(b: u8) -> RaTracking {
    match b {
        b'0' => RaTracking::Lunar,
        b'1' => RaTracking::Solar,
        b'2' => RaTracking::Sidereal,
        b'T' => RaTracking::King,
        b'C' | b'c' => RaTracking::Custom,
        b'9' => RaTracking::Stopped,
        other => RaTracking::Unrecognised(other),
    }
}

const fn dec_tracking(b: u8) -> DecTracking {
    match b {
        b'9' => DecTracking::NoMotion,
        b'C' => DecTracking::Custom,
        other => DecTracking::Unrecognised(other),
    }
}

const fn slewing(b: u8) -> SlewState {
    match b {
        b'0' => SlewState::NotSlewing,
        b'S' => SlewState::Slewing,
        other => SlewState::Unrecognised(other),
    }
}

const fn ra_motion(b: u8) -> RaMotion {
    match b {
        b'0' => RaMotion::None,
        b'E' => RaMotion::East,
        b'W' => RaMotion::West,
        other => RaMotion::Unrecognised(other),
    }
}

const fn dec_motion(b: u8) -> DecMotion {
    match b {
        b'0' => DecMotion::None,
        b'N' => DecMotion::North,
        b'S' => DecMotion::South,
        other => DecMotion::Unrecognised(other),
    }
}

const fn guide_rate(b: u8) -> GuideRate {
    match b {
        b'0' => GuideRate::Quarter,
        b'1' => GuideRate::Half,
        b'2' => GuideRate::One,
        other => GuideRate::Unrecognised(other),
    }
}

const fn centering_rate(b: u8) -> CenteringRate {
    match b {
        b'0' => CenteringRate::Times12,
        b'1' => CenteringRate::Times64,
        b'2' => CenteringRate::Times200,
        b'3' => CenteringRate::Times400To600,
        b'4' => CenteringRate::Times600To1200,
        b'5' => CenteringRate::Quarter,
        b'6' => CenteringRate::Half,
        b'7' => CenteringRate::One,
        b'C' => CenteringRate::Custom,
        other => CenteringRate::Unrecognised(other),
    }
}

const fn slew_rate(b: u8) -> SlewRate {
    match b {
        b'0' => SlewRate::Times600,
        b'1' => SlewRate::Times900,
        b'2' => SlewRate::Times1200,
        b'C' => SlewRate::Custom,
        other => SlewRate::Unrecognised(other),
    }
}

const fn pem(b: u8) -> PemState {
    match b {
        b'O' => PemState::Off,
        b'P' => PemState::Playback,
        b'R' => PemState::Recording,
        b'E' => PemState::Encoder,
        other => PemState::Unrecognised(other),
    }
}

const fn condition(b: u8) -> MountCondition {
    match b {
        b'0' => MountCondition::Normal,
        b'Z' | b'1' => MountCondition::Stalled,
        b'Y' | b'2' => MountCondition::LowVoltage,
        b'X' | b'4' => MountCondition::ServoFault,
        b'N' => MountCondition::Limit(Limit::DecCounterClockwise),
        b'S' => MountCondition::Limit(Limit::DecClockwise),
        b'E' => MountCondition::Limit(Limit::RaEast),
        b'W' => MountCondition::Limit(Limit::RaWest),
        b'z' => MountCondition::Killed,
        other => MountCondition::Unrecognised(other),
    }
}

const fn reversal(b: u8) -> Reversal {
    match b {
        b'0' => Reversal::Normal,
        b'1' => Reversal::Reversed,
        other => Reversal::Unrecognised(other),
    }
}

const fn rate_table(b: u8) -> RateTable {
    match b {
        b'0' => RateTable::Normal,
        b'1' => RateTable::Slower75Percent,
        b'2' => RateTable::Slower50Percent,
        b'3' => RateTable::Mach2GtoHighSpeed,
        other => RateTable::Unrecognised(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_status_rig2_parked() {
        let s = StatusString::parse(b"P99000261P000039").unwrap();
        assert_eq!(s.park, ParkStatus::Parked);
        assert_eq!(s.ra_tracking, RaTracking::Stopped);
        assert_eq!(s.dec_tracking, DecTracking::NoMotion);
        assert_eq!(s.slewing, SlewState::NotSlewing);
        assert_eq!(s.ra_motion, RaMotion::None);
        assert_eq!(s.dec_motion, DecMotion::None);
        assert_eq!(s.guide_rate, GuideRate::One);
        assert_eq!(s.centering_rate, CenteringRate::Half);
        assert_eq!(s.slew_rate, SlewRate::Times900);
        assert_eq!(s.pem, PemState::Playback);
        assert_eq!(s.condition, MountCondition::Normal);
        assert_eq!(s.ew_reversed, Reversal::Normal);
        assert_eq!(s.ns_reversed, Reversal::Normal);
        assert_eq!(s.rate_table, Some(RateTable::Normal));
        assert_eq!(s.unpublished.as_str(), "39");
        assert_eq!(s.park_state(), ParkState::Parked);
        assert!(!s.is_slewing());
        assert!(!s.is_moving());
        assert!(!s.is_tracking());
        assert_eq!(s.fault(), None);
    }

    #[test]
    fn test_status_thirteen_characters_has_no_rate_table() {
        let s = StatusString::parse(b"0200002120000").unwrap();
        assert_eq!(s.rate_table, None);
        assert_eq!(s.unpublished.as_str(), "");
        assert_eq!(s.park_state(), ParkState::Unparked);
        assert!(s.is_tracking());
    }

    #[test]
    fn test_status_refuses_twelve_characters() {
        assert_eq!(
            StatusString::parse(b"P99000261P00").unwrap_err(),
            FieldError::Malformed(FIELD)
        );
    }

    #[test]
    fn test_status_refuses_thirty_three_characters() {
        StatusString::parse(&[b'0'; 33]).unwrap_err();
    }

    #[test]
    fn test_status_refuses_line_feed() {
        StatusString::parse(b"P99000261P00003\n").unwrap_err();
    }

    #[test]
    fn test_status_unrecognised_park_is_parked() {
        let s = StatusString::parse(b"Q99000261P0000").unwrap();
        assert_eq!(s.park, ParkStatus::Unrecognised(b'Q'));
        assert_eq!(s.park_state(), ParkState::Parked);
    }

    #[test]
    fn test_status_auto_park_on_is_unparked() {
        let s = StatusString::parse(b"129000261P0000").unwrap();
        assert_eq!(s.park, ParkStatus::UnparkedAutoParkOn);
        assert_eq!(s.park_state(), ParkState::Unparked);
    }

    #[test]
    fn test_status_unrecognised_slew_character_counts_as_slewing() {
        let s = StatusString::parse(b"029Q00261P0000").unwrap();
        assert!(s.is_slewing());
    }

    #[test]
    fn test_status_slewing_and_moving() {
        let s = StatusString::parse(b"029SWN261P0000").unwrap();
        assert_eq!(s.slewing, SlewState::Slewing);
        assert_eq!(s.ra_motion, RaMotion::West);
        assert_eq!(s.dec_motion, DecMotion::North);
        assert!(s.is_slewing());
        assert!(s.is_moving());
    }

    #[test]
    fn test_status_gtocp3_digit_faults_read_as_letters() {
        let digit = StatusString::parse(b"029000261P100").unwrap();
        let letter = StatusString::parse(b"029000261PZ00").unwrap();
        assert_eq!(digit.condition, MountCondition::Stalled);
        assert_eq!(letter.condition, MountCondition::Stalled);
        assert_eq!(
            StatusString::parse(b"029000261P200").unwrap().condition,
            MountCondition::LowVoltage
        );
        assert_eq!(
            StatusString::parse(b"029000261P400").unwrap().condition,
            MountCondition::ServoFault
        );
    }

    #[test]
    fn test_status_limits_and_kill() {
        let s = StatusString::parse(b"029000261PW00").unwrap();
        assert_eq!(s.fault(), Some(MountCondition::Limit(Limit::RaWest)));
        let s = StatusString::parse(b"029000261Pz00").unwrap();
        assert_eq!(s.fault(), Some(MountCondition::Killed));
    }

    #[test]
    fn test_status_king_and_custom_rates() {
        assert_eq!(
            StatusString::parse(b"0T9000261P0000").unwrap().ra_tracking,
            RaTracking::King
        );
        assert_eq!(
            StatusString::parse(b"0cC00026CP0000").unwrap().ra_tracking,
            RaTracking::Custom
        );
    }
}
