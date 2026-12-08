use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Conservative default `GoTo` slew rate: 2°/s = 7200 arcsec/s. Deliberately
/// slower than real `GoTo` mounts (3–4°/s) so the predicted slew duration
/// over-estimates and the deadline won't false-abort a healthy slew.
const DEFAULT_SLEW_RATE_ARCSEC_PER_SEC: f64 = 7200.0;

/// Assumed mount `GoTo` slew rate in arcsec/sec, feeding the predictive slew
/// deadline (`predicted = great-circle distance / rate + settle`).
///
/// The generic Alpaca `Telescope` trait exposes no GoTo-rate property, so
/// this config value is the rate source; set it per-rig for a tighter
/// deadline.
///
/// Validated at load (parse-don't-validate): a non-finite or non-positive
/// rate is rejected during deserialization, so a bad config fails at
/// startup rather than at slew time.
/// Serializes transparently as the inner `f64` (and the JSON Schema is a
/// plain number), matching the `try_from = "f64"` deserialization.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct SlewRateArcsecPerSec(f64);

impl SlewRateArcsecPerSec {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field if `value` is non-finite or
    /// not positive.
    pub fn try_new(value: f64) -> Result<Self, String> {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!(
                "slew_rate_arcsec_per_sec must be a finite positive number, got {value}"
            ));
        }
        Ok(Self(value))
    }

    /// The rate in arcsec/sec.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl Default for SlewRateArcsecPerSec {
    fn default() -> Self {
        Self(DEFAULT_SLEW_RATE_ARCSEC_PER_SEC)
    }
}

impl TryFrom<f64> for SlewRateArcsecPerSec {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

/// The id of the Meridian Flip Watch's safety source (rp.md § Meridian
/// Flip Watch): what `safety_changed`, a refusal's `data.monitor` and
/// `get_safety_status` call it. No safety monitor may take it.
pub const MERIDIAN_FLIP_SAFETY_ID: &str = "meridian-flip";

/// `equipment.mount.meridian_flip` (rp.md § Meridian Flip Watch). Every
/// field is optional, and an absent block runs the watch on the
/// defaults; any other key is refused by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeridianFlipConfig {
    /// `false` turns the watch, its `meridian-flip` safety source and
    /// `acknowledge_meridian_flip` off. Default `true`.
    #[serde(default = "default_flip_enabled")]
    pub enabled: bool,
    /// How often the watch reads the mount. Default `"30s"`; must be
    /// greater than zero.
    #[serde(
        default = "default_flip_poll_interval",
        deserialize_with = "deserialize_flip_poll_interval",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub poll_interval: Duration,
    /// How long after the flip falls due an orchestrator has to
    /// acknowledge it before rp treats the flip as overdue and parks the
    /// mount. Default `"15m"`; must be greater than zero.
    #[serde(
        default = "default_flip_ack_timeout",
        deserialize_with = "deserialize_flip_ack_timeout",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub ack_timeout: Duration,
}

impl Default for MeridianFlipConfig {
    fn default() -> Self {
        Self {
            enabled: default_flip_enabled(),
            poll_interval: default_flip_poll_interval(),
            ack_timeout: default_flip_ack_timeout(),
        }
    }
}

const fn default_flip_enabled() -> bool {
    true
}

const fn default_flip_poll_interval() -> Duration {
    Duration::from_secs(30)
}

const fn default_flip_ack_timeout() -> Duration {
    Duration::from_mins(15)
}

fn deserialize_flip_poll_interval<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    super::equipment::deserialize_positive_interval(
        deserializer,
        "equipment.mount.meridian_flip.poll_interval",
    )
}

fn deserialize_flip_ack_timeout<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    super::equipment::deserialize_positive_interval(
        deserializer,
        "equipment.mount.meridian_flip.ack_timeout",
    )
}

/// The single mount an `rp` deployment may have.
///
/// Piggyback rigs share one mount across multiple optical trains
/// (multiple cameras / focusers / filter wheels). Multi-mount support
/// is in `rp.md` Future Considerations. The singular `Option` reflects
/// that contract in the type; `None` is valid for camera-only /
/// flats-rig configurations.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MountConfig {
    pub alpaca_url: String,
    #[serde(default)]
    pub device_number: u32,
    /// Optional identity pin: the Alpaca `UniqueID` the device at
    /// `device_number` must report in its server's `configureddevices`
    /// list, or the connect is refused (rp.md § Device Identity Pin).
    /// Omitted, the entry binds whatever device its server lists there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub unique_id: Option<super::UniqueIdPin>,
    /// Mechanical settle time applied after the mount reports
    /// `Slewing == false`, before `slew` returns. Set per-rig (gear
    /// backlash, mount mass, etc.) — defaults to zero. Per-call
    /// `settle_after` on `slew` overrides this value (including
    /// `"0s"` to skip).
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub settle_after_slew: Option<Duration>,
    /// Assumed mount `GoTo` slew rate (arcsec/sec) used to size the
    /// predictive slew deadline. Defaults to 7200 (2°/s), a conservative
    /// slow-stepper rate; set per-rig for a tighter bound.
    #[serde(default)]
    pub slew_rate_arcsec_per_sec: SlewRateArcsecPerSec,
    /// Optional guider rp-managed service (rp.md § Guider Service).
    /// Guiding is mount-scoped — the guider corrects and dithers by
    /// moving the mount — so the block nests here; a guider without a
    /// mount is unrepresentable. `None` ⇒ the guiding MCP tools report
    /// "guider not configured".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guiding: Option<super::guiding::GuidingConfig>,
    /// Optional HTTP Basic Auth credentials for connecting to auth-enabled Alpaca services
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<rp_auth::config::ClientAuthConfig>,
    /// The operator's word that a power cut and the next power-up leave
    /// the mount where it parks, for a mount whose driver answers no
    /// `ParkMatchesPowerUpPose` Action; `get_park_state` reports it as
    /// `park_matches_power_up_pose`. A driver that lists the Action
    /// answers for itself. Absent, such a mount keeps its power through
    /// the day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_cut_keeps_pose: Option<bool>,
    /// The Meridian Flip Watch (rp.md § Meridian Flip Watch). Absent, it
    /// runs on [`MeridianFlipConfig::default`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meridian_flip: Option<MeridianFlipConfig>,
}

impl MountConfig {
    /// The watch's effective settings: the block, or the defaults when
    /// it is absent.
    #[must_use]
    pub fn meridian_flip(&self) -> MeridianFlipConfig {
        self.meridian_flip.unwrap_or_default()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use crate::config::load_config;

    #[test]
    fn power_cut_keeps_pose_is_optional_and_reads_either_way() {
        let bare: super::MountConfig =
            serde_json::from_value(serde_json::json!({"alpaca_url": "http://localhost:11122"}))
                .unwrap();
        assert_eq!(bare.power_cut_keeps_pose, None);
        assert!(serde_json::to_value(&bare)
            .unwrap()
            .get("power_cut_keeps_pose")
            .is_none());
        let vouched: super::MountConfig = serde_json::from_value(serde_json::json!({
            "alpaca_url": "http://localhost:11122",
            "power_cut_keeps_pose": true
        }))
        .unwrap();
        assert_eq!(vouched.power_cut_keeps_pose, Some(true));
    }

    fn mount_with(meridian_flip: serde_json::Value) -> Result<super::MountConfig, String> {
        serde_json::from_value(serde_json::json!({
            "alpaca_url": "http://localhost:11122",
            "meridian_flip": meridian_flip
        }))
        .map_err(|e| e.to_string())
    }

    #[test]
    fn an_absent_meridian_flip_block_runs_the_watch_on_its_defaults() {
        let bare: super::MountConfig =
            serde_json::from_value(serde_json::json!({"alpaca_url": "http://localhost:11122"}))
                .unwrap();
        assert_eq!(bare.meridian_flip, None);
        let flip = bare.meridian_flip();
        assert!(flip.enabled);
        assert_eq!(flip.poll_interval, Duration::from_secs(30));
        assert_eq!(flip.ack_timeout, Duration::from_mins(15));
        assert!(serde_json::to_value(&bare)
            .unwrap()
            .get("meridian_flip")
            .is_none());
    }

    #[test]
    fn a_meridian_flip_block_sets_each_field_and_defaults_the_rest() {
        let m = mount_with(serde_json::json!({"ack_timeout": "20m"})).unwrap();
        let flip = m.meridian_flip();
        assert!(flip.enabled);
        assert_eq!(flip.poll_interval, Duration::from_secs(30));
        assert_eq!(flip.ack_timeout, Duration::from_mins(20));
        let off = mount_with(serde_json::json!({"enabled": false, "poll_interval": "5s"})).unwrap();
        assert!(!off.meridian_flip().enabled);
        assert_eq!(off.meridian_flip().poll_interval, Duration::from_secs(5));
    }

    #[test]
    fn a_meridian_flip_block_round_trips() {
        let m =
            mount_with(serde_json::json!({"poll_interval": "10s", "ack_timeout": "5m"})).unwrap();
        let back: super::MountConfig =
            serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
        assert_eq!(back.meridian_flip, m.meridian_flip);
    }

    #[test]
    fn a_zero_meridian_flip_interval_is_rejected_by_name() {
        let error = mount_with(serde_json::json!({"poll_interval": "0s"})).unwrap_err();
        assert!(
            error.contains("equipment.mount.meridian_flip.poll_interval"),
            "{error}"
        );
        let error = mount_with(serde_json::json!({"ack_timeout": "0s"})).unwrap_err();
        assert!(
            error.contains("equipment.mount.meridian_flip.ack_timeout"),
            "{error}"
        );
    }

    #[test]
    fn an_unknown_meridian_flip_key_is_refused() {
        let error = mount_with(serde_json::json!({"margin": "5m"})).unwrap_err();
        assert!(error.contains("margin"), "{error}");
    }

    #[test]
    fn mount_config_minimal_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "mount": {
                        "alpaca_url": "http://localhost:11122"
                    }
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        let m = config.equipment.mount.as_ref().unwrap();
        assert_eq!(m.alpaca_url, "http://localhost:11122");
        assert_eq!(m.device_number, 0);
        assert!(m.settle_after_slew.is_none());
        assert!(m.auth.is_none());
    }

    #[test]
    fn mount_config_with_settle_and_auth() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "mount": {
                        "alpaca_url": "http://localhost:11122",
                        "device_number": 1,
                        "settle_after_slew": "3s",
                        "auth": {"username": "u", "password": "p"}
                    }
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        let m = config.equipment.mount.as_ref().unwrap();
        assert_eq!(m.device_number, 1);
        assert_eq!(m.settle_after_slew, Some(Duration::from_secs(3)));
        let auth = m.auth.as_ref().unwrap();
        assert_eq!(auth.username, "u");
        assert_eq!(auth.password, "p");
    }

    #[test]
    fn mount_config_slew_rate_defaults_to_7200() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "mount": {"alpaca_url": "http://localhost:11122"}
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        let m = config.equipment.mount.as_ref().unwrap();
        assert_eq!(m.slew_rate_arcsec_per_sec.value(), 7200.0);
    }

    #[test]
    fn mount_config_slew_rate_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "mount": {
                        "alpaca_url": "http://localhost:11122",
                        "slew_rate_arcsec_per_sec": 3600
                    }
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        let m = config.equipment.mount.as_ref().unwrap();
        assert_eq!(m.slew_rate_arcsec_per_sec.value(), 3600.0);
    }

    #[test]
    fn mount_config_slew_rate_rejects_non_positive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "mount": {
                        "alpaca_url": "http://localhost:11122",
                        "slew_rate_arcsec_per_sec": -1.0
                    }
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(
            err.contains("slew_rate_arcsec_per_sec must be a finite positive number"),
            "expected the validation message, got: {err}"
        );
    }

    #[test]
    fn slew_rate_newtype_validation_boundaries() {
        use super::SlewRateArcsecPerSec;
        assert_eq!(SlewRateArcsecPerSec::default().value(), 7200.0);
        assert_eq!(
            SlewRateArcsecPerSec::try_new(3600.0).unwrap().value(),
            3600.0
        );
        // The `<= 0.0` edge and the non-finite branch (unreachable from
        // JSON, defensive-only) are rejected and name the field.
        assert!(SlewRateArcsecPerSec::try_new(0.0)
            .unwrap_err()
            .contains("slew_rate_arcsec_per_sec"));
        assert!(SlewRateArcsecPerSec::try_new(-1.0).is_err());
        assert!(SlewRateArcsecPerSec::try_new(f64::NAN).is_err());
        assert!(SlewRateArcsecPerSec::try_new(f64::INFINITY).is_err());
    }

    #[test]
    fn mount_config_rejects_unknown_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "mount": {
                        "alpaca_url": "http://localhost:11122",
                        "park_on_disconnect": true
                    }
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("park_on_disconnect"), "{err}");
    }

    #[test]
    fn mount_config_omitted_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert!(config.equipment.mount.is_none());
    }
}
