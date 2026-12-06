//! The service config (docs/services/guide-darks.md § Configuration).
//!
//! The HTTP `server` block, the `rp` client fields, the guider client
//! block, and what a build takes when its call names nothing: the
//! exposures and the frames a master is made of. Each field's rule is in
//! its type and checked at load: an `exposures` list that is empty,
//! repeats an exposure or holds one that is not positive, a `frames` below
//! [`MIN_FRAMES`], and a guider URL that is not `http://` or `https://`
//! each fail it, naming the field.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

pub use rusty_photon_server_config::AdvertisingServerConfig;

use crate::error::{GuideDarksError, Result};

/// The fewest darks a master is made of: with fewer, the master's own
/// noise maps hundreds of pixels (docs/services/guide-darks.md § The
/// master).
pub const MIN_FRAMES: u32 = 3;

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
    /// `rp`'s MCP endpoint, dialed per tool call; `rp`'s image and
    /// equipment API is read on the same server. Required: it has no
    /// sensible default.
    pub mcp_server_url: String,
    /// HTTP Basic credentials presented to `rp`: the observatory
    /// credential, which doctor `--fix` wires.
    #[serde(default)]
    pub service_auth: Option<rp_mcp_client::ClientAuthConfig>,
    /// PEM CA path used to trust a TLS-enabled `rp` and guider with a
    /// self-signed certificate; unset, both are verified against the
    /// platform roots. Credentials are sent only when the URL is https.
    #[serde(default)]
    pub ca_cert: Option<String>,
    /// The guider whose library a build fills. Required.
    pub guider: GuiderClientConfig,
    /// The exposures a build makes masters for when its call names none.
    #[serde(default)]
    pub exposures: Exposures,
    /// The darks a master is made of when the call names no count.
    #[serde(default)]
    pub frames: Frames,
}

/// How the provider reaches the guider.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuiderClientConfig {
    /// The guider's server, as `https://localhost:11129`.
    pub url: GuiderUrl,
    /// HTTP Basic credentials presented to the guider; sent only over
    /// verified HTTPS.
    #[serde(default)]
    pub auth: Option<rp_mcp_client::ClientAuthConfig>,
}

/// The guider's base URL: `http://` or `https://`, without a trailing
/// slash.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct GuiderUrl(String);

impl GuiderUrl {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for GuiderUrl {
    type Error = String;

    fn try_from(url: String) -> std::result::Result<Self, Self::Error> {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(format!(
                "the guider's url {url:?} is not an http:// or https:// URL"
            ));
        }
        Ok(Self(url.trim_end_matches('/').to_owned()))
    }
}

/// A list of exposures: at least one, each positive, none twice.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct Exposures(Vec<Duration>);

impl Exposures {
    #[must_use]
    pub fn as_slice(&self) -> &[Duration] {
        &self.0
    }
}

impl Default for Exposures {
    /// 1 s to 6 s, the range PHD2's dark library defaults to.
    fn default() -> Self {
        Self((1..=6).map(Duration::from_secs).collect())
    }
}

impl TryFrom<Vec<String>> for Exposures {
    type Error = String;

    fn try_from(texts: Vec<String>) -> std::result::Result<Self, Self::Error> {
        parse_exposures(&texts).map(Self)
    }
}

/// Parse a list of humantime exposures by the rules a build takes them
/// at, from the config or from a call: at least one, each positive, none
/// twice.
///
/// # Errors
///
/// The first rule the list breaks, naming the exposure.
pub fn parse_exposures(texts: &[String]) -> std::result::Result<Vec<Duration>, String> {
    if texts.is_empty() {
        return Err("exposures must name at least one exposure".to_owned());
    }
    let mut exposures: Vec<Duration> = Vec::with_capacity(texts.len());
    for text in texts {
        let exposure = humantime::parse_duration(text)
            .map_err(|e| format!("exposure {text:?} is not a duration: {e}"))?;
        if exposure.is_zero() {
            return Err(format!("exposure {text} is not positive"));
        }
        if exposures.contains(&exposure) {
            return Err(format!(
                "exposure {} is listed twice",
                humantime::format_duration(exposure)
            ));
        }
        exposures.push(exposure);
    }
    Ok(exposures)
}

/// How many darks make a master: at least [`MIN_FRAMES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u32")]
pub struct Frames(u32);

impl Frames {
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for Frames {
    /// 5, as PHD2's dark library takes for each exposure.
    fn default() -> Self {
        Self(5)
    }
}

impl TryFrom<u32> for Frames {
    type Error = String;

    fn try_from(frames: u32) -> std::result::Result<Self, Self::Error> {
        if frames < MIN_FRAMES {
            return Err(format!("frames must be at least {MIN_FRAMES}"));
        }
        Ok(Self(frames))
    }
}

impl Config {
    #[must_use]
    pub const fn rp_auth(&self) -> Option<&rp_mcp_client::ClientAuthConfig> {
        self.service_auth.as_ref()
    }

    pub fn ca(&self) -> Option<&Path> {
        self.ca_cert.as_deref().map(Path::new)
    }

    /// `rp`'s HTTP origin, derived from its MCP endpoint: where its image
    /// and equipment API answers. A trailing slash on the endpoint
    /// (`…/mcp/`) is tolerated.
    #[must_use]
    pub fn rp_base_url(&self) -> &str {
        let trimmed = self.mcp_server_url.trim_end_matches('/');
        trimmed.strip_suffix("/mcp").unwrap_or(trimmed)
    }
}

/// guide-darks' default `server` block when the file omits it: port
/// 11174 on all interfaces, plain HTTP.
pub(crate) const fn default_server() -> AdvertisingServerConfig {
    AdvertisingServerConfig::new(11174)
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

/// Parse a config document. `origin` names the source in the message.
///
/// # Errors
///
/// Returns [`GuideDarksError::Config`] if `contents` does not parse as a
/// [`Config`].
pub fn parse_config(contents: &str, origin: &str) -> Result<Config> {
    serde_json::from_str(contents).map_err(|e| {
        GuideDarksError::Config(format!("failed to parse config file '{origin}': {e}"))
    })
}

/// Load a [`Config`] from the JSON file at `path`.
///
/// # Errors
///
/// Returns [`GuideDarksError::Config`] if the file cannot be read or does
/// not parse as a [`Config`].
pub fn load_config(path: &Path) -> Result<Config> {
    let contents = std::fs::read_to_string(path).map_err(|e| {
        GuideDarksError::Config(format!(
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

    const MINIMAL: &str = r#"{
        "mcp_server_url": "http://localhost:11115/mcp",
        "guider": { "url": "http://localhost:11129" }
    }"#;

    fn with(fields: &str) -> String {
        format!(
            r#"{{ "mcp_server_url": "http://x/mcp", "guider": {{ "url": "http://g:11129" }}, {fields} }}"#
        )
    }

    #[test]
    fn a_minimal_config_takes_the_documented_defaults() {
        let config = parse_config(MINIMAL, "test").unwrap();
        assert_eq!(config.mcp_server_url, "http://localhost:11115/mcp");
        assert_eq!(config.guider.url.as_str(), "http://localhost:11129");
        assert!(config.guider.auth.is_none());
        assert!(config.service_auth.is_none());
        assert!(config.ca_cert.is_none());
        assert_eq!(
            config.exposures.as_slice(),
            [1, 2, 3, 4, 5, 6].map(Duration::from_secs)
        );
        assert_eq!(config.frames.get(), 5);
        // A file without a `server` block keeps loading via the default.
        assert_eq!(config.server.port, 11174);
        assert_eq!(config.server.bind_address.to_string(), "0.0.0.0");
        assert!(config.server.tls.is_none());
        assert!(config.server.auth.is_none());
    }

    #[test]
    fn mcp_server_url_is_required() {
        let err = parse_config(r#"{ "guider": { "url": "http://g" } }"#, "test").unwrap_err();
        assert!(err.to_string().contains("mcp_server_url"), "{err}");
    }

    #[test]
    fn the_guider_block_is_required() {
        let err = parse_config(r#"{ "mcp_server_url": "http://x/mcp" }"#, "test").unwrap_err();
        assert!(err.to_string().contains("guider"), "{err}");
    }

    #[test]
    fn every_field_parses() {
        let json = r#"{
            "server": { "port": 12000, "bind_address": "127.0.0.1" },
            "mcp_server_url": "https://rig:11115/mcp",
            "service_auth": { "username": "observatory", "password": "s3cret" },
            "ca_cert": "/etc/rusty-photon/pki/ca.pem",
            "guider": {
                "url": "https://rig:11129/",
                "auth": { "username": "observatory", "password": "s3cret" }
            },
            "exposures": ["500ms", "1s 500ms"],
            "frames": 7
        }"#;
        let config = parse_config(json, "test").unwrap();
        assert_eq!(config.server.socket_addr().to_string(), "127.0.0.1:12000");
        assert_eq!(config.rp_auth().unwrap().username, "observatory");
        assert_eq!(config.ca(), Some(Path::new("/etc/rusty-photon/pki/ca.pem")));
        assert_eq!(config.guider.url.as_str(), "https://rig:11129");
        assert_eq!(config.guider.auth.unwrap().username, "observatory");
        assert_eq!(
            config.exposures.as_slice(),
            [Duration::from_millis(500), Duration::from_millis(1500)]
        );
        assert_eq!(config.frames.get(), 7);
    }

    #[test]
    fn rp_base_url_strips_the_mcp_suffix_with_or_without_a_trailing_slash() {
        for url in ["http://host:11115/mcp", "http://host:11115/mcp/"] {
            let config = parse_config(
                &format!(r#"{{ "mcp_server_url": "{url}", "guider": {{ "url": "http://g" }} }}"#),
                "test",
            )
            .unwrap();
            assert_eq!(config.rp_base_url(), "http://host:11115", "{url}");
        }
    }

    #[test]
    fn an_empty_exposures_list_is_refused() {
        let err = parse_config(&with(r#""exposures": []"#), "test").unwrap_err();
        assert!(
            err.to_string()
                .contains("exposures must name at least one exposure"),
            "{err}"
        );
    }

    #[test]
    fn a_repeated_exposure_is_refused_naming_it() {
        let err = parse_config(&with(r#""exposures": ["2s", "2000ms"]"#), "test").unwrap_err();
        assert!(
            err.to_string().contains("exposure 2s is listed twice"),
            "{err}"
        );
    }

    #[test]
    fn an_exposure_that_is_not_positive_is_refused_naming_it() {
        let err = parse_config(&with(r#""exposures": ["1s", "0s"]"#), "test").unwrap_err();
        assert!(
            err.to_string().contains("exposure 0s is not positive"),
            "{err}"
        );
    }

    #[test]
    fn an_exposure_that_is_not_a_duration_is_refused_naming_it() {
        let err = parse_config(&with(r#""exposures": ["soon"]"#), "test").unwrap_err();
        assert!(err.to_string().contains("\"soon\""), "{err}");
    }

    #[test]
    fn frames_below_three_are_refused() {
        let err = parse_config(&with(r#""frames": 2"#), "test").unwrap_err();
        assert!(
            err.to_string().contains("frames must be at least 3"),
            "{err}"
        );
        parse_config(&with(r#""frames": 3"#), "test").unwrap();
    }

    #[test]
    fn a_guider_url_of_another_scheme_is_refused() {
        let json =
            r#"{ "mcp_server_url": "http://x/mcp", "guider": { "url": "localhost:11129" } }"#;
        let err = parse_config(json, "test").unwrap_err();
        assert!(
            err.to_string().contains("not an http:// or https:// URL"),
            "{err}"
        );
    }

    #[test]
    fn an_unknown_key_is_rejected_naming_it() {
        let err = parse_config(&with(r#""dither_pixels": 5.0"#), "test").unwrap_err();
        assert!(err.to_string().contains("dither_pixels"), "{err}");
        let json =
            r#"{ "mcp_server_url": "http://x/mcp", "guider": { "url": "http://g", "port": 1 } }"#;
        let err = parse_config(json, "test").unwrap_err();
        assert!(err.to_string().contains("port"), "{err}");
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
        assert_eq!(config.server.socket_addr().to_string(), "0.0.0.0:11174");
    }

    #[test]
    fn load_config_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("guide-darks.json");
        std::fs::write(&path, MINIMAL).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.mcp_server_url, "http://localhost:11115/mcp");
    }

    #[test]
    fn load_config_missing_file() {
        let err = load_config(Path::new("/nonexistent/guide-darks/config.json")).unwrap_err();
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
            "guide-darks has no sensible default config"
        );
    }
}
