//! Configuration for the `ui-htmx` BFF.
//!
//! The BFF is not an ASCOM device; this is its own small config: the
//! listening server, the required [`RpTarget`] and the optional
//! [`PierCamLink`], edited on the BFF's own setup page ([`crate::setup`]).
//! The retired `drivers` override map fails loudly at load
//! (`deny_unknown_fields`); the retired `sentinel` block is ignored with a
//! warning, because installs an earlier doctor wired carry it and an upgrade
//! runs no doctor. Doctor's `config.retired-keys` fix deletes both
//! (`docs/services/ui-htmx.md` § Configuration).

use tracing::warn;

use std::path::{Path, PathBuf};

pub use rusty_photon_server_config::ServerConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Top-level BFF configuration.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_server")]
    pub server: ServerConfig,
    /// The rp orchestrator every surface reads: the `/stream` feed, the
    /// `/targets` inbox, and the navigation's link to rp's setup page.
    /// **Required**: an rp-less BFF has no purpose, so a config without the
    /// block (or with `"rp": null`) fails loudly at load instead of starting
    /// a useless server.
    pub rp: RpTarget,
    /// pier-cam's page, which the navigation links as **Pier cam** while the
    /// block names it. Absent from a file that names none; a file that
    /// spells it `null` names none too.
    #[serde(
        default,
        deserialize_with = "PierCamLink::null_as_unset",
        skip_serializing_if = "PierCamLink::is_unset"
    )]
    pub pier_cam: PierCamLink,
    /// The retired `sentinel` block, which nothing reads: the BFF restarts no
    /// service. Installs an earlier doctor wired carry it, and an upgrade
    /// runs no doctor, so it is accepted and ignored rather than refused —
    /// [`load_config`] warns, doctor's `config.retired-keys` fix deletes it,
    /// and the setup page's next save drops it. It never reaches the page or
    /// a file the BFF writes.
    #[serde(default, skip_serializing)]
    #[schemars(skip)]
    pub sentinel: Option<serde::de::IgnoredAny>,
}

/// The command-line overrides the BFF runs with: `--port` pins
/// `server.port`, which the setup page then shows as pinned and never saves.
#[derive(Debug, Clone, Copy, Default)]
pub struct CliOverrides {
    pub port: Option<u16>,
}

impl rusty_photon_config::ConfigFile for Config {}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: default_server(),
            rp: RpTarget::default(),
            pier_cam: PierCamLink::default(),
            sentinel: None,
        }
    }
}

/// The BFF's default `server` block when the config file omits it: port 11120
/// on all interfaces, plain HTTP.
const fn default_server() -> ServerConfig {
    ServerConfig::new(11120)
}

/// HTTP Basic credentials the BFF presents to rp.
#[derive(Clone, Serialize, Deserialize, JsonSchema, derive_more::Debug)]
#[serde(deny_unknown_fields)]
pub struct DriverAuth {
    pub username: String,
    /// Plaintext Basic-Auth password — redacted from `Debug` so it never lands
    /// in logs or test output.
    #[debug("<redacted>")]
    pub password: String,
}

/// How to reach the rp orchestrator: its REST API (`/api/equipment`,
/// `/api/events/subscribe`), its MCP endpoint (`/mcp`) and its setup page
/// (`/setup`), all under `base_url`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RpTarget {
    #[serde(default = "default_rp_base_url")]
    pub base_url: String,
    /// Optional HTTP Basic credentials for an auth-enabled rp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<DriverAuth>,
    /// Optional PEM CA path for a TLS-enabled rp (trusted via `rusty-photon-tls`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<PathBuf>,
}

impl Default for RpTarget {
    fn default() -> Self {
        Self {
            base_url: default_rp_base_url(),
            auth: None,
            ca_cert_path: None,
        }
    }
}

fn default_rp_base_url() -> String {
    // rp's default server port (services/rp/src/config/server.rs).
    "http://127.0.0.1:11115".to_string()
}

/// Where pier-cam serves its page, which the navigation links as **Pier
/// cam**. The BFF never requests it: the browser follows the link, and
/// answers pier-cam's own login there.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PierCamLink {
    /// pier-cam's page; unset, the navigation carries no link to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-setup-hint" = "pier-cam's page, such as https://rig.local:11134/: the navigation links it as Pier cam. Empty, it carries no such link."))]
    pub url: Option<PierCamUrl>,
}

impl PierCamLink {
    const fn is_unset(&self) -> bool {
        self.url.is_none()
    }

    /// The block as the file holds it, `null` read as a block that names no
    /// page, as the other optional blocks (`server.tls`, `rp.auth`) read it.
    /// The field is not an `Option` itself, which the setup page would name
    /// as edited in the file, so that the page draws `url`.
    fn null_as_unset<'de, D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(Option::<Self>::deserialize(deserializer)?.unwrap_or_default())
    }
}

/// The address of pier-cam's page: an `http` or `https` URL that carries
/// no credentials, checked as the configuration is read.
///
/// The page's own links are relative, so the link the navigation draws is
/// [`page`](Self::page), whose path ends in `/`; the file keeps the address
/// as it is written there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
#[schemars(inline)]
pub struct PierCamUrl {
    /// The address as the configuration writes it, trimmed.
    written: String,
    /// The page's address: `written` with its path ending in `/`.
    page: String,
}

impl PierCamUrl {
    /// The address of pier-cam's page, its path ending in `/` so that the
    /// page's relative links resolve under it.
    #[must_use]
    pub fn page(&self) -> &str {
        &self.page
    }
}

impl TryFrom<String> for PierCamUrl {
    type Error = String;

    /// Deliberately no echo of the address: one that carries a credential
    /// must not reach the message, which logs and the setup page show.
    fn try_from(text: String) -> Result<Self, Self::Error> {
        let written = text.trim();
        let mut url = reqwest::Url::parse(written).map_err(|_| {
            "pier_cam.url must be an http:// or https:// URL, such as https://rig.local:11134/"
                .to_string()
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("pier_cam.url must be an http:// or https:// URL".to_string());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(
                "pier_cam.url must not carry credentials: the browser asks for pier-cam's \
                 login itself"
                    .to_string(),
            );
        }
        if !url.path().ends_with('/') {
            let path = format!("{}/", url.path());
            url.set_path(&path);
        }
        Ok(Self {
            written: written.to_string(),
            page: url.to_string(),
        })
    }
}

impl From<PierCamUrl> for String {
    fn from(url: PierCamUrl) -> Self {
        url.written
    }
}

/// Load BFF configuration from a JSON file.
///
/// # Errors
///
/// Returns an error if the file cannot be read or does not parse as a
/// [`Config`].
pub fn load_config(path: &Path) -> Result<Config, Box<dyn std::error::Error + Send + Sync>> {
    let content = std::fs::read_to_string(path)?;
    let config: Config = serde_json::from_str(&content)?;
    if config.sentinel.is_some() {
        warn!(
            path = %path.display(),
            "the configuration carries the retired sentinel block, which nothing reads: \
             `rusty-photon-doctor --fix` deletes it"
        );
    }
    Ok(config)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_roster_first() {
        // The single-box default: rp on localhost — rp's roster is the only
        // device source.
        let c = Config::default();
        assert_eq!(c.server.bind_address.to_string(), "0.0.0.0");
        assert_eq!(c.server.port, 11120);
        assert!(c.server.tls.is_none());
        assert!(c.server.auth.is_none());
        assert_eq!(c.rp.base_url, "http://127.0.0.1:11115");
    }

    #[test]
    fn deserialises_with_defaults_for_omitted_fields() {
        let json = r#"{ "server": { "port": 9000 }, "rp": {} }"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert_eq!(c.server.port, 9000);
        assert_eq!(c.server.bind_address.to_string(), "0.0.0.0");
        assert_eq!(c.rp.base_url, "http://127.0.0.1:11115");
    }

    #[test]
    fn missing_rp_target_is_rejected() {
        // rp is required: an rp-less BFF has no purpose (every surface is
        // rp-backed), so the config must name where rp is.
        let err = serde_json::from_str::<Config>(r#"{ "server": { "port": 9000 } }"#).unwrap_err();
        assert!(err.to_string().contains("rp"), "{err}");
    }

    #[test]
    fn retired_drivers_map_is_rejected() {
        // The static drivers override map is retired: rp's roster is the
        // only device source, and a config carrying the key — even empty —
        // fails loudly instead of being silently ignored.
        let err = serde_json::from_str::<Config>(r#"{ "rp": {}, "drivers": {} }"#).unwrap_err();
        assert!(err.to_string().contains("drivers"), "{err}");
    }

    #[test]
    fn default_scaffold_round_trips_through_load_config() {
        // main() writes `Config::default()` to the platform config path on
        // first start (resolve_and_init); that serialized form must load back
        // cleanly.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-htmx.json");
        let scaffold = serde_json::to_string_pretty(&Config::default()).unwrap();
        std::fs::write(&path, scaffold).unwrap();
        let c = load_config(&path).unwrap();
        assert_eq!(c.server.port, 11120);
        assert_eq!(c.rp.base_url, "http://127.0.0.1:11115");
    }

    #[test]
    fn retired_sentinel_block_is_ignored_and_never_written_back() {
        // Installs an earlier doctor wired carry the block, and an upgrade
        // runs no doctor: the BFF must start over it.
        let c: Config = serde_json::from_str(
            r#"{ "rp": {}, "sentinel": { "base_url": "http://127.0.0.1:11114" } }"#,
        )
        .unwrap();
        assert!(c.sentinel.is_some());
        let written = serde_json::to_value(&c).unwrap();
        assert!(written.get("sentinel").is_none(), "{written}");
    }

    #[test]
    fn the_schema_the_setup_page_renders_has_no_sentinel_block() {
        let schema = serde_json::to_value(schemars::schema_for!(Config)).unwrap();
        assert!(schema["properties"].get("sentinel").is_none(), "{schema}");
    }

    #[test]
    fn load_config_reads_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-htmx.json");
        std::fs::write(&path, r#"{ "server": { "port": 8080 }, "rp": {} }"#).unwrap();
        let c = load_config(&path).unwrap();
        assert_eq!(c.server.port, 8080);
    }

    #[test]
    fn load_config_missing_file_errors() {
        load_config(Path::new("/tmp/ui_htmx_nonexistent_4242.json")).unwrap_err();
    }

    #[test]
    fn rp_target_null_is_rejected() {
        // The BFF has no rp-less mode: an explicit null is a config error,
        // as a missing block is.
        serde_json::from_str::<Config>(r#"{ "rp": null }"#).unwrap_err();
    }

    #[test]
    fn rp_target_parses_when_present() {
        let json = r#"{
            "rp": {
                "base_url": "https://pi.local:11115",
                "auth": { "username": "obs", "password": "secret" }
            }
        }"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert_eq!(c.rp.base_url, "https://pi.local:11115");
        assert_eq!(c.rp.auth.unwrap().username, "obs");
    }

    #[test]
    fn rp_target_defaults_base_url_to_rp_port() {
        let c: Config = serde_json::from_str(r#"{ "rp": {} }"#).unwrap();
        assert_eq!(c.rp.base_url, "http://127.0.0.1:11115");
    }

    #[test]
    fn rp_target_default_impl_matches_the_serde_defaults() {
        // `RpTarget::default()` and `serde_json::from_str("{}")` must agree —
        // both paths hand out the same scaffold.
        let d = RpTarget::default();
        assert_eq!(d.base_url, "http://127.0.0.1:11115");
        assert!(d.auth.is_none());
        assert!(d.ca_cert_path.is_none());
        // And an rp target round-trips through serialization unchanged.
        let json = serde_json::to_string(&d).unwrap();
        let back: RpTarget = serde_json::from_str(&json).unwrap();
        assert_eq!(back.base_url, d.base_url);
        assert!(back.auth.is_none());
        assert!(back.ca_cert_path.is_none());
    }

    #[test]
    fn config_rejects_unknown_top_level_field() {
        let err = serde_json::from_str::<Config>(r#"{"plugins": []}"#).unwrap_err();
        assert!(err.to_string().contains("plugins"), "{err}");
    }

    #[test]
    fn driver_auth_rejects_unknown_field() {
        let json = r#"{"rp": {"auth": {"username": "u", "password": "p", "realm": "x"}}}"#;
        let err = serde_json::from_str::<Config>(json).unwrap_err();
        assert!(err.to_string().contains("realm"), "{err}");
    }

    #[test]
    fn rp_target_rejects_unknown_field() {
        let json = r#"{"rp": {"discovery_port": 32227}}"#;
        let err = serde_json::from_str::<Config>(json).unwrap_err();
        assert!(err.to_string().contains("discovery_port"), "{err}");
    }

    #[test]
    fn driver_auth_password_redacted_in_debug() {
        let auth = DriverAuth {
            username: "obs".to_string(),
            password: "hunter2".to_string(),
        };
        let rendered = format!("{auth:?}");
        assert!(!rendered.contains("hunter2"), "password leaked: {rendered}");
        assert!(rendered.contains("obs"));
        assert!(rendered.contains("<redacted>"));
    }
}

/// The optional `pier_cam` block: the address of pier-cam's page, which the
/// navigation links, checked as the configuration is read.
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod pier_cam_link {
    use super::*;

    fn with_pier_cam(url: &str) -> Result<Config, serde_json::Error> {
        serde_json::from_str(&format!(
            r#"{{ "rp": {{}}, "pier_cam": {{ "url": {url:?} }} }}"#
        ))
    }

    fn page(url: &str) -> String {
        with_pier_cam(url)
            .unwrap()
            .pier_cam
            .url
            .unwrap()
            .page()
            .to_string()
    }

    fn refusal(url: &str) -> String {
        with_pier_cam(url).unwrap_err().to_string()
    }

    #[test]
    fn a_configuration_naming_no_pier_cam_has_no_link() {
        assert!(Config::default().pier_cam.url.is_none());
        let c: Config = serde_json::from_str(r#"{ "rp": {} }"#).unwrap();
        assert!(c.pier_cam.url.is_none());
        let c: Config = serde_json::from_str(r#"{ "rp": {}, "pier_cam": {} }"#).unwrap();
        assert!(c.pier_cam.url.is_none());
    }

    #[test]
    fn a_null_block_loads_as_naming_no_page_and_is_not_written_back() {
        let c: Config = serde_json::from_str(r#"{ "rp": {}, "pier_cam": null }"#).unwrap();
        assert!(c.pier_cam.url.is_none());
        let written = serde_json::to_value(&c).unwrap();
        assert!(written.get("pier_cam").is_none(), "{written}");
    }

    #[test]
    fn a_null_address_in_the_block_names_no_page() {
        let c: Config =
            serde_json::from_str(r#"{ "rp": {}, "pier_cam": { "url": null } }"#).unwrap();
        assert!(c.pier_cam.url.is_none());
    }

    #[test]
    fn a_configuration_naming_no_pier_cam_writes_no_block() {
        let written = serde_json::to_value(Config::default()).unwrap();
        assert!(written.get("pier_cam").is_none(), "{written}");
    }

    #[test]
    fn the_page_is_the_address_with_its_path_ending_in_a_slash() {
        assert_eq!(page("http://127.0.0.1:11134"), "http://127.0.0.1:11134/");
        assert_eq!(page("https://rig.local:11134/"), "https://rig.local:11134/");
        assert_eq!(
            page("https://rig.example/pier-cam"),
            "https://rig.example/pier-cam/"
        );
    }

    #[test]
    fn the_address_is_trimmed_and_written_back_as_written() {
        let c = with_pier_cam("  https://rig.local:11134 ").unwrap();
        assert_eq!(
            c.pier_cam.url.as_ref().unwrap().page(),
            "https://rig.local:11134/"
        );
        let written = serde_json::to_value(&c).unwrap();
        assert_eq!(
            written["pier_cam"],
            serde_json::json!({ "url": "https://rig.local:11134" })
        );
    }

    #[test]
    fn an_address_that_is_not_an_http_url_is_refused_naming_the_field() {
        for url in ["ftp://rig.local:11134", "rig.local:11134", "", "http://"] {
            let err = refusal(url);
            assert!(err.contains("pier_cam.url"), "{url:?}: {err}");
            assert!(err.contains("http:// or https://"), "{url:?}: {err}");
        }
    }

    #[test]
    fn an_address_carrying_credentials_is_refused_without_echoing_them() {
        let err = refusal("http://obs:hunter2@rig.local:11134");
        assert!(err.contains("pier_cam.url"), "{err}");
        assert!(err.contains("must not carry credentials"), "{err}");
        assert!(!err.contains("hunter2"), "the password leaked: {err}");
    }

    #[test]
    fn an_unknown_key_in_the_block_is_refused() {
        let err =
            serde_json::from_str::<Config>(r#"{ "rp": {}, "pier_cam": { "base_url": "x" } }"#)
                .unwrap_err();
        assert!(err.to_string().contains("base_url"), "{err}");
    }

    #[test]
    fn the_setup_page_draws_the_address_as_a_text_input_it_can_clear() {
        let schema = serde_json::to_value(schemars::schema_for!(Config)).unwrap();
        let model = rusty_photon_setup::FieldModel::from_schema(&schema);
        let field = model.field("pier_cam.url").expect("a pier_cam.url field");
        assert_eq!(
            field.kind(),
            &rusty_photon_setup::FieldKind::Str { nullable: true }
        );
        assert!(
            field.hint().unwrap().contains("Pier cam"),
            "{:?}",
            field.hint()
        );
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
        assert_eq!(meta.class, ServerClass::Core);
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
