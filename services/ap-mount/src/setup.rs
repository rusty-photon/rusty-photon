//! The driver's half of its setup pages: what `rusty-photon-setup` needs to
//! know of ap-mount's configuration.
//!
//! The pages themselves (the render, the save, the origin check, the
//! Security section, the reload) are the shared crate's. This module names
//! the `Config` type, its normalization and the rules a save checks beyond
//! the typed load, the one secret, the field the command line pins, and the
//! section the mount's page edits. The typed load refuses every range as
//! it deserializes, naming the field, so a submission that breaks one is
//! refused before [`ApMountDriver::validate`] runs. See
//! `docs/services/ap-mount.md` § Setup pages and § Validation rules.

use rusty_photon_config::driver::{ConfigurableDriver, DeviceSection, FieldError};

use crate::config::{CliOverrides, Config, Link};

/// The mount's device type in its Alpaca path spelling.
pub const DEVICE_TYPE: &str = "telescope";

/// The marker that wires ap-mount's `Config` into the shared setup pages.
pub struct ApMountDriver;

impl ConfigurableDriver for ApMountDriver {
    type Config = Config;
    type Overrides = CliOverrides;

    /// Trims the controller's host or serial path, which are otherwise
    /// opened as written.
    fn normalize(config: &mut Config) {
        match &mut config.transport.link {
            Link::Tcp { host, .. } => trim(host),
            Link::Serial { port, .. } => trim(port),
        }
    }

    /// What a save refuses beyond the typed load: a blank `unique_id`, which
    /// the start mints only when the file has none, and the rules that span
    /// fields, each beside the field it names.
    fn validate(config: &Config) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if config.mount.unique_id.trim().is_empty() {
            errors.push(FieldError {
                path: "mount.unique_id".to_owned(),
                msg: "must not be empty (it is the device's stable ASCOM UniqueID)".to_owned(),
            });
        }
        errors.extend(
            config
                .spanning_errors()
                .into_iter()
                .map(|(path, msg)| FieldError {
                    path: path.to_owned(),
                    msg,
                }),
        );
        errors
    }

    /// The server-auth password hash, which the Security section edits and
    /// never shows.
    fn secret_pointers() -> &'static [&'static str] {
        &["/server/auth/password_hash"]
    }

    fn override_paths(overrides: &CliOverrides) -> Vec<String> {
        overrides
            .server_port
            .map(|_| "server.port".to_owned())
            .into_iter()
            .collect()
    }

    fn apply_overrides(config: &mut Config, overrides: &CliOverrides) {
        overrides.apply(config);
    }

    /// The mount's page edits the `mount` section; the server page holds
    /// `transport` and `server`.
    fn device_sections(config: &Config) -> Vec<DeviceSection> {
        vec![DeviceSection {
            device_type: DEVICE_TYPE.to_owned(),
            device_number: 0,
            pointer: "/mount".to_owned(),
            name: config.mount.name.clone(),
            enabled: config.mount.enabled,
        }]
    }
}

fn trim(text: &mut String) {
    let trimmed = text.trim();
    if trimmed.len() != text.len() {
        *text = trimmed.to_owned();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn config() -> Config {
        serde_json::from_value(json!({
            "transport": {"kind": "tcp", "host": "mount.lan", "port": 23},
            "mount": {
                "unique_id": "ap-mount-id",
                "site": {"latitude_degrees": 31.5, "longitude_degrees": -99.4}
            }
        }))
        .unwrap()
    }

    fn paths(errors: &[FieldError]) -> Vec<&str> {
        errors.iter().map(|e| e.path.as_str()).collect()
    }

    #[test]
    fn test_validate_accepts_a_loaded_config() {
        assert_eq!(ApMountDriver::validate(&config()), Vec::<FieldError>::new());
    }

    #[test]
    fn test_validate_refuses_a_blank_unique_id() {
        let mut c = config();
        c.mount.unique_id = "  ".to_owned();
        assert_eq!(paths(&ApMountDriver::validate(&c)), ["mount.unique_id"]);
    }

    #[test]
    fn test_validate_names_the_field_a_spanning_rule_breaks() {
        let mut c = config();
        c.transport.polling_interval = std::time::Duration::from_secs(4);
        assert_eq!(
            paths(&ApMountDriver::validate(&c)),
            ["mount.safety_work_stall"]
        );
    }

    #[test]
    fn test_normalize_trims_the_host_and_the_serial_path() {
        let mut c = config();
        c.transport.link = Link::Tcp {
            host: " mount.lan\n".to_owned(),
            port: 23,
        };
        ApMountDriver::normalize(&mut c);
        assert_eq!(
            c.transport.link,
            Link::Tcp {
                host: "mount.lan".to_owned(),
                port: 23
            }
        );
        c.transport.link = Link::Serial {
            port: " /dev/ttyUSB0 ".to_owned(),
            baud_rate: 9_600,
        };
        ApMountDriver::normalize(&mut c);
        assert_eq!(
            c.transport.link,
            Link::Serial {
                port: "/dev/ttyUSB0".to_owned(),
                baud_rate: 9_600
            }
        );
    }

    #[test]
    fn test_the_server_port_flag_pins_its_field() {
        let pinned = CliOverrides {
            server_port: Some(4242),
        };
        assert_eq!(ApMountDriver::override_paths(&pinned), ["server.port"]);
        assert_eq!(
            ApMountDriver::override_paths(&CliOverrides::default()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn test_the_mounts_page_edits_the_mount_section() {
        let sections = ApMountDriver::device_sections(&config());
        assert_eq!(
            sections,
            [DeviceSection {
                device_type: "telescope".to_owned(),
                device_number: 0,
                pointer: "/mount".to_owned(),
                name: "AstroPhysics GTO Mount".to_owned(),
                enabled: true,
            }]
        );
    }

    #[test]
    fn test_the_pages_secret_is_the_auth_hash_alone() {
        assert_eq!(
            ApMountDriver::secret_pointers(),
            ["/server/auth/password_hash"]
        );
    }
}
