//! The service config (docs/services/exposure-model.md § Configuration).
//!
//! The HTTP `server` block, the `rp` client fields, the store path and the
//! `characterize` and `sky` blocks. Each value a run works with is checked
//! as the file loads, so none is checked again.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

pub use rusty_photon_server_config::AdvertisingServerConfig;

use crate::error::{ExposureModelError, Result};

/// The file name of the redb store under the state directory.
pub const STORE_FILE_NAME: &str = "exposure-model.redb";

/// The service configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The HTTP server for `/mcp` and `/health`. Files without a
    /// `server` block keep loading via the default.
    /// `advertised_url`'s authority joins the `/mcp` `Host` allowlist,
    /// which is how `rp` reaches the provider by its public ACME name.
    #[serde(default = "default_server")]
    pub server: AdvertisingServerConfig,
    /// `rp`'s MCP endpoint, dialed per tool call. Required: it has no
    /// sensible default.
    pub mcp_server_url: String,
    /// HTTP Basic credentials presented to `rp` on MCP calls: the
    /// observatory credential, which doctor `--fix` wires.
    #[serde(default)]
    pub service_auth: Option<rp_mcp_client::ClientAuthConfig>,
    /// PEM CA path used to trust a TLS-enabled `rp` with a self-signed
    /// certificate; unset, `rp` is verified against the platform roots.
    /// `rp-mcp-client` sends `service_auth` only when the URL is https.
    #[serde(default)]
    pub ca_cert: Option<String>,
    /// How a camera mode is measured.
    #[serde(default)]
    pub characterize: Characterize,
    /// Which frames a sky fit takes.
    #[serde(default)]
    pub sky: Sky,
    /// Override for the redb store file; `None` resolves to the platform
    /// state directory ([`Config::store_path`]).
    #[serde(default)]
    pub store_path: Option<PathBuf>,
}

/// The `characterize` block as the file holds it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawCharacterize {
    bias_pairs: u32,
    levels: u32,
    #[serde(with = "humantime_serde")]
    min_exposure: Duration,
    #[serde(with = "humantime_serde")]
    max_exposure: Duration,
    linearity_tolerance: f64,
}

impl Default for RawCharacterize {
    fn default() -> Self {
        Self {
            bias_pairs: 3,
            levels: 12,
            min_exposure: Duration::from_millis(250),
            max_exposure: Duration::from_mins(1),
            linearity_tolerance: 0.02,
        }
    }
}

/// How a camera mode is measured
/// (docs/services/exposure-model.md § The measurement).
///
/// Valid by construction: at least one pair of bias frames, 10 to 100 flat levels, exposures the levels fit
/// between, and a tolerance above 0 and at most 0.1.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawCharacterize")]
pub struct Characterize {
    bias_pairs: u32,
    levels: u32,
    min_exposure: Duration,
    max_exposure: Duration,
    linearity_tolerance: f64,
}

impl Characterize {
    /// Pairs of bias frames per binning.
    #[must_use]
    pub const fn bias_pairs(&self) -> u32 {
        self.bias_pairs
    }

    /// Flat levels per binning.
    #[must_use]
    pub const fn levels(&self) -> u32 {
        self.levels
    }

    /// The shortest a flat may be.
    #[must_use]
    pub const fn min_exposure(&self) -> Duration {
        self.min_exposure
    }

    /// The longest a flat may be.
    #[must_use]
    pub const fn max_exposure(&self) -> Duration {
        self.max_exposure
    }

    /// How far a level may lie from the response line and still be on it,
    /// as a fraction.
    #[must_use]
    pub const fn linearity_tolerance(&self) -> f64 {
        self.linearity_tolerance
    }
}

impl Default for Characterize {
    fn default() -> Self {
        let raw = RawCharacterize::default();
        Self {
            bias_pairs: raw.bias_pairs,
            levels: raw.levels,
            min_exposure: raw.min_exposure,
            max_exposure: raw.max_exposure,
            linearity_tolerance: raw.linearity_tolerance,
        }
    }
}

impl TryFrom<RawCharacterize> for Characterize {
    type Error = String;

    fn try_from(raw: RawCharacterize) -> std::result::Result<Self, Self::Error> {
        if raw.bias_pairs == 0 {
            return Err("characterize.bias_pairs must be at least 1".to_owned());
        }
        if !(10..=100).contains(&raw.levels) {
            return Err(format!(
                "characterize.levels must be 10 to 100, not {}",
                raw.levels
            ));
        }
        if raw.min_exposure.is_zero() {
            return Err("characterize.min_exposure must be above 0".to_owned());
        }
        // The levels are evenly spaced from the first, which must be at
        // least the one, to the last, which must be at most the other.
        if raw.min_exposure.saturating_mul(raw.levels) > raw.max_exposure {
            return Err(format!(
                "characterize.max_exposure ({}) must be at least levels x min_exposure ({} x {})",
                humantime::format_duration(raw.max_exposure),
                raw.levels,
                humantime::format_duration(raw.min_exposure),
            ));
        }
        if !(raw.linearity_tolerance > 0.0 && raw.linearity_tolerance <= 0.1) {
            return Err(format!(
                "characterize.linearity_tolerance must be above 0 and at most 0.1, not {}",
                raw.linearity_tolerance
            ));
        }
        Ok(Self {
            bias_pairs: raw.bias_pairs,
            levels: raw.levels,
            min_exposure: raw.min_exposure,
            max_exposure: raw.max_exposure,
            linearity_tolerance: raw.linearity_tolerance,
        })
    }
}

/// The `sky` block as the file holds it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawSky {
    clear_sky_temperature_c: f64,
}

impl Default for RawSky {
    fn default() -> Self {
        Self {
            clear_sky_temperature_c: -20.0,
        }
    }
}

/// Which frames a sky fit takes (docs/services/exposure-model.md § Which
/// frames count).
///
/// Valid by construction: a clear-sky temperature from -60 to 30 °C.
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawSky")]
pub struct Sky {
    clear_sky_temperature_c: f64,
}

impl Sky {
    /// The warmest sky temperature a frame counts as clear at.
    #[must_use]
    pub const fn clear_sky_temperature_c(&self) -> f64 {
        self.clear_sky_temperature_c
    }
}

impl Default for Sky {
    fn default() -> Self {
        Self {
            clear_sky_temperature_c: RawSky::default().clear_sky_temperature_c,
        }
    }
}

impl TryFrom<RawSky> for Sky {
    type Error = String;

    fn try_from(raw: RawSky) -> std::result::Result<Self, Self::Error> {
        if !(-60.0..=30.0).contains(&raw.clear_sky_temperature_c) {
            return Err(format!(
                "sky.clear_sky_temperature_c must be -60 to 30, not {}",
                raw.clear_sky_temperature_c
            ));
        }
        Ok(Self {
            clear_sky_temperature_c: raw.clear_sky_temperature_c,
        })
    }
}

impl Config {
    #[must_use]
    pub const fn rp_auth(&self) -> Option<&rp_mcp_client::ClientAuthConfig> {
        self.service_auth.as_ref()
    }

    pub fn rp_ca(&self) -> Option<&Path> {
        self.ca_cert.as_deref().map(Path::new)
    }

    /// The server `mcp_server_url` is on, which serves `rp`'s image API
    /// too. A trailing slash on the endpoint (`.../mcp/`) is tolerated.
    #[must_use]
    pub fn rp_base_url(&self) -> &str {
        let trimmed = self.mcp_server_url.trim_end_matches('/');
        trimmed.strip_suffix("/mcp").unwrap_or(trimmed)
    }

    /// Where the store lives: `store_path` when set,
    /// otherwise `exposure-model.redb` in the platform state directory
    /// (docs/services/exposure-model.md § Store).
    ///
    /// # Errors
    ///
    /// Returns [`ExposureModelError::Config`] if the platform state
    /// directory cannot be resolved (no `store_path`, and no platform
    /// config directory on macOS / Windows).
    pub fn store_path(&self) -> Result<PathBuf> {
        match &self.store_path {
            Some(path) => Ok(path.clone()),
            None => Ok(default_state_dir()?.join(STORE_FILE_NAME)),
        }
    }
}

/// The Linux state directory, provisioned and owned by the packaged
/// unit's systemd `StateDirectory=`.
#[cfg(not(any(windows, target_os = "macos")))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the macOS / Windows variant can fail to resolve the platform directory; one signature for both"
)]
fn default_state_dir() -> Result<PathBuf> {
    Ok(PathBuf::from("/var/lib/rusty-photon/exposure-model"))
}

/// macOS and Windows keep state beside the config, as `rp` does:
/// `~/Library/Application Support/rusty-photon/exposure-model/` and
/// `%PROGRAMDATA%\rusty-photon\exposure-model\`.
#[cfg(any(windows, target_os = "macos"))]
fn default_state_dir() -> Result<PathBuf> {
    rusty_photon_config::default_config_dir()
        .map(|dir| dir.join("exposure-model"))
        .map_err(|e| {
            ExposureModelError::Config(format!(
                "cannot resolve the platform state directory for the store: {e}"
            ))
        })
}

/// exposure-model's default `server` block when the file omits it:
/// port 11175 on all interfaces, plain HTTP.
pub(crate) const fn default_server() -> AdvertisingServerConfig {
    AdvertisingServerConfig::new(11175)
}

/// CLI overrides layered over the file config after load: `--port` and
/// `--bind-address` pin `server.port` / `server.bind_address` over
/// whatever the file (or the `default_server()` fallback) supplied.
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    /// `--port` → `server.port`.
    pub port: Option<u16>,
    /// `--bind-address` → `server.bind_address`.
    pub bind_address: Option<IpAddr>,
}

impl CliOverrides {
    /// Apply the overrides onto `config` in place.
    pub const fn apply(&self, config: &mut Config) {
        if let Some(port) = self.port {
            config.server.port = port;
        }
        if let Some(bind_address) = self.bind_address {
            config.server.bind_address = bind_address;
        }
    }
}

/// Parse a config document.
///
/// # Errors
///
/// Returns [`ExposureModelError::Config`] if `contents` does not parse as
/// a [`Config`], a value outside its range included. `origin` names the
/// source in the message.
pub fn parse_config(contents: &str, origin: &str) -> Result<Config> {
    serde_json::from_str(contents).map_err(|e| {
        ExposureModelError::Config(format!("failed to parse config file '{origin}': {e}"))
    })
}

/// Load a [`Config`] from the JSON file at `path`.
///
/// # Errors
///
/// Returns [`ExposureModelError::Config`] if the file cannot be read
/// or does not parse as a [`Config`].
pub fn load_config(path: &Path) -> Result<Config> {
    let contents = std::fs::read_to_string(path).map_err(|e| {
        ExposureModelError::Config(format!(
            "failed to read config file '{}': {}",
            path.display(),
            e
        ))
    })?;
    parse_config(&contents, &path.display().to_string())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"{ "mcp_server_url": "http://localhost:11115/mcp" }"#;

    #[test]
    fn a_minimal_config_takes_the_documented_defaults() {
        let config = parse_config(MINIMAL, "test").unwrap();
        assert_eq!(config.mcp_server_url, "http://localhost:11115/mcp");
        let characterize = &config.characterize;
        assert_eq!(characterize.bias_pairs(), 3);
        assert_eq!(characterize.levels(), 12);
        assert_eq!(characterize.min_exposure(), Duration::from_millis(250));
        assert_eq!(characterize.max_exposure(), Duration::from_mins(1));
        assert_eq!(characterize.linearity_tolerance(), 0.02);
        assert_eq!(config.sky.clear_sky_temperature_c(), -20.0);
        assert!(config.store_path.is_none());
        assert!(config.service_auth.is_none());
        assert!(config.ca_cert.is_none());
        // A file without a `server` block keeps loading via the default.
        assert_eq!(config.server.port, 11175);
        assert_eq!(config.server.bind_address.to_string(), "0.0.0.0");
        assert!(config.server.tls.is_none());
        assert!(config.server.auth.is_none());
    }

    #[test]
    fn mcp_server_url_is_required() {
        let err = parse_config("{}", "test").unwrap_err();
        assert!(err.to_string().contains("mcp_server_url"), "{err}");
    }

    #[test]
    fn overrides_parse() {
        let json = r#"{
            "server": { "port": 12000, "bind_address": "127.0.0.1" },
            "mcp_server_url": "https://rig:11115/mcp",
            "service_auth": { "username": "observatory", "password": "s3cret" },
            "ca_cert": "/etc/rusty-photon/pki/ca.pem",
            "characterize": {
                "bias_pairs": 5, "levels": 20, "min_exposure": "500ms",
                "max_exposure": "2m", "linearity_tolerance": 0.05
            },
            "sky": { "clear_sky_temperature_c": -12.5 },
            "store_path": "/data/camera.redb"
        }"#;
        let config = parse_config(json, "test").unwrap();
        assert_eq!(config.server.socket_addr().to_string(), "127.0.0.1:12000");
        assert_eq!(config.rp_auth().unwrap().username, "observatory");
        assert_eq!(
            config.rp_ca(),
            Some(Path::new("/etc/rusty-photon/pki/ca.pem"))
        );
        let characterize = &config.characterize;
        assert_eq!(characterize.bias_pairs(), 5);
        assert_eq!(characterize.levels(), 20);
        assert_eq!(characterize.min_exposure(), Duration::from_millis(500));
        assert_eq!(characterize.max_exposure(), Duration::from_mins(2));
        assert_eq!(characterize.linearity_tolerance(), 0.05);
        assert_eq!(config.sky.clear_sky_temperature_c(), -12.5);
        assert_eq!(
            config.store_path().unwrap(),
            PathBuf::from("/data/camera.redb")
        );
    }

    #[test]
    fn the_default_store_path_ends_in_the_store_file_under_the_service_dir() {
        let config = parse_config(MINIMAL, "test").unwrap();
        let path = config.store_path().unwrap();
        assert_eq!(path.file_name().unwrap(), STORE_FILE_NAME);
        assert_eq!(
            path.parent().unwrap().file_name().unwrap(),
            "exposure-model",
            "{}",
            path.display()
        );
    }

    fn refusal(characterize: &str) -> String {
        let json =
            format!(r#"{{ "mcp_server_url": "http://x/mcp", "characterize": {characterize} }}"#);
        parse_config(&json, "test").unwrap_err().to_string()
    }

    #[test]
    fn a_value_outside_its_range_fails_the_load_naming_it() {
        for (characterize, named) in [
            (r#"{ "bias_pairs": 0 }"#, "characterize.bias_pairs"),
            (r#"{ "levels": 9 }"#, "characterize.levels"),
            (r#"{ "levels": 101 }"#, "characterize.levels"),
            (r#"{ "min_exposure": "0s" }"#, "characterize.min_exposure"),
            (
                r#"{ "max_exposure": "2999ms" }"#,
                "characterize.max_exposure",
            ),
            (
                r#"{ "linearity_tolerance": 0.0 }"#,
                "characterize.linearity_tolerance",
            ),
            (
                r#"{ "linearity_tolerance": 0.11 }"#,
                "characterize.linearity_tolerance",
            ),
            (r#"{ "bias_frames": 3 }"#, "bias_frames"),
        ] {
            let message = refusal(characterize);
            assert!(message.contains(named), "{characterize}: {message}");
        }
    }

    #[test]
    fn a_clear_sky_warmer_than_any_night_fails_the_load() {
        for temperature in ["30.1", "-60.1"] {
            let json = format!(
                r#"{{ "mcp_server_url": "http://x/mcp", "sky": {{ "clear_sky_temperature_c": {temperature} }} }}"#
            );
            let message = parse_config(&json, "test").unwrap_err().to_string();
            assert!(message.contains("sky.clear_sky_temperature_c"), "{message}");
        }
    }

    #[test]
    fn a_value_at_the_end_of_its_range_loads() {
        for characterize in [
            r#"{ "bias_pairs": 1, "levels": 10, "linearity_tolerance": 0.1 }"#,
            r#"{ "levels": 100 }"#,
            r#"{ "max_exposure": "3s" }"#,
        ] {
            parse_config(
                &format!(
                    r#"{{ "mcp_server_url": "http://x/mcp", "characterize": {characterize} }}"#
                ),
                "test",
            )
            .unwrap();
        }
    }

    #[test]
    fn rp_base_url_strips_the_mcp_suffix_with_or_without_a_trailing_slash() {
        for url in ["http://host:11115/mcp", "http://host:11115/mcp/"] {
            let config =
                parse_config(&format!(r#"{{ "mcp_server_url": "{url}" }}"#), "test").unwrap();
            assert_eq!(config.rp_base_url(), "http://host:11115", "{url}");
        }
    }

    #[test]
    fn an_unknown_key_is_rejected_naming_it() {
        let json = r#"{ "mcp_server_url": "http://x/mcp", "dither_pixels": 5.0 }"#;
        let err = parse_config(json, "test").unwrap_err();
        assert!(err.to_string().contains("dither_pixels"), "{err}");
    }

    #[test]
    fn cli_overrides_pin_port_and_bind_address() {
        let mut config = parse_config(MINIMAL, "test").unwrap();
        let overrides = CliOverrides {
            port: Some(12345),
            bind_address: Some("127.0.0.1".parse().unwrap()),
        };
        overrides.apply(&mut config);
        assert_eq!(config.server.socket_addr().to_string(), "127.0.0.1:12345");
    }

    #[test]
    fn empty_cli_overrides_leave_the_config_untouched() {
        let mut config = parse_config(MINIMAL, "test").unwrap();
        CliOverrides::default().apply(&mut config);
        assert_eq!(config.server.socket_addr().to_string(), "0.0.0.0:11175");
    }

    #[test]
    fn load_config_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exposure-model.json");
        std::fs::write(&path, MINIMAL).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.mcp_server_url, "http://localhost:11115/mcp");
    }

    #[test]
    fn load_config_missing_file() {
        let err = load_config(Path::new("/nonexistent/exposure-model/config.json")).unwrap_err();
        assert!(err.to_string().contains("failed to read config file"));
    }

    #[test]
    fn load_config_invalid_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not valid json").unwrap();
        let err = load_config(&path).unwrap_err();
        assert!(err.to_string().contains("failed to parse config file"));
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod doctor_toml_parity {
    use rusty_photon_server_config::doctor_toml::{parse, ServerClass};

    use super::default_server;

    /// `pkg/doctor.toml` is this service's catalog entry for
    /// `rusty-photon-doctor` and must match the config defaults
    /// (docs/services/doctor.md §The derived catalog).
    #[test]
    fn pkg_doctor_toml_matches_config_defaults() {
        let meta = parse(include_str!("../pkg/doctor.toml")).unwrap();
        assert_eq!(meta.port, default_server().port);
        assert_eq!(meta.class, ServerClass::Advertising);
        assert!(
            meta.config_gated,
            "exposure-model has no sensible default config"
        );
    }
}
