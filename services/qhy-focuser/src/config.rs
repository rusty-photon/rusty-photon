//! Configuration types for the QHY Q-Focuser driver

pub use rusty_photon_server_config::AlpacaServerConfig;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Main configuration structure
///
/// `deny_unknown_fields` so typoed or removed keys fail loudly at load
/// instead of being silently ignored.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub serial: SerialConfig,
    pub server: AlpacaServerConfig,
    pub focuser: FocuserConfig,
}

impl rusty_photon_config::ConfigFile for Config {}

/// Where each device's ASCOM `UniqueID` lives in the config file: the JSON
/// pointers the startup bootstrap mints into.
pub const IDENTITY_POINTERS: &[&str] = &["/focuser/unique_id"];

impl Default for Config {
    fn default() -> Self {
        Self {
            serial: SerialConfig::default(),
            server: AlpacaServerConfig::new(11113),
            focuser: FocuserConfig::default(),
        }
    }
}

/// Serial port configuration
///
/// `deny_unknown_fields` so typoed or removed keys fail loudly at load
/// instead of being silently ignored.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SerialConfig {
    pub port: String,
    #[serde(default = "default_baud_rate")]
    pub baud_rate: u32,
    // `humantime_serde` stores the duration as a string (e.g. "1s"); schemars
    // describes it as a string so the schema matches the wire form.
    #[serde(default = "default_polling_interval", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub polling_interval: Duration,
    #[serde(default = "default_timeout", with = "humantime_serde")]
    #[schemars(with = "String")]
    pub timeout: Duration,
}

/// Focuser device configuration
///
/// `deny_unknown_fields` so typoed or removed keys fail loudly at load
/// instead of being silently ignored.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FocuserConfig {
    pub name: String,
    /// ASCOM `UniqueID`. Minted as a `UUIDv4` on first run by
    /// `rusty_photon_config::materialize_identity` (JSON pointer
    /// `/focuser/unique_id`), persisted, and never overwritten. Defaults to an
    /// empty string so an absent or empty value triggers minting rather than
    /// reusing a hardcoded literal.
    #[serde(default)]
    pub unique_id: String,
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_step")]
    pub max_step: u32,
    #[serde(default)]
    pub speed: u8,
    #[serde(default)]
    pub reverse: bool,
}

const fn default_baud_rate() -> u32 {
    9600
}

const fn default_polling_interval() -> Duration {
    Duration::from_secs(1)
}

const fn default_timeout() -> Duration {
    Duration::from_secs(2)
}

const fn default_true() -> bool {
    true
}

const fn default_max_step() -> u32 {
    64_000
}

/// Platform-dependent default serial port. Both values are placeholders the
/// operator replaces with the real device path: until then the driver
/// serves the focuser as not connected, and a connect answers `NOT_CONNECTED` naming
/// the port, on Windows (`COM3`) exactly as on Unix (`/dev/ttyACM0`).
#[cfg(windows)]
const DEFAULT_SERIAL_PORT: &str = "COM3";
#[cfg(not(windows))]
const DEFAULT_SERIAL_PORT: &str = "/dev/ttyACM0";

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_SERIAL_PORT.to_string(),
            baud_rate: default_baud_rate(),
            polling_interval: default_polling_interval(),
            timeout: default_timeout(),
        }
    }
}

impl Default for FocuserConfig {
    fn default() -> Self {
        Self {
            name: "QHY Q-Focuser".to_string(),
            // Empty by default; minted as a UUIDv4 on first run and persisted by
            // `rusty_photon_config::materialize_identity`.
            unique_id: String::new(),
            description: "QHY Q-Focuser (EAF) Stepper Motor Controller".to_string(),
            enabled: true,
            max_step: default_max_step(),
            speed: 0,
            reverse: false,
        }
    }
}

/// Load configuration from a JSON file
///
/// # Errors
///
/// Returns the read error if the file cannot be read, or the JSON error if its
/// contents do not parse as a [`Config`].
pub fn load_config(
    path: &Path,
) -> std::result::Result<Config, Box<dyn std::error::Error + Send + Sync>> {
    let content = std::fs::read_to_string(path)?;
    let config: Config = serde_json::from_str(&content)?;
    Ok(config)
}

/// CLI overrides layered over the file config.
///
/// Tracks which fields are pinned by a command-line flag so the setup pages
/// can show a pinned field and never persist it (see
/// `docs/services/qhy-focuser.md` "Setup pages").
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    /// `--port` → `serial.port`.
    pub serial_port: Option<String>,
    /// `--server-port` → `server.port`.
    pub server_port: Option<u16>,
}

impl CliOverrides {
    /// Dotted JSON paths currently pinned by an active override. Shown pinned
    /// on the setup pages and skipped by a save.
    #[must_use]
    pub fn pinned_paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        if self.serial_port.is_some() {
            paths.push("serial.port".to_string());
        }
        if self.server_port.is_some() {
            paths.push("server.port".to_string());
        }
        paths
    }

    /// Apply the overrides onto `config` in place.
    pub fn apply(&self, config: &mut Config) {
        if let Some(port) = &self.serial_port {
            config.serial.port.clone_from(port);
        }
        if let Some(port) = self.server_port {
            config.server.port = port;
        }
    }
}

/// Load the effective config: the file at `path` if it exists, else
/// `Config::default()`, with CLI `overrides` applied on top.
///
/// This is what the running driver uses. A present-but-corrupt file is
/// surfaced (naming the path) rather than silently reset.
///
/// # Errors
///
/// Returns a message naming the path if the file exists but cannot be read or
/// does not parse as a [`Config`]; an absent file is the default, not an error.
pub fn load_effective_config(
    path: &Path,
    overrides: &CliOverrides,
) -> std::result::Result<Config, Box<dyn std::error::Error + Send + Sync>> {
    let mut config = rusty_photon_config::load_file::<Config>(path)?.unwrap_or_default();
    overrides.apply(&mut config);
    Ok(config)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// A hand-written file that leaves out the device sections gains each
    /// one from the defaults, with a minted id, and then loads.
    #[test]
    #[cfg_attr(miri, ignore)] // the save fsyncs the config's directory, which Miri does not support
    fn bootstrap_fills_left_out_device_sections_from_the_defaults() {
        let default = serde_json::to_value(Config::default()).unwrap();
        let sections: Vec<&str> = IDENTITY_POINTERS
            .iter()
            .map(|pointer| pointer.split('/').nth(1).unwrap())
            .collect();
        let mut written = default.clone();
        for section in &sections {
            written.as_object_mut().unwrap().remove(*section).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, written.to_string()).unwrap();

        rusty_photon_config::materialize_identity::<Config>(&path, &default, IDENTITY_POINTERS)
            .unwrap();

        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for section in sections {
            let mut got = on_disk[section].clone();
            let id = got.as_object_mut().unwrap().remove("unique_id").unwrap();
            assert!(!id.as_str().unwrap().is_empty(), "{section}: {id}");
            let mut want = default[section].clone();
            want.as_object_mut().unwrap().remove("unique_id");
            assert_eq!(got, want, "{section}");
        }
        rusty_photon_config::load_file::<Config>(&path)
            .unwrap()
            .unwrap();
    }

    #[test]
    fn default_config_has_expected_values() {
        let config = Config::default();

        assert_eq!(config.focuser.name, "QHY Q-Focuser");
        assert!(config.focuser.enabled);
        assert_eq!(config.focuser.max_step, 64_000);
        assert_eq!(config.focuser.speed, 0);
        assert!(!config.focuser.reverse);

        #[cfg(not(windows))]
        assert_eq!(config.serial.port, "/dev/ttyACM0");
        #[cfg(windows)]
        assert_eq!(config.serial.port, "COM3");
        assert_eq!(config.serial.baud_rate, 9600);
        assert_eq!(config.serial.polling_interval, Duration::from_secs(1));
        assert_eq!(config.serial.timeout, Duration::from_secs(2));

        assert_eq!(config.server.port, 11113);
        assert_eq!(config.server.bind_address.to_string(), "0.0.0.0");
    }

    #[test]
    fn focuser_config_default() {
        let config = FocuserConfig::default();

        assert_eq!(config.name, "QHY Q-Focuser");
        // `unique_id` defaults to empty so it is minted on first run rather than
        // reusing a hardcoded literal (see `resolve_and_init` in main.rs).
        assert_eq!(config.unique_id, "");
        assert_ne!(config.description, "");
        assert!(config.enabled);
        assert_eq!(config.max_step, 64_000);
        assert_eq!(config.speed, 0);
        assert!(!config.reverse);
    }

    #[test]
    fn serial_config_default() {
        let config = SerialConfig::default();

        #[cfg(not(windows))]
        assert_eq!(config.port, "/dev/ttyACM0");
        #[cfg(windows)]
        assert_eq!(config.port, "COM3");
        assert_eq!(config.baud_rate, 9600);
        assert_eq!(config.polling_interval, Duration::from_secs(1));
        assert_eq!(config.timeout, Duration::from_secs(2));
    }

    #[test]
    fn config_serializes_to_json() {
        let config = Config::default();
        let json = serde_json::to_string(&config).unwrap();

        assert!(json.contains("QHY Q-Focuser"));
        #[cfg(not(windows))]
        assert!(json.contains("/dev/ttyACM0"));
        #[cfg(windows)]
        assert!(json.contains("COM3"));
        assert!(json.contains("9600"));
        assert!(json.contains("11113"));
    }

    #[test]
    fn config_deserializes_from_json() {
        let json = r#"{
            "serial": {
                "port": "/dev/ttyACM0",
                "baud_rate": 115200,
                "polling_interval": "2s",
                "timeout": "5s"
            },
            "server": {
                "port": 8080
            },
            "focuser": {
                "name": "Test Focuser",
                "unique_id": "test-focuser-001",
                "description": "Test focuser description",
                "enabled": true,
                "max_step": 100000,
                "speed": 3,
                "reverse": true
            }
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();

        assert_eq!(config.focuser.name, "Test Focuser");
        assert_eq!(config.focuser.unique_id, "test-focuser-001");
        assert!(config.focuser.enabled);
        assert_eq!(config.focuser.max_step, 100_000);
        assert_eq!(config.focuser.speed, 3);
        assert!(config.focuser.reverse);

        assert_eq!(config.serial.port, "/dev/ttyACM0");
        assert_eq!(config.serial.baud_rate, 115_200);
        assert_eq!(config.serial.polling_interval, Duration::from_secs(2));
        assert_eq!(config.serial.timeout, Duration::from_secs(5));
        assert_eq!(config.server.port, 8080);
    }

    #[test]
    fn config_deserializes_with_defaults() {
        let json = r#"{
            "serial": {
                "port": "/dev/ttyUSB1"
            },
            "server": {
                "port": 9000
            },
            "focuser": {
                "name": "Minimal Focuser",
                "unique_id": "min-focuser-001",
                "description": "Minimal config"
            }
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();

        assert_eq!(config.focuser.name, "Minimal Focuser");
        assert_eq!(config.serial.port, "/dev/ttyUSB1");
        assert_eq!(config.serial.baud_rate, 9600);
        assert_eq!(config.serial.polling_interval, Duration::from_secs(1));
        assert_eq!(config.serial.timeout, Duration::from_secs(2));
        assert!(config.focuser.enabled);
        assert_eq!(config.focuser.max_step, 64_000);
        assert_eq!(config.focuser.speed, 0);
        assert!(!config.focuser.reverse);
    }

    #[test]
    fn config_deserializes_with_omitted_unique_id() {
        // A config that omits `unique_id` must still parse, defaulting the field
        // to empty so first-run minting fills it.
        let json = r#"{
            "serial": { "port": "/dev/ttyUSB1" },
            "server": { "port": 9000 },
            "focuser": {
                "name": "No-ID Focuser",
                "description": "unique_id omitted"
            }
        }"#;

        let config: Config = serde_json::from_str(json).unwrap();

        assert_eq!(config.focuser.name, "No-ID Focuser");
        assert_eq!(config.focuser.unique_id, "");
    }

    #[test]
    fn a_typoed_top_level_field_is_rejected_loudly() {
        let err = serde_json::from_str::<Config>(r#"{"serial_typo": 1}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("serial_typo"), "{err}");
    }

    #[test]
    fn a_typoed_serial_field_is_rejected_loudly() {
        let err = serde_json::from_str::<SerialConfig>(r#"{"port": "/dev/ttyACM0", "baud": 9600}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("baud"), "{err}");
    }

    #[test]
    fn a_typoed_focuser_field_is_rejected_loudly() {
        let err = serde_json::from_str::<FocuserConfig>(
            r#"{"name": "F", "description": "d", "max_stpe": 1000}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("max_stpe"), "{err}");
    }

    #[test]
    fn config_clone_works() {
        let config = Config::default();
        let cloned = config.clone();

        assert_eq!(config.focuser.name, cloned.focuser.name);
        assert_eq!(config.serial.port, cloned.serial.port);
        assert_eq!(config.server.port, cloned.server.port);
    }

    #[test]
    fn config_debug_works() {
        let config = Config::default();
        let debug_str = format!("{config:?}");

        assert!(debug_str.contains("Config"));
        assert!(debug_str.contains("FocuserConfig"));
        assert!(debug_str.contains("SerialConfig"));
        assert!(debug_str.contains("AlpacaServerConfig"));
    }

    #[test]
    fn load_config_from_file() {
        let dir = std::env::temp_dir().join("qhy_focuser_test_load_config");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        let json = r#"{
            "serial": { "port": "/dev/ttyUSB0", "baud_rate": 115200 },
            "server": { "port": 9999 },
            "focuser": {
                "name": "Test Focuser",
                "unique_id": "test-001",
                "description": "A test focuser",
                "speed": 7
            }
        }"#;
        std::fs::write(&path, json).unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.serial.port, "/dev/ttyUSB0");
        assert_eq!(config.serial.baud_rate, 115_200);
        assert_eq!(config.server.port, 9999);
        assert_eq!(config.focuser.name, "Test Focuser");
        assert_eq!(config.focuser.speed, 7);

        // Cleanup
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_config_nonexistent_file() {
        let path = std::path::PathBuf::from("/tmp/qhy_focuser_nonexistent_config_12345.json");
        let result = load_config(&path);
        assert!(result.is_err());
    }

    #[test]
    fn load_config_invalid_json() {
        let dir = std::env::temp_dir().join("qhy_focuser_test_invalid_json");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad_config.json");

        std::fs::write(&path, "this is not valid json").unwrap();

        let result = load_config(&path);
        assert!(result.is_err());

        // Cleanup
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod doctor_toml_parity {
    use rusty_photon_server_config::doctor_toml::{parse, ServerClass};

    use super::Config;

    /// `pkg/doctor.toml` is this service's catalog entry for
    /// `rusty-photon-doctor` and must match the config defaults
    /// (docs/services/doctor.md §The derived catalog).
    #[test]
    fn pkg_doctor_toml_matches_config_defaults() {
        let meta = parse(include_str!("../pkg/doctor.toml")).unwrap();
        assert_eq!(meta.port, Config::default().server.port);
        assert_eq!(meta.class, ServerClass::Alpaca);

        // The declared serial pointer must resolve, in the serialized
        // default config, to the declared platform default.
        let serial = meta.serial.unwrap();
        let value = serde_json::to_value(Config::default()).unwrap();
        let port = value.pointer(&serial.pointer).unwrap().as_str().unwrap();
        #[cfg(unix)]
        assert_eq!(port, serial.default_unix);
        #[cfg(windows)]
        assert_eq!(port, serial.default_windows);
        assert_eq!(serial.gate, None);

        // Hardware-measured USB identity; pins the file against edits.
        // The board is a GigaDevice GD32 speaking USB-CDC, so these are the
        // microcontroller's ids, not QHY's. No usb_model: the descriptor is
        // the stock "GD32-CDC_ACM" and names the MCU, not the focuser.
        let usb = meta.usb.unwrap();
        assert_eq!(usb.vendor, "28e9");
        assert_eq!(usb.product.as_deref(), Some("018a"));
        assert_eq!(usb.model, None);
    }
}

#[cfg(test)]
mod persisted_config_shape {
    use rusty_photon_server_config::unset::explicit_nulls;

    use super::Config;

    /// An unset optional field is spelled by its key's absence, never by an
    /// explicit `null` — see [`rusty_photon_server_config::unset`] for why.
    /// A field that grows without `skip_serializing_if` trips here rather
    /// than filling operators' config files with nulls.
    #[test]
    fn the_default_config_persists_no_explicit_nulls() {
        let persisted = serde_json::to_value(Config::default()).unwrap();
        assert_eq!(
            explicit_nulls(&persisted),
            Vec::<String>::new(),
            "unset optional fields must be omitted, not written as null: {persisted}"
        );
    }
}
