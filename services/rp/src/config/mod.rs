//! Configuration types and JSON loader.
//!
//! Top-level [`Config`] is built by [`load_config`] from a JSON file.
//! Each block lives in a sibling module: [`session`], [`site`],
//! [`target_store`], [`safety`], [`imaging`], [`centering`], [`cooling`],
//! [`plate_solver`], [`server`], and [`equipment`] with its per-device
//! configs ([`camera`], [`focuser`], [`mount`] and the mount-scoped
//! [`guiding`] service block, [`filter_wheel`], [`cover_calibrator`],
//! [`rotator`], [`dome`], [`switch`], [`safety_monitor`],
//! [`observing_conditions`]) and the [`optical_train`] light-path lists;
//! [`naming_template`] validates and compiles the `session` patterns.
//! The submodules' public types are re-exported here, so callers name
//! them as `crate::config::CameraConfig`.

pub mod camera;
pub mod centering;
pub mod cooling;
pub mod cover_calibrator;
pub mod dome;
pub mod equipment;
pub mod filter_wheel;
pub mod focuser;
pub mod guiding;
pub mod imaging;
pub mod mount;
pub mod naming_template;
pub mod observing_conditions;
pub mod optical_train;
pub mod planner;
pub mod plate_solver;
pub mod rotator;
pub mod safety;
pub mod safety_monitor;
pub mod server;
pub mod session;
pub mod site;
pub mod switch;
pub mod target_store;

pub use camera::{CameraConfig, DarkExposures, PixelSizeUm};
pub use centering::CenteringConfig;
pub use cooling::CoolingConfig;
pub use cover_calibrator::CoverCalibratorConfig;
pub use dome::DomeConfig;
pub use equipment::{EquipmentConfig, UniqueIdPin, MOUNT_ID};
pub use filter_wheel::FilterWheelConfig;
pub use focuser::FocuserConfig;
pub use guiding::{FocusWatchConfig, GuiderDefaults, GuidingConfig};
pub use imaging::ImagingConfig;
pub use mount::{MeridianFlipConfig, MountConfig, MERIDIAN_FLIP_SAFETY_ID};
pub use observing_conditions::ObservingConditionsConfig;
pub use optical_train::{FocalLengthMm, OpticalTrainConfig, PositionAngleDegrees, TrainPurpose};
pub use planner::{
    MaxTimeFactor, MoonAvoidanceConfig, MoonRule, PlannerConfig, ShortenMargin, SubLengthConfig,
    SwampTarget, DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG, DEFAULT_SHORTEN_MARGIN,
};
pub use plate_solver::PlateSolverConfig;
pub use rotator::RotatorConfig;
pub use safety::{GateOverrides, SafetyConfig};
pub use safety_monitor::SafetyMonitorConfig;
pub use server::{AdvertisedUrl, ServerConfig};
pub use session::SessionConfig;
pub use site::SiteConfig;
pub use switch::{OutputConfig, ProtectedReason, SwitchConfig};
pub use target_store::{TargetStoreConfig, TargetStoreConfigWire};

use std::path::Path;

use rusty_photon_config::driver::FieldError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, RpError};

/// `deny_unknown_fields` so typoed or removed top-level keys fail loudly at
/// load instead of being silently ignored.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub session: SessionConfig,
    pub equipment: EquipmentConfig,
    /// Observer site (lat/lon). Required for ephemeris features
    /// (`compute_alt_az`, `get_target_status`, etc.); optional otherwise.
    /// When `Some` and a mount is configured, `rp` validates the
    /// configured lat/lon against the mount's `SiteLatitude` /
    /// `SiteLongitude` on connect — see `docs/services/rp.md`
    /// §"Site Validation Against the ASCOM Mount".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<SiteConfig>,
    #[serde(default)]
    pub plugins: Vec<Value>,
    /// Target-store settings (`db_path`, `default_goals`,
    /// `default_scheduling`). Targets themselves live in the redb store
    /// (added via `add_target`) and have no config form: a `targets` key,
    /// or an array in place of this object, fails loudly at load
    /// (`deny_unknown_fields` + the typed field).
    #[serde(default)]
    pub target_store: TargetStoreConfigWire,
    /// The planner's knobs (rp.md § Decision Logic, § Moon Avoidance).
    /// Absent and null are the same unset block, persisted by omitting
    /// the key; the block refuses any key but its own three.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<PlannerConfig>,
    /// Safety-enforcement knobs (rp.md § Safety); the monitors
    /// themselves live under `equipment.safety_monitors`.
    #[serde(default)]
    pub safety: SafetyConfig,
    #[serde(default)]
    pub imaging: ImagingConfig,
    /// Per-rig estimates that size the advisory `center_on_target`
    /// deadline carried on `centering_started`. Always present;
    /// an omitted block uses [`CenteringConfig`]'s defaults.
    #[serde(default)]
    pub centering: CenteringConfig,
    /// Camera-cooling controller tuning (rp.md § Camera Cooling).
    /// Always present; an omitted block uses [`CoolingConfig`]'s
    /// defaults. The per-camera setpoint ladders live under
    /// `equipment.cameras[].cooler_targets_c`.
    #[serde(default)]
    pub cooling: CoolingConfig,
    /// Optional plate-solver service. When `None`, the `plate_solve`
    /// MCP tool returns `plate solver not configured`. Mirrors the
    /// `Option<MountConfig>` pattern — the service is optional
    /// infrastructure, not part of the equipment surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plate_solver: Option<PlateSolverConfig>,
    #[serde(default = "server::default_server")]
    pub server: ServerConfig,
    /// PEM CA certificate `rp` trusts for every outbound HTTPS connection
    /// it makes as a client: Alpaca devices (`equipment.*[].alpaca_url`),
    /// the plate-solver service, the guider service, event plugins'
    /// `webhook_url` and tool providers' `mcp_server_url` (rp.md
    /// § Configuration). An observatory runs one CA (`rusty_photon_tls`),
    /// so this is a single rp-level setting rather than per-target — the
    /// `ca_cert` field doctor wires into every client service
    /// (`CLIENT_WIRING` in `services/doctor/src/provision/mod.rs`). `Some`
    /// becomes the client's **only** trusted root (`tls_certs_only`) — it
    /// replaces, not adds to, the platform trust store, so a public-CA
    /// `https://` target becomes unreachable alongside the observatory CA.
    /// `None` (the default) uses the platform trust store, so an https
    /// target signed by the observatory's self-signed CA fails certificate
    /// verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<String>,
}

impl rusty_photon_config::ConfigFile for Config {
    /// The field rules the setup page's save applies, reported as startup
    /// reports them: the first offending field. [`load_config`] runs them
    /// through here, so the startup bootstrap holds a scaffold it is about
    /// to write to the same rules the load will.
    fn check(&self) -> std::result::Result<(), String> {
        validate_config(self)
            .into_iter()
            .next()
            .map_or(Ok(()), |err| Err(format!("{} {}", err.path, err.msg)))
    }
}

impl Config {
    /// [`Config::ca_cert`] as a `Path`, for `rusty_photon_tls::client`.
    pub fn ca_cert_path(&self) -> Option<&Path> {
        self.ca_cert.as_deref().map(Path::new)
    }
}

/// Minimal runnable scaffold `rp` writes on first start when no config
/// exists at the platform default path.
///
/// No equipment, default server,
/// session data under a platform-dependent directory — the packaged unit's
/// `StateDirectory` (`/var/lib/rusty-photon/rp/`) on Linux,
/// `~/Library/Application Support/rusty-photon/rp/` on macOS,
/// `%PROGRAMDATA%\rusty-photon\rp\` on Windows. Must stay
/// deserializable into [`Config`] — the packaged first-start contract
/// depends on it.
#[must_use]
pub fn default_scaffold() -> serde_json::Value {
    serde_json::json!({
        "session": { "data_directory": default_data_directory() },
        "equipment": {},
        "server": { "port": 11115, "bind_address": "0.0.0.0" }
    })
}

/// The Linux state path, provisioned and owned by the packaged unit's
/// systemd `StateDirectory=`; also the macOS last-resort fallback.
#[cfg(any(not(windows), test))]
const LINUX_STATE_DATA_DIR: &str = "/var/lib/rusty-photon/rp/data";

/// The scaffold's platform-dependent `session.data_directory` default.
///
/// The startup target-store open creates this directory (rp.md § Target
/// Store), so the default has to be writable by whatever account the
/// packaged service runs as. Linux gets that from systemd `StateDirectory=`
/// and Windows from `LocalSystem`'s access to `%PROGRAMDATA%`; macOS has no
/// equivalent — `brew services` runs as the invoking user, who cannot write
/// `/var/lib` — so macOS puts session data beside the config, mirroring the
/// Windows layout under its own platform root.
#[cfg(not(any(windows, target_os = "macos")))]
fn default_data_directory() -> String {
    LINUX_STATE_DATA_DIR.to_string()
}
#[cfg(target_os = "macos")]
fn default_data_directory() -> String {
    macos_data_directory(rusty_photon_config::default_config_dir().ok())
}
#[cfg(windows)]
fn default_data_directory() -> String {
    rusty_photon_config::program_data_root(std::env::var_os("ProgramData"))
        .join("rusty-photon")
        .join("rp")
        .join("data")
        .to_string_lossy()
        .into_owned()
}

/// Pure resolution of the macOS `session.data_directory` default from the
/// resolved platform config directory (`~/Library/Application Support/
/// rusty-photon`, what `rusty-photon-config` puts `rp.json` in): session
/// data lands in `rp/data` beneath it. Falls back to
/// [`LINUX_STATE_DATA_DIR`] when no home directory resolves at all — a
/// machine with no home is no better served by either path, and that one
/// is at least documented. Parameterized over the resolved directory, and
/// compiled on macOS and in test builds on every platform, so the logic is
/// unit-testable on non-macOS hosts.
#[cfg(any(target_os = "macos", test))]
fn macos_data_directory(config_dir: Option<std::path::PathBuf>) -> String {
    config_dir.map_or_else(
        || LINUX_STATE_DATA_DIR.to_string(),
        |dir| dir.join("rp").join("data").to_string_lossy().into_owned(),
    )
}

/// Domain validation shared by startup ([`load_config`]) and the setup
/// page's save (via [`crate::setup::driver::RpConfigDriver`]).
///
/// Empty result means valid. Paths are dotted with array indices
/// (`equipment.cameras.0.cooler_targets_c`) so a UI can render each error
/// next to its field; messages name the device id where one exists.
#[must_use]
pub fn validate_config(config: &Config) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if let Some(site) = config.site.as_ref() {
        errors.extend(site.field_errors());
    }
    if config.session.session_state_file.is_some() {
        errors.push(FieldError {
            path: "session.session_state_file".to_string(),
            msg: format!(
                "was retired with the session registry — rp keeps no run state; \
                 delete the key. {ORCHESTRATOR_REGISTRATION_REMOVED}"
            ),
        });
    }
    if let Some(pattern) = config.session.file_naming_pattern.as_deref() {
        if let Err(msg) = naming_template::validate_pattern(pattern) {
            errors.push(FieldError {
                path: "session.file_naming_pattern".to_string(),
                msg,
            });
        }
    }
    if let Some(pattern) = config.session.directory_pattern.as_deref() {
        if let Err(msg) = naming_template::validate_directory_pattern(pattern) {
            errors.push(FieldError {
                path: "session.directory_pattern".to_string(),
                msg,
            });
        }
    }
    // Grading thresholds only ever apply to frames the progress scan can
    // find, and the scan needs the naming templates to find any (rp.md §
    // Progress derivation). Configured without them, `default_grading`
    // would silently judge nothing — a misconfiguration worth failing on
    // rather than a working setup.
    if config.target_store.default_grading.is_some() && config.session.file_naming_pattern.is_none()
    {
        errors.push(FieldError {
            path: "target_store.default_grading".to_string(),
            msg: "grading thresholds need session.file_naming_pattern configured — \
                  without it capture writes flat filenames the progress scan cannot \
                  attribute to a target, so no frame would ever be graded"
                .to_string(),
        });
    }
    errors.extend(default_goal_errors(config));
    errors.extend(retired_moon_limit_errors(config));
    errors.extend(moon_filter_errors(config));
    errors.extend(min_panel_block_errors(config));
    for (index, cam) in config.equipment.cameras.iter().enumerate() {
        errors.extend(cam.field_errors(index));
    }
    for (index, train) in config.equipment.optical_trains.iter().enumerate() {
        errors.extend(train.field_errors(index));
    }
    for (index, switch) in config.equipment.switches.iter().enumerate() {
        errors.extend(switch.field_errors(index));
    }
    errors.extend(config.equipment.duplicate_pin_errors());
    errors.extend(config.equipment.roster_id_errors());
    errors.extend(config.equipment.power_map_errors());
    // The optical-train graph rules (roster existence, terminal camera,
    // order consistency, the one-guiding-train rule) live with the
    // derived model so validation and derivation cannot drift apart.
    match crate::equipment::trains::TrainModel::try_from_equipment(&config.equipment) {
        Ok(trains) => errors.extend(default_goal_dark_errors(config, &trains)),
        Err(train_errors) => errors.extend(train_errors),
    }
    errors.extend(plugin_registration_errors(&config.plugins));
    // The safety-gate overrides must name catalog tools, once each
    // (rp.md § In-Flight Tool Calls → Operator overrides). With a tool
    // provider registered, a name that is not a built-in may be one of
    // the provider's — only startup, after discovery, can tell, and it
    // rejects a name that is in neither (`ClassTable::with_catalog`).
    let has_providers = has_tool_providers(&config.plugins);
    errors.extend(crate::mcp::gate::override_errors_against(
        &config.safety.gate,
        |name| has_providers || crate::mcp::gate::class_of(name).is_some(),
    ));
    errors
}

/// Each default time goal whose `fallback_sub` no imaging camera has a
/// dark for (rp.md § Dark exposures). The goals and the ladders are both
/// this file's, so the pair is refused here and not at each `add_target`
/// that would apply it. A goal that does not parse is
/// [`default_goal_errors`]' to report.
fn default_goal_dark_errors(
    config: &Config,
    trains: &crate::equipment::trains::TrainModel,
) -> Vec<FieldError> {
    let darks = crate::readout_modes::ImagingDarkExposures::configured(&config.equipment, trains);
    config
        .target_store
        .default_goals
        .iter()
        .enumerate()
        .filter_map(|(index, goal)| {
            let msg = darks.fallback_sub_error(goal.quota().ok()?)?;
            Some(FieldError {
                path: format!("target_store.default_goals.{index}.fallback_sub"),
                msg,
            })
        })
        .collect()
}

/// `target_store.default_scheduling` keys for a per-target Moon limit,
/// which rp does not have: the Moon is judged per filter, by
/// `planner.moon_avoidance`, and a target only opts out of it (rp.md
/// § Moon Avoidance). Each one that holds a value is refused naming the
/// migration; `null` reads as unset.
fn retired_moon_limit_errors(config: &Config) -> Vec<FieldError> {
    let scheduling = &config.target_store.default_scheduling;
    [
        (
            "min_moon_separation_degrees",
            scheduling.min_moon_separation_degrees,
        ),
        (
            "max_moon_illumination_fraction",
            scheduling.max_moon_illumination_fraction,
        ),
    ]
    .into_iter()
    .filter(|(_, value)| value.is_some())
    .map(|(key, _)| FieldError {
        path: format!("target_store.default_scheduling.{key}"),
        msg: "is not a Moon limit rp has: the Moon is judged per filter by \
              planner.moon_avoidance, and a target opts out with \
              scheduling.avoid_moon; delete the key"
            .to_string(),
    })
    .collect()
}

/// A `planner.min_panel_block` shorter than the acquisition margin
/// (`planner.acquisition_margin`, 5 minutes unset): a panel's block that
/// cannot hold its own acquisition spends the night slewing between
/// panels (rp.md § Mosaic Blocks).
fn min_panel_block_errors(config: &Config) -> Vec<FieldError> {
    let Some(planner) = config.planner.as_ref() else {
        return Vec::new();
    };
    let Some(block) = planner.min_panel_block.map(planner::MinPanelBlock::value) else {
        return Vec::new();
    };
    let margin = planner.acquisition_margin.map_or(
        crate::planner::decision::DEFAULT_ACQUISITION_MARGIN,
        planner::AcquisitionMargin::value,
    );
    if block >= margin {
        return Vec::new();
    }
    vec![FieldError {
        path: "planner.min_panel_block".to_string(),
        msg: format!(
            "must be at least planner.acquisition_margin ({}), so a panel's block holds its \
             acquisition; got {}",
            humantime::format_duration(margin),
            humantime::format_duration(block)
        ),
    }]
}

/// `planner.moon_avoidance.filters` keys that name no slot of a configured
/// filter wheel (rp.md § Moon Avoidance → Configuration). A goal's filter
/// is a slot name, since `set_filter` resolves nothing else, so a key that
/// names no slot is a misspelling that would leave the goals it was meant
/// for on the `default` rule.
fn moon_filter_errors(config: &Config) -> Vec<FieldError> {
    let Some(moon) = config
        .planner
        .as_ref()
        .and_then(|p| p.moon_avoidance.as_ref())
    else {
        return Vec::new();
    };
    let slots: Vec<String> = config
        .equipment
        .filter_wheels
        .iter()
        .flat_map(FilterWheelConfig::filter_names)
        .collect();
    moon.filters
        .keys()
        .filter(|key| !slots.contains(key))
        .map(|key| FieldError {
            path: format!("planner.moon_avoidance.filters.{key}"),
            msg: if slots.is_empty() {
                format!(
                    "`{key}` names no filter-wheel slot: no equipment.filter_wheels[] lists \
                     any filters, so an unfiltered goal takes moon_avoidance.default"
                )
            } else {
                format!(
                    "`{key}` names no filter-wheel slot; the configured slots are {}",
                    slots.join(", ")
                )
            },
        })
        .collect()
}

/// The startup warning to emit when progress derivation is inert, or
/// `None` when it is live.
///
/// Progress is derived by scanning the frames `capture` wrote (rp.md §
/// Progress derivation), and only a configured `session.file_naming_pattern`
/// puts a target's identity into the path. Without it every capture still
/// succeeds and still records what it is — it just lands in a flat
/// `<uuid8>.fits` the scan cannot attribute, so goals silently never
/// advance. That is a config-time mistake with a night-time symptom, so it
/// is worth saying out loud at startup even though it is not fatal:
/// unlike `target_store.default_grading` (which cannot mean anything
/// without a pattern and so fails the load), a rig may legitimately image
/// without goals.
#[must_use]
pub fn progress_derivation_warning(session: &session::SessionConfig) -> Option<&'static str> {
    session.file_naming_pattern.is_none().then_some(
        "session.file_naming_pattern is not configured: capture writes flat \
         <uuid8>.fits filenames, so the progress scan cannot attribute frames to a \
         target. Every target's progress stays 0/0 and goal-terminated sessions \
         never end on goals — they run to max_frames or dawn. See \
         docs/services/rp.md § Progress derivation.",
    )
}

/// A plugin registration stays an opaque `Value` — it is a plugin-author
/// surface, so unknown keys are legal there in a way they are nowhere else
/// in this config. The registrations rp itself *dials* are the exception,
/// because on those rp reads the URL it dials — an event plugin's
/// `webhook_url` (an emitted event, rp.md § Delivery: Webhooks) and a
/// tool provider's `mcp_server_url` (its MCP server, rp.md § Tool
/// Provider Registration) — and `auth`, the credential it presents there
/// (the same observatory credential every first-party client presents).
/// Both are permanent configuration faults when malformed — a
/// half-written credential would be read as "no credential" and 401 every
/// request; a bad URL would fail every attempt — so both fail at load
/// rather than at first use, which means `load_config`, the setup page's
/// save, and `rp doctor` all reject them identically instead
/// of leaving the first session of the night to discover it. The same
/// scope decides which registrations doctor offers to wire a credential
/// into (`RpView::plugin_targets`).
///
/// A `type: "orchestrator"` entry is rejected outright, naming the
/// migration (rp.md § Plugin Types): rp dials no orchestrator, and
/// accepting the entry silently would leave an operator believing rp
/// will start their session at dusk.
fn plugin_registration_errors(plugins: &[Value]) -> Vec<FieldError> {
    // Each dialed registration is checked by running the very parse its
    // runtime builds from — `EventSubscription::parse` for the bus's
    // subscribers, `ToolProviderRegistration::parse` for the providers
    // rp aggregates — so a config that loads is a config rp dials. There
    // is no second implementation here to drift from the runtime's.
    let mut errors: Vec<FieldError> = plugins
        .iter()
        .enumerate()
        .filter_map(|(index, plugin)| {
            if is_orchestrator(plugin) {
                Some(FieldError {
                    path: format!("plugins.{index}.type"),
                    msg: format!(
                        "({}) is an orchestrator registration, which rp does not serve: \
                         {ORCHESTRATOR_REGISTRATION_REMOVED}",
                        registration_name(plugin)
                    ),
                })
            } else if is_event_plugin(plugin) {
                EventSubscription::parse(index, plugin).err()
            } else if is_tool_provider(plugin) {
                ToolProviderRegistration::parse(index, plugin).err()
            } else {
                None
            }
        })
        .collect();
    errors.extend(duplicate_tool_provider_names(plugins));
    errors
}

/// Two tool providers sharing a `name` is a configuration fault: the name
/// is how a proxied tool's errors, the `provider_changed` event and the
/// startup log identify the provider, and two providers under one name
/// would make every one of those ambiguous.
fn duplicate_tool_provider_names(plugins: &[Value]) -> Vec<FieldError> {
    let mut seen = std::collections::HashSet::new();
    plugins
        .iter()
        .enumerate()
        .filter(|(_, plugin)| is_tool_provider(plugin))
        .filter_map(|(index, plugin)| {
            let name = plugin.get("name").and_then(Value::as_str)?;
            (!seen.insert(name)).then(|| FieldError {
                path: format!("plugins.{index}.name"),
                msg: format!("tool provider `{name}` is registered more than once"),
            })
        })
        .collect()
}

/// Whether any registration is a tool provider.
///
/// The case where a `safety.gate` name that is not a built-in tool may
/// still be one of the provider's, which only startup can tell (rp.md §
/// Tool Provider Registration).
#[must_use]
pub fn has_tool_providers(plugins: &[Value]) -> bool {
    plugins.iter().any(is_tool_provider)
}

/// The migration message for the retired orchestrator surface.
///
/// Every rejection of a `type: "orchestrator"` entry or a
/// `session.session_state_file` key ends with it, at load, on a
/// setup-page save and in `rp doctor` alike.
pub const ORCHESTRATOR_REGISTRATION_REMOVED: &str = "orchestrator registrations were removed; \
     start runs at session-runner — see docs/services/session-runner.md";

/// The name a registration is reported under. Optional on the entry —
/// rp only labels errors and logs with it and the index is what
/// identifies the entry — so an unnamed one reads as `plugin`.
fn registration_name(entry: &Value) -> &str {
    entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("plugin")
}

/// One `type: "event"` registration, parsed into everything a delivery
/// needs: who to POST to, which events, and the credential to present.
///
/// [`Self::parse`] is the single implementation of what an event
/// registration must carry. [`plugin_registration_errors`] runs it to
/// reject a faulty registration at config load, and
/// [`crate::events::EventBus`] runs it to build the subscribers it
/// delivers to, so the config rp accepts and the config rp acts on are
/// the same set by construction.
#[derive(Debug)]
pub struct EventSubscription {
    pub name: String,
    pub webhook_url: String,
    pub subscribes_to: Vec<String>,
    pub auth: Option<rp_auth::config::ClientAuthConfig>,
}

impl EventSubscription {
    /// Parse `plugins[index]`, which the caller has already established is
    /// an event registration ([`is_event_plugin`]).
    ///
    /// Every field is required, and the error names the offending one.
    /// An event registration exists to receive deliveries, so one that can
    /// receive none — no name, no `webhook_url`, a `subscribes_to` that is
    /// absent, empty, or not a list of event-name strings — is a
    /// configuration fault rather than an inert entry. Read as inert, a
    /// `subscribe_to` typo would leave a plugin that looks registered,
    /// logs nothing, and is fed nothing until dawn: delivery is
    /// fire-and-forget, so a subscriber rp never even attempts to reach
    /// produces no failure to notice (rp.md § Delivery: Webhooks).
    ///
    /// `index` is the registration's position in `plugins[]`, because that
    /// is the path an operator can act on — nothing stops two
    /// registrations sharing a `name`.
    ///
    /// # Errors
    ///
    /// Returns a [`FieldError`] at `plugins.<index>.<field>` if `name` is
    /// not a string, `webhook_url` is absent or not an `http`/`https` URL
    /// rp can POST to, `subscribes_to` is absent, empty, or not a list of
    /// strings, or `auth` is present but malformed.
    pub fn parse(index: usize, entry: &Value) -> std::result::Result<Self, FieldError> {
        let at = |name: &str, msg: &str| FieldError {
            path: format!("plugins.{index}.{name}"),
            msg: msg.to_string(),
        };

        let name = entry.get("name").and_then(Value::as_str).ok_or_else(|| {
            at(
                "name",
                "is required and must be a string naming the subscriber",
            )
        })?;

        let url_value = entry
            .get(EVENT_URL_FIELD)
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                at(
                    EVENT_URL_FIELD,
                    "is required: an event registration carries the URL rp POSTs each subscribed event to",
                )
            })?;
        let webhook_url =
            validate_callback_url(url_value).map_err(|msg| at(EVENT_URL_FIELD, &msg))?;

        let subscribed = entry
            .get("subscribes_to")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                at(
                    "subscribes_to",
                    "is required and must be an array of the event names rp should deliver",
                )
            })?;
        let subscribes_to = subscribed
            .iter()
            .enumerate()
            .map(|(position, v)| {
                // Names the position rather than echoing the entry: an
                // error message is rendered by the UI and by `rp doctor`,
                // and the position is what an operator edits anyway.
                v.as_str().map(String::from).ok_or_else(|| {
                    at(
                        "subscribes_to",
                        &format!("entry {position} must be an event-name string"),
                    )
                })
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if subscribes_to.is_empty() {
            return Err(at(
                "subscribes_to",
                "must name at least one event; a registration subscribed to nothing is never \
                 delivered to, so remove it instead",
            ));
        }

        let auth = match entry.get("auth") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                serde_json::from_value::<rp_auth::config::ClientAuthConfig>(value.clone())
                    .map_err(|e| at("auth", &e.to_string()))?,
            ),
        };

        Ok(Self {
            name: name.to_string(),
            webhook_url: webhook_url.to_string(),
            subscribes_to,
            auth,
        })
    }
}

/// The registration field naming the endpoint rp POSTs each subscribed
/// event to (rp.md § Delivery: Webhooks).
///
/// Read by
/// [`crate::events::EventBus`]'s registration lookup and validated by
/// [`plugin_registration_errors`] through this one name.
pub const EVENT_URL_FIELD: &str = "webhook_url";

/// The registration field naming a tool provider's MCP server, which rp
/// dials at startup to discover and then proxy its tools (rp.md § Tool
/// Provider Registration).
pub const TOOL_PROVIDER_URL_FIELD: &str = "mcp_server_url";

/// One `type: "tool_provider"` registration, parsed.
///
/// Everything the aggregation needs: where the provider's MCP server
/// is, the credential to present there, which of its tools opt out of
/// the safety gate, and which catalog tools it requires.
///
/// [`Self::parse`] is the single implementation of what a tool-provider
/// registration must carry. [`plugin_registration_errors`] runs it to
/// reject a faulty registration at config load, and
/// [`crate::mcp::providers`] runs it to build the providers it dials, so
/// the config rp accepts and the config rp acts on are the same set by
/// construction.
#[derive(Debug, Clone)]
pub struct ToolProviderRegistration {
    pub name: String,
    pub mcp_server_url: String,
    /// The credential presented to the provider — HTTP Basic over
    /// verified HTTPS only, the policy every first-party client follows
    /// (`rp-mcp-client`).
    pub auth: Option<rp_auth::config::ClientAuthConfig>,
    /// The provider's tools the registration opts out of the safety gate
    /// (`"gate": {"<tool>": "none"}`, rp.md § Tool Provider
    /// Registration). Every other tool of the provider is gated.
    pub ungated_tools: Vec<String>,
    /// Catalog tools the provider needs (`requires_tools`), checked
    /// against the merged catalog at startup.
    pub requires_tools: Vec<String>,
    /// The provider's tools that are focus operations, each with the
    /// argument carrying the train it focuses (`"focus_tools":
    /// {"<tool>": "<argument>"}`, rp.md § Tool Provider Registration).
    /// rp brackets a call to one with the focus event triple.
    pub focus_tools: std::collections::BTreeMap<String, String>,
}

/// The registration's `focus_tools` map (`"<tool>": "<argument>"`):
/// absent or `null` is empty; every value must be a non-empty string
/// naming the argument that carries the train id.
fn parse_focus_tools(
    index: usize,
    entry: &Value,
) -> std::result::Result<std::collections::BTreeMap<String, String>, FieldError> {
    let at = |msg: String| FieldError {
        path: format!("plugins.{index}.focus_tools"),
        msg,
    };
    match entry.get("focus_tools") {
        None | Some(Value::Null) => Ok(std::collections::BTreeMap::new()),
        Some(Value::Object(focus_tools)) => focus_tools
            .iter()
            .map(|(tool, argument)| match argument.as_str() {
                Some(argument) if !argument.is_empty() => Ok((tool.clone(), argument.to_string())),
                _ => Err(at(format!(
                    "`{tool}` must name the argument carrying the train id (a non-empty \
                     string), got {argument}"
                ))),
            })
            .collect(),
        Some(other) => Err(at(format!(
            "must be an object of \"<tool>\": \"<argument>\" entries, got {other}"
        ))),
    }
}

impl ToolProviderRegistration {
    /// Parse `plugins[index]`, which the caller has already established is
    /// a tool-provider registration ([`is_tool_provider`]).
    ///
    /// `index` is the registration's position in `plugins[]`, because
    /// that is the path an operator can act on.
    ///
    /// # Errors
    ///
    /// Returns a [`FieldError`] at `plugins.<index>.<field>` if `name` is
    /// absent or not a string, `mcp_server_url` is absent or not an
    /// `http`/`https` URL rp can dial, `auth` is present but malformed,
    /// `gate` is present but not an object of `"<tool>": "none"` entries,
    /// or `requires_tools` is present but not a list of tool-name strings.
    pub fn parse(index: usize, entry: &Value) -> std::result::Result<Self, FieldError> {
        let at = |name: &str, msg: &str| FieldError {
            path: format!("plugins.{index}.{name}"),
            msg: msg.to_string(),
        };

        let name = entry.get("name").and_then(Value::as_str).ok_or_else(|| {
            at(
                "name",
                "is required and must be a string naming the tool provider",
            )
        })?;

        let url_value = entry
            .get(TOOL_PROVIDER_URL_FIELD)
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                at(
                    TOOL_PROVIDER_URL_FIELD,
                    "is required: a tool-provider registration carries the URL of the MCP \
                     server rp discovers and proxies its tools from",
                )
            })?;
        let mcp_server_url =
            validate_callback_url(url_value).map_err(|msg| at(TOOL_PROVIDER_URL_FIELD, &msg))?;

        let auth = match entry.get("auth") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                serde_json::from_value::<rp_auth::config::ClientAuthConfig>(value.clone())
                    .map_err(|e| at("auth", &e.to_string()))?,
            ),
        };

        let ungated_tools = match entry.get("gate") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(gate)) => gate
                .iter()
                .map(|(tool, class)| match class.as_str() {
                    Some("none") => Ok(tool.clone()),
                    _ => Err(at(
                        "gate",
                        &format!(
                            "`{tool}` must be \"none\" (the only opt-out; a provider's tools are \
                             gated unless listed here), got {class}"
                        ),
                    )),
                })
                .collect::<std::result::Result<Vec<_>, _>>()?,
            Some(other) => {
                return Err(at(
                    "gate",
                    &format!("must be an object of \"<tool>\": \"none\" entries, got {other}"),
                ))
            }
        };

        let requires_tools = match entry.get("requires_tools") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(required)) => required
                .iter()
                .enumerate()
                .map(|(position, v)| {
                    v.as_str().map(String::from).ok_or_else(|| {
                        at(
                            "requires_tools",
                            &format!("entry {position} must be a tool-name string"),
                        )
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?,
            Some(other) => {
                return Err(at(
                    "requires_tools",
                    &format!("must be an array of tool-name strings, got {other}"),
                ))
            }
        };

        let focus_tools = parse_focus_tools(index, entry)?;

        Ok(Self {
            name: name.to_string(),
            mcp_server_url: mcp_server_url.to_string(),
            auth,
            ungated_tools,
            requires_tools,
            focus_tools,
        })
    }

    /// Every tool-provider registration in `plugins`, in order.
    ///
    /// # Errors
    ///
    /// Returns the first registration's [`FieldError`] — the config
    /// loader already ran the same parse over all of them, so a failure
    /// here is a `Config` built without it.
    pub fn parse_all(plugins: &[Value]) -> std::result::Result<Vec<Self>, FieldError> {
        plugins
            .iter()
            .enumerate()
            .filter(|(_, plugin)| is_tool_provider(plugin))
            .map(|(index, plugin)| Self::parse(index, plugin))
            .collect()
    }
}

/// `target_store.default_goals` under the rules `add_target` applies to
/// the goals it is given (rp.md § Goal forms, § Goal camera settings):
/// each goal parses, no two goals overlap, and a goal names only the
/// camera settings `session.file_naming_pattern` carries a token for.
fn default_goal_errors(config: &Config) -> Vec<FieldError> {
    let goals = &config.target_store.default_goals;
    let mut errors = Vec::new();
    for (index, goal) in goals.iter().enumerate() {
        let path = |field: &str| format!("target_store.default_goals.{index}.{field}");
        if let Err(e) = goal.binning.parse::<rp_vocabulary::Binning>() {
            errors.push(FieldError {
                path: path("binning"),
                msg: e.to_string(),
            });
        }
        if let Err(bad) = goal.quota() {
            errors.extend(bad.into_iter().map(|e| FieldError {
                path: path(e.field),
                msg: e.msg,
            }));
        }
    }
    // The set-level rule needs every goal parsed; the loop above reports
    // each one that is not.
    let parsed: std::result::Result<Vec<rp_targets::AcquisitionGoal>, String> = goals
        .iter()
        .map(rp_targets::AcquisitionGoal::try_from)
        .collect();
    if let Ok(parsed) = parsed {
        if let Err(e) = rp_targets::validate_goals(&parsed) {
            errors.push(FieldError {
                path: "target_store.default_goals".to_string(),
                msg: e.to_string(),
            });
        }
    }
    let settings = match config.session.file_naming_pattern.as_deref() {
        None => naming_template::SettingTokens::default(),
        Some(pattern) => match naming_template::CompiledTemplate::compile(pattern) {
            Ok(template) => template.setting_tokens(),
            // The pattern's own error is reported where it is checked.
            Err(_) => return errors,
        },
    };
    for (index, goal) in goals.iter().enumerate() {
        for (field, msg) in settings.uncounted(
            goal.readout_mode.is_some(),
            goal.gain.is_some(),
            goal.offset.is_some(),
        ) {
            errors.push(FieldError {
                path: format!("target_store.default_goals.{index}.{field}"),
                msg,
            });
        }
    }
    errors
}

/// A callback URL must be an `http://` or `https://` URL rp can actually
/// POST to. Rejected at load for the same reason `server.advertised_url`
/// is: a bad scheme or a non-URL is a permanent configuration fault, and
/// left to first use it would only surface as a failed delivery in the
/// middle of the night. Mirrors [`server::AdvertisedUrl`]'s rule rather
/// than inventing a second one, plus one rule of its own — see the
/// userinfo branch.
///
/// Returns the accepted URL so a caller that needs the string — the
/// [`EventSubscription`] parse — takes it from the check rather than
/// re-reading the `Value` and having to handle a "not a string" case
/// this function has already ruled out.
fn validate_callback_url(value: &Value) -> std::result::Result<&str, String> {
    let Some(url) = value.as_str() else {
        return Err(format!("must be a string, got {value}"));
    };
    // Every branch that echoes the URL back redacts it first: a
    // `FieldError` is rendered by the UI and by `rp doctor`, and these
    // two run *before* the userinfo check below — on inputs that may not
    // even parse — so a malformed credential-bearing URL would otherwise
    // leak its password on the way to being rejected.
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!(
            "must be an http:// or https:// URL, got {:?}",
            redact_userinfo(url)
        ));
    }
    // The scheme is already known to be http(s), for which the URL
    // grammar requires a host — so a successful parse here is a URL rp
    // can post to, and the host-less case arrives as a parse error
    // ("empty host") rather than needing a branch of its own.
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| format!("is not a valid URL ({e}): {:?}", redact_userinfo(url)))?;
    // Embedded credentials are rejected rather than honored: rp logs this
    // URL on every delivery attempt, so a password in it is a password in
    // the night's logs, and the sibling `auth` block — which rp applies
    // per-request, marked sensitive — would silently win over it anyway.
    // This message omits the URL entirely rather than redacting it: there
    // is nothing left to point at that the field path does not say.
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(
            "must not embed credentials in the URL; put them in the sibling `auth` block"
                .to_string(),
        );
    }
    Ok(url)
}

/// `url` with any embedded userinfo replaced by `***`, for the messages
/// that echo a rejected URL back to an operator.
///
/// Deliberately textual rather than going through [`reqwest::Url`]: the
/// callers run on input that has already failed a scheme check or failed
/// to parse at all, so there is no parsed URL to read a username off.
/// Scans only the authority — up to the first `/`, `?`, or `#` — so a
/// later `@` in a path or query is left alone.
fn redact_userinfo(url: &str) -> std::borrow::Cow<'_, str> {
    let authority_start = url.find("://").map_or(0, |i| i.saturating_add(3));
    let Some(rest) = url.get(authority_start..) else {
        return std::borrow::Cow::Borrowed(url);
    };
    let authority = rest
        .find(['/', '?', '#'])
        .and_then(|i| rest.get(..i))
        .unwrap_or(rest);
    // The last `@` in the authority is the delimiter; an earlier one
    // would be inside the userinfo itself.
    let Some(at) = authority.rfind('@') else {
        return std::borrow::Cow::Borrowed(url);
    };
    // Everything after the `@`, including the path and query — only the
    // userinfo is dropped.
    match (
        url.get(..authority_start),
        url.get(authority_start.saturating_add(at).saturating_add(1)..),
    ) {
        (Some(prefix), Some(after)) => std::borrow::Cow::Owned(format!("{prefix}***@{after}")),
        _ => std::borrow::Cow::Borrowed(url),
    }
}

/// Whether a plugin registration is the orchestrator kind.
///
/// The single place that rule is written: rp dials no orchestrator and
/// rejects the type at load ([`ORCHESTRATOR_REGISTRATION_REMOVED`]).
pub fn is_orchestrator(plugin: &Value) -> bool {
    plugin.get("type").and_then(Value::as_str) == Some("orchestrator")
}

/// Whether a plugin registration is the event-webhook kind — the single
/// place that rule is written, shared by [`plugin_registration_errors`]
/// and [`crate::events::EventBus`]'s registration lookup.
pub fn is_event_plugin(plugin: &Value) -> bool {
    plugin.get("type").and_then(Value::as_str) == Some("event")
}

/// Whether a plugin registration is the tool-provider kind — the single
/// place that rule is written, shared by [`plugin_registration_errors`]
/// and [`ToolProviderRegistration::parse_all`].
pub fn is_tool_provider(plugin: &Value) -> bool {
    plugin.get("type").and_then(Value::as_str) == Some("tool_provider")
}

/// Reads, parses, and domain-validates the config file at `path`.
///
/// # Errors
///
/// Returns [`RpError::Config`] if the file cannot be read, is not valid
/// JSON for [`Config`], or fails [`validate_config`] — naming only the
/// first offending field, as startup aborts on it.
pub fn load_config(path: &Path) -> Result<Config> {
    let contents = std::fs::read_to_string(path).map_err(|e| {
        RpError::Config(format!(
            "failed to read config file '{}': {}",
            path.display(),
            e
        ))
    })?;
    let config: Config = serde_json::from_str(&contents).map_err(|e| {
        RpError::Config(format!(
            "failed to parse config file '{}': {}",
            path.display(),
            e
        ))
    })?;
    // Same field validation as the setup page's save; startup aborts on
    // the first offending field.
    rusty_photon_config::ConfigFile::check(&config).map_err(RpError::Config)?;
    Ok(config)
}

#[cfg(test)]
pub(crate) mod test_support {
    pub const MINIMAL_CONFIG_JSON: &str = r#"{
        "session": {"data_directory": "/tmp/rp-test"},
        "equipment": {}
    }"#;
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::test_support::MINIMAL_CONFIG_JSON;
    use super::*;

    #[test]
    fn default_scaffold_deserializes_into_config() {
        let config: Config = serde_json::from_value(default_scaffold()).unwrap();
        #[cfg(not(any(windows, target_os = "macos")))]
        assert_eq!(config.session.data_directory, LINUX_STATE_DATA_DIR);
        // Under the config root when a home resolves, else the fallback —
        // both end the same way, so this holds without a home on the runner.
        #[cfg(target_os = "macos")]
        assert!(
            config
                .session
                .data_directory
                .ends_with("/rusty-photon/rp/data"),
            "{}",
            config.session.data_directory
        );
        #[cfg(windows)]
        assert!(
            config
                .session
                .data_directory
                .ends_with(r"\rusty-photon\rp\data"),
            "{}",
            config.session.data_directory
        );
        assert!(config.equipment.cameras.is_empty());
        assert!(config.site.is_none());
        assert_eq!(config.server.port, 11115);
    }

    #[test]
    fn macos_data_directory_sits_under_the_config_root() {
        let root = "/Users/astro/Library/Application Support/rusty-photon";
        let dir = macos_data_directory(Some(std::path::PathBuf::from(root)));
        // Compared as `Path`s, not strings: `PathBuf::join` emits the *host's*
        // separator, and this macOS-only path is also built on the Windows and
        // Linux hosts that run the test. `Path` equality is component-wise, so
        // this still pins the tail exactly.
        let relative = std::path::Path::new(&dir)
            .strip_prefix(root)
            .unwrap_or_else(|_| panic!("{dir} is not under {root}"));
        assert_eq!(relative, std::path::Path::new("rp/data"));
    }

    #[test]
    fn macos_data_directory_falls_back_without_a_home() {
        assert_eq!(macos_data_directory(None), LINUX_STATE_DATA_DIR);
    }

    #[test]
    fn load_config_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, MINIMAL_CONFIG_JSON).unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.session.data_directory, "/tmp/rp-test");
        assert_eq!(config.server.port, 11115);
        assert_eq!(config.server.bind_address.to_string(), "0.0.0.0");
        assert_eq!(config.imaging.cache_max_mib, 1024);
        assert_eq!(config.imaging.cache_max_images, 8);
    }

    #[test]
    fn ca_cert_omitted_defaults_to_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, MINIMAL_CONFIG_JSON).unwrap();

        let config = load_config(&path).unwrap();
        assert!(config.ca_cert.is_none());
        assert!(config.ca_cert_path().is_none());
    }

    #[test]
    fn ca_cert_path_reflects_the_configured_string() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "ca_cert": "/etc/rusty-photon/pki/ca.pem"
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.ca_cert_path(),
            Some(Path::new("/etc/rusty-photon/pki/ca.pem"))
        );
    }

    #[test]
    fn load_config_missing_file() {
        let err = load_config(Path::new("/nonexistent/rp/config.json")).unwrap_err();
        assert!(err.to_string().contains("failed to read config file"));
    }

    #[test]
    fn load_config_rejects_unknown_top_level_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "server": { "port": 0 },
                "workflows": []
            }"#,
        )
        .unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(err.contains("workflows"), "{err}");
    }

    #[test]
    fn load_config_invalid_json() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not valid json").unwrap();

        let err = load_config(&path).unwrap_err();
        assert!(err.to_string().contains("failed to parse config file"));
    }

    /// The paths [`validate_config`] reports for a config whose
    /// `target_store.default_goals` are a sound goal and then `goal`.
    fn paths_with_default_goal(goal: Value) -> Vec<String> {
        let mut config: Config = serde_json::from_value(default_scaffold()).unwrap();
        config.target_store.default_goals = serde_json::from_value(serde_json::json!([
            { "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20 },
            goal
        ]))
        .unwrap();
        validate_config(&config)
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    #[test]
    fn a_default_goal_with_half_a_form_is_reported_at_the_missing_field() {
        assert_eq!(
            paths_with_default_goal(serde_json::json!({
                "filter": "L", "binning": "1x1", "integration": "2h"
            })),
            ["target_store.default_goals.1.fallback_sub"]
        );
    }

    #[test]
    fn a_default_goal_mixing_the_forms_is_reported_at_the_other_forms_field() {
        assert_eq!(
            paths_with_default_goal(serde_json::json!({
                "filter": "L", "binning": "1x1",
                "integration": "2h", "fallback_sub": "2m", "desired_count": 20
            })),
            ["target_store.default_goals.1.desired_count"]
        );
    }

    #[test]
    fn a_default_goal_with_a_zero_is_reported_at_the_zero() {
        assert_eq!(
            paths_with_default_goal(serde_json::json!({
                "filter": "L", "binning": "1x1", "exposure_duration": "5m", "desired_count": 0
            })),
            ["target_store.default_goals.1.desired_count"]
        );
        assert_eq!(
            paths_with_default_goal(serde_json::json!({
                "filter": "L", "binning": "1x1", "integration": "0s", "fallback_sub": "2m"
            })),
            ["target_store.default_goals.1.integration"]
        );
    }

    #[test]
    fn every_bad_field_of_a_default_goal_is_reported() {
        assert_eq!(
            paths_with_default_goal(serde_json::json!({
                "filter": "L", "binning": "2by2", "exposure_duration": "soon", "desired_count": 0
            })),
            [
                "target_store.default_goals.1.binning",
                "target_store.default_goals.1.exposure_duration",
                "target_store.default_goals.1.desired_count"
            ]
        );
    }

    /// The errors [`validate_config`] reports for a default time goal of
    /// 3-minute subs, on a rig whose imaging trains' cameras have `ladders`
    /// and whose camera outside every train lists 3 minutes.
    fn errors_with_a_3m_fallback_sub(ladders: &[&[&str]]) -> Vec<FieldError> {
        let camera = |id: &str, ladder: &[&str]| {
            serde_json::json!({
                "id": id, "alpaca_url": "http://localhost:11121", "dark_exposures": ladder
            })
        };
        let mut cameras = vec![camera("spare-cam", &["3m"])];
        let mut trains = Vec::new();
        for (index, ladder) in ladders.iter().enumerate() {
            let id = format!("cam-{index}");
            cameras.push(camera(&id, ladder));
            trains.push(serde_json::json!({ "id": format!("train-{index}"), "devices": [id] }));
        }
        let mut raw = default_scaffold();
        raw["equipment"]["cameras"] = cameras.into();
        raw["equipment"]["optical_trains"] = trains.into();
        raw["target_store"] = serde_json::json!({
            "default_goals": [
                { "filter": "Ha", "binning": "1x1", "exposure_duration": "7s", "desired_count": 20 },
                { "filter": "L", "binning": "1x1", "integration": "2h", "fallback_sub": "3m" }
            ]
        });
        validate_config(&serde_json::from_value(raw).unwrap())
    }

    #[test]
    fn a_default_goals_fallback_sub_no_imaging_camera_has_a_dark_for_is_reported() {
        let errors = errors_with_a_3m_fallback_sub(&[&["1m", "2m"], &["2m", "5m"]]);
        assert_eq!(
            errors,
            [FieldError {
                path: "target_store.default_goals.1.fallback_sub".to_string(),
                msg: "3m is not one of the imaging cameras' dark_exposures (1m, 2m, 5m)"
                    .to_string(),
            }]
        );
    }

    #[test]
    fn a_default_goals_fallback_sub_is_accepted_when_a_camera_may_take_it() {
        // One lists it; one lists nothing; there is no imaging camera.
        for ladders in [
            &[&["1m", "2m"][..], &["3m"][..]][..],
            &[&["1m", "2m"][..], &[][..]][..],
            &[][..],
        ] {
            assert_eq!(errors_with_a_3m_fallback_sub(ladders), [], "{ladders:?}");
        }
    }

    #[test]
    fn load_config_refuses_a_bad_default_goal_naming_it() {
        let mut raw = default_scaffold();
        raw["target_store"] = serde_json::json!({
            "default_goals": [{ "filter": "L", "binning": "1x1", "integration": "2h" }]
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, raw.to_string()).unwrap();

        let err = load_config(&path).unwrap_err().to_string();
        assert!(
            err.contains("target_store.default_goals.0.fallback_sub"),
            "{err}"
        );
    }

    #[test]
    fn load_config_refuses_a_target_store_number_out_of_range_naming_it() {
        for (block, key, value) in [
            ("import", "dedup_arcsec", 0.0),
            ("default_grading", "min_snr", -1.0),
            ("default_scheduling", "min_altitude_degrees", 91.0),
        ] {
            let mut raw = default_scaffold();
            raw["session"]["file_naming_pattern"] =
                serde_json::json!("{target}_{filter}_{binning}_{frame_number}_{exposure_duration}");
            raw["target_store"] = serde_json::json!({ block: { key: value } });
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            std::fs::write(&path, raw.to_string()).unwrap();

            let err = load_config(&path).unwrap_err().to_string();
            assert!(
                err.contains(&format!("target_store.{block}.{key} must be ")),
                "{err}"
            );
        }
    }

    /// A config with one filter wheel naming `slots` and the Moon rules
    /// `filters` keys.
    fn config_with_moon_filters(slots: &[&str], keys: &[&str]) -> Config {
        let mut config: Config = serde_json::from_value(default_scaffold()).unwrap();
        if !slots.is_empty() {
            config.equipment.filter_wheels = vec![serde_json::from_value(serde_json::json!({
                "id": "main-fw",
                "alpaca_url": "http://localhost:11123",
                "filters": slots
            }))
            .unwrap()];
        }
        let filters: serde_json::Map<String, Value> = keys
            .iter()
            .map(|key| {
                (
                    (*key).to_string(),
                    serde_json::json!({"distance_degrees": 60, "width_days": 7}),
                )
            })
            .collect();
        config.planner = Some(
            serde_json::from_value(serde_json::json!({
                "moon_avoidance": {"filters": filters}
            }))
            .unwrap(),
        );
        config
    }

    fn config_with_default_scheduling(scheduling: Value) -> Config {
        serde_json::from_value(serde_json::json!({
            "session": {"data_directory": "/tmp/rp-test"},
            "equipment": {},
            "target_store": {"default_scheduling": scheduling}
        }))
        .unwrap()
    }

    #[test]
    fn a_moon_limit_in_default_scheduling_is_refused_naming_the_migration() {
        let config = config_with_default_scheduling(serde_json::json!({
            "min_moon_separation_degrees": 30,
            "max_moon_illumination_fraction": 1.0
        }));
        let errors = validate_config(&config);
        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "target_store.default_scheduling.min_moon_separation_degrees",
                "target_store.default_scheduling.max_moon_illumination_fraction",
            ]
        );
        assert!(
            errors[0].msg.contains("planner.moon_avoidance"),
            "{:?}",
            errors[0]
        );
    }

    #[test]
    fn a_null_moon_limit_in_default_scheduling_reads_as_unset() {
        let config = config_with_default_scheduling(serde_json::json!({
            "min_moon_separation_degrees": null,
            "max_moon_illumination_fraction": null
        }));
        assert_eq!(validate_config(&config), Vec::new());
    }

    #[test]
    fn a_moon_limit_in_default_scheduling_is_never_written_back() {
        let config = config_with_default_scheduling(serde_json::json!({
            "min_moon_separation_degrees": null
        }));
        let written = serde_json::to_value(&config).unwrap();
        assert_eq!(
            written["target_store"]["default_scheduling"],
            serde_json::json!({}),
            "{written}"
        );
    }

    #[test]
    fn moon_filter_keys_that_name_wheel_slots_pass() {
        let config = config_with_moon_filters(&["L", "Ha", "OIII"], &["Ha", "OIII"]);
        assert_eq!(validate_config(&config), Vec::new());
    }

    #[test]
    fn a_moon_filter_key_naming_no_slot_fails_naming_the_key_and_the_slots() {
        let config = config_with_moon_filters(&["L", "Ha"], &["HA"]);
        let errors = validate_config(&config);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "planner.moon_avoidance.filters.HA");
        assert!(
            errors[0].msg.contains("the configured slots are L, Ha"),
            "{:?}",
            errors[0]
        );
    }

    #[test]
    fn a_moon_filter_key_on_a_rig_without_named_slots_fails() {
        let config = config_with_moon_filters(&[], &["Ha"]);
        let errors = validate_config(&config);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0]
                .msg
                .contains("no equipment.filter_wheels[] lists any filters"),
            "{:?}",
            errors[0]
        );
    }

    #[test]
    fn an_empty_moon_filter_key_fails() {
        let config = config_with_moon_filters(&["L"], &[""]);
        let errors = validate_config(&config);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "planner.moon_avoidance.filters.");
    }

    #[test]
    fn a_planner_block_that_is_null_is_unset() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "session": {"data_directory": "/tmp/rp-test"},
            "equipment": {},
            "planner": null
        }))
        .unwrap();
        assert_eq!(config.planner, None);
    }

    #[test]
    fn validate_config_flags_site_camera_and_train_fields_with_dotted_paths() {
        let mut config: Config = serde_json::from_value(default_scaffold()).unwrap();
        config.site = Some(crate::config::SiteConfig {
            latitude_degrees: 91.0,
            longitude_degrees: 181.0,
        });
        config.equipment.cameras = vec![
            serde_json::from_value(serde_json::json!({
                "id": "bad-cam",
                "alpaca_url": "http://localhost:11120",
                "cooler_targets_c": [-12]
            }))
            .unwrap(),
            serde_json::from_value(serde_json::json!({
                "id": "good-cam",
                "alpaca_url": "http://localhost:11121"
            }))
            .unwrap(),
        ];
        config.equipment.optical_trains = vec![serde_json::from_value(serde_json::json!({
            "id": "main",
            "devices": ["ghost-focuser", "good-cam"]
        }))
        .unwrap()];

        let errors = validate_config(&config);
        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "site.latitude_degrees",
                "site.longitude_degrees",
                "equipment.cameras.0.cooler_targets_c",
                "equipment.optical_trains.0.devices.0",
            ]
        );
        assert!(
            errors[2].msg.contains("bad-cam"),
            "camera errors name the device id for humans: {:?}",
            errors[2]
        );
        assert!(
            errors[3].msg.contains("ghost-focuser"),
            "train errors name the offending device id: {:?}",
            errors[3]
        );
    }

    #[test]
    fn validate_config_accepts_scaffold() {
        let config: Config = serde_json::from_value(default_scaffold()).unwrap();
        assert_eq!(validate_config(&config), vec![]);
    }

    #[test]
    fn a_min_panel_block_shorter_than_the_acquisition_margin_is_refused() {
        for (planner, path_expected) in [
            (serde_json::json!({"min_panel_block": "4m"}), true),
            (
                serde_json::json!({"min_panel_block": "10m", "acquisition_margin": "15m"}),
                true,
            ),
            (serde_json::json!({"min_panel_block": "5m"}), false),
            (
                serde_json::json!({"min_panel_block": "2m", "acquisition_margin": "0s"}),
                false,
            ),
        ] {
            let mut scaffold = default_scaffold();
            scaffold["planner"] = planner.clone();
            let config: Config = serde_json::from_value(scaffold).unwrap();
            let paths: Vec<String> = validate_config(&config)
                .into_iter()
                .map(|e| e.path)
                .collect();
            if path_expected {
                assert_eq!(paths, vec!["planner.min_panel_block"], "{planner}");
            } else {
                assert_eq!(paths, Vec::<String>::new(), "{planner}");
            }
        }
    }

    #[test]
    fn grading_thresholds_without_a_naming_pattern_are_rejected() {
        // Without `file_naming_pattern` the progress scan has nothing to
        // attribute frames with, so the thresholds would judge nothing
        // (rp.md § Progress derivation).
        let mut scaffold = default_scaffold();
        scaffold["target_store"] = serde_json::json!({
            "default_grading": { "max_hfr_pixels": 3.0 }
        });
        let config: Config = serde_json::from_value(scaffold).unwrap();
        let errors = validate_config(&config);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].path, "target_store.default_grading");
        assert!(errors[0].msg.contains("file_naming_pattern"), "{errors:?}");
    }

    #[test]
    fn grading_thresholds_are_accepted_alongside_a_naming_pattern() {
        let mut scaffold = default_scaffold();
        scaffold["session"]["file_naming_pattern"] =
            serde_json::json!("{target}_{filter}_{binning}_{frame_number}_{exposure_duration}");
        scaffold["target_store"] = serde_json::json!({
            "default_grading": { "max_hfr_pixels": 3.0 }
        });
        let config: Config = serde_json::from_value(scaffold).unwrap();
        assert_eq!(validate_config(&config), vec![]);
    }

    /// A rig may legitimately image without goals, so a missing naming
    /// pattern warns rather than failing the load — but it must warn,
    /// because the symptom (goals that never advance) otherwise only
    /// shows up mid-night.
    #[test]
    fn a_missing_naming_pattern_warns_that_progress_derivation_is_inert() {
        let config: Config = serde_json::from_value(default_scaffold()).unwrap();
        assert!(config.session.file_naming_pattern.is_none());

        let warning = progress_derivation_warning(&config.session)
            .expect("no naming pattern must produce a startup warning");
        assert!(warning.contains("file_naming_pattern"), "{warning}");
        assert!(warning.contains("progress"), "{warning}");
    }

    #[test]
    fn a_configured_naming_pattern_warns_about_nothing() {
        let mut scaffold = default_scaffold();
        scaffold["session"]["file_naming_pattern"] =
            serde_json::json!("{target}_{filter}_{binning}_{frame_number}_{exposure_duration}");
        let config: Config = serde_json::from_value(scaffold).unwrap();
        assert_eq!(progress_derivation_warning(&config.session), None);
    }

    /// Serialize → deserialize → serialize must be a fixed point: the setup
    /// page's save persists the typed round trip of what it read, so any
    /// asymmetric field would corrupt the persisted config.
    fn assert_value_round_trips(config: &Config) -> serde_json::Value {
        let value = serde_json::to_value(config).unwrap();
        let back: Config = serde_json::from_value(value.clone()).unwrap();
        let again = serde_json::to_value(&back).unwrap();
        assert_eq!(again, value, "Config JSON round-trip must be stable");
        value
    }

    #[test]
    fn config_json_round_trips_default_scaffold() {
        let config: Config = serde_json::from_value(default_scaffold()).unwrap();
        assert_value_round_trips(&config);
    }

    #[test]
    fn config_json_round_trips_fully_populated_sample() {
        // Every block populated, including all humantime-serde Duration
        // fields (which serialize as humantime strings) and both secret
        // shapes (server auth hash + per-device client auth password).
        let sample = serde_json::json!({
            "session": {
                "data_directory": "/data/lights",
                "file_naming_pattern": "{target}_{filter}"
            },
            "site": { "latitude_degrees": 47.6062, "longitude_degrees": -122.3321 },
            "equipment": {
                "cameras": [{
                    "id": "main-cam",
                    "name": "Main",
                    "alpaca_url": "https://localhost:11120",
                    "device_type": "camera",
                    "device_number": 0,
                    "cooler_targets_c": [-10, 5],
                    "cooler_max_delta_c": 35.0,
                    "gain": 100,
                    "offset": 50,
                    "readout_time_estimate": "8s",
                    "auth": { "username": "observatory", "password": "secret" }
                }],
                "optical_trains": [{
                    "id": "main",
                    "purpose": "imaging",
                    "focal_length_mm": 1000.0,
                    "devices": ["main-focuser", "main-fw", "main-cam"]
                }],
                "mount": {
                    "alpaca_url": "http://localhost:11122",
                    "device_number": 0,
                    "settle_after_slew": "3s",
                    "slew_rate_arcsec_per_sec": 7200.0,
                    "guiding": {
                        "url": "http://localhost:11130",
                        "timeout": "90s",
                        "settle_pixels": 0.8,
                        "settle_time": "10s",
                        "settle_timeout": "1m",
                        "dither_pixels": 5.0,
                        "recalibrate_above_deg": 5.0,
                        "auth": { "username": "observatory", "password": "secret" }
                    },
                    "auth": { "username": "observatory", "password": "secret" }
                },
                "focusers": [{
                    "id": "main-focuser",
                    "alpaca_url": "http://localhost:11113",
                    "device_number": 0,
                    "min_position": 0,
                    "max_position": 100_000,
                    "steps_per_sec": 1200.0,
                    "auth": { "username": "observatory", "password": "secret" }
                }],
                "filter_wheels": [{
                    "id": "main-fw",
                    "alpaca_url": "http://localhost:11123",
                    "device_number": 0,
                    "filters": ["L", "R", "G", "B"],
                    "auth": { "username": "observatory", "password": "secret" }
                }],
                "cover_calibrators": [{
                    "id": "flat-panel",
                    "alpaca_url": "http://localhost:11125",
                    "device_number": 0,
                    "poll_interval": "3s",
                    "auth": { "username": "observatory", "password": "secret" }
                }],
                "safety_monitors": [{
                    "id": "weather-watcher",
                    "alpaca_url": "http://localhost:11111",
                    "device_number": 0,
                    "auth": { "username": "observatory", "password": "secret" }
                }]
            },
            "plugins": [{
                "name": "image-analyzer",
                "type": "event",
                "webhook_url": "http://127.0.0.1:11140/webhook",
                "subscribes_to": ["exposure_complete"]
            }],
            "target_store": {
                "db_path": "/data/targets.redb",
                "default_goals": [{ "filter": "L", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20 }],
                "default_scheduling": { "min_altitude_degrees": 20.0 }
            },
            "planner": { "min_altitude_degrees": 20 },
            "safety": { "poll_interval": "10s" },
            "imaging": { "cache_max_mib": 1024, "cache_max_images": 8 },
            "centering": { "solve_time_estimate": "30s", "slew_overhead_estimate": "10s" },
            "cooling": {
                "poll_interval": "10s",
                "plateau_window": "2m",
                "plateau_threshold_c": 0.5,
                "tolerance_c": 1.0,
                "max_cooler_power_pct": 90.0,
                "regulation_margin_c": 3.0,
                "max_cooldown": "20m",
                "ambient_margin_c": 2.0,
                "ambient_max_age": "10m",
                "warmup_step_interval": "2m",
                "warm_target_c": 10.0
            },
            "plate_solver": { "url": "http://localhost:11131", "timeout": "1m", "default_search_radius_deg": 3.0,
                               "auth": { "username": "observatory", "password": "secret" } },
            "server": {
                "port": 11115,
                "bind_address": "127.0.0.1",
                "tls": { "cert": "/etc/pki/rp.pem", "key": "/etc/pki/rp-key.pem" },
                "auth": { "username": "observatory", "password_hash": "$argon2id$v=19$m=19456,t=2,p=1$abc" }
            }
        });

        let config: Config = serde_json::from_value(sample).unwrap();
        let value = assert_value_round_trips(&config);

        // humantime-serde fields serialize as humantime strings, not
        // `{secs, nanos}` objects — the wire shape the schema declares.
        for (pointer, expected) in [
            ("/equipment/cameras/0/readout_time_estimate", "8s"),
            ("/equipment/mount/settle_after_slew", "3s"),
            ("/equipment/cover_calibrators/0/poll_interval", "3s"),
            ("/safety/poll_interval", "10s"),
            ("/centering/solve_time_estimate", "30s"),
            ("/centering/slew_overhead_estimate", "10s"),
            ("/cooling/poll_interval", "10s"),
            ("/cooling/plateau_window", "2m"),
            ("/cooling/max_cooldown", "20m"),
            ("/cooling/ambient_max_age", "10m"),
            ("/cooling/warmup_step_interval", "2m"),
            ("/plate_solver/timeout", "1m"),
            ("/equipment/mount/guiding/timeout", "1m 30s"),
            ("/equipment/mount/guiding/settle_time", "10s"),
            ("/equipment/mount/guiding/settle_timeout", "1m"),
        ] {
            assert_eq!(
                value.pointer(pointer).and_then(Value::as_str),
                Some(expected),
                "expected humantime string at {pointer}, got {:?}",
                value.pointer(pointer)
            );
        }
    }

    /// A plugin registration is otherwise opaque, but on a registration rp
    /// dials the `auth` block is read as rp's client credential — a
    /// half-written one must fail at load (and so on a setup-page save and
    /// in `rp doctor`) rather than be silently read as "no credential" and
    /// 401 every request.
    #[test]
    fn a_malformed_plugin_auth_block_fails_to_load() {
        for (plugin_type, url_field, url) in [
            ("event", "webhook_url", "http://127.0.0.1:11140/webhook"),
            (
                "tool_provider",
                "mcp_server_url",
                "http://127.0.0.1:11150/mcp",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            std::fs::write(
                &path,
                format!(
                    r#"{{
                        "session": {{"data_directory": "/tmp/rp-test"}},
                        "equipment": {{}},
                        "plugins": [{{
                            "name": "a-plugin",
                            "type": "{plugin_type}",
                            "{url_field}": "{url}",
                            "subscribes_to": ["exposure_complete"],
                            "auth": {{"username": "observatory"}}
                        }}],
                        "server": {{ "port": 0 }}
                    }}"#
                ),
            )
            .unwrap();

            let error = load_config(&path).unwrap_err().to_string();
            assert!(
                error.contains("plugins.0.auth") && error.contains("password"),
                "unexpected error for {plugin_type}: {error}"
            );
        }
    }

    fn load_with_plugins(plugins: Value) -> std::result::Result<Config, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "plugins": plugins,
                "server": {"port": 0},
            })
            .to_string(),
        )
        .unwrap();
        load_config(&path).map_err(|e| e.to_string())
    }

    /// The tool-provider parse, field by field: what a registration must
    /// carry to be dialed, with the offending field named.
    #[test]
    fn a_tool_provider_registration_is_validated_at_load() {
        for (entry, expected_path, expected) in [
            (
                serde_json::json!({"type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp"}),
                "plugins.0.name",
                "required",
            ),
            (
                serde_json::json!({"name": "p", "type": "tool_provider"}),
                "plugins.0.mcp_server_url",
                "required",
            ),
            (
                serde_json::json!({"name": "p", "type": "tool_provider", "mcp_server_url": "ipc:///run/p.sock"}),
                "plugins.0.mcp_server_url",
                "http://",
            ),
            (
                serde_json::json!({"name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp", "gate": {"echo": "off"}}),
                "plugins.0.gate",
                "must be \"none\"",
            ),
            (
                serde_json::json!({"name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp", "gate": ["echo"]}),
                "plugins.0.gate",
                "must be an object",
            ),
            (
                serde_json::json!({"name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp", "requires_tools": [1]}),
                "plugins.0.requires_tools",
                "entry 0",
            ),
            (
                serde_json::json!({"name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp", "requires_tools": "capture"}),
                "plugins.0.requires_tools",
                "must be an array",
            ),
        ] {
            let error = load_with_plugins(serde_json::json!([entry])).unwrap_err();
            assert!(
                error.contains(expected_path) && error.contains(expected),
                "expected `{expected_path}` / `{expected}` for {entry}, got: {error}"
            );
        }
    }

    #[test]
    fn a_valid_tool_provider_registration_parses_every_field() {
        let config = load_with_plugins(serde_json::json!([{
            "name": "ml-quality-classifier",
            "type": "tool_provider",
            "mcp_server_url": "https://127.0.0.1:11150/mcp",
            "auth": {"username": "observatory", "password": "s3cret"},
            "gate": {"classify_image_quality": "none"},
            "requires_tools": ["compute_image_stats", "capture"],
            "focus_tools": {"refocus_image": "train_id"},
            "some_plugin_specific_key": 42
        }]))
        .unwrap();
        let providers = ToolProviderRegistration::parse_all(&config.plugins).unwrap();
        assert_eq!(providers.len(), 1);
        let provider = &providers[0];
        assert_eq!(provider.name, "ml-quality-classifier");
        assert_eq!(provider.mcp_server_url, "https://127.0.0.1:11150/mcp");
        assert_eq!(provider.auth.as_ref().unwrap().username, "observatory");
        assert_eq!(provider.ungated_tools, ["classify_image_quality"]);
        assert_eq!(provider.requires_tools, ["compute_image_stats", "capture"]);
        assert_eq!(
            provider
                .focus_tools
                .get("refocus_image")
                .map(String::as_str),
            Some("train_id")
        );
        // The registration's other keys stay the plugin author's business.
        assert_eq!(config.plugins[0]["some_plugin_specific_key"], 42);
    }

    #[test]
    fn a_focus_tools_entry_must_name_its_train_argument() {
        for (focus_tools, expected) in [
            (
                serde_json::json!({"focus_train": ""}),
                "must name the argument carrying the train id",
            ),
            (
                serde_json::json!({"focus_train": 7}),
                "must name the argument carrying the train id",
            ),
            (
                serde_json::json!(["focus_train"]),
                "must be an object of \"<tool>\": \"<argument>\" entries",
            ),
        ] {
            let err = load_with_plugins(serde_json::json!([{
                "name": "focus-model",
                "type": "tool_provider",
                "mcp_server_url": "https://127.0.0.1:11173/mcp",
                "focus_tools": focus_tools
            }]))
            .unwrap_err();
            assert!(err.contains("plugins.0.focus_tools"), "{err}");
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn two_tool_providers_under_one_name_fail_to_load() {
        let error = load_with_plugins(serde_json::json!([
            {"name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp"},
            {"name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11151/mcp"},
        ]))
        .unwrap_err();
        assert!(
            error.contains("plugins.1.name") && error.contains("more than once"),
            "{error}"
        );
    }

    /// A `safety.gate` name that is not a built-in tool may be a
    /// provider's, which only startup can tell: with a provider
    /// registered the load defers the check, without one it rejects the
    /// name at load (safety.feature "An override naming an unknown tool
    /// fails startup").
    #[test]
    fn a_gate_override_naming_a_non_builtin_tool_is_deferred_only_with_a_provider() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let write = |plugins: Value| {
            std::fs::write(
                &path,
                serde_json::json!({
                    "session": {"data_directory": "/tmp/rp-test"},
                    "equipment": {},
                    "plugins": plugins,
                    "safety": {"gate": {"ungated": ["classify_image_quality"]}},
                    "server": {"port": 0},
                })
                .to_string(),
            )
            .unwrap();
        };
        write(serde_json::json!([]));
        let error = load_config(&path).unwrap_err().to_string();
        assert!(
            error.contains("safety.gate.ungated.0") && error.contains("classify_image_quality"),
            "{error}"
        );
        write(serde_json::json!([{
            "name": "p", "type": "tool_provider", "mcp_server_url": "http://127.0.0.1:11150/mcp"
        }]));
        load_config(&path).expect("deferred to startup with a provider registered");
    }

    /// Validation runs the same [`EventSubscription::parse`] the bus
    /// builds subscribers with, so an undeliverable registration is
    /// refused by a setup-page save and `rp doctor` exactly as it is by
    /// startup. What the parse rejects is pinned case-by-case where it
    /// runs (`events::tests::an_undeliverable_registration_fails_startup`);
    /// what this pins is that the load path runs it at all — a
    /// `subscribe_to` typo must not reach a running rp, where it would
    /// leave a plugin that looks registered and is fed nothing until dawn.
    #[test]
    fn an_undeliverable_event_registration_fails_to_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            serde_json::json!({
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "plugins": [{
                    "name": "image-analyzer",
                    "type": "event",
                    "webhook_url": "http://127.0.0.1:11140/webhook",
                    "subscribe_to": ["exposure_complete"],
                }],
                "server": {"port": 0},
            })
            .to_string(),
        )
        .unwrap();

        let error = load_config(&path).unwrap_err().to_string();
        assert!(
            error.contains("plugins.0.subscribes_to"),
            "must name the field to fix: {error}"
        );
    }

    /// rp dials no orchestrator: an orchestrator registration accepted
    /// silently would leave an operator believing rp will start their
    /// session at dusk, so every entry is rejected naming the migration —
    /// complete or stub, first or second, whatever else it carries.
    #[test]
    fn an_orchestrator_registration_is_rejected_naming_the_migration() {
        for entry in [
            serde_json::json!({"name": "session-runner", "type": "orchestrator"}),
            serde_json::json!({
                "name": "session-runner",
                "type": "orchestrator",
                "invoke_url": "http://127.0.0.1:11171/invoke",
                "config": {"workflow": "deep_sky"},
            }),
            serde_json::json!({"type": "orchestrator"}),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            std::fs::write(
                &path,
                serde_json::json!({
                    "session": {"data_directory": "/tmp/rp-test"},
                    "equipment": {},
                    "plugins": [
                        {
                            "name": "image-analyzer",
                            "type": "event",
                            "webhook_url": "http://127.0.0.1:11140/webhook",
                            "subscribes_to": ["exposure_complete"],
                        },
                        entry,
                    ],
                    "server": {"port": 0},
                })
                .to_string(),
            )
            .unwrap();

            let error = load_config(&path).unwrap_err().to_string();
            let name = entry
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("plugin");
            assert!(
                error.contains("plugins.1.type")
                    && error.contains(name)
                    && error.contains("session-runner")
                    && error.contains("docs/services/session-runner.md"),
                "must name the entry and the migration: {error}"
            );
        }
    }

    #[test]
    fn config_file_check_is_the_startup_field_validation() {
        use rusty_photon_config::ConfigFile as _;
        let mut config: Config = serde_json::from_value(default_scaffold()).unwrap();
        config.check().unwrap();

        config.site = Some(crate::config::SiteConfig {
            latitude_degrees: 91.0,
            longitude_degrees: 0.0,
        });

        let err = config.check().unwrap_err();
        assert!(err.starts_with("site.latitude_degrees "), "{err}");
    }

    /// The other half of the retired surface: `session.session_state_file`,
    /// the session registry's state file. It is parsed on purpose so the
    /// rejection can name the migration, rather than serde's bare "unknown
    /// field" (`an_unknown_session_key_fails_loud` covers a real typo).
    #[test]
    fn a_session_state_file_key_is_rejected_naming_the_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {
                    "data_directory": "/tmp/rp-test",
                    "session_state_file": "/tmp/rp-test/session_state.json"
                },
                "equipment": {},
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let error = load_config(&path).unwrap_err().to_string();
        assert!(
            error.contains("session.session_state_file")
                && error.contains("delete the key")
                && error.contains("docs/services/session-runner.md"),
            "must name the key and the migration: {error}"
        );
    }

    /// The callback URL is the registration's primary field, so it fails
    /// at load on the same terms as `auth` beside it — a bad scheme is a
    /// permanent fault, and left to first use it would only surface as a
    /// failed delivery in the middle of the night.
    #[test]
    fn a_non_http_callback_url_fails_to_load() {
        for (plugin_type, url_field) in [
            ("event", "webhook_url"),
            ("tool_provider", "mcp_server_url"),
        ] {
            a_non_http_url_fails_to_load(plugin_type, url_field);
        }
    }

    fn a_non_http_url_fails_to_load(plugin_type: &str, url_field: &str) {
        for (url, expected) in [
            ("ftp://127.0.0.1:11170/invoke", "http://"),
            ("127.0.0.1:11170/invoke", "http://"),
            ("http://", "empty host"),
            // Embedded credentials: rp logs the callback URL on every
            // attempt, and the sibling `auth` block would win anyway.
            (
                "https://observatory:s3cret@127.0.0.1:11170/invoke",
                "must not embed credentials",
            ),
            ("https://observatory@127.0.0.1:11170/invoke", "credentials"),
            // A credential-bearing URL that is *also* malformed is
            // rejected by an earlier branch — one that echoes the URL
            // back. The shared secret-free assertion below is the
            // point of these two: rejection must not leak what it
            // rejected.
            ("ftp://observatory:s3cret@127.0.0.1:11170/invoke", "http://"),
            ("https://observatory:s3cret@", "empty host"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.json");
            std::fs::write(
                &path,
                format!(
                    r#"{{
                        "session": {{"data_directory": "/tmp/rp-test"}},
                        "equipment": {{}},
                        "plugins": [{{
                            "name": "a-plugin",
                            "type": "{plugin_type}",
                            "subscribes_to": ["exposure_complete"],
                            "{url_field}": "{url}"
                        }}],
                        "server": {{ "port": 0 }}
                    }}"#
                ),
            )
            .unwrap();

            let error = load_config(&path).unwrap_err().to_string();
            assert!(
                error.contains(&format!("plugins.0.{url_field}")) && error.contains(expected),
                "unexpected error for {plugin_type} {url:?}: {error}"
            );
            // The whole point of rejecting embedded credentials is to
            // keep them out of logs, so the rejection itself must not
            // echo one back: a `FieldError` is rendered by the UI and
            // by `rp doctor`.
            assert!(
                !error.contains("s3cret"),
                "the rejection leaked the embedded password: {error}"
            );
        }
    }

    /// The redaction the rejection messages depend on, pinned directly:
    /// it runs on input that may not parse, so it cannot lean on
    /// `reqwest::Url` and has to get the authority boundaries right
    /// itself.
    #[test]
    fn redact_userinfo_strips_only_the_authoritys_credentials() {
        for (url, expected) in [
            // Nothing to redact — returned untouched.
            (
                "https://127.0.0.1:11170/invoke",
                "https://127.0.0.1:11170/invoke",
            ),
            ("127.0.0.1:11170/invoke", "127.0.0.1:11170/invoke"),
            // User and user:password forms.
            (
                "https://observatory:s3cret@127.0.0.1:11170/invoke",
                "https://***@127.0.0.1:11170/invoke",
            ),
            ("https://observatory@127.0.0.1/x", "https://***@127.0.0.1/x"),
            // Malformed but still credential-bearing: the case the parse
            // branch echoes.
            ("https://observatory:s3cret@", "https://***@"),
            // Scheme-less, so the authority starts at 0.
            ("observatory:s3cret@127.0.0.1/x", "***@127.0.0.1/x"),
            // An `@` past the authority is part of the path or query, not
            // a credential, and must survive.
            (
                "https://127.0.0.1/hook@v2?to=a@b",
                "https://127.0.0.1/hook@v2?to=a@b",
            ),
        ] {
            assert_eq!(redact_userinfo(url), expected, "for {url:?}");
        }
    }

    /// A registration of a type rp does not dial keeps its own
    /// URL-shaped key, same as its `auth`: the surface is opaque there.
    #[test]
    fn an_undialed_plugins_invoke_url_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "plugins": [{
                    "name": "some-sidecar",
                    "type": "sidecar",
                    "invoke_url": "ipc:///run/plugin.sock"
                }],
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.plugins[0]["invoke_url"], "ipc:///run/plugin.sock");
    }

    /// The opaque half of the same rule: rp interprets `auth` on the
    /// registrations it dials alone, so a differently-shaped `auth` key
    /// on a type it does not dial is its author's business and must not
    /// fail rp's load. (A tool provider is dialed, so its `auth` *is*
    /// held to the client-credential shape —
    /// `a_malformed_plugin_auth_block_fails_to_load`.)
    #[test]
    fn an_undialed_plugins_own_auth_shape_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "plugins": [{
                    "name": "some-sidecar",
                    "type": "sidecar",
                    "auth": {"bearer_token": "the-plugin-authors-own-shape"}
                }],
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(
            config.plugins[0]["auth"]["bearer_token"],
            "the-plugin-authors-own-shape"
        );
    }

    /// The opaque half of the same rule: a registration's other keys stay
    /// the plugin author's business, and an absent `auth` is the ordinary
    /// no-credential case.
    #[test]
    fn a_plugin_registration_without_auth_loads_with_its_own_keys_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{
                "session": {"data_directory": "/tmp/rp-test"},
                "equipment": {},
                "plugins": [{
                    "name": "image-analyzer",
                    "type": "event",
                    "webhook_url": "http://127.0.0.1:11140/webhook",
                    "subscribes_to": ["exposure_complete"],
                    "config": {"camera_id": "main-cam"},
                    "some_plugin_specific_key": 42
                }],
                "server": { "port": 0 }
            }"#,
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        assert_eq!(config.plugins.len(), 1);
        assert_eq!(config.plugins[0]["some_plugin_specific_key"], 42);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod persisted_config_shape {
    use rusty_photon_server_config::unset::explicit_nulls;

    use super::{default_scaffold, Config};

    /// An unset optional field is spelled by its key's absence, never by an
    /// explicit `null` — see [`rusty_photon_server_config::unset`] for why.
    /// A field that grows without `skip_serializing_if` trips here rather
    /// than filling operators' config files with nulls.
    ///
    /// rp has no `Config::default()`, so the subject is the scaffold rp
    /// writes on first start — the packaged config an operator actually
    /// opens.
    #[test]
    fn the_scaffolded_config_persists_no_explicit_nulls() {
        let config: Config = serde_json::from_value(default_scaffold()).unwrap();
        let persisted = serde_json::to_value(config).unwrap();
        assert_eq!(
            explicit_nulls(&persisted),
            Vec::<String>::new(),
            "unset optional fields must be omitted, not written as null: {persisted}"
        );
    }
}
