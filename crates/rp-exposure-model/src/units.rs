//! The units the figures are in. None converts to another implicitly, so
//! a level in ADU cannot be passed where electrons are meant.

use serde::{Deserialize, Serialize};

/// A figure that is not a number its unit can hold.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("{value} is not {unit}: {rule}")]
pub struct UnitError {
    value: f64,
    unit: &'static str,
    rule: &'static str,
}

const NOT_NEGATIVE: &str = "it must be finite and 0 or more";
const POSITIVE: &str = "it must be finite and above 0";

/// A level or a noise in the camera's own counts: finite, 0 or more.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(with = "f64")
)]
#[serde(into = "f64", try_from = "f64")]
pub struct Adu(f64);

/// A number of electrons in one output pixel, or a noise in electrons:
/// finite, 0 or more.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(with = "f64")
)]
#[serde(into = "f64", try_from = "f64")]
pub struct Electrons(f64);

/// A conversion gain, the electrons one ADU stands for: finite, above 0.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(with = "f64")
)]
#[serde(into = "f64", try_from = "f64")]
pub struct ElectronsPerAdu(f64);

impl TryFrom<f64> for Adu {
    type Error = UnitError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value >= 0.0 {
            Ok(Self(value))
        } else {
            Err(UnitError {
                value,
                unit: "a level in ADU",
                rule: NOT_NEGATIVE,
            })
        }
    }
}

impl TryFrom<f64> for Electrons {
    type Error = UnitError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value >= 0.0 {
            Ok(Self(value))
        } else {
            Err(UnitError {
                value,
                unit: "a number of electrons",
                rule: NOT_NEGATIVE,
            })
        }
    }
}

impl TryFrom<f64> for ElectronsPerAdu {
    type Error = UnitError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value > 0.0 {
            Ok(Self(value))
        } else {
            Err(UnitError {
                value,
                unit: "a conversion gain in electrons per ADU",
                rule: POSITIVE,
            })
        }
    }
}

impl From<Adu> for f64 {
    fn from(level: Adu) -> Self {
        level.0
    }
}

impl From<Electrons> for f64 {
    fn from(electrons: Electrons) -> Self {
        electrons.0
    }
}

impl From<ElectronsPerAdu> for f64 {
    fn from(gain: ElectronsPerAdu) -> Self {
        gain.0
    }
}

impl Adu {
    /// The level in ADU as a plain number.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl Electrons {
    /// The electrons as a plain number.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl ElectronsPerAdu {
    /// The electrons one ADU stands for, as a plain number.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }

    /// The electrons a level or a noise of `adu` stands for.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the product is too large for a number.
    pub fn electrons(self, adu: Adu) -> Result<Electrons, UnitError> {
        Electrons::try_from(adu.0 * self.0)
    }

    /// The level `electrons` reach.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the quotient is too large for a number.
    pub fn adu(self, electrons: Electrons) -> Result<Adu, UnitError> {
        Adu::try_from(electrons.0 / self.0)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_level_is_finite_and_not_negative() {
        assert_eq!(Adu::try_from(0.0).unwrap().get(), 0.0);
        for value in [-0.1, f64::NAN, f64::INFINITY] {
            Adu::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn electrons_are_finite_and_not_negative() {
        assert_eq!(Electrons::try_from(1.3).unwrap().get(), 1.3);
        for value in [-0.1, f64::NAN, f64::INFINITY] {
            Electrons::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn a_conversion_gain_is_above_zero() {
        assert_eq!(ElectronsPerAdu::try_from(0.337).unwrap().get(), 0.337);
        for value in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            ElectronsPerAdu::try_from(value).unwrap_err();
        }
    }

    #[test]
    fn a_refusal_names_the_unit_and_its_rule() {
        let err = ElectronsPerAdu::try_from(0.0).unwrap_err();
        assert_eq!(
            err.to_string(),
            "0 is not a conversion gain in electrons per ADU: it must be finite and above 0"
        );
    }

    #[test]
    fn electrons_and_adu_convert_through_the_gain() {
        let gain = ElectronsPerAdu::try_from(0.5).unwrap();
        let electrons = gain.electrons(Adu::try_from(300.0).unwrap()).unwrap();
        assert_eq!(electrons.get(), 150.0);
        assert_eq!(gain.adu(electrons).unwrap().get(), 300.0);
    }

    #[test]
    fn a_level_past_the_largest_number_is_refused() {
        let gain = ElectronsPerAdu::try_from(1e-300).unwrap();
        gain.adu(Electrons::try_from(1e300).unwrap()).unwrap_err();
        let gain = ElectronsPerAdu::try_from(1e300).unwrap();
        gain.electrons(Adu::try_from(1e300).unwrap()).unwrap_err();
    }

    #[test]
    fn a_unit_is_a_plain_number_on_the_wire() {
        let gain: ElectronsPerAdu = serde_json::from_str("0.337").unwrap();
        assert_eq!(serde_json::to_string(&gain).unwrap(), "0.337");
        serde_json::from_str::<ElectronsPerAdu>("0").unwrap_err();
        serde_json::from_str::<Electrons>("-1").unwrap_err();
    }
}
