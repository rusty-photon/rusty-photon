use std::time::Duration;

use rusty_photon_config::driver::FieldError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::camera::CameraConfig;
use super::cover_calibrator::CoverCalibratorConfig;
use super::dome::DomeConfig;
use super::filter_wheel::FilterWheelConfig;
use super::focuser::FocuserConfig;
use super::mount::{MountConfig, MERIDIAN_FLIP_SAFETY_ID};
use super::observing_conditions::ObservingConditionsConfig;
use super::optical_train::OpticalTrainConfig;
use super::rotator::RotatorConfig;
use super::safety_monitor::SafetyMonitorConfig;
use super::switch::SwitchConfig;

/// Default `temperature_event_delta_c`: half a degree is well above
/// focuser-probe noise and well under the drift that moves focus on a
/// typical refractor.
const DEFAULT_TEMPERATURE_EVENT_DELTA_C: f64 = 0.5;

/// The drift, in °C since the last emission, at which the Focuser
/// Temperature Watch emits `temperature_changed`
/// (`equipment.temperature_event_delta_c`, rp.md § Focuser Temperature
/// Watch).
///
/// Validated at load (parse-don't-validate): a zero, negative or
/// non-finite delta is rejected during deserialization — zero would
/// emit on every jitter of the probe — so a bad config fails at
/// startup rather than flooding the event stream all night. Serializes
/// transparently as the inner `f64`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct TemperatureEventDeltaC(f64);

impl TemperatureEventDeltaC {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field if `value` is non-finite or
    /// not positive.
    pub fn try_new(value: f64) -> Result<Self, String> {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!(
                "equipment.temperature_event_delta_c must be a finite positive number, got {value}"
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

impl Default for TemperatureEventDeltaC {
    fn default() -> Self {
        Self(DEFAULT_TEMPERATURE_EVENT_DELTA_C)
    }
}

impl TryFrom<f64> for TemperatureEventDeltaC {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

/// An equipment entry's identity pin (rp.md § Device Identity Pin).
///
/// The Alpaca `UniqueID` the device at the entry's `device_number` must
/// report in its server's `configureddevices` list, or the connect is
/// refused.
///
/// Validated at load (parse-don't-validate): an empty value, or one with
/// leading or trailing whitespace, is rejected during deserialization.
/// The pin is compared as written with the `UniqueID` the server lists,
/// padding stripped, so a padded pin could never match, and rejecting it
/// beats trimming a value the operator did not write. Serializes
/// transparently as the inner string; each field carrying one declares
/// its JSON Schema as a plain optional string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct UniqueIdPin(String);

impl UniqueIdPin {
    /// The single validating constructor.
    ///
    /// # Errors
    ///
    /// Returns a message naming the field if `value` is empty or has
    /// leading or trailing whitespace.
    pub fn try_new(value: String) -> Result<Self, String> {
        if value.is_empty() {
            return Err(
                "unique_id must not be empty; omit the key to leave the entry unpinned".into(),
            );
        }
        if value.trim() != value {
            return Err(format!(
                "unique_id must not have leading or trailing whitespace, got {value:?}"
            ));
        }
        Ok(Self(value))
    }

    /// The pinned `UniqueID`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for UniqueIdPin {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<UniqueIdPin> for String {
    fn from(pin: UniqueIdPin) -> Self {
        pin.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EquipmentConfig {
    /// Cadence of the reconnect supervisor's per-device session health
    /// checks (rp.md § Device Session Recovery; default `"30s"`). Dead
    /// sessions — a downstream service restarted, or a device that was
    /// unreachable at startup — are re-established at this interval.
    /// Must be greater than zero: a zero interval would turn the
    /// supervisor into a busy loop, so it is rejected at config load
    /// (parse-don't-validate).
    #[serde(
        default = "default_reconnect_interval",
        deserialize_with = "deserialize_reconnect_interval",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub reconnect_interval: Duration,
    /// Cadence of the Focuser Temperature Watch (rp.md § Focuser
    /// Temperature Watch; default `"30s"`): every interval, each
    /// connected focuser's probe is read once. Tens of seconds is
    /// plenty — a probe drifts a fraction of a degree per minute at
    /// most, and one read per focuser per interval is the whole cost.
    /// A drift is noticed within one interval plus one read timeout
    /// (5 s; the reads of a pass run concurrently, so that bound holds
    /// however many focusers are configured). Must be greater than
    /// zero (a busy loop otherwise), rejected at config load.
    #[serde(
        default = "default_temperature_poll_interval",
        deserialize_with = "deserialize_temperature_poll_interval",
        serialize_with = "humantime_serde::serialize"
    )]
    #[schemars(with = "String")]
    pub temperature_poll_interval: Duration,
    /// The drift since the last emission at which the watch emits
    /// `temperature_changed` (default `0.5` °C).
    #[serde(default)]
    pub temperature_event_delta_c: TemperatureEventDeltaC,
    #[serde(default)]
    pub cameras: Vec<CameraConfig>,
    /// Optical trains (rp.md § Optical Trains): ordered roster
    /// device-id lists, objective side first, terminating in a camera.
    /// The cross-array graph rules are validated by
    /// `crate::equipment::trains::TrainModel::try_from_equipment`.
    #[serde(default)]
    pub optical_trains: Vec<OpticalTrainConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<MountConfig>,
    #[serde(default)]
    pub focusers: Vec<FocuserConfig>,
    #[serde(default)]
    pub filter_wheels: Vec<FilterWheelConfig>,
    #[serde(default)]
    pub cover_calibrators: Vec<CoverCalibratorConfig>,
    #[serde(default)]
    pub safety_monitors: Vec<SafetyMonitorConfig>,
    #[serde(default)]
    pub switches: Vec<SwitchConfig>,
    #[serde(default)]
    pub rotators: Vec<RotatorConfig>,
    #[serde(default)]
    pub observing_conditions: Vec<ObservingConditionsConfig>,
    #[serde(default)]
    pub domes: Vec<DomeConfig>,
}

impl Default for EquipmentConfig {
    fn default() -> Self {
        Self {
            reconnect_interval: default_reconnect_interval(),
            temperature_poll_interval: default_temperature_poll_interval(),
            temperature_event_delta_c: TemperatureEventDeltaC::default(),
            cameras: Vec::new(),
            optical_trains: Vec::new(),
            mount: None,
            focusers: Vec::new(),
            filter_wheels: Vec::new(),
            cover_calibrators: Vec::new(),
            safety_monitors: Vec::new(),
            switches: Vec::new(),
            rotators: Vec::new(),
            observing_conditions: Vec::new(),
            domes: Vec::new(),
        }
    }
}

impl EquipmentConfig {
    /// Entries of one kind that pin the same `UniqueID` on the same server
    /// at two or more different `device_number`s, as a field-level error
    /// on every entry of that group. A server lists a device at one
    /// number, so the entries at all but one of those numbers could never
    /// bind; they would be refused every night with an error pointing at a
    /// twin's number (rp.md § Device Identity Pin).
    ///
    /// Entries that share the server, the `device_number` *and* the pin
    /// all address the one device and are consistent, so they are not
    /// flagged: rp accepts two entries for one device unpinned, and a pin
    /// they agree on changes nothing about that. The check is per server:
    /// a `UniqueID` can repeat across servers (two hosts, each with one
    /// serial-less camera of the same model, list the same index-based
    /// `UniqueID`), and there every entry binds.
    #[must_use]
    pub fn duplicate_pin_errors(&self) -> Vec<FieldError> {
        /// `(id, alpaca_url, device_number, pin)` of each entry of one kind.
        type Pinned<'a> = Vec<(&'a str, &'a str, u32, Option<&'a UniqueIdPin>)>;
        /// Pinned entries by `(server, pin)`, each as `(index, id, device_number)`.
        type Groups<'a> = std::collections::BTreeMap<(String, &'a str), Vec<(usize, &'a str, u32)>>;
        macro_rules! pinned {
            ($entries:expr) => {
                $entries
                    .iter()
                    .map(|e| {
                        (
                            e.id.as_str(),
                            e.alpaca_url.as_str(),
                            e.device_number,
                            e.unique_id.as_ref(),
                        )
                    })
                    .collect::<Pinned<'_>>()
            };
        }
        let kinds: [(&str, Pinned<'_>); 9] = [
            ("cameras", pinned!(self.cameras)),
            ("filter_wheels", pinned!(self.filter_wheels)),
            ("cover_calibrators", pinned!(self.cover_calibrators)),
            ("focusers", pinned!(self.focusers)),
            ("safety_monitors", pinned!(self.safety_monitors)),
            ("switches", pinned!(self.switches)),
            ("rotators", pinned!(self.rotators)),
            ("observing_conditions", pinned!(self.observing_conditions)),
            ("domes", pinned!(self.domes)),
        ];
        let mut errors = Vec::new();
        for (key, entries) in kinds {
            // Entries grouped by (server, pin), in roster order.
            let mut groups = Groups::new();
            for (index, (id, url, number, pin)) in entries.into_iter().enumerate() {
                if let Some(pin) = pin {
                    groups
                        .entry((server_key(url), pin.as_str()))
                        .or_default()
                        .push((index, id, number));
                }
            }
            for ((_, pin), members) in groups {
                let numbers: std::collections::BTreeSet<u32> =
                    members.iter().map(|&(_, _, number)| number).collect();
                if numbers.len() < 2 {
                    // One number: every entry addresses the same device.
                    continue;
                }
                let numbers: Vec<String> = numbers.iter().map(u32::to_string).collect();
                // Every member carries the error, so whichever entry an
                // editor has open shows it next to its own field.
                for &(index, id, number) in &members {
                    let others: Vec<String> = members
                        .iter()
                        .filter(|&&(other, _, _)| other != index)
                        .map(|(other, other_id, other_number)| {
                            format!(
                                "equipment.{key}.{other} ('{other_id}') at device_number \
                                 {other_number}"
                            )
                        })
                        .collect();
                    errors.push(FieldError {
                        path: format!("equipment.{key}.{index}.unique_id"),
                        msg: format!(
                            "UniqueID {pin:?} is pinned on the same server at device_number \
                             {} (this entry '{id}' at {number}; also {}); a server lists a \
                             device at one number, so the entries at all but one of those \
                             numbers could never bind",
                            numbers.join(" and "),
                            others.join(", ")
                        ),
                    });
                }
            }
        }
        errors.sort_by(|a, b| a.path.cmp(&b.path));
        errors
    }

    /// Every roster entry as `(kind key, index, id)`, kind by kind in the
    /// file's order. The mount has no entry here: it has no `id`.
    fn roster(&self) -> Vec<(&'static str, usize, &str)> {
        macro_rules! ids {
            ($key:literal, $entries:expr) => {
                $entries
                    .iter()
                    .enumerate()
                    .map(|(index, e)| ($key, index, e.id.as_str()))
            };
        }
        ids!("cameras", self.cameras)
            .chain(ids!("filter_wheels", self.filter_wheels))
            .chain(ids!("cover_calibrators", self.cover_calibrators))
            .chain(ids!("focusers", self.focusers))
            .chain(ids!("safety_monitors", self.safety_monitors))
            .chain(ids!("switches", self.switches))
            .chain(ids!("rotators", self.rotators))
            .chain(ids!("observing_conditions", self.observing_conditions))
            .chain(ids!("domes", self.domes))
            .collect()
    }

    /// Roster ids name one device each (rp.md § Power Switching): an id
    /// may not repeat, within a kind or across kinds, and no entry may be
    /// called `mount`, the id that names the mount. A power map's
    /// `devices` and a `disconnect_device` call address a device by its
    /// id alone. The error sits on every entry after the first that
    /// takes an id.
    #[must_use]
    pub fn roster_id_errors(&self) -> Vec<FieldError> {
        let mut first: std::collections::HashMap<&str, (&str, usize)> =
            std::collections::HashMap::new();
        let mut errors = Vec::new();
        for (key, index, id) in self.roster() {
            let path = format!("equipment.{key}.{index}.id");
            if id == MOUNT_ID {
                errors.push(FieldError {
                    path,
                    msg: format!(
                        "'{MOUNT_ID}' is the id that names the mount; give this entry another id"
                    ),
                });
            } else if key == "safety_monitors" && id == MERIDIAN_FLIP_SAFETY_ID {
                errors.push(FieldError {
                    path,
                    msg: format!(
                        "'{MERIDIAN_FLIP_SAFETY_ID}' is the id of the meridian flip watch's \
                         safety source; give this safety monitor another id"
                    ),
                });
            } else if let Some((other_key, other_index)) = first.get(id) {
                errors.push(FieldError {
                    path,
                    msg: format!(
                        "id '{id}' is already the id of equipment.{other_key}.{other_index}; \
                         roster ids are unique across every kind"
                    ),
                });
            } else {
                first.insert(id, (key, index));
            }
        }
        errors
    }

    /// The power map's rules that reach past its own entry (rp.md
    /// § Power Switching): every id an output's `devices` lists names a
    /// roster entry (`mount` only while a mount is configured), and an
    /// output that lists a safety monitor or a switch is protected.
    #[must_use]
    pub fn power_map_errors(&self) -> Vec<FieldError> {
        let kinds: std::collections::HashMap<&str, &str> = self
            .roster()
            .into_iter()
            .map(|(key, _, id)| (id, key))
            .collect();
        let mut errors = Vec::new();
        for (i, switch) in self.switches.iter().enumerate() {
            for (j, output) in switch.outputs.iter().enumerate() {
                for (k, device) in output.devices.iter().enumerate() {
                    let known = if device == MOUNT_ID {
                        self.mount.is_some()
                    } else {
                        kinds.contains_key(device.as_str())
                    };
                    if !known {
                        errors.push(FieldError {
                            path: format!("equipment.switches.{i}.outputs.{j}.devices.{k}"),
                            msg: format!(
                                "'{device}' names no roster entry (switch '{}', output '{}')",
                                switch.id, output.name
                            ),
                        });
                    }
                }
                if output.protected.is_some() {
                    continue;
                }
                let needs_protection =
                    output
                        .devices
                        .iter()
                        .find_map(|device| match kinds.get(device.as_str()) {
                            Some(&"safety_monitors") => Some(("safety monitor", device)),
                            Some(&"switches") => Some(("power box", device)),
                            _ => None,
                        });
                if let Some((kind, device)) = needs_protection {
                    errors.push(FieldError {
                        path: format!("equipment.switches.{i}.outputs.{j}.protected"),
                        msg: format!(
                            "output '{}' feeds {kind} '{device}', so it must be protected: \
                             say why it is never switched off (switch '{}')",
                            output.name, switch.id
                        ),
                    });
                }
            }
        }
        errors
    }
}

/// The id that names the singular mount wherever the roster's ids are
/// used: in a power map's `devices`, and in `disconnect_device` and
/// `connect_device`. No roster entry may take it.
pub const MOUNT_ID: &str = "mount";

/// The server an `alpaca_url` names, spelled one way: parsed and
/// re-serialized, so a trailing slash, the host's case or an explicit
/// default port do not hide a duplicate. Two names for one host
/// (`localhost` and `127.0.0.1`) still read as two servers. A URL that
/// does not parse is compared as written.
fn server_key(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(|_| url.to_string(), |parsed| parsed.to_string())
}

const fn default_reconnect_interval() -> Duration {
    Duration::from_secs(30)
}

fn deserialize_reconnect_interval<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_positive_interval(deserializer, "equipment.reconnect_interval")
}

const fn default_temperature_poll_interval() -> Duration {
    Duration::from_secs(30)
}

fn deserialize_temperature_poll_interval<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_positive_interval(deserializer, "equipment.temperature_poll_interval")
}

/// A humantime interval that must be greater than zero — both cadences
/// here are loops, and a zero interval would make either a busy loop.
pub(super) fn deserialize_positive_interval<'de, D>(
    deserializer: D,
    field: &'static str,
) -> Result<Duration, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let interval: Duration = humantime_serde::deserialize(deserializer)?;
    if interval.is_zero() {
        return Err(serde::de::Error::custom(format!(
            "{field} must be greater than zero"
        )));
    }
    Ok(interval)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use crate::config::load_config;
    use crate::config::test_support::MINIMAL_CONFIG_JSON;

    fn equipment(value: serde_json::Value) -> super::EquipmentConfig {
        serde_json::from_value(value).unwrap()
    }

    fn paths(errors: &[rusty_photon_config::driver::FieldError]) -> Vec<&str> {
        errors.iter().map(|e| e.path.as_str()).collect()
    }

    #[test]
    fn a_roster_id_repeated_across_kinds_is_rejected_on_the_later_entry() {
        let config = equipment(serde_json::json!({
            "cameras": [{"id": "ppba", "alpaca_url": "http://127.0.0.1:11121"}],
            "switches": [{"id": "ppba", "alpaca_url": "http://127.0.0.1:11112"}],
            "observing_conditions": [{"id": "ppba-weather", "alpaca_url": "http://127.0.0.1:11112"}]
        }));

        let errors = config.roster_id_errors();

        assert_eq!(paths(&errors), vec!["equipment.switches.0.id"]);
        assert!(
            errors[0].msg.contains("equipment.cameras.0"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn an_entry_called_mount_is_rejected() {
        let config = equipment(serde_json::json!({
            "focusers": [{"id": "mount", "alpaca_url": "http://127.0.0.1:11113"}]
        }));

        let errors = config.roster_id_errors();

        assert_eq!(paths(&errors), vec!["equipment.focusers.0.id"]);
        assert!(
            errors[0].msg.contains("names the mount"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn a_safety_monitor_called_meridian_flip_is_rejected() {
        let config = equipment(serde_json::json!({
            "safety_monitors": [{"id": "meridian-flip", "alpaca_url": "http://127.0.0.1:11114"}]
        }));

        let errors = config.roster_id_errors();

        assert_eq!(paths(&errors), vec!["equipment.safety_monitors.0.id"]);
        assert!(
            errors[0]
                .msg
                .contains("meridian flip watch's safety source"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn a_device_of_another_kind_may_be_called_meridian_flip() {
        let config = equipment(serde_json::json!({
            "focusers": [{"id": "meridian-flip", "alpaca_url": "http://127.0.0.1:11113"}]
        }));

        assert_eq!(paths(&config.roster_id_errors()), Vec::<&str>::new());
    }

    #[test]
    fn a_power_map_device_must_name_a_roster_entry() {
        let config = equipment(serde_json::json!({
            "cameras": [{"id": "main-cam", "alpaca_url": "http://127.0.0.1:11121"}],
            "switches": [{
                "id": "ppba", "alpaca_url": "http://127.0.0.1:11112",
                "outputs": [{"name": "Quad 12V Output", "devices": ["main-cam", "mian-cam", "mount"]}]
            }]
        }));

        let errors = config.power_map_errors();

        assert_eq!(
            paths(&errors),
            vec![
                "equipment.switches.0.outputs.0.devices.1",
                "equipment.switches.0.outputs.0.devices.2"
            ]
        );
        assert!(
            errors[0].msg.contains("'mian-cam' names no roster entry"),
            "{}",
            errors[0].msg
        );
    }

    #[test]
    fn mount_names_the_mount_in_a_power_map_once_one_is_configured() {
        let config = equipment(serde_json::json!({
            "mount": {"alpaca_url": "http://127.0.0.1:11117"},
            "switches": [{
                "id": "ppba", "alpaca_url": "http://127.0.0.1:11112",
                "outputs": [{"name": "Quad 12V Output", "devices": ["mount"]}]
            }]
        }));

        assert_eq!(config.power_map_errors(), Vec::new());
    }

    #[test]
    fn an_output_feeding_a_safety_monitor_or_a_power_box_must_be_protected() {
        let config = equipment(serde_json::json!({
            "safety_monitors": [{"id": "roof", "alpaca_url": "http://127.0.0.1:11114"}],
            "switches": [
                {
                    "id": "ppba", "alpaca_url": "http://127.0.0.1:11112",
                    "outputs": [
                        {"name": "Quad 12V Output", "devices": ["roof"]},
                        {"name": "USB Hub", "devices": ["upb"]},
                        {"name": "Adjustable Output", "devices": ["roof"], "protected": "the roof sensor runs off it"}
                    ]
                },
                {"id": "upb", "alpaca_url": "http://127.0.0.1:11116"}
            ]
        }));

        let errors = config.power_map_errors();

        assert_eq!(
            paths(&errors),
            vec![
                "equipment.switches.0.outputs.0.protected",
                "equipment.switches.0.outputs.1.protected"
            ]
        );
        assert!(
            errors[0].msg.contains("safety monitor 'roof'"),
            "{}",
            errors[0].msg
        );
        assert!(
            errors[1].msg.contains("power box 'upb'"),
            "{}",
            errors[1].msg
        );
    }

    #[test]
    fn equipment_config_rejects_unknown_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {"rotator": {}},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("rotator"), "{err}");
    }

    #[test]
    fn reconnect_interval_omitted_applies_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, MINIMAL_CONFIG_JSON).unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.equipment.reconnect_interval, Duration::from_secs(30));
    }

    /// A zero interval would turn the supervisor into a busy loop, so
    /// the config loader rejects it with the field named.
    #[test]
    fn reconnect_interval_rejects_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {"reconnect_interval": "0s"},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(
            err.contains("reconnect_interval must be greater than zero"),
            "{err}"
        );
    }

    #[test]
    fn temperature_watch_knobs_omitted_apply_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, MINIMAL_CONFIG_JSON).unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.equipment.temperature_poll_interval,
            Duration::from_secs(30)
        );
        assert_eq!(config.equipment.temperature_event_delta_c.value(), 0.5);
    }

    #[test]
    fn temperature_watch_knobs_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {
                    "temperature_poll_interval": "200ms",
                    "temperature_event_delta_c": 1.5
                },
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.equipment.temperature_poll_interval,
            Duration::from_millis(200)
        );
        assert_eq!(config.equipment.temperature_event_delta_c.value(), 1.5);
    }

    /// A zero interval would be a busy loop, so the loader rejects it
    /// with the field named — the same rule as `reconnect_interval`.
    #[test]
    fn temperature_poll_interval_rejects_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {"temperature_poll_interval": "0s"},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(
            err.contains("temperature_poll_interval must be greater than zero"),
            "{err}"
        );
    }

    /// A zero delta would emit on every jitter of the probe; a negative
    /// one could never be reached. Both fail at load, naming the field.
    #[test]
    fn temperature_event_delta_rejects_non_positive_values() {
        for bad in ["0", "-0.5", "1e400"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            std::fs::write(
                &path,
                format!(
                    r#"{{
                        "session": {{"data_directory": "/tmp/rp-test"}},
                        "equipment": {{"temperature_event_delta_c": {bad}}},
                        "server": {{ "port": 0 }}
                    }}"#
                ),
            )
            .unwrap();

            let err = load_config(&path).unwrap_err().to_string();
            assert!(
                err.contains("temperature_event_delta_c must be a finite positive number")
                    || err.contains("number out of range"),
                "delta {bad}: {err}"
            );
        }
        assert!(super::TemperatureEventDeltaC::try_new(f64::NAN).is_err());
        assert!(super::TemperatureEventDeltaC::try_new(f64::INFINITY).is_err());
    }

    fn config_with_equipment(equipment: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            format!(
                r#"{{
                    "session": {{"data_directory": "/tmp/rp-test"}},
                    "equipment": {equipment},
                    "server": {{ "port": 0 }}
                }}"#
            ),
        )
        .unwrap();
        (dir, path)
    }

    /// The pin is accepted on an array kind and on the singular mount,
    /// and is held verbatim.
    #[test]
    fn unique_id_pin_loads_on_array_entries_and_the_mount() {
        let (_dir, path) = config_with_equipment(
            r#"{
                "cameras": [{"id": "qhy600m", "alpaca_url": "http://127.0.0.1:11121",
                             "device_number": 1, "unique_id": "QHY600M-a1b2 c3"}],
                "mount": {"alpaca_url": "http://127.0.0.1:11117",
                          "unique_id": "GTi-mount-1"}
            }"#,
        );
        let config = load_config(&path).unwrap();
        let camera_pin = config.equipment.cameras[0].unique_id.as_ref().unwrap();
        assert_eq!(camera_pin.as_str(), "QHY600M-a1b2 c3");
        let mount_pin = config.equipment.mount.unwrap().unique_id.unwrap();
        assert_eq!(mount_pin.as_str(), "GTi-mount-1");
    }

    #[test]
    fn an_absent_unique_id_leaves_the_entry_unpinned() {
        let (_dir, path) = config_with_equipment(
            r#"{"switches": [{"id": "ppba", "alpaca_url": "http://127.0.0.1:11112"}]}"#,
        );
        let config = load_config(&path).unwrap();
        assert!(config.equipment.switches[0].unique_id.is_none());
    }

    /// An empty or padded pin could never match a listed `UniqueID`, so
    /// it fails the load instead of refusing the device every night.
    #[test]
    fn unique_id_pin_rejects_empty_and_padded_values() {
        for (bad, needle) in [
            (r#""""#, "unique_id must not be empty"),
            (r#"" QHY600M-a1b2""#, "leading or trailing whitespace"),
            (r#""QHY600M-a1b2\n""#, "leading or trailing whitespace"),
        ] {
            let (_dir, path) = config_with_equipment(&format!(
                r#"{{"focusers": [{{"id": "f", "alpaca_url": "http://127.0.0.1:11113",
                                    "unique_id": {bad}}}]}}"#
            ));
            let err = load_config(&path).unwrap_err().to_string();
            assert!(err.contains(needle), "pin {bad}: {err}");
        }
    }

    /// Entries of one kind pinning one `UniqueID` at different numbers on
    /// one server all fail validation, each naming the numbers and the
    /// others, so an editor sees the error on whichever entry it has open;
    /// spelling the URL differently (a trailing slash) does not hide the
    /// duplicate. The same pin on two kinds (a camera and the filter
    /// wheel sharing its handle) is legal, and so is the same pin on two
    /// servers (index-based serial-less `UniqueID`s repeat across hosts).
    #[test]
    fn duplicate_pins_within_a_kind_are_rejected_on_every_entry() {
        let (_dir, path) = config_with_equipment(
            r#"{
                "cameras": [
                    {"id": "imaging", "alpaca_url": "http://127.0.0.1:11121",
                     "device_number": 0, "unique_id": "QHY600M-a1b2"},
                    {"id": "guide", "alpaca_url": "http://127.0.0.1:11121",
                     "device_number": 1},
                    {"id": "imaging-copy", "alpaca_url": "http://127.0.0.1:11121/",
                     "device_number": 2, "unique_id": "QHY600M-a1b2"},
                    {"id": "other-host", "alpaca_url": "http://pier2.example:11121",
                     "device_number": 0, "unique_id": "QHY600M-a1b2"}
                ],
                "filter_wheels": [{"id": "cfw", "alpaca_url": "http://127.0.0.1:11121",
                                   "unique_id": "QHY600M-a1b2"}]
            }"#,
        );
        let contents = std::fs::read_to_string(&path).unwrap();
        let config: crate::config::Config = serde_json::from_str(&contents).unwrap();

        let errors = config.equipment.duplicate_pin_errors();

        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "equipment.cameras.0.unique_id",
                "equipment.cameras.2.unique_id"
            ]
        );
        assert!(
            errors[0]
                .msg
                .contains("device_number 0 and 2 (this entry 'imaging' at 0; also equipment.cameras.2 ('imaging-copy') at device_number 2)"),
            "{}",
            errors[0].msg
        );
        assert!(
            errors[1]
                .msg
                .contains("(this entry 'imaging-copy' at 2; also equipment.cameras.0 ('imaging') at device_number 0)"),
            "{}",
            errors[1].msg
        );
        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("equipment.cameras.0.unique_id"), "{err}");
    }

    /// Entries that share the server, the `device_number` and the pin all
    /// address one device, so they load: rp accepts two entries for one
    /// device unpinned, and a pin they agree on is consistent with that.
    #[test]
    fn entries_for_one_device_load_pinned_alike_or_unpinned() {
        let (_dir, path) = config_with_equipment(
            r#"{
                "cameras": [
                    {"id": "a", "alpaca_url": "http://127.0.0.1:11121", "device_number": 0},
                    {"id": "b", "alpaca_url": "http://127.0.0.1:11121", "device_number": 0},
                    {"id": "c", "alpaca_url": "http://127.0.0.1:11121", "device_number": 1,
                     "unique_id": "QHY600M-a1b2"},
                    {"id": "d", "alpaca_url": "http://127.0.0.1:11121/", "device_number": 1,
                     "unique_id": "QHY600M-a1b2"}
                ]
            }"#,
        );
        let config = load_config(&path).unwrap();
        assert_eq!(config.equipment.duplicate_pin_errors(), Vec::new());
    }

    /// A group mixing entries at one number with one at another is a
    /// conflict for all of them: each is flagged, and the message names
    /// both numbers without claiming the same-number entries conflict
    /// with each other.
    #[test]
    fn a_pin_at_two_numbers_flags_every_entry_including_those_sharing_one() {
        let (_dir, path) = config_with_equipment(
            r#"{
                "focusers": [
                    {"id": "f0", "alpaca_url": "http://127.0.0.1:11113", "device_number": 0,
                     "unique_id": "EAF-1234"},
                    {"id": "f0-alias", "alpaca_url": "http://127.0.0.1:11113",
                     "device_number": 0, "unique_id": "EAF-1234"},
                    {"id": "f1", "alpaca_url": "http://127.0.0.1:11113", "device_number": 1,
                     "unique_id": "EAF-1234"}
                ]
            }"#,
        );
        let contents = std::fs::read_to_string(&path).unwrap();
        let config: crate::config::Config = serde_json::from_str(&contents).unwrap();

        let errors = config.equipment.duplicate_pin_errors();

        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "equipment.focusers.0.unique_id",
                "equipment.focusers.1.unique_id",
                "equipment.focusers.2.unique_id",
            ]
        );
        for error in &errors {
            assert!(
                error.msg.contains("at device_number 0 and 1"),
                "the message must name both numbers: {}",
                error.msg
            );
            assert!(
                error
                    .msg
                    .contains("the entries at all but one of those numbers"),
                "{}",
                error.msg
            );
        }
        assert!(
            errors[1].msg.contains(
                "(this entry 'f0-alias' at 0; also equipment.focusers.0 ('f0') at device_number 0, \
                 equipment.focusers.2 ('f1') at device_number 1)"
            ),
            "{}",
            errors[1].msg
        );
    }

    /// A pin serializes back as the plain string it was loaded from, so
    /// a setup-page save persists what the operator wrote.
    #[test]
    fn unique_id_pin_round_trips_as_a_plain_string() {
        let pin = super::UniqueIdPin::try_new("ZWO:ASI1600MM:noserial-0".to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(&pin).unwrap(),
            serde_json::json!("ZWO:ASI1600MM:noserial-0")
        );
    }

    /// The schema advertises the pin as an optional plain string, the
    /// shape the setup page's schema walker renders as a text input
    /// (docs/crates/rusty-photon-setup.md § Fields).
    #[test]
    fn unique_id_schema_is_an_optional_string() {
        let schema = schemars::schema_for!(crate::config::DomeConfig);
        let value = serde_json::to_value(&schema).unwrap();
        let field = value
            .pointer("/properties/unique_id")
            .expect("schema must carry the unique_id property");
        assert_eq!(
            field.pointer("/type").unwrap(),
            &serde_json::json!(["string", "null"])
        );
    }

    #[test]
    fn reconnect_interval_parses_humantime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {"reconnect_interval": "500ms"},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.equipment.reconnect_interval,
            Duration::from_millis(500)
        );
    }
}
