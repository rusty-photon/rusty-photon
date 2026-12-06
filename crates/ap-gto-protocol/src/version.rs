//! `:V#`: the controller and its firmware, and the gate that serves only the
//! P02 line of the GTOCP4, 5 and 6.
//!
//! Parsing and support are apart: [`ControllerVersion`] parses every reply
//! the controllers send, so the service can report what it met, and
//! [`SupportedController`] can be built only for a served controller, so a
//! connect that holds one has passed the gate.

use std::fmt;

use crate::error::FieldError;
use crate::sexagesimal::Cursor;

const FIELD: &str = "controller version";

/// A GTOCP3 ROM chip revision: a letter and an optional digit (`V2`, `S1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChipLetter {
    letter: u8,
    digit: Option<u8>,
}

impl ChipLetter {
    /// The revision letter.
    #[must_use]
    pub fn letter(self) -> char {
        char::from(self.letter)
    }

    /// The digit after the letter, if any.
    #[must_use]
    pub const fn digit(self) -> Option<u8> {
        self.digit
    }
}

impl fmt::Display for ChipLetter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.letter())?;
        if let Some(digit) = self.digit {
            write!(f, "{digit}")?;
        }
        Ok(())
    }
}

/// What `:V#` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControllerVersion {
    /// `VCPg-Pll-rr`: "VCP4-P02-17" is generation 4, line 2, revision 17.
    Vcp {
        generation: u8,
        line: u8,
        revision: u8,
    },
    /// A GTOCP3's chip revision.
    ChipRevision(ChipLetter),
}

impl ControllerVersion {
    /// Parses the reply without its `#`.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, FieldError> {
        if let Some(rest) = text.strip_prefix(b"VCP") {
            let mut c = Cursor::new(rest, FIELD);
            let generation = c.exact_digits(1)?;
            c.expect(b'-')?;
            c.expect(b'P')?;
            let line = c.exact_digits(2)?;
            c.expect(b'-')?;
            let revision = c.exact_digits(2)?;
            c.end()?;
            let byte = |v: u32| u8::try_from(v).map_err(|_| FieldError::Malformed(FIELD));
            return Ok(Self::Vcp {
                generation: byte(generation)?,
                line: byte(line)?,
                revision: byte(revision)?,
            });
        }
        match text {
            [letter] if letter.is_ascii_uppercase() => Ok(Self::ChipRevision(ChipLetter {
                letter: *letter,
                digit: None,
            })),
            [letter, digit] if letter.is_ascii_uppercase() && digit.is_ascii_digit() => {
                Ok(Self::ChipRevision(ChipLetter {
                    letter: *letter,
                    digit: char::from(*digit)
                        .to_digit(10)
                        .and_then(|d| u8::try_from(d).ok()),
                }))
            }
            _ => Err(FieldError::Malformed(FIELD)),
        }
    }
}

impl fmt::Display for ControllerVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vcp {
                generation,
                line,
                revision,
            } => write!(f, "VCP{generation}-P{line:02}-{revision:02}"),
            Self::ChipRevision(chip) => write!(f, "{chip}"),
        }
    }
}

/// The generation of a served controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Generation {
    Gtocp4,
    Gtocp5,
    Gtocp6,
}

/// A controller the driver serves: a GTOCP4, 5 or 6 on the P02 line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SupportedController {
    generation: Generation,
    revision: u8,
}

impl SupportedController {
    /// The controller's generation.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    /// The `yy` of `P02-yy`.
    #[must_use]
    pub const fn revision(&self) -> u8 {
        self.revision
    }

    /// P02-19 or later, which fixes the timer's unintended parks and the
    /// HTTP interface's hang ([FW]).
    #[must_use]
    pub const fn has_park_timer_fixes(&self) -> bool {
        self.revision >= 19
    }
}

/// Why a controller is not served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Unsupported {
    /// A `VCP` controller on a line other than P02: the GTOCP4's P01 line,
    /// which ends at P01-14.
    #[error("firmware line P{line:02} (revision {revision:02}); only the P02 line is served")]
    Line { line: u8, revision: u8 },
    /// A `VCP` generation other than 4, 5 or 6.
    #[error("controller generation VCP{0}; only the GTOCP4, 5 and 6 are served")]
    Generation(u8),
    /// A GTOCP3.
    #[error("GTOCP3 chip revision {0}; the GTOCP3 is not served")]
    Chip(ChipLetter),
}

impl TryFrom<ControllerVersion> for SupportedController {
    type Error = Unsupported;

    fn try_from(version: ControllerVersion) -> Result<Self, Unsupported> {
        match version {
            ControllerVersion::ChipRevision(chip) => Err(Unsupported::Chip(chip)),
            ControllerVersion::Vcp {
                generation,
                line,
                revision,
            } => {
                let generation = match generation {
                    4 => Generation::Gtocp4,
                    5 => Generation::Gtocp5,
                    6 => Generation::Gtocp6,
                    other => return Err(Unsupported::Generation(other)),
                };
                if line != 2 {
                    return Err(Unsupported::Line { line, revision });
                }
                Ok(Self {
                    generation,
                    revision,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rig2's controller, as the AP V2 driver logs it at connect
    /// (docs/validation/2026-11-27-mount-bridge-mach1-gto-rig2/driver-connect.txt,
    /// "Firmware=VCP4-P02-17"): the driver's decoding of the reply, not a raw
    /// capture, so a unit-test literal and not a fixture line.
    const RIG2_VERSION: &[u8] = b"VCP4-P02-17";

    #[test]
    fn test_version_parses_rig2() {
        let version = ControllerVersion::parse(RIG2_VERSION).unwrap();
        assert_eq!(
            version,
            ControllerVersion::Vcp {
                generation: 4,
                line: 2,
                revision: 17
            }
        );
        assert_eq!(version.to_string(), "VCP4-P02-17");
    }

    #[test]
    fn test_version_rig2_is_supported_without_park_timer_fixes() {
        let version = ControllerVersion::parse(RIG2_VERSION).unwrap();
        let supported = SupportedController::try_from(version).unwrap();
        assert_eq!(supported.generation(), Generation::Gtocp4);
        assert_eq!(supported.revision(), 17);
        assert!(!supported.has_park_timer_fixes());
    }

    #[test]
    fn test_version_p02_19_has_park_timer_fixes() {
        let version = ControllerVersion::parse(b"VCP5-P02-19").unwrap();
        let supported = SupportedController::try_from(version).unwrap();
        assert_eq!(supported.generation(), Generation::Gtocp5);
        assert!(supported.has_park_timer_fixes());
    }

    #[test]
    fn test_version_gtocp6_is_supported() {
        let version = ControllerVersion::parse(b"VCP6-P02-22").unwrap();
        assert_eq!(
            SupportedController::try_from(version).unwrap().generation(),
            Generation::Gtocp6
        );
    }

    #[test]
    fn test_version_p01_line_is_refused() {
        let version = ControllerVersion::parse(b"VCP4-P01-14").unwrap();
        assert_eq!(
            SupportedController::try_from(version).unwrap_err(),
            Unsupported::Line {
                line: 1,
                revision: 14
            }
        );
    }

    #[test]
    fn test_version_other_generation_is_refused() {
        let version = ControllerVersion::parse(b"VCP3-P02-01").unwrap();
        assert_eq!(
            SupportedController::try_from(version).unwrap_err(),
            Unsupported::Generation(3)
        );
    }

    #[test]
    fn test_version_gtocp3_chip_is_parsed_and_refused() {
        let version = ControllerVersion::parse(b"V2").unwrap();
        assert_eq!(version.to_string(), "V2");
        let err = SupportedController::try_from(version).unwrap_err();
        assert!(
            matches!(err, Unsupported::Chip(chip) if chip.letter() == 'V' && chip.digit() == Some(2))
        );
        let version = ControllerVersion::parse(b"S").unwrap();
        assert_eq!(version.to_string(), "S");
    }

    #[test]
    fn test_version_refuses_garbage() {
        ControllerVersion::parse(b"VCP4-P2-17").unwrap_err();
        ControllerVersion::parse(b"v2").unwrap_err();
        ControllerVersion::parse(b"").unwrap_err();
        ControllerVersion::parse(b"VCP4-P02-17x").unwrap_err();
    }
}
