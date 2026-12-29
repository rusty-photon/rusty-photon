//! The publication and its camera table.

use std::fmt;

use jiff::Timestamp;
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

use crate::units::{Adu, Electrons, ElectronsPerAdu, UnitError};

/// Everything the exposure-model provider publishes to `rp`, one section
/// per kind of parameter.
///
/// A section a document lacks reads as empty and one a reader does not
/// know is ignored, so the provider and `rp` can know different sets of
/// sections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExposureModel {
    /// When the provider fitted what the document holds, RFC 3339.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub fitted_at: Timestamp,
    /// The camera table: what each measured mode of a camera collects.
    #[serde(default)]
    pub camera_modes: Vec<CameraMode>,
}

/// One camera at one readout mode, gain, offset and binning. Every figure
/// is per output pixel at the binning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CameraMode {
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    /// The driver's ASCOM `DriverVersion` when it was measured.
    pub driver_version: String,
    /// The readout mode's name; `null` for a camera without readout modes.
    #[serde(default)]
    pub readout_mode: Option<String>,
    /// `null` for a camera without a gain.
    #[serde(default)]
    pub gain: Option<i32>,
    /// `null` for a camera without an offset.
    #[serde(default)]
    pub offset: Option<i32>,
    /// The binning as `"AxB"`.
    pub binning: Binning,
    /// The level of a frame without light.
    pub bias_adu: Adu,
    pub conversion_gain_e_per_adu: ElectronsPerAdu,
    /// The noise of a frame without light, its fixed pattern included.
    pub read_noise_e: Electrons,
    /// The electrons a pixel takes before its response leaves the line.
    pub usable_well_e: Electrons,
    /// When the mode was measured, RFC 3339.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub measured_at: Timestamp,
}

/// The settings a [`CameraMode`] is looked up by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModeKey {
    pub readout_mode: Option<String>,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub binning: Binning,
}

/// `1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30`, leaving
/// out a setting the camera does not have.
impl fmt::Display for ModeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.binning)?;
        if let Some(mode) = &self.readout_mode {
            write!(f, ", readout mode {mode}")?;
        }
        if let Some(gain) = self.gain {
            write!(f, ", gain {gain}")?;
        }
        if let Some(offset) = self.offset {
            write!(f, ", offset {offset}")?;
        }
        Ok(())
    }
}

/// Why a document that parses is still not one to store.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("camera_modes[{index}] has a blank {field}")]
    Blank { index: usize, field: &'static str },
    #[error("camera_modes[{index}] repeats camera '{unique_id}' at {key}")]
    Repeated {
        index: usize,
        unique_id: String,
        key: ModeKey,
    },
}

impl CameraMode {
    /// The settings the entry is looked up by.
    #[must_use]
    pub fn key(&self) -> ModeKey {
        ModeKey {
            readout_mode: self.readout_mode.clone(),
            gain: self.gain,
            offset: self.offset,
            binning: self.binning,
        }
    }

    /// The level where the usable well ends.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the level is too large for a number.
    pub fn saturation_level(&self) -> Result<Adu, UnitError> {
        let well = self.conversion_gain_e_per_adu.adu(self.usable_well_e)?;
        Adu::try_from(self.bias_adu.get() + well.get())
    }
}

impl ExposureModel {
    /// Check what the types cannot: every camera entry names its camera
    /// and driver, and no two are for one camera and its settings.
    ///
    /// # Errors
    ///
    /// [`ModelError`] naming the first entry that fails.
    pub fn check(&self) -> Result<(), ModelError> {
        for (index, mode) in self.camera_modes.iter().enumerate() {
            for (field, value) in [
                ("unique_id", &mode.unique_id),
                ("driver_version", &mode.driver_version),
            ] {
                if value.trim().is_empty() {
                    return Err(ModelError::Blank { index, field });
                }
            }
            let key = mode.key();
            let repeated = self
                .camera_modes
                .iter()
                .take(index)
                .any(|earlier| earlier.unique_id == mode.unique_id && earlier.key() == key);
            if repeated {
                return Err(ModelError::Repeated {
                    index,
                    unique_id: mode.unique_id.clone(),
                    key,
                });
            }
        }
        Ok(())
    }

    /// The entry for the camera `unique_id` at `key`, whatever driver
    /// version it was measured with.
    #[must_use]
    pub fn camera_mode(&self, unique_id: &str, key: &ModeKey) -> Option<&CameraMode> {
        self.camera_modes
            .iter()
            .find(|mode| mode.unique_id == unique_id && mode.key() == *key)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn document() -> serde_json::Value {
        serde_json::json!({
            "fitted_at": "2026-12-28T17:42:10Z",
            "camera_modes": [{
                "unique_id": "cam-1",
                "driver_version": "0.1.0",
                "readout_mode": "High Gain Mode 16BIT",
                "gain": 56,
                "offset": 30,
                "binning": "1x1",
                "bias_adu": 500.0,
                "conversion_gain_e_per_adu": 0.5,
                "read_noise_e": 1.3,
                "usable_well_e": 20_000.0,
                "measured_at": "2026-12-28T17:20:03Z"
            }]
        })
    }

    fn model() -> ExposureModel {
        serde_json::from_value(document()).unwrap()
    }

    #[test]
    fn a_document_round_trips() {
        assert_eq!(serde_json::to_value(model()).unwrap(), document());
    }

    #[test]
    fn a_missing_section_is_empty_and_an_unknown_one_is_ignored() {
        let model: ExposureModel = serde_json::from_value(serde_json::json!({
            "fitted_at": "2026-12-28T17:42:10Z",
            "sky": [{ "filter": "Ha" }]
        }))
        .unwrap();
        assert_eq!(model.camera_modes, []);
        model.check().unwrap();
    }

    #[test]
    fn a_document_without_its_time_does_not_parse() {
        let err =
            serde_json::from_value::<ExposureModel>(serde_json::json!({ "camera_modes": [] }))
                .unwrap_err();
        assert!(err.to_string().contains("fitted_at"), "{err}");
    }

    #[test]
    fn an_entry_with_an_impossible_figure_does_not_parse() {
        let mut bad = document();
        bad["camera_modes"][0]["conversion_gain_e_per_adu"] = serde_json::json!(0.0);
        let err = serde_json::from_value::<ExposureModel>(bad).unwrap_err();
        assert!(err.to_string().contains("conversion gain"), "{err}");
    }

    #[test]
    fn the_usable_well_ends_at_its_level_above_the_bias() {
        let level = model().camera_modes[0].saturation_level().unwrap();
        assert_eq!(level.get(), 40_500.0);
    }

    #[test]
    fn a_blank_identity_is_refused_naming_the_entry() {
        let mut model = model();
        model.camera_modes[0].driver_version = " ".to_owned();
        assert_eq!(
            model.check().unwrap_err().to_string(),
            "camera_modes[0] has a blank driver_version"
        );
    }

    #[test]
    fn two_entries_for_one_camera_and_setting_are_refused() {
        let mut model = model();
        model.camera_modes.push(model.camera_modes[0].clone());
        assert_eq!(
            model.check().unwrap_err().to_string(),
            "camera_modes[1] repeats camera 'cam-1' at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30"
        );
    }

    #[test]
    fn two_cameras_may_share_a_setting() {
        let mut model = model();
        let mut other = model.camera_modes[0].clone();
        other.unique_id = "cam-2".to_owned();
        model.camera_modes.push(other);
        model.check().unwrap();
    }

    #[test]
    fn a_mode_is_found_by_every_one_of_its_settings() {
        let model = model();
        let key = model.camera_modes[0].key();
        assert!(model.camera_mode("cam-1", &key).is_some());
        assert!(model.camera_mode("cam-2", &key).is_none());
        for other in [
            ModeKey {
                readout_mode: None,
                ..key.clone()
            },
            ModeKey {
                gain: Some(0),
                ..key.clone()
            },
            ModeKey {
                offset: None,
                ..key.clone()
            },
            ModeKey {
                binning: Binning { x: 2, y: 2 },
                ..key
            },
        ] {
            assert!(model.camera_mode("cam-1", &other).is_none(), "{other}");
        }
    }
}
