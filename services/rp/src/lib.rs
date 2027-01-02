#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::indexing_slicing
    )
)]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![cfg_attr(
    test,
    allow(
        clippy::needless_pass_by_ref_mut,
        clippy::needless_pass_by_value,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        clippy::used_underscore_binding,
        clippy::significant_drop_tightening,
        clippy::significant_drop_in_scrutinee,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::suboptimal_flops,
        clippy::too_many_lines,
        clippy::option_if_let_else,
        clippy::match_same_arms,
        clippy::float_cmp,
        clippy::similar_names,
        clippy::struct_excessive_bools,
    )
)]

pub mod config;
pub mod cooling;
pub mod doctor;
pub mod equipment;
pub mod error;
pub mod events;
pub mod exposure_model;
pub mod guide_run_watch;
pub mod guiding_watch;
pub mod imaging;
pub mod mcp;
pub mod meridian_flip;
pub mod motion_gate;
pub mod persistence;
pub mod planner;
pub mod readout_modes;
pub mod rfc3339;
pub mod routes;
pub mod safety;
pub mod setup;
pub mod temperature_delta;
pub mod temperature_watch;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) mod test_guider;
#[cfg(test)]
mod test_time;
pub mod train_lease;

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use tracing::{debug, info, warn};

use rusty_photon_tls::config::TlsConfig;
use tokio_util::sync::CancellationToken;

use crate::config::{AdvertisedUrl, Config};
use crate::equipment::EquipmentRegistry;
use crate::error::Result;
use crate::events::EventBus;
use crate::exposure_model::PublishedExposureModel;
use crate::mcp::handler::SessionConfig;
use crate::mcp::McpHandler;
use crate::persistence::ImageCache;
use crate::routes::{build_router, AppState};
use crate::safety::{RigProbe, SafetyEnforcer, SafetySources, SafetyStatus};

/// Builder for the rp server.
///
/// Configures equipment, event bus, session manager, and MCP handler,
/// then binds the server. The returned [`BoundServer`] can be inspected
/// (e.g. `listen_addr()`) before calling `start()`.
pub struct ServerBuilder {
    config: Option<Config>,
    config_path: Option<std::path::PathBuf>,
}

impl ServerBuilder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            config: None,
            config_path: None,
        }
    }

    #[must_use]
    pub fn with_config(mut self, config: Config) -> Self {
        self.config = Some(config);
        self
    }

    /// The resolved config-file path the server was loaded from. A save
    /// of the setup page persists to it.
    #[must_use]
    pub fn with_config_path(mut self, path: std::path::PathBuf) -> Self {
        self.config_path = Some(path);
        self
    }

    /// Connect the equipment, assemble every subsystem from the config,
    /// and bind the listener — everything short of serving.
    ///
    /// # Errors
    ///
    /// Returns [`RpError::Config`](crate::error::RpError::Config) if the
    /// builder is missing its config or config path, or if any
    /// config-derived piece fails to validate or build (plugin
    /// registrations, site, target store, planner altitude floor, plate
    /// solver, optical trains, naming templates, guider client);
    /// [`RpError::SiteMismatch`](crate::error::RpError::SiteMismatch) if
    /// the mount disagrees with the configured site; and
    /// [`RpError::Io`](crate::error::RpError::Io) if the listener cannot
    /// bind. Equipment that fails to connect is not an error here — the
    /// registry records it as disconnected.
    pub async fn build(self) -> Result<BoundServer> {
        let config = required(
            self.config,
            "config is required \u{2014} call .with_config(...) first",
        )?;
        let config_path = required(
            self.config_path,
            "config path is required \u{2014} call .with_config_path(...) first",
        )?;
        let bind_addr = config.server.socket_addr();

        let equipment = connect_equipment(&config).await?;

        let trains = validated_trains(&config)?;
        let (event_bus, cooling) = build_event_spine(&config, &equipment, &trains)?;

        let session_config = SessionConfig {
            data_directory: config.session.data_directory.clone(),
        };

        let naming_templates = build_naming_templates(&config)?;
        let image_cache = build_image_cache(&config, naming_templates.as_deref());

        let site = build_site(&config)?;

        // Target store (rp.md § Target Store): the sole source of planner
        // targets — the config holds none, and a `targets` key fails at load.
        let (target_store, target_store_config) = open_target_store(&config).await?;
        let planner = PlannerKnobs::from_config(&config);
        let (plate_solver_client, plate_solver_default_radius) = build_plate_solver(&config)?;
        warn_about_uncounted_progress(&config, target_store.as_ref(), naming_templates.as_deref())
            .await;

        let guiding_config = config
            .equipment
            .mount
            .as_ref()
            .and_then(|m| m.guiding.as_ref());
        let (guider_client, guider_defaults) = build_guider(&config, guiding_config, &event_bus)?;
        spawn_focus_watch_if_configured(
            &trains,
            guider_client.clone(),
            guiding_config.and_then(|g| g.focus_watch),
            &event_bus,
        );

        // Tool providers are dialed and discovered before the class
        // table, which carries their tools (rp.md § Plugin-Provided
        // Tools); an unreachable provider or a colliding tool name
        // fails startup here.
        let providers = build_providers(&config, &event_bus).await?;

        // The safety state is shared between the enforcer (writer) and
        // the MCP dispatch (the gate reads it), so it is built before
        // either; the class table is the built-in default plus the
        // provider tools, with the operator's `safety.gate` overrides
        // applied, logged once here so an operator can see what their
        // config did.
        let safety_status = Arc::new(SafetyStatus::default());
        let classes = build_class_table(&config, &providers)?;

        let meridian_flip = build_meridian_flip(&config);

        let mcp = planner
            .wire(McpHandler::new(
                equipment.clone(),
                event_bus.clone(),
                session_config,
                image_cache.clone(),
                site,
            ))
            .with_providers(&providers)
            .with_class_table(classes)
            .with_safety_status(safety_status.clone())
            .with_plate_solver(plate_solver_client, plate_solver_default_radius)
            .with_guider(guider_client.clone(), guider_defaults)
            .with_trains(trains)
            .with_centering_config(config.centering.clone())
            .with_cooling(cooling)
            .with_target_store(Some(target_store), target_store_config)
            .with_exposure_model(PublishedExposureModel::load(&config.session.data_directory))
            .with_naming_templates(naming_templates)
            .with_meridian_flip(meridian_flip.clone());

        // Cancellation token for in-flight SSE streams
        // (`/api/events/subscribe`). Cloned into AppState so the handler can
        // end its stream, and stored on BoundServer so `start()` can cancel it
        // when the lifecycle shutdown fires — otherwise a long-lived SSE body
        // would block axum's graceful shutdown from ever completing.
        let sse_shutdown = CancellationToken::new();

        let safety = build_safety(&config, &mcp, guider_client, &safety_status);

        let reconnect =
            build_reconnect(&config, &equipment, &event_bus).with_providers(Arc::new(providers));

        let temperature_watch = build_temperature_watch(&config, &equipment, &event_bus);
        let meridian_flip_watch = meridian_flip.map(|flip| {
            crate::meridian_flip::MeridianFlipWatch::new(flip, equipment.clone(), event_bus.clone())
        });

        let (leases, frames_being_written) = (mcp.leases.clone(), image_cache.writing().clone());

        let (setup, readout_modes) =
            build_setup_and_record(&config, config_path, &equipment, &event_bus).await;
        let state = AppState {
            equipment,
            mcp,
            image_cache,
            sse_shutdown: sse_shutdown.clone(),
            setup,
        };

        let router = assemble_router(state, &config, bind_addr.ip());

        let tls = config.server.tls.clone();

        let (listener, local_addr) = bind_listener(bind_addr).await?;

        Ok(BoundServer {
            listener,
            router,
            local_addr,
            tls,
            sse_shutdown,
            safety,
            reconnect,
            temperature_watch,
            meridian_flip_watch,
            readout_modes,
            leases,
            frames_being_written,
        })
    }
}

impl Default for ServerBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Dial and discover every `type: "tool_provider"` registration
/// (rp.md § Tool Provider Registration), checking the merge against
/// the built-in catalog.
///
/// # Errors
///
/// Returns [`RpError::Config`] naming the provider when one cannot be
/// reached within the connect budget, when a provider tool collides
/// with a built-in or another provider's tool, or when a registration
/// requires a tool the merged catalog does not have.
async fn build_providers(
    config: &Config,
    event_bus: &Arc<EventBus>,
) -> Result<crate::mcp::providers::Providers> {
    let registrations = crate::config::ToolProviderRegistration::parse_all(&config.plugins)
        .map_err(|e| {
            crate::error::RpError::Config(format!(
                "{} {} (load_config should have already rejected this)",
                e.path, e.msg
            ))
        })?;
    if registrations.is_empty() {
        return Ok(crate::mcp::providers::Providers::none());
    }
    let built_in: Vec<String> = McpHandler::merged_tool_router()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect();
    crate::mcp::providers::Providers::connect(
        &registrations,
        config.ca_cert_path(),
        event_bus.clone(),
        &built_in,
    )
    .await
}

/// The effective tool-class table (rp.md § Safety → In-Flight Tool
/// Calls → Operator overrides): the built-in default plus every
/// provider tool with its registration class, with `safety.gate` on
/// top — logged once so the operator can see what their config did.
///
/// # Errors
///
/// Returns [`RpError::Config`] naming every offending entry when the
/// overrides name a tool that is neither built-in nor a provider's, or
/// list one on both sides. The config loader already ran the check
/// against the built-ins; a name it deferred because a provider was
/// registered is finally judged here.
fn build_class_table(
    config: &Config,
    providers: &crate::mcp::providers::Providers,
) -> Result<Arc<crate::mcp::gate::ClassTable>> {
    let classes =
        crate::mcp::gate::ClassTable::with_catalog(&config.safety.gate, &providers.tool_classes())
            .map_err(|errors| {
                let detail: Vec<String> = errors
                    .iter()
                    .map(|e| format!("{} {}", e.path, e.msg))
                    .collect();
                crate::error::RpError::Config(detail.join("; "))
            })?;
    let overrides = &config.safety.gate;
    if overrides.gated.is_empty() && overrides.ungated.is_empty() {
        info!(gated = ?classes.gated(), "safety gate: built-in tool classes");
    } else {
        info!(
            gated = ?classes.gated(),
            gated_by_override = ?overrides.gated,
            ungated_by_override = ?overrides.ungated,
            "safety gate: tool classes with safety.gate overrides applied"
        );
    }
    Ok(Arc::new(classes))
}

/// How long shutdown waits for the train leases to give everything back
/// (rp.md § Train Lease): a lease gives back once the last call under it
/// has ended, and the bound keeps a call still winding down from holding
/// the process.
const LEASE_SHUTDOWN_BOUND: std::time::Duration = std::time::Duration::from_secs(12);

/// Safety enforcement (rp.md § Safety): the enforcer writes the safety
/// status the MCP dispatch gates on, and the handler's in-flight
/// tool-call registry is shared with it so an unsafe transition can
/// cancel every gated call in flight. Its sources are the safety
/// monitors and, while it runs, the Meridian Flip Watch's. The enforcer
/// is `None` when there is neither — every tool then runs ungated and no
/// polling task is spawned.
///
/// The enforcer never touches the MCP transport: an unsafe transition
/// cancels in-flight calls through the in-flight registry and closes
/// the gate; the transport itself is session-less (rp.md § MCP Server)
/// and keeps serving every request.
fn build_safety(
    config: &Config,
    mcp: &McpHandler,
    guider_client: Option<Arc<dyn rp_guider::GuiderClient>>,
    safety_status: &Arc<SafetyStatus>,
) -> Option<SafetyEnforcer<RigProbe>> {
    SafetyEnforcer::from_registry(
        SafetySources {
            equipment: mcp.equipment.clone(),
            meridian_flip: mcp.meridian_flip.clone(),
        },
        mcp.event_bus.clone(),
        mcp.in_flight.clone(),
        mcp.leases.clone(),
        safety_status.clone(),
        guider_client,
        config.safety.poll_interval,
    )
}

/// The setup page over the file at `config_path`, and the record of the
/// cameras' readout modes that writes through it (rp.md § Camera Readout
/// Modes), with the startup connect's lists written: built before rp
/// serves.
async fn build_setup_and_record(
    config: &Config,
    config_path: std::path::PathBuf,
    equipment: &Arc<EquipmentRegistry>,
    event_bus: &Arc<EventBus>,
) -> (crate::setup::Pages, crate::readout_modes::CameraRecord) {
    // The page's running config is the loaded file: rp has no
    // config-overriding CLI flags.
    let setup = crate::setup::pages(config, config_path, equipment.clone());
    let record = crate::readout_modes::CameraRecord::after_startup(
        equipment.clone(),
        setup.clone(),
        event_bus,
    )
    .await;
    (setup, record)
}

/// Reconnect supervisor (rp.md § Device Session Recovery): heals device
/// sessions killed by a downstream service restart and picks up devices
/// that were unreachable at startup. The tool-provider lane is added by
/// the caller once the providers exist.
fn build_reconnect(
    config: &Config,
    equipment: &Arc<EquipmentRegistry>,
    event_bus: &Arc<EventBus>,
) -> crate::equipment::ReconnectSupervisor {
    crate::equipment::ReconnectSupervisor::new(
        equipment.clone(),
        event_bus.clone(),
        config.equipment.reconnect_interval,
        config.ca_cert_path().map(std::path::Path::to_path_buf),
    )
}

/// Focuser Temperature Watch (rp.md § Focuser Temperature Watch): polls
/// every connected focuser's probe and emits `temperature_changed` on a
/// delta. `None` when no focuser is configured — nothing to watch, no
/// task.
fn build_temperature_watch(
    config: &Config,
    equipment: &Arc<EquipmentRegistry>,
    event_bus: &Arc<EventBus>,
) -> Option<crate::temperature_watch::TemperatureWatch> {
    if config.equipment.focusers.is_empty() {
        debug!("no focusers configured; temperature watch not started");
        return None;
    }
    Some(crate::temperature_watch::TemperatureWatch::new(
        equipment.clone(),
        event_bus.clone(),
        config.equipment.temperature_poll_interval,
        config.equipment.temperature_event_delta_c,
    ))
}

/// Meridian Flip Watch (rp.md § Meridian Flip Watch): the state its
/// polling task, the acknowledgement, `get_meridian_status` and the
/// `meridian-flip` safety source share. `None` when no mount is
/// configured or `equipment.mount.meridian_flip.enabled` is `false`.
fn build_meridian_flip(config: &Config) -> Option<Arc<crate::meridian_flip::MeridianFlip>> {
    let mount = config.equipment.mount.as_ref()?;
    let flip = mount.meridian_flip();
    if !flip.enabled {
        debug!("meridian flip watch off (equipment.mount.meridian_flip.enabled is false)");
        return None;
    }
    Some(Arc::new(crate::meridian_flip::MeridianFlip::new(&flip)))
}

/// The builder-contract error for a missing required builder field.
fn required<T>(value: Option<T>, hint: &str) -> Result<T> {
    value.ok_or_else(|| crate::error::RpError::Config(format!("ServerBuilder::build: {hint}")))
}

/// Connect the equipment registry, then validate the configured site
/// against the mount's reported SiteLatitude/SiteLongitude. A mismatch
/// beyond 0.01° aborts startup — see docs/services/rp.md §"Site
/// Validation Against the ASCOM Mount". When site config is omitted,
/// the mount lacks the property, or no mount is configured, this is a
/// debug-logged no-op.
async fn connect_equipment(config: &Config) -> Result<Arc<EquipmentRegistry>> {
    debug!("initializing equipment registry");
    let equipment =
        Arc::new(EquipmentRegistry::new(&config.equipment, config.ca_cert_path()).await);
    equipment.validate_site(config.site.as_ref()).await?;
    Ok(equipment)
}

/// Build the event bus and the camera-cooling controller (rp.md § Camera
/// Cooling): the `start_cooldown` / `start_warmup` tools are the only
/// callers that command a cooler — no rp code path does — while
/// `get_cooling_status` and `do_capture`, per frame, read its record. The trains name the
/// focuser probes its ambient preflight reads.
fn build_event_spine(
    config: &Config,
    equipment: &Arc<EquipmentRegistry>,
    trains: &crate::equipment::trains::TrainModel,
) -> Result<(Arc<EventBus>, Arc<crate::cooling::CoolingController>)> {
    debug!("initializing event bus");
    let event_bus = Arc::new(
        EventBus::from_config(&config.plugins, config.ca_cert_path())
            .map_err(crate::error::RpError::Config)?,
    );

    debug!("initializing cooling controller");
    let cooling = Arc::new(
        crate::cooling::CoolingController::new(
            equipment.clone(),
            event_bus.clone(),
            config.cooling.clone(),
        )
        .with_train_probes(trains),
    );
    Ok((event_bus, cooling))
}

/// Assemble the HTTP router: the MCP `Host` allowlist (the system
/// hostname, the configured `advertised_url`, the bind facts — rp.md
/// § MCP Server), the route table, and the optional authentication
/// layer.
fn assemble_router(state: AppState, config: &Config, bind_ip: IpAddr) -> axum::Router {
    let hostname = hostname::get().ok().and_then(|h| h.into_string().ok());
    let mcp_allowed_hosts = additional_allowed_hosts(
        config.server.advertised_url.as_ref(),
        bind_ip,
        hostname.as_deref(),
        &interface_addrs(bind_ip),
    );
    debug!(
        ?mcp_allowed_hosts,
        "MCP Host allowlist, in addition to the loopback defaults"
    );
    let router = build_router(state, mcp_allowed_hosts);

    // Layer authentication if configured
    match &config.server.auth {
        Some(auth) => {
            if config.server.tls.is_none() {
                tracing::warn!(
                    "Authentication is enabled but TLS is not. \
                     Credentials will be transmitted in cleartext. \
                     Consider enabling TLS (see `doctor --fix`)."
                );
            }
            rp_auth::layer(router, auth)
        }
        None => router,
    }
}

/// Build the observer site (if configured) once, at startup, so the
/// tzf-rs `DefaultFinder` is constructed exactly once per process and
/// the IANA timezone is logged on the same path that populates
/// `McpHandler`.
fn build_site(config: &Config) -> Result<Option<rp_ephemeris::Site>> {
    config
        .site
        .as_ref()
        .map(|site_cfg| {
            let site =
                rp_ephemeris::Site::new(site_cfg.latitude_degrees, site_cfg.longitude_degrees)
                    .map_err(|e| crate::error::RpError::Config(format!("site: {e}")))?;
            tracing::info!("{}", site);
            if let Err(e) = site.time_zone() {
                tracing::warn!("{}", zone_warning(site.iana_timezone(), &e));
            }
            Ok(site)
        })
        .transpose()
}

/// The warning startup logs when this host's time zone database has no
/// zone `zone`, the lookup failing with `error`: the night dates frames
/// file under then roll at noon UTC, not at the site's local noon. jiff
/// chooses its database once per process, so the remedy takes effect at
/// rp's next start.
fn zone_warning(zone: &str, error: &jiff::Error) -> String {
    format!(
        "the site's time zone {zone} is not in this host's time zone database ({error}); \
         frames file under night dates that roll at noon UTC, not local noon, until rp \
         restarts with a database that has it: on Linux the tzdata package, on Windows \
         an rp build whose embedded database has it"
    )
}

/// Warn about the progress the scan cannot count: every target's, with no
/// file naming pattern (rp.md § Progress derivation), and each stored
/// goal's that names a camera setting the pattern cannot carry (rp.md §
/// Goal camera settings). A store that cannot be listed is left to the
/// tools that read it.
async fn warn_about_uncounted_progress(
    config: &Config,
    store: &dyn rp_targets::TargetStore,
    templates: Option<&crate::config::naming_template::NamingTemplates>,
) {
    if let Some(warning) = crate::config::progress_derivation_warning(&config.session) {
        tracing::warn!("{}", warning);
    }
    let targets = match store.list_targets().await {
        Ok(targets) => targets,
        Err(e) => {
            debug!(error = %e, "could not list the target store to check its goals against the naming pattern");
            return;
        }
    };
    let settings = crate::config::naming_template::SettingTokens::of(templates);
    for warning in settings.uncounted_goals(&targets) {
        tracing::warn!("{}", warning);
    }
}

/// Open the target store, at `target_store.db_path` or
/// `<data_directory>/targets.redb` — unconditionally; it is the sole
/// source of planner targets — and settle the moves of its targets' frames
/// that were cut short.
async fn open_target_store(
    config: &Config,
) -> Result<(
    Arc<dyn rp_targets::TargetStore>,
    crate::config::target_store::TargetStoreConfig,
)> {
    let target_store_config =
        crate::config::target_store::parse_target_store_config(&config.target_store)
            .map_err(|e| crate::error::RpError::Config(format!("target_store: {e}")))?;
    let target_store_db_path = target_store_config.store_path(&config.session.data_directory);
    if let Some(parent) = target_store_db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            crate::error::RpError::Config(format!(
                "target_store.db_path \"{}\": failed to create parent directory: {e}",
                target_store_db_path.display()
            ))
        })?;
    }
    let target_store: Arc<dyn rp_targets::TargetStore> = Arc::new(
        rp_targets::RedbTargetStore::open(&target_store_db_path)
            .await
            .map_err(|e| {
                crate::error::RpError::Config(format!(
                    "target_store.db_path \"{}\": failed to open target store: {e}",
                    target_store_db_path.display()
                ))
            })?,
    );
    // Before anything counts a target's frames or takes one (rp.md
    // § Mosaics, Renaming the target's frames). It renames files and moves
    // no hardware.
    crate::persistence::MoveContext {
        store: Arc::clone(&target_store),
        journals: crate::persistence::MoveJournals::beside(target_store_db_path),
        data_directory: std::path::PathBuf::from(&config.session.data_directory),
    }
    .settle_all()
    .await;
    Ok((target_store, target_store_config))
}

/// The planner's settings with their defaults applied: the planner-wide
/// floor `min_altitude_degrees` (20°; per-target overrides apply), the
/// Sun limit `max_sun_altitude_degrees` (−18°), a new target's
/// `acquisition_margin` (5 minutes), a new target's `meridian_hold` (30
/// minutes ahead of its transit to 5 minutes past it), a mosaic panel's
/// `min_panel_block` (30 minutes), the band of a time goal's sub (10, and
/// 12 to shorten) and the per-filter Moon rules (none) (rp.md § Decision
/// Logic, § Mosaic Blocks, § The Sub Length, § Moon Avoidance). The config load has
/// already checked every value (`config::planner`).
#[derive(Debug, Clone, PartialEq)]
struct PlannerKnobs {
    default_min_altitude_degrees: f64,
    max_sun_altitude_degrees: f64,
    acquisition_margin: std::time::Duration,
    meridian_hold: crate::planner::decision::MeridianHold,
    min_panel_block: std::time::Duration,
    sub_band: planner::sub_length::SwampBand,
    moon_avoidance: Option<crate::config::MoonAvoidanceConfig>,
}

impl PlannerKnobs {
    /// `mcp` with these knobs in place of its defaults.
    fn wire(self, mcp: McpHandler) -> McpHandler {
        mcp.with_planner_default_min_altitude(self.default_min_altitude_degrees)
            .with_planner_max_sun_altitude(self.max_sun_altitude_degrees)
            .with_planner_acquisition_margin(self.acquisition_margin)
            .with_planner_meridian_hold(self.meridian_hold)
            .with_planner_min_panel_block(self.min_panel_block)
            .with_planner_sub_band(self.sub_band)
            .with_moon_avoidance(self.moon_avoidance)
    }

    fn from_config(config: &Config) -> Self {
        let planner = config.planner.clone().unwrap_or_default();
        let meridian_hold = planner.meridian_hold.unwrap_or_default();
        Self {
            default_min_altitude_degrees: planner
                .min_altitude_degrees
                .map_or(20.0, crate::config::planner::MinAltitudeDegrees::value),
            max_sun_altitude_degrees: planner.max_sun_altitude_degrees.map_or(
                crate::planner::decision::DEFAULT_MAX_SUN_ALTITUDE_DEG,
                crate::config::planner::MaxSunAltitudeDegrees::value,
            ),
            acquisition_margin: planner.acquisition_margin.map_or(
                crate::planner::decision::DEFAULT_ACQUISITION_MARGIN,
                crate::config::planner::AcquisitionMargin::value,
            ),
            meridian_hold: crate::planner::decision::MeridianHold {
                before: meridian_hold.before(),
                after: meridian_hold.after(),
            },
            min_panel_block: planner.min_panel_block.map_or(
                crate::config::planner::DEFAULT_MIN_PANEL_BLOCK,
                crate::config::planner::MinPanelBlock::value,
            ),
            sub_band: planner.sub_length.unwrap_or_default().into(),
            moon_avoidance: planner.moon_avoidance,
        }
    }
}

/// The optional plate-solver client plus its configured default search
/// radius.
type PlateSolverParts = (
    Option<Arc<dyn rp_plate_solver::PlateSolveClient>>,
    Option<f64>,
);

/// Build the plate-solver HTTP client when the operator configured
/// one. Failure to build (e.g. invalid TLS bag in reqwest's builder)
/// aborts startup loud rather than silently disabling the tool — same
/// posture as wrapper config validation.
fn build_plate_solver(config: &Config) -> Result<PlateSolverParts> {
    match &config.plate_solver {
        Some(ps_cfg) => {
            let client = rp_plate_solver::PlateSolverClient::new(
                ps_cfg.url.clone(),
                ps_cfg.timeout,
                ps_cfg.auth.as_ref(),
                config.ca_cert_path(),
            )
            .map_err(|e| {
                crate::error::RpError::Config(format!(
                    "plate_solver: failed to build HTTP client: {e}"
                ))
            })?;
            let arc: Arc<dyn rp_plate_solver::PlateSolveClient> = Arc::new(client);
            Ok((Some(arc), ps_cfg.default_search_radius_deg))
        }
        None => Ok((None, None)),
    }
}

/// The derived optical-train model (rp.md § Optical Trains).
/// `load_config` already ran the same graph validation, so a failure
/// here is a code bug — surface it loud regardless.
fn validated_trains(config: &Config) -> Result<crate::equipment::trains::TrainModel> {
    crate::equipment::trains::TrainModel::try_from_equipment(&config.equipment).map_err(|errors| {
        let msg = errors.first().map_or_else(
            || "optical_trains validation failed".to_string(),
            |e| format!("{} {}", e.path, e.msg),
        );
        crate::error::RpError::Config(msg)
    })
}

/// `capture`'s target-linkage naming templates (rp.md § Capture Tool
/// Details, § Capture-time target linkage). `load_config` already
/// validated both patterns via the same `naming_template::validate_*`
/// calls this compiles with, so a failure here is a code bug — surface it
/// loud regardless, same posture as `validated_trains`.
fn build_naming_templates(
    config: &Config,
) -> Result<Option<Arc<crate::config::naming_template::NamingTemplates>>> {
    Ok(
        crate::config::naming_template::NamingTemplates::from_session_config(&config.session)
            .map_err(|e| {
                crate::error::RpError::Config(format!(
                    "session naming templates: {e} (load_config should have already \
                     rejected this)"
                ))
            })?
            .map(Arc::new),
    )
}

/// The image cache, with its disk-fallback scan bounded to the depth
/// `capture` writes under `data_directory` — `directory_pattern`'s
/// component count, or 0 with no naming template (rp.md § Document
/// Resolution). That is why the templates are built before the cache.
fn build_image_cache(
    config: &Config,
    naming_templates: Option<&crate::config::naming_template::NamingTemplates>,
) -> ImageCache {
    let frame_directory_depth =
        naming_templates.map_or(0, |templates| templates.directory.path_component_count());
    ImageCache::new(
        config.imaging.cache_max_mib,
        config.imaging.cache_max_images,
        std::path::PathBuf::from(&config.session.data_directory),
        frame_directory_depth,
    )
}

/// Build the guider HTTP client when the operator configured one
/// (`equipment.mount.guiding`) — same aborts-loud posture as the plate
/// solver. The client Arc is shared between the MCP tools and the
/// safety enforcer's stop-guiding-on-unsafe step, and it carries the
/// Guide Run Watch (rp.md § Guide Run Watch): every start and stop rp
/// sends the guider goes through it, so the watch knows which stops
/// are rp's own.
fn build_guider(
    config: &Config,
    guiding_config: Option<&crate::config::guiding::GuidingConfig>,
    event_bus: &Arc<EventBus>,
) -> Result<(
    Option<Arc<dyn rp_guider::GuiderClient>>,
    crate::config::GuiderDefaults,
)> {
    match guiding_config {
        Some(g_cfg) => {
            let client = rp_guider::GuiderServiceClient::new(
                g_cfg.url.clone(),
                g_cfg.timeout,
                g_cfg.calibration_timeout,
                g_cfg.auth.as_ref(),
                config.ca_cert_path(),
            )
            .map_err(|e| {
                crate::error::RpError::Config(format!("guider: failed to build HTTP client: {e}"))
            })?;
            let watched: Arc<dyn rp_guider::GuiderClient> =
                Arc::new(crate::guide_run_watch::WatchedGuider::new(
                    Arc::new(client),
                    Arc::clone(event_bus),
                    g_cfg.star_lost_after,
                ));
            Ok((Some(watched), g_cfg.defaults()))
        }
        None => Ok((None, crate::config::GuiderDefaults::default())),
    }
}

/// Spawn the Guide Focus Watch (rp.md § Guide Focus Watch) when the
/// operator configured `focus_watch` and a guider client exists.
/// Events only — the orchestrator owns the refocus response.
fn spawn_focus_watch_if_configured(
    trains: &crate::equipment::trains::TrainModel,
    guider_client: Option<Arc<dyn rp_guider::GuiderClient>>,
    watch_cfg: Option<crate::config::guiding::FocusWatchConfig>,
    event_bus: &Arc<EventBus>,
) {
    let (Some(client), Some(watch_cfg)) = (guider_client, watch_cfg) else {
        return;
    };
    let guiding_train_id = trains.guiding_train().map(|t| t.id.clone());
    let guiding_focusers = crate::guiding_watch::GuidingFocusers::of(trains);
    crate::guiding_watch::spawn(
        client,
        event_bus.clone(),
        watch_cfg,
        guiding_train_id,
        guiding_focusers,
    );
}

/// Bind the listener. The stdout line is parsed by BDD tests to
/// discover the bound port, so it must go to stdout (not
/// tracing/stderr) — console mode only: stdout is a dead handle under
/// the Windows SCM, and the only stdout consumer (bdd-infra's port
/// parser) never runs services with `--service`.
async fn bind_listener(bind_addr: SocketAddr) -> Result<(tokio::net::TcpListener, SocketAddr)> {
    let listener = rusty_photon_tls::server::bind_dual_stack_tokio(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    if !rusty_photon_service_lifecycle::is_scm_service() {
        println!("Bound rp server bound_addr={local_addr}");
    }
    info!("rp service bound on {}", local_addr);
    Ok((listener, local_addr))
}

/// The `Host` authorities rp's MCP transport accepts *in addition to*
/// rmcp's loopback defaults (rp.md § MCP Server): every name a client
/// can reasonably be configured with, so its own DNS-rebinding
/// protection never rejects a legitimate client — the system hostname
/// (what a wildcard bind is reached as), the authority of a configured
/// `advertised_url`, the literal bind address of an explicit bind, and
/// — for a wildcard bind — the interface addresses that listener really
/// answers on.
///
/// Entries carry no port (matching the name on any port) except the one
/// from `advertised_url`, which is taken verbatim so a configured port
/// is honoured.
fn additional_allowed_hosts(
    advertised: Option<&AdvertisedUrl>,
    bind_ip: IpAddr,
    hostname: Option<&str>,
    interface_addrs: &[IpAddr],
) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    if let Some(host) = hostname {
        hosts.push(host.to_string());
    }
    if let Some(url) = advertised {
        hosts.push(url.authority().to_string());
    }
    // A wildcard bind names no reachable address of its own; the
    // interface addresses below stand in for it.
    if !bind_ip.is_unspecified() {
        hosts.push(bind_ip.to_string());
    }
    hosts.extend(interface_addrs.iter().map(IpAddr::to_string));

    let mut seen = std::collections::HashSet::new();
    hosts.retain(|host| !host.is_empty() && seen.insert(host.clone()));
    hosts
}

/// Every non-loopback address a local interface answers on, for a
/// wildcard bind — an orchestrator holding only a LAN address dials one
/// of these. Empty for an explicit bind (that single address is added on
/// its own) and on enumeration failure, which is logged and non-fatal:
/// the hostname and loopback entries still stand.
fn interface_addrs(bind_ip: IpAddr) -> Vec<IpAddr> {
    if !bind_ip.is_unspecified() {
        return Vec::new();
    }
    match if_addrs::get_if_addrs() {
        Ok(interfaces) => interfaces
            .iter()
            .filter(|interface| !interface.is_loopback())
            .map(if_addrs::Interface::ip)
            .collect(),
        Err(e) => {
            warn!(
                error = %e,
                "could not enumerate local interfaces; MCP requests addressed to a \
                 LAN address of this host will be rejected"
            );
            Vec::new()
        }
    }
}

/// A fully bound rp server ready to accept connections.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    router: axum::Router,
    local_addr: SocketAddr,
    tls: Option<TlsConfig>,
    /// Cancelled by `start()` when the lifecycle shutdown future resolves, so
    /// in-flight `/api/events/subscribe` SSE streams end and axum's graceful
    /// shutdown can drain. A clone lives in `AppState` for the handler.
    sse_shutdown: CancellationToken,
    /// Safety polling loop, spawned by `start()` and cancelled on shutdown.
    /// `None` when no safety monitors are configured.
    safety: Option<SafetyEnforcer<RigProbe>>,
    /// Reconnect supervisor (rp.md § Device Session Recovery), spawned
    /// by `start()` and cancelled on shutdown.
    reconnect: crate::equipment::ReconnectSupervisor,
    /// Focuser Temperature Watch (rp.md § Focuser Temperature Watch),
    /// spawned by `start()` and cancelled on shutdown. `None` when no
    /// focuser is configured.
    temperature_watch: Option<crate::temperature_watch::TemperatureWatch>,
    /// Meridian Flip Watch (rp.md § Meridian Flip Watch), spawned by
    /// `start()` and cancelled on shutdown. `None` when no mount is
    /// configured or the watch is off.
    meridian_flip_watch: Option<crate::meridian_flip::MeridianFlipWatch>,
    /// The record of the cameras' readout modes and geometry (rp.md
    /// § Camera Readout Modes, § Recorded Camera Geometry), spawned by
    /// `start()` and cancelled on shutdown.
    readout_modes: crate::readout_modes::CameraRecord,
    /// The train leases (rp.md § Train Lease), shared with the MCP
    /// handler: shutdown ends every one and waits, bounded, for each to
    /// give everything back.
    leases: Arc<crate::train_lease::TrainLeases>,
    /// The frames being written (rp.md § Capture Tool Details,
    /// Answering at download): shutdown ends no frame's write, and
    /// waits for each to end.
    frames_being_written: crate::persistence::FramesBeingWritten,
}

impl BoundServer {
    pub const fn listen_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Run the server until `shutdown` resolves: one inline safety poll,
    /// then the HTTP(S) serve loop with graceful drain.
    ///
    /// # Errors
    ///
    /// Returns [`RpError::Server`](crate::error::RpError::Server) if the
    /// TLS serve loop fails, or [`RpError::Io`](crate::error::RpError::Io)
    /// if the plain one does; a clean shutdown is `Ok`.
    pub async fn start(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        // Safety before serving (rp.md § What Survives an rp Restart):
        // with monitors configured, complete one poll inline so the
        // safety gate reflects reality — and unsafe conditions already
        // secured the equipment — before the first client is answered.
        // The loop then continues from that state. The lifecycle
        // shutdown is chained below.
        let safety_cancel = CancellationToken::new();
        let safety_task = match self.safety {
            Some(enforcer) => {
                let mut per_monitor = std::collections::HashMap::new();
                let overall = enforcer.poll_once(&mut per_monitor, true).await;
                let cancel = safety_cancel.clone();
                Some(tokio::spawn(enforcer.run_from(
                    cancel,
                    per_monitor,
                    overall,
                )))
            }
            None => None,
        };

        // The reconnect supervisor rides the same cancellation as the
        // safety loop; the startup connect just ran, so its first pass
        // is one full interval out.
        let reconnect_task = tokio::spawn(self.reconnect.run(safety_cancel.clone()));

        // The temperature watch rides the same cancellation; like the
        // supervisor, its first pass is one full interval out, so
        // nothing it does runs on the connect path.
        let temperature_task = self
            .temperature_watch
            .map(|watch| tokio::spawn(watch.run(safety_cancel.clone())));

        // The meridian flip watch rides the same cancellation; its first
        // pass is one full interval out too.
        let meridian_flip_task = self
            .meridian_flip_watch
            .map(|watch| tokio::spawn(watch.run(safety_cancel.clone())));

        // The readout-mode record rides the same cancellation; it writes
        // only the configuration file, as a camera's session is
        // established.
        let readout_modes_task = tokio::spawn(self.readout_modes.run(safety_cancel.clone()));

        // Chain the lifecycle shutdown to the SSE cancellation token: when the
        // signal fires, cancel in-flight `/api/events/subscribe` streams first
        // so their long-lived response bodies end, then let axum's graceful
        // shutdown drain the remaining connections. Without this, a connected
        // SSE consumer would keep the server from ever shutting down. The
        // safety polling loop rides the same signal.
        let sse_shutdown = self.sse_shutdown;
        let shutdown_leases = self.leases.clone();
        let graceful = async move {
            shutdown.await;
            sse_shutdown.cancel();
            safety_cancel.cancel();
            // A lease admits no call once rp is shutting down.
            shutdown_leases.end_all(&crate::train_lease::LeaseEnd::Shutdown);
        };

        if let Some(ref tls_config) = self.tls {
            info!("rp service started on {} (TLS)", self.local_addr);
            rusty_photon_tls::server::serve_tls(self.listener, self.router, tls_config, graceful)
                .await
                .map_err(|e| crate::error::RpError::Server(e.to_string()))?;
        } else {
            info!("rp service started on {}", self.local_addr);
            axum::serve(self.listener, self.router)
                .with_graceful_shutdown(graceful)
                .await?;
        }

        // The safety loop, reconnect supervisor, the watches and the
        // readout-mode record were cancelled by `graceful`; join them so
        // the process doesn't exit mid-transition.
        if let Some(task) = safety_task {
            let _ = task.await;
        }
        let _ = reconnect_task.await;
        if let Some(task) = temperature_task {
            let _ = task.await;
        }
        if let Some(task) = meridian_flip_task {
            let _ = task.await;
        }
        let _ = readout_modes_task.await;
        // Each ended lease gives everything back once nothing runs under
        // it; one still giving back at the bound ends with the process.
        self.leases.settle(LEASE_SHUTDOWN_BOUND).await;
        // A frame a capture answered for at its download is the caller's
        // already: it is written before the process ends.
        self.frames_being_written.wait_all().await;

        debug!("rp service shut down");
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn advertised(url: &str) -> AdvertisedUrl {
        serde_json::from_value(serde_json::json!(url)).unwrap()
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn a_zone_the_host_lacks_is_warned_of_naming_it_and_what_follows() {
        let missing = jiff::tz::TimeZone::get("Nowhere/Atlantis").unwrap_err();
        let warning = zone_warning("America/Chicago", &missing);
        assert!(warning.contains("America/Chicago"), "{warning}");
        assert!(warning.contains("Nowhere/Atlantis"), "{warning}");
        assert!(warning.contains("noon UTC"), "{warning}");
        assert!(warning.contains("tzdata"), "{warning}");
        assert!(warning.contains("restarts"), "{warning}");
    }

    #[test]
    fn explicit_bind_allows_its_own_address_and_the_hostname() {
        let hosts = additional_allowed_hosts(None, ip("192.168.1.10"), Some("rig"), &[]);
        assert_eq!(hosts, vec!["rig", "192.168.1.10"]);
    }

    #[test]
    fn wildcard_bind_allows_the_hostname_and_every_interface_address() {
        // The wildcard address itself is dialable by nobody, so it is not
        // an entry; the addresses that listener answers on are.
        let hosts = additional_allowed_hosts(
            None,
            ip("0.0.0.0"),
            Some("rig"),
            &[ip("192.168.1.10"), ip("2001:db8::1")],
        );
        assert_eq!(hosts, vec!["rig", "192.168.1.10", "2001:db8::1"]);
    }

    #[test]
    fn ipv6_wildcard_bind_allows_the_hostname_and_every_interface_address() {
        let hosts = additional_allowed_hosts(None, ip("::"), Some("rig"), &[ip("2001:db8::1")]);
        assert_eq!(hosts, vec!["rig", "2001:db8::1"]);
    }

    #[test]
    fn the_advertised_host_is_allowed_with_its_port() {
        // A client configured with the advertised URL must be accepted,
        // port and all.
        let hosts = additional_allowed_hosts(
            Some(&advertised("https://observatory.example:11115")),
            ip("0.0.0.0"),
            Some("rig"),
            &[],
        );
        assert_eq!(hosts, vec!["rig", "observatory.example:11115"]);
    }

    #[test]
    fn allowed_hosts_are_deduplicated() {
        // A hostname-shaped interface address, or an advertised URL naming
        // the bind address, must not produce a duplicate entry.
        let hosts = additional_allowed_hosts(
            Some(&advertised("http://192.168.1.10")),
            ip("192.168.1.10"),
            Some("rig"),
            &[],
        );
        assert_eq!(hosts, vec!["rig", "192.168.1.10"]);
    }

    #[test]
    fn without_a_hostname_only_the_derivable_addresses_are_allowed() {
        // Loopback still answers: rmcp's defaults hold it, and this list
        // only ever extends them.
        let hosts = additional_allowed_hosts(None, ip("0.0.0.0"), None, &[]);
        assert!(hosts.is_empty(), "{hosts:?}");
    }

    #[test]
    fn an_explicit_bind_enumerates_no_interfaces() {
        assert_eq!(
            interface_addrs(ip("127.0.0.1")),
            Vec::<std::net::IpAddr>::new()
        );
        assert_eq!(
            interface_addrs(ip("192.168.1.10")),
            Vec::<std::net::IpAddr>::new()
        );
    }

    #[test]
    fn a_wildcard_bind_enumerates_only_non_loopback_interfaces() {
        // Whatever this host has, loopback is never in the list: rmcp's
        // defaults already cover it, and a duplicate would be noise.
        for addr in interface_addrs(ip("0.0.0.0")) {
            assert!(!addr.is_loopback(), "loopback leaked into the list: {addr}");
        }
    }

    /// A registered tool provider nobody answers fails the build naming
    /// it (rp.md § Tool Provider Registration): without its `tools/list`
    /// there is no catalog to build. Loopback port 1 refuses at once, so
    /// the three attempts cost only their retry delays.
    #[tokio::test(start_paused = true)]
    async fn build_fails_loud_when_a_tool_provider_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let config: Config = serde_json::from_value(serde_json::json!({
            "session": {"data_directory": dir.path().join("data").to_string_lossy()},
            "equipment": {},
            "plugins": [{
                "name": "ml-quality-classifier",
                "type": "tool_provider",
                "mcp_server_url": "http://127.0.0.1:1/mcp"
            }],
            "server": {"port": 0}
        }))
        .unwrap();

        let err = ServerBuilder::new()
            .with_config(config)
            .with_config_path(dir.path().join("config.json"))
            .build()
            .await
            .err()
            .expect("build must fail when the provider cannot be reached");
        assert!(
            err.to_string().contains("`ml-quality-classifier`")
                && err.to_string().contains("unreachable"),
            "{err}"
        );
    }

    /// `ServerBuilder::build` aborts loud when the plate-solver client
    /// can't be built — here, an invalid `ca_cert` path makes
    /// `client_builder` fail. Pins the "`plate_solver`: failed to build
    /// HTTP client" error path: the client carries rp's top-level
    /// `ca_cert` (rp.md § Configuration).
    #[tokio::test]
    async fn build_fails_loud_when_plate_solver_client_cannot_be_built() {
        let dir = tempfile::tempdir().unwrap();
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "session": {"data_directory": dir.path().join("data").to_string_lossy()},
            "equipment": {},
            "plate_solver": {"url": "http://127.0.0.1:11131"},
            "server": {"port": 0}
        }))
        .unwrap();
        config.ca_cert = Some("/nonexistent/ca.pem".to_string());

        // `BoundServer` isn't `Debug`, so `unwrap_err()` doesn't apply.
        let err = ServerBuilder::new()
            .with_config(config)
            .with_config_path(dir.path().join("config.json"))
            .build()
            .await
            .err()
            .expect("build must fail when the client can't be constructed");
        assert!(
            err.to_string()
                .contains("plate_solver: failed to build HTTP client"),
            "{err}"
        );
    }

    /// Same as above for the guider client, configured at
    /// `equipment.mount.guiding`.
    #[tokio::test]
    async fn build_fails_loud_when_guider_client_cannot_be_built() {
        let dir = tempfile::tempdir().unwrap();
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "session": {"data_directory": dir.path().join("data").to_string_lossy()},
            "equipment": {
                "mount": {
                    "alpaca_url": "http://127.0.0.1:11122",
                    "guiding": {"url": "http://127.0.0.1:11130"}
                }
            },
            "server": {"port": 0}
        }))
        .unwrap();
        config.ca_cert = Some("/nonexistent/ca.pem".to_string());

        // `BoundServer` isn't `Debug`, so `unwrap_err()` doesn't apply.
        let err = ServerBuilder::new()
            .with_config(config)
            .with_config_path(dir.path().join("config.json"))
            .build()
            .await
            .err()
            .expect("build must fail when the client can't be constructed");
        assert!(
            err.to_string()
                .contains("guider: failed to build HTTP client"),
            "{err}"
        );
    }

    fn config_with_planner(planner: serde_json::Value) -> Config {
        serde_json::from_value(serde_json::json!({
            "session": {"data_directory": "/nonexistent/data"},
            "equipment": {},
            "planner": planner,
            "server": {"port": 0}
        }))
        .unwrap()
    }

    #[test]
    fn absent_planner_knobs_read_their_defaults() {
        for planner in [serde_json::Value::Null, serde_json::json!({})] {
            let knobs = PlannerKnobs::from_config(&config_with_planner(planner));
            assert_eq!(knobs.default_min_altitude_degrees, 20.0);
            assert_eq!(knobs.max_sun_altitude_degrees, -18.0);
            assert_eq!(
                knobs.acquisition_margin,
                std::time::Duration::from_secs(300)
            );
            assert_eq!(
                knobs.meridian_hold,
                crate::planner::decision::MeridianHold {
                    before: std::time::Duration::from_mins(30),
                    after: std::time::Duration::from_mins(5),
                }
            );
            assert_eq!(knobs.min_panel_block, std::time::Duration::from_mins(30));
            assert_eq!(knobs.sub_band, planner::sub_length::SwampBand::default());
            assert_eq!(knobs.moon_avoidance, None);
        }
    }

    #[test]
    fn set_planner_knobs_read_their_values() {
        let knobs = PlannerKnobs::from_config(&config_with_planner(serde_json::json!({
            "max_sun_altitude_degrees": 90,
            "min_altitude_degrees": -90.0,
            "acquisition_margin": "90s",
            "meridian_hold": {"before": "20m", "after": "10m"},
            "min_panel_block": "45m",
            "sub_length": {"swamp_target": 20},
            "moon_avoidance": {"default": {"distance_degrees": 120, "width_days": 14}}
        })));
        assert_eq!(knobs.max_sun_altitude_degrees, 90.0);
        assert_eq!(knobs.default_min_altitude_degrees, -90.0);
        assert_eq!(knobs.acquisition_margin, std::time::Duration::from_secs(90));
        assert_eq!(
            knobs.meridian_hold,
            crate::planner::decision::MeridianHold {
                before: std::time::Duration::from_mins(20),
                after: std::time::Duration::from_mins(10),
            }
        );
        assert_eq!(knobs.min_panel_block, std::time::Duration::from_mins(45));
        assert_ne!(knobs.sub_band, planner::sub_length::SwampBand::default());
        let moon = knobs.moon_avoidance.unwrap();
        assert_eq!(moon.default.unwrap().distance_degrees.value(), 120.0);
    }
}
