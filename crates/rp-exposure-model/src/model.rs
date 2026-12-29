//! The publication, its camera table and what makes it valid.

use std::fmt;

use jiff::Timestamp;
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

use crate::sections::{
    DarkLevel, DarkLevelBasis, FilterSky, HighlightBasis, NearestDarkLevel, TargetDarkLevel,
    TargetHighlight, TypicalDarkLevel,
};
use crate::units::{Adu, Electrons, ElectronsPerAdu, ElectronsPerSecond, UnitError};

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
    /// The sky model of each filter of a camera.
    #[serde(default)]
    pub sky_filters: Vec<FilterSky>,
    /// The dark level a filter and mode has over the targets measured.
    #[serde(default)]
    pub typical_dark_levels: Vec<TypicalDarkLevel>,
    /// The dark level of each target in a filter and mode.
    #[serde(default)]
    pub target_dark_levels: Vec<TargetDarkLevel>,
    /// How bright each target's brightest region is in a filter and mode.
    #[serde(default)]
    pub target_highlights: Vec<TargetHighlight>,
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

/// The settings a [`CameraMode`] and a dark level are looked up by.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ModeKey {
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
    #[error("{section}[{index}] has a blank {field}")]
    Blank {
        section: &'static str,
        index: usize,
        field: &'static str,
    },
    #[error("camera_modes[{index}] repeats camera '{unique_id}' at {key}")]
    Repeated {
        index: usize,
        unique_id: String,
        key: ModeKey,
    },
    #[error("{section}[{index}] repeats {what}")]
    RepeatedSky {
        section: &'static str,
        index: usize,
        what: String,
    },
    #[error(
        "{section}[{index}] is of {} of camera '{unique_id}', which has no sky_filters entry",
        filter_name(filter.as_deref())
    )]
    NoFilterSky {
        section: &'static str,
        index: usize,
        unique_id: String,
        filter: Option<String>,
    },
}

/// `filter 'Ha'`, and what stands for it on a train without a wheel.
pub fn filter_name(filter: Option<&str>) -> String {
    filter.map_or_else(
        || "the train without a filter".to_owned(),
        |filter| format!("filter '{filter}'"),
    )
}

/// Refuse the first of `fields` that is blank.
fn named(
    section: &'static str,
    index: usize,
    fields: &[(&'static str, Option<&str>)],
) -> Result<(), ModelError> {
    match fields
        .iter()
        .find(|(_, value)| value.is_some_and(|value| value.trim().is_empty()))
    {
        Some((field, _)) => Err(ModelError::Blank {
            section,
            index,
            field,
        }),
        None => Ok(()),
    }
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
    /// Check what the types cannot: every entry names what it is of, no two
    /// are of one thing, and every dark level is in a filter whose sky the
    /// document holds.
    ///
    /// # Errors
    ///
    /// [`ModelError`] naming the first entry that fails.
    pub fn check(&self) -> Result<(), ModelError> {
        for (index, mode) in self.camera_modes.iter().enumerate() {
            named(
                "camera_modes",
                index,
                &[
                    ("unique_id", Some(&mode.unique_id)),
                    ("driver_version", Some(&mode.driver_version)),
                ],
            )?;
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
        self.check_filters()?;
        self.check_typical_levels()?;
        self.check_target_levels()?;
        self.check_highlights()
    }

    fn check_filters(&self) -> Result<(), ModelError> {
        const SECTION: &str = "sky_filters";
        for (index, sky) in self.sky_filters.iter().enumerate() {
            let filter = sky.filter.as_deref();
            named(
                SECTION,
                index,
                &[("unique_id", Some(&sky.unique_id)), ("filter", filter)],
            )?;
            let is_same = |earlier: &FilterSky| {
                earlier.unique_id == sky.unique_id && earlier.filter == sky.filter
            };
            if self.sky_filters.iter().take(index).any(is_same) {
                return Err(ModelError::RepeatedSky {
                    section: SECTION,
                    index,
                    what: format!("{} of camera '{}'", filter_name(filter), sky.unique_id),
                });
            }
        }
        Ok(())
    }

    fn check_typical_levels(&self) -> Result<(), ModelError> {
        const SECTION: &str = "typical_dark_levels";
        for (index, level) in self.typical_dark_levels.iter().enumerate() {
            let filter = level.filter.as_deref();
            self.check_level(SECTION, index, &level.unique_id, filter)?;
            let is_same = |earlier: &TypicalDarkLevel| {
                earlier.unique_id == level.unique_id
                    && earlier.filter == level.filter
                    && earlier.mode == level.mode
            };
            if self.typical_dark_levels.iter().take(index).any(is_same) {
                return Err(ModelError::RepeatedSky {
                    section: SECTION,
                    index,
                    what: format!(
                        "{} of camera '{}' at {}",
                        filter_name(filter),
                        level.unique_id,
                        level.mode
                    ),
                });
            }
        }
        Ok(())
    }

    fn check_target_levels(&self) -> Result<(), ModelError> {
        const SECTION: &str = "target_dark_levels";
        for (index, level) in self.target_dark_levels.iter().enumerate() {
            let filter = level.filter.as_deref();
            named(SECTION, index, &[("target", Some(&level.target))])?;
            self.check_level(SECTION, index, &level.unique_id, filter)?;
            let is_same = |earlier: &TargetDarkLevel| {
                earlier.unique_id == level.unique_id
                    && earlier.target == level.target
                    && earlier.filter == level.filter
                    && earlier.mode == level.mode
            };
            if self.target_dark_levels.iter().take(index).any(is_same) {
                return Err(ModelError::RepeatedSky {
                    section: SECTION,
                    index,
                    what: format!(
                        "target '{}' in {} of camera '{}' at {}",
                        level.target,
                        filter_name(filter),
                        level.unique_id,
                        level.mode
                    ),
                });
            }
        }
        Ok(())
    }

    fn check_highlights(&self) -> Result<(), ModelError> {
        const SECTION: &str = "target_highlights";
        for (index, highlight) in self.target_highlights.iter().enumerate() {
            let filter = highlight.filter.as_deref();
            named(
                SECTION,
                index,
                &[
                    ("unique_id", Some(&highlight.unique_id)),
                    ("target", Some(&highlight.target)),
                    ("filter", filter),
                ],
            )?;
            let is_same = |earlier: &TargetHighlight| {
                earlier.unique_id == highlight.unique_id
                    && earlier.target == highlight.target
                    && earlier.filter == highlight.filter
                    && earlier.mode == highlight.mode
            };
            if self.target_highlights.iter().take(index).any(is_same) {
                return Err(ModelError::RepeatedSky {
                    section: SECTION,
                    index,
                    what: format!(
                        "target '{}' in {} of camera '{}' at {}",
                        highlight.target,
                        filter_name(filter),
                        highlight.unique_id,
                        highlight.mode
                    ),
                });
            }
        }
        Ok(())
    }

    /// Check that a dark level names its camera, and a filter whose sky
    /// the document holds.
    fn check_level(
        &self,
        section: &'static str,
        index: usize,
        unique_id: &str,
        filter: Option<&str>,
    ) -> Result<(), ModelError> {
        named(section, index, &[("unique_id", Some(unique_id))])?;
        if self.filter_sky(unique_id, filter).is_none() {
            return Err(ModelError::NoFilterSky {
                section,
                index,
                unique_id: unique_id.to_owned(),
                filter: filter.map(str::to_owned),
            });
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

    /// The sky of `filter` on the camera `unique_id`; `None` names a train
    /// without a filter wheel.
    #[must_use]
    pub fn filter_sky(&self, unique_id: &str, filter: Option<&str>) -> Option<&FilterSky> {
        self.sky_filters
            .iter()
            .find(|sky| sky.unique_id == unique_id && sky.filter.as_deref() == filter)
    }

    /// How bright `target` is in `filter` on the camera `unique_id`, for a
    /// frame at `mode`. The figure is in electrons, so an entry of another
    /// mode at the same binning serves too: measured goes before
    /// estimated, complete before clipped, the mode's own before
    /// another's.
    #[must_use]
    pub fn highlight(
        &self,
        unique_id: &str,
        target: &str,
        filter: Option<&str>,
        mode: &ModeKey,
    ) -> Option<&TargetHighlight> {
        // Of two entries, the larger is the better one to go by.
        let worth = |highlight: &TargetHighlight| match highlight.basis {
            HighlightBasis::Measured {
                frames,
                at_least: false,
            } => {
                let own = highlight.mode == *mode;
                (2, own, frames)
            }
            HighlightBasis::Measured { at_least: true, .. } => (1, false, 0),
            HighlightBasis::Catalogue => (0, false, 0),
        };
        self.target_highlights
            .iter()
            .filter(|highlight| {
                highlight.unique_id == unique_id
                    && highlight.target == target
                    && highlight.filter.as_deref() == filter
                    && highlight.mode.binning == mode.binning
            })
            .max_by(|a, b| {
                worth(a)
                    .cmp(&worth(b))
                    .then_with(|| a.peak_e_per_s.get().total_cmp(&b.peak_e_per_s.get()))
            })
    }

    /// The dark level of `target` in `filter` at `mode`, on the camera
    /// `unique_id`: its own, else the typical one.
    #[must_use]
    pub fn dark_level(
        &self,
        unique_id: &str,
        target: &str,
        filter: Option<&str>,
        mode: &ModeKey,
    ) -> Option<DarkLevel> {
        let own = self
            .target_dark_levels
            .iter()
            .find(|level| {
                level.unique_id == unique_id
                    && level.target == target
                    && level.filter.as_deref() == filter
                    && level.mode == *mode
            })
            .map(|level| DarkLevel {
                rate: level.rate_e_per_s,
                basis: DarkLevelBasis::Target {
                    frames: level.frames,
                },
            });
        own.or_else(|| self.typical_dark_level(unique_id, filter, mode))
    }

    /// The dark level of `filter` for a frame at `mode`, on the camera
    /// `unique_id`, from whichever mode has one: `target`'s own in the
    /// mode, its own in another, the typical one in the mode, the typical
    /// one in another; without a `target`, the typical one. Of several
    /// other modes the one with the most frames, or targets, serves. A
    /// level of another binning is scaled by the pixels' area.
    #[must_use]
    pub fn nearest_dark_level(
        &self,
        unique_id: &str,
        target: Option<&str>,
        filter: Option<&str>,
        mode: &ModeKey,
    ) -> Option<NearestDarkLevel> {
        let own = self
            .target_dark_levels
            .iter()
            .filter(|level| {
                level.unique_id == unique_id
                    && Some(level.target.as_str()) == target
                    && level.filter.as_deref() == filter
            })
            .max_by_key(|level| (level.mode == *mode, level.frames))
            .map(|level| {
                let frames = level.frames;
                (
                    level.rate_e_per_s,
                    DarkLevelBasis::Target { frames },
                    &level.mode,
                )
            });
        let (rate, basis, measured_in) = own.or_else(|| {
            self.typical_dark_levels
                .iter()
                .filter(|level| level.unique_id == unique_id && level.filter.as_deref() == filter)
                .max_by_key(|level| (level.mode == *mode, level.targets))
                .map(|level| {
                    let targets = level.targets;
                    (
                        level.rate_e_per_s,
                        DarkLevelBasis::Typical { targets },
                        &level.mode,
                    )
                })
        })?;
        let pixels = |binning: Binning| f64::from(binning.x) * f64::from(binning.y);
        let area = pixels(mode.binning) / pixels(measured_in.binning);
        Some(NearestDarkLevel {
            level: DarkLevel {
                rate: ElectronsPerSecond::try_from(rate.get() * area).ok()?,
                basis,
            },
            measured_in: (measured_in != mode).then(|| measured_in.clone()),
        })
    }

    /// The typical dark level of `filter` at `mode`, on the camera
    /// `unique_id`.
    fn typical_dark_level(
        &self,
        unique_id: &str,
        filter: Option<&str>,
        mode: &ModeKey,
    ) -> Option<DarkLevel> {
        self.typical_dark_levels
            .iter()
            .find(|level| {
                level.unique_id == unique_id
                    && level.filter.as_deref() == filter
                    && level.mode == *mode
            })
            .map(|level| DarkLevel {
                rate: level.rate_e_per_s,
                basis: DarkLevelBasis::Typical {
                    targets: level.targets,
                },
            })
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// An entry of `target_highlights` in L at `gain`.
    fn highlight(
        target: &str,
        gain: i32,
        peak: f64,
        basis: serde_json::Value,
    ) -> serde_json::Value {
        let mut entry = serde_json::json!({
            "unique_id": "cam-1", "target": target, "filter": "L",
            "readout_mode": "High Gain Mode 16BIT", "gain": gain, "offset": 30,
            "binning": "1x1", "peak_e_per_s": peak
        });
        for (key, value) in basis.as_object().unwrap() {
            entry[key] = value.clone();
        }
        entry
    }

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
            }],
            "sky_filters": [{
                "unique_id": "cam-1",
                "filter": "Ha",
                "scale_e_per_s_per_nl": 0.0002,
                "extinction_mag_per_airmass": 0.061,
                "airmass_term": 0.37,
                "frames": 380,
                "moonlit_frames": 189,
                "fitted_at": "2026-12-28T17:40:00Z"
            }],
            "typical_dark_levels": [{
                "unique_id": "cam-1",
                "filter": "Ha",
                "readout_mode": "High Gain Mode 16BIT",
                "gain": 56,
                "offset": 30,
                "binning": "1x1",
                "rate_e_per_s": 0.017,
                "targets": 6
            }],
            "target_dark_levels": [{
                "unique_id": "cam-1",
                "target": "vdb-34",
                "filter": "Ha",
                "readout_mode": "High Gain Mode 16BIT",
                "gain": 56,
                "offset": 30,
                "binning": "1x1",
                "rate_e_per_s": 0.028,
                "frames": 41
            }],
            "target_highlights": [highlight("m31", 56, 129.0, serde_json::json!({
                "basis": "measured", "frames": 40, "at_least": false
            }))]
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
            "highlights": [{ "target": "m31" }]
        }))
        .unwrap();
        assert_eq!(model.camera_modes, []);
        assert_eq!(model.sky_filters, []);
        assert_eq!(model.target_dark_levels, []);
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

    fn refusal(change: impl FnOnce(&mut ExposureModel)) -> String {
        let mut model = model();
        change(&mut model);
        model.check().unwrap_err().to_string()
    }

    #[test]
    fn a_blank_name_in_the_sky_is_refused() {
        assert_eq!(
            refusal(|m| m.sky_filters[0].filter = Some(" ".to_owned())),
            "sky_filters[0] has a blank filter"
        );
        assert_eq!(
            refusal(|m| m.typical_dark_levels[0].unique_id = String::new()),
            "typical_dark_levels[0] has a blank unique_id"
        );
        assert_eq!(
            refusal(|m| m.target_dark_levels[0].target = String::new()),
            "target_dark_levels[0] has a blank target"
        );
        assert_eq!(
            refusal(|m| m.target_highlights[0].target = String::new()),
            "target_highlights[0] has a blank target"
        );
    }

    #[test]
    fn a_sky_said_twice_is_refused() {
        assert_eq!(
            refusal(|m| m.sky_filters.push(m.sky_filters[0].clone())),
            "sky_filters[1] repeats filter 'Ha' of camera 'cam-1'"
        );
        assert_eq!(
            refusal(|m| m.typical_dark_levels.push(m.typical_dark_levels[0].clone())),
            "typical_dark_levels[1] repeats filter 'Ha' of camera 'cam-1' at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30"
        );
        assert_eq!(
            refusal(|m| m.target_dark_levels.push(m.target_dark_levels[0].clone())),
            "target_dark_levels[1] repeats target 'vdb-34' in filter 'Ha' of camera 'cam-1' at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30"
        );
    }

    #[test]
    fn a_highlight_said_twice_is_refused() {
        assert_eq!(
            refusal(|m| m.target_highlights.push(m.target_highlights[0].clone())),
            "target_highlights[1] repeats target 'm31' in filter 'L' of camera 'cam-1' at 1x1, readout mode High Gain Mode 16BIT, gain 56, offset 30"
        );
    }

    /// The peak looked up of `m31` in L at gain 56 among `entries`, each a
    /// gain, a peak and a basis.
    fn found(entries: &[(i32, f64, serde_json::Value)]) -> Option<f64> {
        let mut model = model();
        let key = model.camera_modes[0].key();
        model.target_highlights = entries
            .iter()
            .map(|(gain, peak, basis)| {
                serde_json::from_value(highlight("m31", *gain, *peak, basis.clone())).unwrap()
            })
            .collect();
        model
            .highlight("cam-1", "m31", Some("L"), &key)
            .map(|highlight| highlight.peak_e_per_s.get())
    }

    #[test]
    fn a_highlight_is_the_modes_own_then_anothers_then_a_limit_then_an_estimate() {
        let measured = |frames: u32| serde_json::json!({ "basis": "measured", "frames": frames, "at_least": false });
        let clipped = serde_json::json!({ "basis": "measured", "frames": 99, "at_least": true });
        let estimate = serde_json::json!({ "basis": "catalogue" });
        let all = [
            (0, 900.0, estimate.clone()),
            (56, 300.0, clipped),
            (0, 131.0, measured(80)),
            (30, 127.0, measured(50)),
            (56, 129.0, measured(2)),
        ];
        assert_eq!(found(&all), Some(129.0));
        assert_eq!(found(&all[..4]), Some(131.0));
        assert_eq!(found(&all[..2]), Some(300.0));
        assert_eq!(found(&all[..1]), Some(900.0));
        assert_eq!(
            found(&[(0, 5.0, estimate.clone()), (56, 4.0, estimate)]),
            Some(5.0)
        );
        assert_eq!(found(&[]), None);
    }

    #[test]
    fn a_highlight_is_of_its_camera_target_filter_and_binning_only() {
        let model = model();
        let mode = model.camera_modes[0].key();
        let binned = ModeKey {
            binning: Binning { x: 2, y: 2 },
            ..mode.clone()
        };
        assert!(model.highlight("cam-1", "m31", Some("L"), &mode).is_some());
        for (camera, target, filter, mode) in [
            ("cam-2", "m31", Some("L"), &mode),
            ("cam-1", "m81", Some("L"), &mode),
            ("cam-1", "m31", Some("Ha"), &mode),
            ("cam-1", "m31", Some("L"), &binned),
        ] {
            assert_eq!(model.highlight(camera, target, filter, mode), None);
        }
    }

    #[test]
    fn a_dark_level_in_a_filter_without_a_sky_is_refused() {
        assert_eq!(
            refusal(|m| m.typical_dark_levels[0].filter = None),
            "typical_dark_levels[0] is of the train without a filter of camera 'cam-1', which has no sky_filters entry"
        );
        assert_eq!(
            refusal(|m| m.target_dark_levels[0].filter = Some("OIII".to_owned())),
            "target_dark_levels[0] is of filter 'OIII' of camera 'cam-1', which has no sky_filters entry"
        );
    }

    #[test]
    fn a_target_has_its_own_dark_level_and_another_the_typical_one() {
        let model = model();
        let mode = model.camera_modes[0].key();
        let level = |target: &str| {
            model
                .dark_level("cam-1", target, Some("Ha"), &mode)
                .unwrap()
        };
        assert_eq!(level("vdb-34").rate.get(), 0.028);
        assert_eq!(level("vdb-34").basis, DarkLevelBasis::Target { frames: 41 });
        assert_eq!(level("m31").rate.get(), 0.017);
        assert_eq!(level("m31").basis, DarkLevelBasis::Typical { targets: 6 });
        assert_eq!(
            model.typical_dark_level("cam-1", Some("Ha"), &mode),
            Some(level("m31"))
        );
    }

    #[test]
    fn a_dark_level_is_of_its_camera_filter_and_mode_only() {
        let model = model();
        let mode = model.camera_modes[0].key();
        let other = ModeKey {
            gain: Some(0),
            ..mode.clone()
        };
        for (camera, filter, mode) in [
            ("cam-2", Some("Ha"), &mode),
            ("cam-1", None, &mode),
            ("cam-1", Some("Ha"), &other),
        ] {
            assert_eq!(model.dark_level(camera, "vdb-34", filter, mode), None);
        }
        assert!(model.filter_sky("cam-1", Some("Ha")).is_some());
        assert!(model.filter_sky("cam-1", None).is_none());
    }

    /// A model whose Ha dark levels are `own` of `vdb-34` and `typical`,
    /// each a gain, a binning, a rate and a count, and the level a frame
    /// at gain 56, 1x1 takes: its rate, its basis and the gain it was
    /// measured at when that is another mode's.
    fn nearest(
        own: &[(i32, &str, f64, u32)],
        typical: &[(i32, &str, f64, u32)],
    ) -> Option<(f64, DarkLevelBasis, Option<i32>)> {
        let mut model = model();
        let mode = model.camera_modes[0].key();
        let (level, average) = (
            model.target_dark_levels[0].clone(),
            model.typical_dark_levels[0].clone(),
        );
        let at = |gain, binning: &str| ModeKey {
            gain: Some(gain),
            binning: binning.parse().unwrap(),
            ..mode.clone()
        };
        model.target_dark_levels = own
            .iter()
            .map(|(gain, binning, rate, frames)| TargetDarkLevel {
                mode: at(*gain, binning),
                rate_e_per_s: ElectronsPerSecond::try_from(*rate).unwrap(),
                frames: *frames,
                ..level.clone()
            })
            .collect();
        model.typical_dark_levels = typical
            .iter()
            .map(|(gain, binning, rate, targets)| TypicalDarkLevel {
                mode: at(*gain, binning),
                rate_e_per_s: ElectronsPerSecond::try_from(*rate).unwrap(),
                targets: *targets,
                ..average.clone()
            })
            .collect();
        let found = model.nearest_dark_level("cam-1", Some("vdb-34"), Some("Ha"), &mode)?;
        Some((
            found.level.rate.get(),
            found.level.basis,
            found.measured_in.and_then(|mode| mode.gain),
        ))
    }

    #[test]
    fn a_dark_level_is_the_targets_own_first_and_the_modes_own_next() {
        let target = |frames| DarkLevelBasis::Target { frames };
        let typical = |targets| DarkLevelBasis::Typical { targets };
        let average = [(56, "1x1", 0.05, 6), (0, "1x1", 0.06, 9)];
        assert_eq!(
            nearest(&[(0, "1x1", 0.02, 90), (56, "1x1", 0.03, 4)], &average),
            Some((0.03, target(4), None))
        );
        assert_eq!(
            nearest(&[(0, "1x1", 0.02, 9), (30, "1x1", 0.04, 12)], &average),
            Some((0.04, target(12), Some(30)))
        );
        assert_eq!(nearest(&[], &average), Some((0.05, typical(6), None)));
        assert_eq!(
            nearest(&[], &average[1..]),
            Some((0.06, typical(9), Some(0)))
        );
        assert_eq!(nearest(&[], &[]), None);
    }

    #[test]
    fn a_dark_level_of_another_binning_is_scaled_by_the_pixels_area() {
        let (rate, _, measured_in) = nearest(&[(56, "2x2", 0.08, 3)], &[]).unwrap();
        assert_eq!(rate, 0.02);
        assert_eq!(measured_in, Some(56));
    }

    #[test]
    fn without_a_target_the_dark_level_is_the_typical_one() {
        let model = model();
        let mode = model.camera_modes[0].key();
        let found = model
            .nearest_dark_level("cam-1", None, Some("Ha"), &mode)
            .unwrap();
        assert_eq!(found.level.basis, DarkLevelBasis::Typical { targets: 6 });
        assert_eq!(
            model.nearest_dark_level("cam-2", None, Some("Ha"), &mode),
            None
        );
        assert_eq!(model.nearest_dark_level("cam-1", None, None, &mode), None);
    }
}
