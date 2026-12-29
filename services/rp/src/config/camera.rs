use std::num::{NonZeroU32, NonZeroU8};
use std::time::Duration;

use rusty_photon_config::driver::FieldError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The dark-library setpoint grid (rp.md § Camera Cooling).
///
/// `cooler_targets_c` values must be multiples of [`COOLER_GRID_STEP_C`]
/// within [`COOLER_GRID_MIN_C`]..=[`COOLER_GRID_MAX_C`]. The same
/// constants drive the JSON-Schema `enum` the setup page renders as a
/// checkbox grid, so schema and validation cannot drift apart.
pub const COOLER_GRID_MIN_C: i32 = -40;
pub const COOLER_GRID_MAX_C: i32 = 15;
pub const COOLER_GRID_STEP_C: i32 = 5;
// A non-positive step would silently desynchronize the schema grid from
// the rem_euclid validation below; fail the build instead.
const _: () = assert!(COOLER_GRID_STEP_C > 0, "cooler grid step must be positive");

/// Every valid rung, ascending.
pub fn cooler_grid() -> impl Iterator<Item = i32> {
    // The step is a positive constant; the fallback keeps `step_by`'s
    // nonzero contract without a cast.
    (COOLER_GRID_MIN_C..=COOLER_GRID_MAX_C)
        .step_by(usize::try_from(COOLER_GRID_STEP_C).unwrap_or(1))
}

/// Schema for `cooler_targets_c`: an array whose items enumerate the
/// 5 °C grid. Expressed as `items.enum` (not `minimum`/`maximum` +
/// `multipleOf`) so a schema-driven UI can render one checkbox per
/// allowed value without knowing the grid.
fn cooler_targets_schema(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "array",
        "items": {
            "type": "integer",
            "enum": cooler_grid().collect::<Vec<_>>(),
        },
        "uniqueItems": true,
    })
}

/// The largest `cooler_max_delta_c` a camera may claim: no thermoelectric
/// cooler pulls a sensor 100 °C below ambient.
pub const COOLER_MAX_DELTA_LIMIT_C: f64 = 100.0;

/// The most a camera's cooler pulls its sensor below ambient on its best
/// night, °C (rp.md § Ambient preflight).
///
/// A finite number above 0 and at most [`COOLER_MAX_DELTA_LIMIT_C`],
/// rejected during deserialization otherwise. Serializes as the bare
/// number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct CoolerMaxDelta(f64);

impl CoolerMaxDelta {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field if `value` is non-finite, not
    /// above 0, or above [`COOLER_MAX_DELTA_LIMIT_C`].
    pub fn try_new(value: f64) -> Result<Self, String> {
        if !value.is_finite() || value <= 0.0 || value > COOLER_MAX_DELTA_LIMIT_C {
            return Err(format!(
                "cooler_max_delta_c must be a finite number above 0 and at most \
                 {COOLER_MAX_DELTA_LIMIT_C}, got {value}"
            ));
        }
        Ok(Self(value))
    }

    /// The delta in °C.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for CoolerMaxDelta {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

/// A camera's recorded pixel size, in microns (rp.md § Recorded Camera
/// Geometry).
///
/// A finite number above 0, rejected during deserialization otherwise.
/// Serializes as the bare number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct PixelSizeUm(f64);

impl PixelSizeUm {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message if `value` is non-finite or not above 0.
    pub fn try_new(value: f64) -> Result<Self, String> {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!(
                "a pixel size must be a finite number of microns above 0, got {value}"
            ));
        }
        Ok(Self(value))
    }

    /// The pixel size in microns.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for PixelSizeUm {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

/// The sub lengths a camera's dark library covers (rp.md § Dark
/// exposures): each above zero and listed once, shortest first.
///
/// Read from humantime strings in any order, and rejected during
/// deserialization otherwise. Serializes as the strings, shortest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
#[schemars(with = "Vec<String>")]
pub struct DarkExposures(Vec<Duration>);

impl DarkExposures {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field for a string that is no
    /// duration, a length of zero, or one listed twice.
    pub fn try_new(lengths: &[String]) -> Result<Self, String> {
        let mut parsed: Vec<Duration> = Vec::with_capacity(lengths.len());
        for text in lengths {
            let length = humantime::parse_duration(text)
                .map_err(|e| format!("dark_exposures: {text:?}: {e}"))?;
            if length.is_zero() {
                return Err(format!(
                    "dark_exposures: a sub length must be greater than zero, got {text:?}"
                ));
            }
            if parsed.contains(&length) {
                return Err(format!(
                    "dark_exposures: {} is listed twice",
                    humantime::format_duration(length)
                ));
            }
            parsed.push(length);
        }
        parsed.sort_unstable();
        Ok(Self(parsed))
    }

    /// The sub lengths, shortest first; empty for a camera without a
    /// ladder.
    #[must_use]
    pub const fn rungs(&self) -> &[Duration] {
        self.0.as_slice()
    }

    /// Whether the camera has no ladder, and its subs are held to none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl TryFrom<Vec<String>> for DarkExposures {
    type Error = String;

    fn try_from(lengths: Vec<String>) -> Result<Self, Self::Error> {
        Self::try_new(&lengths)
    }
}

impl From<DarkExposures> for Vec<String> {
    fn from(ladder: DarkExposures) -> Self {
        ladder
            .0
            .into_iter()
            .map(|length| humantime::format_duration(length).to_string())
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraConfig {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub alpaca_url: String,
    #[serde(default)]
    pub device_type: String,
    #[serde(default)]
    pub device_number: u32,
    /// Optional identity pin: the Alpaca `UniqueID` the device at
    /// `device_number` must report in its server's `configureddevices`
    /// list, or the connect is refused (rp.md § Device Identity Pin).
    /// Omitted, the entry binds whatever device its server lists there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub unique_id: Option<super::UniqueIdPin>,
    /// The dark-library setpoint ladder (rp.md § Camera Cooling):
    /// exactly the sensor temperatures the operator maintains dark
    /// libraries for, as unique integers on the 5 °C grid. At session
    /// start rp selects the lowest rung the cooler can hold tonight
    /// and regulates there for the whole session. Empty (the default)
    /// means rp never touches this camera's cooler.
    #[serde(default)]
    #[schemars(schema_with = "cooler_targets_schema")]
    pub cooler_targets_c: Vec<i32>,
    /// The most this camera's cooler pulls its sensor below ambient on
    /// its best night, °C (rp.md § Ambient preflight). Set, a cooldown
    /// pass starts at the coldest rung the ambient leaves plausibly
    /// reachable instead of at the lowest; omitted, it starts at the
    /// lowest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooler_max_delta_c: Option<CoolerMaxDelta>,
    /// The sub lengths the operator maintains dark masters for at this
    /// camera's cooling rungs, as humantime strings (rp.md § Dark
    /// exposures). A time goal's `fallback_sub` is one of them, unless an
    /// imaging camera has none. Empty (the default): the camera holds its
    /// subs to no list.
    #[serde(default, skip_serializing_if = "DarkExposures::is_empty")]
    pub dark_exposures: DarkExposures,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
    /// Estimated sensor readout + download time for this camera, feeding
    /// the predictive exposure deadline:
    /// `predicted = exposure duration + readout_time_estimate`. There
    /// is no ASCOM Alpaca property for readout time — even where a driver
    /// knows it, it is not exposed — so this config value is the estimate
    /// source. Set it per-rig (a slow USB-2 CCD reads out far slower than a
    /// USB-3 CMOS); omitted → a conservative built-in default. rp does
    /// **not** enforce this deadline (the camera driver owns the exposure
    /// and rp keeps a separate, more generous readout backstop); it rides
    /// the `exposure_started` envelope for the Sentinel watchdog to track.
    /// Accepts a humantime string (e.g. `"8s"`). See `docs/services/rp.md`
    /// §"Event Envelope".
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub readout_time_estimate: Option<Duration>,
    /// Whether the night's camera check checks this camera for a wedge
    /// (rp.md § Checking a camera for a wedge). `false` marks a camera
    /// another client exposes for itself through the night, whose
    /// exposure a check would collide with. rp reports it on each camera
    /// `power_up`, `get_switch` and `get_power_map` list, and acts on it
    /// nowhere itself: `check_camera` checks any camera it is called for.
    #[serde(default = "default_wedge_check")]
    pub wedge_check: bool,
    /// The names the camera lists in its `ReadoutModes`, in its order
    /// (rp.md § Camera Readout Modes). rp writes the list itself each
    /// time the camera connects and lists other modes, so the goal rules
    /// and `get_target_context` have it while the camera is powered
    /// down. Empty (the default): no list until the camera connects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub readout_modes: Vec<String>,
    /// The camera's geometry (rp.md § Recorded Camera Geometry): its
    /// `CameraXSize` and `CameraYSize`, `PixelSizeX` and `PixelSizeY`, and
    /// `MaxBinX` and `MaxBinY`. rp writes each itself as the camera
    /// connects, as it writes `readout_modes`, so a train's field of view
    /// and the binnings a goal may take are known while the camera is
    /// powered down. Absent (the default): unknown until the camera
    /// connects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensor_width_px: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensor_height_px: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_size_x_um: Option<PixelSizeUm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixel_size_y_um: Option<PixelSizeUm>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bin_x: Option<NonZeroU8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bin_y: Option<NonZeroU8>,
    /// Optional HTTP Basic Auth credentials for connecting to auth-enabled Alpaca services
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<rp_auth::config::ClientAuthConfig>,
}

/// A camera the roster leaves `wedge_check` out of is checked.
const fn default_wedge_check() -> bool {
    true
}

impl CameraConfig {
    /// Range-validate the camera as field-level errors (empty = valid),
    /// with `index` naming its position in `equipment.cameras`. Shared by
    /// `load_config` (which aborts startup on the first error) and the
    /// setup page's save. Paths are dotted with the index
    /// (`equipment.cameras.0.cooler_targets_c`) so a UI can map each error
    /// onto its field; the message names the camera id for humans.
    #[must_use]
    pub fn field_errors(&self, index: usize) -> Vec<FieldError> {
        let mut errors = Vec::new();
        let off_grid: Vec<i32> = self
            .cooler_targets_c
            .iter()
            .copied()
            .filter(|t| {
                !(COOLER_GRID_MIN_C..=COOLER_GRID_MAX_C).contains(t)
                    || t.rem_euclid(COOLER_GRID_STEP_C) != 0
            })
            .collect();
        if !off_grid.is_empty() {
            errors.push(FieldError {
                path: format!("equipment.cameras.{index}.cooler_targets_c"),
                msg: format!(
                    "must be multiples of {COOLER_GRID_STEP_C} within \
                     {COOLER_GRID_MIN_C}..={COOLER_GRID_MAX_C}; got {off_grid:?} (camera '{}')",
                    self.id
                ),
            });
        }
        let mut seen = std::collections::HashSet::new();
        let duplicates: Vec<i32> = self
            .cooler_targets_c
            .iter()
            .copied()
            .filter(|t| !seen.insert(*t))
            .collect();
        if !duplicates.is_empty() {
            errors.push(FieldError {
                path: format!("equipment.cameras.{index}.cooler_targets_c"),
                msg: format!(
                    "must not contain duplicates; got {duplicates:?} (camera '{}')",
                    self.id
                ),
            });
        }
        errors
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::num::{NonZeroU32, NonZeroU8};

    use super::{
        CameraConfig, CoolerMaxDelta, DarkExposures, PixelSizeUm, COOLER_MAX_DELTA_LIMIT_C,
    };
    use crate::config::load_config;

    /// Focal length is a train's (`equipment.optical_trains[].focal_length_mm`),
    /// so `focal_length_mm` on a camera is a retired key that must fail
    /// loudly at load (rp.md § Configuration).
    #[test]
    fn camera_config_rejects_retired_focal_length_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "focal_length_mm": 540.0
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("focal_length_mm"), "{err}");
    }

    fn dark_exposures(lengths: &[&str]) -> Result<DarkExposures, String> {
        let lengths: Vec<String> = lengths.iter().map(ToString::to_string).collect();
        DarkExposures::try_new(&lengths)
    }

    #[test]
    fn dark_exposures_read_in_any_order_and_are_written_shortest_first() {
        let camera: CameraConfig = serde_json::from_value(serde_json::json!({
            "id": "main-cam",
            "alpaca_url": "http://localhost:11120",
            "dark_exposures": ["300s", "30s", "2m"]
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(&camera).unwrap()["dark_exposures"],
            serde_json::json!(["30s", "2m", "5m"])
        );
    }

    #[test]
    fn a_camera_without_dark_exposures_writes_none() {
        let camera: CameraConfig = serde_json::from_value(serde_json::json!({
            "id": "main-cam",
            "alpaca_url": "http://localhost:11120"
        }))
        .unwrap();
        assert!(camera.dark_exposures.is_empty());
        let written = serde_json::to_value(&camera).unwrap();
        assert!(written.get("dark_exposures").is_none(), "{written}");
    }

    #[test]
    fn dark_exposures_of_zero_twice_or_no_duration_are_refused_naming_the_field() {
        for (lengths, says) in [
            (["2m", "0s"], "greater than zero"),
            (["2m", "120s"], "2m is listed twice"),
            (["2m", "soon"], "\"soon\""),
        ] {
            let err = dark_exposures(&lengths).unwrap_err();
            assert!(
                err.starts_with("dark_exposures") && err.contains(says),
                "{err}"
            );
        }
    }

    #[test]
    fn camera_config_reads_its_geometry() {
        let camera: CameraConfig = serde_json::from_value(serde_json::json!({
            "id": "main-cam",
            "alpaca_url": "http://localhost:11120",
            "sensor_width_px": 9576,
            "sensor_height_px": 6384,
            "pixel_size_x_um": 3.76,
            "pixel_size_y_um": 3.76,
            "max_bin_x": 4,
            "max_bin_y": 2
        }))
        .unwrap();

        assert_eq!(camera.sensor_width_px.map(NonZeroU32::get), Some(9576));
        assert_eq!(camera.sensor_height_px.map(NonZeroU32::get), Some(6384));
        assert_eq!(camera.pixel_size_x_um.map(PixelSizeUm::value), Some(3.76));
        assert_eq!(camera.pixel_size_y_um.map(PixelSizeUm::value), Some(3.76));
        assert_eq!(camera.max_bin_x.map(NonZeroU8::get), Some(4));
        assert_eq!(camera.max_bin_y.map(NonZeroU8::get), Some(2));
    }

    #[test]
    fn camera_geometry_is_absent_by_default_and_not_written_back() {
        let camera: CameraConfig = serde_json::from_value(serde_json::json!({
            "id": "main-cam",
            "alpaca_url": "http://localhost:11120"
        }))
        .unwrap();

        assert!(camera.sensor_width_px.is_none());
        assert!(camera.pixel_size_x_um.is_none());
        assert!(camera.max_bin_x.is_none());
        let written = serde_json::to_value(&camera).unwrap();
        for key in [
            "sensor_width_px",
            "sensor_height_px",
            "pixel_size_x_um",
            "pixel_size_y_um",
            "max_bin_x",
            "max_bin_y",
        ] {
            assert!(written.get(key).is_none(), "{key} in {written}");
        }
    }

    #[test]
    fn camera_geometry_that_is_not_positive_is_refused() {
        for (key, value) in [
            ("sensor_width_px", serde_json::json!(0)),
            ("max_bin_y", serde_json::json!(0)),
            ("pixel_size_x_um", serde_json::json!(0.0)),
            ("pixel_size_y_um", serde_json::json!(-3.76)),
        ] {
            let mut camera = serde_json::json!({
                "id": "main-cam",
                "alpaca_url": "http://localhost:11120"
            });
            camera[key] = value;
            let refused = serde_json::from_value::<CameraConfig>(camera);
            assert!(refused.is_err(), "{key} was accepted");
        }
    }

    #[test]
    fn camera_config_reads_its_readout_modes_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "readout_modes": ["Normal", "High Gain"]
                        },
                        { "id": "side-cam", "alpaca_url": "http://localhost:11121" }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.equipment.cameras[0].readout_modes,
            ["Normal", "High Gain"]
        );
        assert_eq!(
            config.equipment.cameras[1].readout_modes,
            Vec::<String>::new()
        );
    }

    #[test]
    fn camera_config_readout_time_estimate_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "readout_time_estimate": "8s"
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.equipment.cameras[0].readout_time_estimate,
            Some(std::time::Duration::from_secs(8))
        );
    }

    #[test]
    fn camera_config_readout_time_estimate_defaults_to_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120"
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert!(
            config.equipment.cameras[0]
                .readout_time_estimate
                .is_none(),
            "omitted readout_time_estimate must deserialize to None (the do_capture default applies)"
        );
    }

    #[test]
    fn camera_config_rejects_unknown_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "colour": "mono"
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("colour"), "{err}");
    }

    #[test]
    fn cooler_targets_on_the_grid_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "cooler_targets_c": [-10, 5]
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.equipment.cameras[0].cooler_targets_c, vec![-10, 5]);
    }

    #[test]
    fn cooler_targets_default_to_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120"
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert!(
            config.equipment.cameras[0].cooler_targets_c.is_empty(),
            "an omitted ladder must deserialize to empty (rp never touches the cooler)"
        );
        assert_eq!(
            config.equipment.cameras[0].cooler_max_delta_c, None,
            "an omitted cooler_max_delta_c leaves the camera without an ambient preflight"
        );
    }

    /// Writes a one-camera config whose camera carries `cooler_max_delta_c`
    /// as the given JSON literal, and loads it.
    fn load_with_cooler_max_delta(literal: &str) -> Result<crate::config::Config, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            format!(
                r#"{{
                    "session": {{"data_directory": "/tmp/rp-test"}},
                    "equipment": {{
                        "cameras": [
                            {{
                                "id": "main-cam",
                                "alpaca_url": "http://localhost:11120",
                                "cooler_targets_c": [-10, 5],
                                "cooler_max_delta_c": {literal}
                            }}
                        ]
                    }},
                    "server": {{ "port": 0 }}
                }}"#
            ),
        )
        .unwrap();
        load_config(&path).map_err(|e| e.to_string())
    }

    #[test]
    fn cooler_max_delta_loads_as_its_value() {
        let config = load_with_cooler_max_delta("35").unwrap();
        assert_eq!(
            config.equipment.cameras[0]
                .cooler_max_delta_c
                .map(CoolerMaxDelta::value),
            Some(35.0)
        );
    }

    #[test]
    fn cooler_max_delta_at_its_limit_loads() {
        assert_eq!(
            CoolerMaxDelta::try_new(COOLER_MAX_DELTA_LIMIT_C)
                .unwrap()
                .value(),
            COOLER_MAX_DELTA_LIMIT_C
        );
    }

    #[test]
    fn cooler_max_delta_out_of_range_is_rejected_at_load() {
        for literal in ["0", "-5", "100.5"] {
            let msg = load_with_cooler_max_delta(literal).unwrap_err();
            assert!(
                msg.contains("cooler_max_delta_c"),
                "{literal}: expected a diagnostic naming the field, got: {msg}"
            );
        }
    }

    #[test]
    fn cooler_max_delta_not_finite_is_rejected() {
        for value in [f64::NAN, f64::INFINITY] {
            let msg = CoolerMaxDelta::try_new(value).unwrap_err();
            assert!(msg.contains("cooler_max_delta_c"), "{value}: {msg}");
        }
    }

    #[test]
    fn cooler_targets_off_grid_value_is_rejected_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "cooler_targets_c": [-12]
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let msg = load_config(&path).unwrap_err().to_string();
        assert!(
            msg.contains("cooler_targets_c") && msg.contains("main-cam") && msg.contains("-12"),
            "expected grid diagnostic naming the camera and value, got: {msg}"
        );
    }

    #[test]
    fn cooler_targets_out_of_range_value_is_rejected_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "cooler_targets_c": [-45]
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let msg = load_config(&path).unwrap_err().to_string();
        assert!(
            msg.contains("cooler_targets_c") && msg.contains("-45"),
            "expected range diagnostic, got: {msg}"
        );
    }

    #[test]
    fn cooler_targets_duplicate_value_is_rejected_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "cameras": [
                        {
                            "id": "main-cam",
                            "alpaca_url": "http://localhost:11120",
                            "cooler_targets_c": [-10, -10]
                        }
                    ]
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let msg = load_config(&path).unwrap_err().to_string();
        assert!(
            msg.contains("cooler_targets_c") && msg.contains("duplicates"),
            "expected duplicate diagnostic, got: {msg}"
        );
    }

    /// The schema advertises the grid as `items.enum` so the setup page
    /// can render one checkbox per rung without hardcoding the values
    /// (docs/crates/rusty-photon-setup.md § Fields).
    #[test]
    fn cooler_targets_schema_enumerates_the_grid() {
        let schema = schemars::schema_for!(crate::config::CameraConfig);
        let value = serde_json::to_value(&schema).unwrap();
        let field = value
            .pointer("/properties/cooler_targets_c")
            .expect("schema must carry the cooler_targets_c property");
        assert_eq!(field.pointer("/type").unwrap(), "array");
        assert_eq!(field.pointer("/items/type").unwrap(), "integer");
        assert_eq!(field.pointer("/uniqueItems").unwrap(), true);
        let grid: Vec<i64> = field
            .pointer("/items/enum")
            .and_then(|v| v.as_array())
            .expect("items must enumerate the grid")
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        assert_eq!(
            grid,
            vec![-40, -35, -30, -25, -20, -15, -10, -5, 0, 5, 10, 15],
            "the enum must list every 5 °C rung from -40 to +15, ascending"
        );
    }

    /// Writes a one-camera config whose camera carries `extra` (JSON
    /// members, a leading comma included, or nothing), and loads it.
    fn load_with_camera_members(extra: &str) -> Result<crate::config::Config, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            format!(
                r#"{{
                    "session": {{"data_directory": "/tmp/rp-test"}},
                    "equipment": {{
                        "cameras": [
                            {{
                                "id": "pier-cam",
                                "alpaca_url": "http://localhost:11122"{extra}
                            }}
                        ]
                    }},
                    "server": {{ "port": 0 }}
                }}"#
            ),
        )
        .unwrap();
        load_config(&path).map_err(|e| e.to_string())
    }

    #[test]
    fn a_camera_is_checked_for_a_wedge_unless_its_entry_says_otherwise() {
        let config = load_with_camera_members("").unwrap();
        assert!(config.equipment.cameras[0].wedge_check);
    }

    #[test]
    fn a_camera_whose_entry_sets_wedge_check_false_loads_so() {
        let config = load_with_camera_members(r#", "wedge_check": false"#).unwrap();
        assert!(!config.equipment.cameras[0].wedge_check);
    }

    #[test]
    fn a_wedge_check_that_is_not_a_boolean_fails_the_load() {
        let msg = load_with_camera_members(r#", "wedge_check": "no""#).unwrap_err();
        assert!(msg.contains("invalid type"), "{msg}");
    }

    /// The setup page draws a box from the schema's default where the
    /// file leaves the field out, an Add block's included, so it must be
    /// `true` there (docs/crates/rusty-photon-setup.md § Fields).
    #[test]
    fn wedge_check_schema_is_a_boolean_defaulting_to_true() {
        let schema = schemars::schema_for!(crate::config::CameraConfig);
        let value = serde_json::to_value(&schema).unwrap();
        let field = value
            .pointer("/properties/wedge_check")
            .expect("schema must carry the wedge_check property");
        assert_eq!(field.pointer("/type").unwrap(), "boolean");
        assert_eq!(field.pointer("/default").unwrap(), true);
    }
}
