//! What a rig configures of a grade (docs/crates/rp-frame-grading.md
//! § What goes in).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A setting outside what it can be.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum SettingError {
    /// An extinction that is not a finite number of 0 or more.
    #[error("an extinction is a finite number of magnitudes per airmass, 0 or more, and not {0}")]
    Extinction(f64),
    /// A field step that is not a finite number above 0.
    #[error("a field step is a finite number of arcseconds above 0, and not {0}")]
    FieldStep(f64),
}

/// What a star loses for each airmass, in magnitudes.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Extinction(f64);

impl Extinction {
    /// The magnitudes per airmass.
    #[must_use]
    pub const fn magnitudes_per_airmass(self) -> f64 {
        self.0
    }

    /// What a flux measured at `airmass` is at the zenith.
    pub(crate) fn at_zenith(self, flux: f64, airmass: f64) -> f64 {
        flux * 10f64.powf(0.4 * self.0 * (airmass - 1.0))
    }
}

impl Default for Extinction {
    fn default() -> Self {
        Self(0.15)
    }
}

impl TryFrom<f64> for Extinction {
    type Error = SettingError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value >= 0.0 {
            Ok(Self(value))
        } else {
            Err(SettingError::Extinction(value))
        }
    }
}

impl From<Extinction> for f64 {
    fn from(value: Extinction) -> Self {
        value.0
    }
}

/// How far a field may move between two frames and still be the same
/// field, in arcseconds.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct FieldStep(f64);

impl FieldStep {
    /// The arcseconds.
    #[must_use]
    pub const fn arcseconds(self) -> f64 {
        self.0
    }
}

impl Default for FieldStep {
    fn default() -> Self {
        Self(30.0)
    }
}

impl TryFrom<f64> for FieldStep {
    type Error = SettingError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value > 0.0 {
            Ok(Self(value))
        } else {
            Err(SettingError::FieldStep(value))
        }
    }
}

impl From<FieldStep> for f64 {
    fn from(value: FieldStep) -> Self {
        value.0
    }
}

/// The settings of a grade.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// What a star loses for each airmass.
    #[serde(default)]
    pub extinction: Extinction,
    /// How far a field may move and still be the same field.
    #[serde(default)]
    pub field_step: FieldStep,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_the_plans() {
        let settings = Settings::default();
        assert_eq!(settings.extinction.magnitudes_per_airmass(), 0.15);
        assert_eq!(settings.field_step.arcseconds(), 30.0);
    }

    #[test]
    fn an_extinction_is_0_or_more() {
        assert_eq!(
            Extinction::try_from(0.0).unwrap().magnitudes_per_airmass(),
            0.0
        );
        assert_eq!(
            Extinction::try_from(-0.1).unwrap_err(),
            SettingError::Extinction(-0.1)
        );
        Extinction::try_from(f64::NAN).unwrap_err();
    }

    #[test]
    fn a_field_step_is_above_0() {
        assert_eq!(FieldStep::try_from(45.0).unwrap().arcseconds(), 45.0);
        assert_eq!(
            FieldStep::try_from(0.0).unwrap_err(),
            SettingError::FieldStep(0.0)
        );
        FieldStep::try_from(f64::INFINITY).unwrap_err();
    }

    #[test]
    fn settings_that_name_a_negative_extinction_do_not_parse() {
        let error = serde_json::from_str::<Settings>(r#"{"extinction": -1.0}"#).unwrap_err();
        assert!(error.to_string().contains("an extinction is"), "{error}");
    }

    #[test]
    fn settings_left_out_take_their_defaults() {
        let settings: Settings = serde_json::from_str(r#"{"field_step": 60.0}"#).unwrap();
        assert_eq!(settings.extinction, Extinction::default());
        assert_eq!(settings.field_step.arcseconds(), 60.0);
    }

    #[test]
    fn a_flux_at_the_zenith_is_its_own() {
        assert_eq!(Extinction::default().at_zenith(100.0, 1.0), 100.0);
    }

    #[test]
    fn a_flux_through_two_airmasses_is_brighter_at_the_zenith() {
        let at_zenith = Extinction::try_from(0.25).unwrap().at_zenith(100.0, 2.0);
        // 0.25 magnitudes: a factor of 10^0.1.
        assert!((at_zenith - 125.892_541).abs() < 1e-5, "{at_zenith}");
    }
}
