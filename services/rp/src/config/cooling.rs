use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Tuning knobs for the camera-cooling controller (rp.md § Camera
/// Cooling → Tuning).
///
/// The which-temperatures question lives per camera
/// (`equipment.cameras[].cooler_targets_c`); this block only shapes how
/// the single cooldown pass detects stabilization and plateaus, and how
/// the end-of-session warm-up ramps. Every field has a default and the
/// block is normally omitted; the BDD harness pins the timing knobs
/// short so a pass completes in test time.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoolingConfig {
    /// Cadence of `CCDTemperature`/`CoolerPower` polling during the
    /// cooldown pass. Accepts a humantime string.
    #[serde(default = "default_poll_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub poll_interval: Duration,
    /// How long a trajectory must persist to count as stable (at the
    /// rung) or plateaued (above it). Accepts a humantime string.
    #[serde(default = "default_plateau_window", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub plateau_window: Duration,
    /// Total movement below this across a full `plateau_window` counts
    /// as a plateau (°C).
    #[serde(default = "default_plateau_threshold_c")]
    pub plateau_threshold_c: f64,
    /// "At the rung" means within this of the setpoint (°C).
    #[serde(default = "default_tolerance_c")]
    pub tolerance_c: f64,
    /// Stabilization requires cooler power at or below this (percent) —
    /// a rung held at pegged power has no regulation authority left.
    /// Ignored when the camera cannot report power.
    #[serde(default = "default_max_cooler_power_pct")]
    pub max_cooler_power_pct: f64,
    /// The chosen rung must sit at least this far above the measured
    /// floor (°C).
    #[serde(default = "default_regulation_margin_c")]
    pub regulation_margin_c: f64,
    /// Bound on each rung of the selection pass, from when the rung is
    /// commanded; on expiry the current temperature is treated as the
    /// floor. Accepts a humantime string.
    #[serde(default = "default_max_cooldown", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub max_cooldown: Duration,
    /// How much colder than the ambient reading the ambient preflight
    /// allows the camera's air to be (°C, rp.md § Ambient preflight).
    #[serde(default)]
    pub ambient_margin_c: AmbientMarginC,
    /// A weather reading whose `TimeSinceLastUpdate` answers more than
    /// this is stale, and the ambient preflight does not use it. Accepts
    /// a humantime string; must be greater than zero.
    #[serde(
        default = "default_ambient_max_age",
        deserialize_with = "deserialize_ambient_max_age",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub ambient_max_age: Duration,
    /// Time between +5 °C warm-up steps at session end. Accepts a
    /// humantime string.
    #[serde(default = "default_warmup_step_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub warmup_step_interval: Duration,
    /// Warm-up endpoint when the camera does not report
    /// `HeatSinkTemperature` (°C).
    #[serde(default = "default_warm_target_c")]
    pub warm_target_c: f64,
}

impl Default for CoolingConfig {
    fn default() -> Self {
        Self {
            poll_interval: default_poll_interval(),
            plateau_window: default_plateau_window(),
            plateau_threshold_c: default_plateau_threshold_c(),
            tolerance_c: default_tolerance_c(),
            max_cooler_power_pct: default_max_cooler_power_pct(),
            regulation_margin_c: default_regulation_margin_c(),
            max_cooldown: default_max_cooldown(),
            ambient_margin_c: AmbientMarginC::default(),
            ambient_max_age: default_ambient_max_age(),
            warmup_step_interval: default_warmup_step_interval(),
            warm_target_c: default_warm_target_c(),
        }
    }
}

const fn default_poll_interval() -> Duration {
    Duration::from_secs(10)
}

const fn default_plateau_window() -> Duration {
    Duration::from_mins(2)
}

const fn default_plateau_threshold_c() -> f64 {
    0.5
}

const fn default_tolerance_c() -> f64 {
    1.0
}

const fn default_max_cooler_power_pct() -> f64 {
    90.0
}

const fn default_regulation_margin_c() -> f64 {
    3.0
}

const fn default_max_cooldown() -> Duration {
    Duration::from_mins(20)
}

/// Default `ambient_margin_c`: a station's air and the camera's differ
/// by a degree or two, and a probe's reading by its tolerance.
const DEFAULT_AMBIENT_MARGIN_C: f64 = 2.0;

/// How much colder than the ambient reading the camera's air may be
/// (`cooling.ambient_margin_c`, rp.md § Ambient preflight).
///
/// A finite number at or above zero, rejected during deserialization
/// otherwise: a negative margin would let the preflight pass over rungs
/// even an exact reading leaves reachable. Serializes as the bare
/// number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct AmbientMarginC(f64);

impl AmbientMarginC {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field if `value` is non-finite or
    /// negative.
    pub fn try_new(value: f64) -> Result<Self, String> {
        if !value.is_finite() || value < 0.0 {
            return Err(format!(
                "cooling.ambient_margin_c must be a finite number at or above zero, got {value}"
            ));
        }
        Ok(Self(value))
    }

    /// The margin in °C.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl Default for AmbientMarginC {
    fn default() -> Self {
        Self(DEFAULT_AMBIENT_MARGIN_C)
    }
}

impl TryFrom<f64> for AmbientMarginC {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

const fn default_ambient_max_age() -> Duration {
    Duration::from_mins(10)
}

fn deserialize_ambient_max_age<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    super::equipment::deserialize_positive_interval(deserializer, "cooling.ambient_max_age")
}

const fn default_warmup_step_interval() -> Duration {
    Duration::from_mins(2)
}

const fn default_warm_target_c() -> f64 {
    10.0
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use crate::config::load_config;
    use crate::config::test_support::MINIMAL_CONFIG_JSON;

    #[test]
    fn cooling_block_omitted_uses_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, MINIMAL_CONFIG_JSON).unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.cooling.poll_interval, Duration::from_secs(10));
        assert_eq!(config.cooling.plateau_window, Duration::from_mins(2));
        assert_eq!(config.cooling.plateau_threshold_c, 0.5);
        assert_eq!(config.cooling.tolerance_c, 1.0);
        assert_eq!(config.cooling.max_cooler_power_pct, 90.0);
        assert_eq!(config.cooling.regulation_margin_c, 3.0);
        assert_eq!(config.cooling.max_cooldown, Duration::from_mins(20));
        assert_eq!(config.cooling.ambient_margin_c.value(), 2.0);
        assert_eq!(config.cooling.ambient_max_age, Duration::from_mins(10));
        assert_eq!(config.cooling.warmup_step_interval, Duration::from_mins(2));
        assert_eq!(config.cooling.warm_target_c, 10.0);
    }

    #[test]
    fn cooling_block_partial_override_keeps_other_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "cooling": {"poll_interval": "250ms", "plateau_window": "1s"},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.cooling.poll_interval, Duration::from_millis(250));
        assert_eq!(config.cooling.plateau_window, Duration::from_secs(1));
        assert_eq!(
            config.cooling.tolerance_c, 1.0,
            "omitted tolerance_c keeps its default"
        );
    }

    /// Loads a config whose `cooling` block is the given JSON object.
    fn load_with_cooling(block: &str) -> Result<crate::config::Config, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            format!(
                r#"{{
                    "session": {{"data_directory": "/tmp/rp-test"}},
                    "equipment": {{}},
                    "cooling": {block},
                    "server": {{ "port": 0 }}
                }}"#
            ),
        )
        .unwrap();
        load_config(&path).map_err(|e| e.to_string())
    }

    #[test]
    fn ambient_knobs_load_as_their_values() {
        let config =
            load_with_cooling(r#"{"ambient_margin_c": 0, "ambient_max_age": "90s"}"#).unwrap();
        assert_eq!(config.cooling.ambient_margin_c.value(), 0.0);
        assert_eq!(config.cooling.ambient_max_age, Duration::from_secs(90));
    }

    #[test]
    fn a_negative_ambient_margin_is_rejected_at_load() {
        let msg = load_with_cooling(r#"{"ambient_margin_c": -1}"#).unwrap_err();
        assert!(msg.contains("cooling.ambient_margin_c"), "{msg}");
    }

    #[test]
    fn a_zero_ambient_max_age_is_rejected_at_load() {
        let msg = load_with_cooling(r#"{"ambient_max_age": "0s"}"#).unwrap_err();
        assert!(msg.contains("cooling.ambient_max_age"), "{msg}");
    }

    #[test]
    fn cooling_block_rejects_unknown_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "cooling": {"bogus_knob": 1},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("bogus_knob") || msg.contains("unknown field"),
            "expected unknown-field diagnostic, got: {msg}"
        );
    }
}
