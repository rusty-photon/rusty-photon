//! `McpHandler` — the type that owns rp's MCP state and on which all
//! `#[tool]`-annotated methods live.
//!
//! Per-category tools live in
//! sibling submodules under [`super::built_in`]; each declares its own
//! `#[tool_router(router = tool_router_<category>, vis = "pub")]`
//! impl block on this type. [`McpHandler::new`] merges those
//! per-category routers via the `+` operator on
//! [`rmcp::handler::server::router::tool::ToolRouter`].

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;

use crate::equipment::EquipmentRegistry;
use crate::events::EventBus;
use crate::persistence::ImageCache;

use super::gate::ClassTable;
use super::inflight::InFlight;
use crate::safety::SafetyStatus;

/// The slice of the `session.*` config block the tools read at runtime.
///
/// Where captures and the target store land. The block names no
/// session registry: `data_directory` and the naming patterns are all
/// it carries.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub data_directory: String,
}

#[derive(Clone)]
pub struct McpHandler {
    pub equipment: Arc<EquipmentRegistry>,
    pub event_bus: Arc<EventBus>,
    pub session_config: SessionConfig,
    pub image_cache: ImageCache,
    /// Configured observer site, if any. `None` when the deployment
    /// has no `site` block (camera-only / flats rigs); ephemeris
    /// tools that require a site (`compute_alt_az`, `get_twilight`,
    /// etc.) error cleanly in that case.
    pub site: Option<rp_ephemeris::Site>,
    /// Planner-wide minimum altitude default (degrees). Read from
    /// `Config.planner.min_altitude_degrees`, falling back to 20°
    /// when omitted.
    pub default_min_altitude_degrees: f64,
    /// The planner's Sun limit (degrees): `get_next_target` recommends
    /// no target while the Sun stands above it. Read from
    /// `Config.planner.max_sun_altitude_degrees`, falling back to
    /// astronomical twilight's −18° when omitted.
    pub max_sun_altitude_degrees: f64,
    /// How long a new target's acquisition takes ahead of its first
    /// frame: `get_next_target` adds it to the window of every target
    /// but the caller's `current_target`, and to that one's when the
    /// caller acquires it again or its next frame changes the filter
    /// (rp.md § Decision Logic bullet 1). A target that would cross the
    /// meridian within it waits (bullet 5). Read from
    /// `Config.planner.acquisition_margin`, falling back to 5 minutes when
    /// omitted.
    pub acquisition_margin: std::time::Duration,
    /// How long a target the caller would acquire waits round its
    /// transit while the current target can go on (rp.md § Decision Logic
    /// bullet 5). Read from `Config.planner.meridian_hold`, falling back
    /// to 30 minutes ahead of the transit and 5 minutes past it. It acts
    /// only on a mount that reports a pier side, which
    /// `meridian_hold_for_planner` reads per call.
    pub meridian_hold: crate::planner::decision::MeridianHold,
    /// The shortest block a mosaic's panel is given in a night (rp.md
    /// § Mosaic Blocks). Read from `Config.planner.min_panel_block`,
    /// falling back to
    /// [`crate::config::planner::DEFAULT_MIN_PANEL_BLOCK`].
    pub min_panel_block: std::time::Duration,
    /// How far the sky must swamp the read noise in a time goal's sub
    /// (rp.md § The Sub Length), from `Config.planner.sub_length`.
    pub sub_band: crate::planner::sub_length::SwampBand,
    /// The planner's per-filter Moon rules, `planner.moon_avoidance`
    /// (rp.md § Moon Avoidance). `None` ⇒ no goal is held back for the
    /// Moon.
    pub moon_avoidance: Option<crate::config::MoonAvoidanceConfig>,
    /// Optional plate-solver HTTP client. `None` ⇒ `plate_solve`
    /// MCP tool returns "plate solver not configured". Wired by
    /// `with_plate_solver` from the `plate_solver` block in rp
    /// config.
    pub plate_solver: Option<Arc<dyn rp_plate_solver::PlateSolveClient>>,
    /// Operator-set default applied when the per-call
    /// `search_radius_deg` parameter is omitted. Mirrors
    /// `PlateSolverConfig::default_search_radius_deg`.
    pub plate_solver_default_search_radius_deg: Option<f64>,
    /// Optional guider-service HTTP client. `None` ⇒ every guiding
    /// MCP tool returns "guider not configured". Wired by
    /// `with_guider` from the `guider` block in rp config; the same
    /// client `Arc` is shared with the safety enforcer's
    /// stop-guiding-on-unsafe path.
    pub guider: Option<Arc<dyn rp_guider::GuiderClient>>,
    /// Operator-set guiding defaults (settle threshold/time/timeout,
    /// dither amount) applied when the per-call MCP parameters are
    /// omitted. Mirrors the non-connection fields of
    /// `GuidingConfig`.
    pub guider_defaults: crate::config::GuiderDefaults,
    /// The derived optical-train model (rp.md § Optical Trains).
    /// `do_capture` resolves each camera's train through it, for the
    /// exposure document's train facts and the light path in its
    /// `optics` block. The default (no trains) gives no train facts,
    /// and an `optics` block of the camera's own geometry alone.
    pub trains: crate::equipment::trains::TrainModel,
    /// The mount motion gate (rp.md § Mount Motion Gate). Behind an
    /// `Arc` so every clone of the handler — rmcp clones it per MCP
    /// connection — contends on the same gate.
    pub motion_gate: Arc<crate::motion_gate::MotionGate>,
    /// The train leases (rp.md § Train Lease): the seen ids, the
    /// reservation table leases and rp's own sweeps share, and every
    /// live lease. Shared with the safety enforcer, whose unsafe
    /// transition ends them, and with the server, whose shutdown does.
    pub leases: Arc<crate::train_lease::TrainLeases>,
    /// Per-rig estimates sizing the advisory `center_on_target` deadline
    /// carried on `centering_started` (rp.md § Event Envelope). Wired by
    /// `with_centering_config` from the `centering` block in rp config;
    /// tests use `CenteringConfig::default()`.
    pub centering: crate::config::CenteringConfig,
    /// Camera-cooling controller (rp.md § Camera Cooling): the body of
    /// the `start_cooldown` / `start_warmup` / `get_cooling_status`
    /// tools, and read by `do_capture` to stamp the currently held rung on each exposure
    /// document. `None` in tests that only exercise other tools — the
    /// cooling tools then report "not configured" and frames record no
    /// `cooler_setpoint_c`.
    pub cooling: Option<Arc<crate::cooling::CoolingController>>,
    /// The target store (rp.md § Target Store). `None` in tests that
    /// only exercise other tool categories and configs where opening
    /// it failed to matter — the target CRUD tools then report "target
    /// store not configured". Wired by `with_target_store` from
    /// lib.rs, which always opens one (`target_store.db_path`, default
    /// `<data_directory>/targets.redb`).
    pub target_store: Option<Arc<dyn rp_targets::TargetStore>>,
    /// The published exposure model (rp.md § Published Exposure Model).
    /// Wired by `with_exposure_model` from lib.rs, which always loads it;
    /// `None` in tests that need none.
    pub exposure_model: Option<Arc<crate::exposure_model::PublishedExposureModel>>,
    /// The `target_store` config block (rp.md § Target Store →
    /// Configuration): the goals `add_target` applies when the caller
    /// supplies no `goals[]`, the scheduling and grading defaults a
    /// target inherits, and the import tunables.
    pub target_store_defaults: crate::config::TargetStoreConfig,
    /// `session.file_naming_pattern`/`directory_pattern`, compiled once
    /// at startup (rp.md § Persistence). `None` when
    /// `file_naming_pattern` is unset — `do_capture` then keeps writing
    /// a flat `<doc_uuid_8>.fits` regardless of `capture`'s
    /// `target`/`frame_type` parameters. Wired by `with_naming_templates`
    /// from lib.rs.
    pub naming_templates: Option<Arc<crate::config::naming_template::NamingTemplates>>,
    /// Merged tool catalog. Built by summing per-category routers
    /// in [`McpHandler::new`]; consumed by the
    /// `#[tool_handler(router = self.tool_router)]` `ServerHandler`
    /// impl in [`super`].
    pub tool_router: ToolRouter<Self>,
    /// The in-flight tool-call registry (rp.md § Safety → In-Flight
    /// Tool Calls). Every `tools/call` is entered here by the
    /// `ServerHandler::call_tool` wrapper in [`super`]; the safety
    /// enforcer holds the same `Arc` and cancels the gated entries on
    /// the unsafe transition. Behind an `Arc` so every clone of the
    /// handler — rmcp clones it per MCP connection — shares one
    /// registry.
    pub in_flight: Arc<InFlight>,
    /// The effective tool-class table (rp.md § Safety → In-Flight Tool
    /// Calls): the built-in default with the operator's `safety.gate`
    /// overrides applied. Read at dispatch to refuse gated tools while
    /// unsafe and to register each call with its class; reported by
    /// `get_safety_status`. Behind an `Arc` so every clone of the
    /// handler shares one table.
    pub classes: Arc<ClassTable>,
    /// The safety state the gate reads (rp.md § Safety): written by the
    /// safety enforcer, which holds the same `Arc`; `get_safety_status`
    /// reports it. The default is safe with no monitors — what a
    /// deployment without safety monitors, or a unit test, sees.
    pub safety: Arc<SafetyStatus>,
    /// The Meridian Flip Watch's state (rp.md § Meridian Flip Watch),
    /// shared with its polling task and the `meridian-flip` safety
    /// source: what `acknowledge_meridian_flip` acts on and
    /// `get_meridian_status` reports. `None` when no mount is configured
    /// or the watch is off — and in tests that do not wire it.
    pub meridian_flip: Option<Arc<crate::meridian_flip::MeridianFlip>>,
    /// The per-camera work after a download (rp.md § Capture Tool
    /// Details, Answering at download and Measuring the frame): the
    /// order a camera's frames are written in, the failed write its
    /// next capture reports, and its measurement lane. Behind an `Arc`
    /// so every clone of the handler shares them.
    pub(crate) frame_writes: Arc<super::frame_writes::FrameWrites>,
    /// Each target's lock (rp.md § Mosaics, The target's lock), which its
    /// captures and its writes hold. Behind an `Arc` so every
    /// clone of the handler contends on the same locks.
    pub(crate) target_locks: Arc<super::target_locks::TargetLocks>,
}

impl McpHandler {
    pub fn new(
        equipment: Arc<EquipmentRegistry>,
        event_bus: Arc<EventBus>,
        session_config: SessionConfig,
        image_cache: ImageCache,
        site: Option<rp_ephemeris::Site>,
    ) -> Self {
        let motion_gate = Arc::new(crate::motion_gate::MotionGate::new(event_bus.clone()));
        Self {
            equipment,
            event_bus,
            session_config,
            image_cache,
            site,
            default_min_altitude_degrees: 20.0,
            max_sun_altitude_degrees: crate::planner::decision::DEFAULT_MAX_SUN_ALTITUDE_DEG,
            acquisition_margin: crate::planner::decision::DEFAULT_ACQUISITION_MARGIN,
            meridian_hold: crate::planner::decision::MeridianHold {
                before: crate::config::planner::DEFAULT_MERIDIAN_HOLD_BEFORE,
                after: crate::config::planner::DEFAULT_MERIDIAN_HOLD_AFTER,
            },
            min_panel_block: crate::config::planner::DEFAULT_MIN_PANEL_BLOCK,
            sub_band: crate::planner::sub_length::SwampBand::default(),
            moon_avoidance: None,
            plate_solver: None,
            plate_solver_default_search_radius_deg: None,
            guider: None,
            guider_defaults: crate::config::GuiderDefaults::default(),
            trains: crate::equipment::trains::TrainModel::default(),
            motion_gate,
            leases: Arc::new(crate::train_lease::TrainLeases::default()),
            centering: crate::config::CenteringConfig::default(),
            cooling: None,
            target_store: None,
            exposure_model: None,
            target_store_defaults: crate::config::TargetStoreConfig::default(),
            naming_templates: None,
            // Each `built_in/<category>.rs` declares a
            // `#[tool_router(router = tool_router_<name>, vis = "pub")]`
            // block whose generated associated function returns the
            // per-category `ToolRouter<Self>`. The `ToolRouter` type
            // implements `Add` so we sum them into one merged catalog.
            // Adding a new tool category = append one
            // `+ Self::tool_router_<name>()` in `merged_tool_router`.
            tool_router: Self::merged_tool_router(),
            in_flight: Arc::new(InFlight::default()),
            classes: Arc::new(ClassTable::default()),
            safety: Arc::new(SafetyStatus::default()),
            meridian_flip: None,
            frame_writes: Arc::default(),
            target_locks: Arc::default(),
        }
    }

    /// The one merged catalog out of the per-category routers.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "rmcp `ToolRouter`'s `Add` is a catalog merge; there is no arithmetic to overflow"
    )]
    pub(crate) fn merged_tool_router() -> ToolRouter<Self> {
        Self::tool_router_camera()
            + Self::tool_router_imaging()
            + Self::tool_router_filter_wheel()
            + Self::tool_router_cover_calibrator()
            + Self::tool_router_focuser()
            + Self::tool_router_mount()
            + Self::tool_router_rotator()
            + Self::tool_router_plate_solve()
            + Self::tool_router_guider()
            + Self::tool_router_center_on_target()
            + Self::tool_router_planner()
            + Self::tool_router_targets()
            + Self::tool_router_plan_schema()
            + Self::tool_router_safety()
            + Self::tool_router_observing_conditions()
            + Self::tool_router_cooling()
            + Self::tool_router_trains()
            + Self::tool_router_train_lease()
            + Self::tool_router_power()
            + Self::tool_router_exposure_model()
            + Self::tool_router_grading()
    }

    /// Wire the effective tool-class table (the built-in default with
    /// the `safety.gate` overrides applied). The lib.rs build path
    /// calls this with the table it built from config; tests keep the
    /// built-in default.
    #[must_use]
    pub fn with_class_table(mut self, classes: Arc<ClassTable>) -> Self {
        self.classes = classes;
        self
    }

    /// Merge the tool providers' proxy routes into the catalog (rp.md
    /// § Plugin-Provided Tools). The merge was already checked for
    /// collisions by `Providers::connect`, so every route lands under
    /// a name no built-in uses; the class table must already carry the
    /// provider tools (`ClassTable::with_catalog`) or the dispatch
    /// treats them as unknown.
    #[must_use]
    pub fn with_providers(mut self, providers: &super::providers::Providers) -> Self {
        for route in providers.routes() {
            self.tool_router.add_route(route);
        }
        self
    }

    /// Share the safety status with the safety enforcer, so the gate
    /// at dispatch reads what the enforcer writes (rp.md § Safety).
    /// Tests that never flip conditions keep the safe default.
    #[must_use]
    pub fn with_safety_status(mut self, safety: Arc<SafetyStatus>) -> Self {
        self.safety = safety;
        self
    }

    /// Wire the planner-wide minimum-altitude default after
    /// construction. The lib.rs build path calls this with
    /// `planner.min_altitude_degrees` (defaulting to 20°); it is the
    /// altitude floor `get_next_target` applies to a store-backed
    /// target that carries no per-target or `default_scheduling`
    /// override. Tests can leave the default as-is.
    #[must_use]
    pub const fn with_planner_default_min_altitude(
        mut self,
        default_min_altitude_degrees: f64,
    ) -> Self {
        self.default_min_altitude_degrees = default_min_altitude_degrees;
        self
    }

    /// Wire the planner's Sun limit after construction. The lib.rs
    /// build path calls this with `planner.max_sun_altitude_degrees`
    /// (defaulting to −18°); while the Sun stands above it,
    /// `get_next_target` eliminates every target. Tests can leave the
    /// default as-is.
    #[must_use]
    pub const fn with_planner_max_sun_altitude(mut self, max_sun_altitude_degrees: f64) -> Self {
        self.max_sun_altitude_degrees = max_sun_altitude_degrees;
        self
    }

    /// Wire the shortest block a mosaic's panel is given in a night
    /// (rp.md § Mosaic Blocks) after construction. The lib.rs build path
    /// calls this with `planner.min_panel_block` (defaulting to 30
    /// minutes). Tests can leave the default as-is.
    #[must_use]
    pub const fn with_planner_min_panel_block(
        mut self,
        min_panel_block: std::time::Duration,
    ) -> Self {
        self.min_panel_block = min_panel_block;
        self
    }

    /// Wire the planner's meridian hold after construction. The lib.rs
    /// build path calls this with `planner.meridian_hold` (defaulting to
    /// 30 minutes ahead of a transit and 5 minutes past it);
    /// `get_next_target` applies it on a mount that reports a pier side.
    /// Tests can leave the default as-is.
    #[must_use]
    pub const fn with_planner_meridian_hold(
        mut self,
        meridian_hold: crate::planner::decision::MeridianHold,
    ) -> Self {
        self.meridian_hold = meridian_hold;
        self
    }

    /// Wire how far the sky must swamp the read noise in a time goal's sub
    /// after construction. The lib.rs build path calls this with
    /// `planner.sub_length`. Tests can leave the default as-is.
    #[must_use]
    pub const fn with_planner_sub_band(
        mut self,
        sub_band: crate::planner::sub_length::SwampBand,
    ) -> Self {
        self.sub_band = sub_band;
        self
    }

    /// Wire the planner's acquisition margin after construction. The
    /// lib.rs build path calls this with `planner.acquisition_margin`
    /// (defaulting to 5 minutes); `get_next_target` adds it to a new
    /// target's window. Tests can leave the default as-is.
    #[must_use]
    pub const fn with_planner_acquisition_margin(
        mut self,
        acquisition_margin: std::time::Duration,
    ) -> Self {
        self.acquisition_margin = acquisition_margin;
        self
    }

    /// Set the planner's per-filter Moon rules (rp.md § Moon
    /// Avoidance). The production build path calls this with
    /// `planner.moon_avoidance`; left unset, no goal is held back for the
    /// Moon.
    #[must_use]
    pub fn with_moon_avoidance(
        mut self,
        moon_avoidance: Option<crate::config::MoonAvoidanceConfig>,
    ) -> Self {
        self.moon_avoidance = moon_avoidance;
        self
    }

    /// Wire the plate-solver HTTP client + operator-set search-radius
    /// default. `None` for `client` keeps the MCP tool reporting
    /// "not configured"; `None` for the radius means the wrapper
    /// falls through to ASTAP's own default when the per-call
    /// parameter is also omitted.
    #[must_use]
    pub fn with_plate_solver(
        mut self,
        client: Option<Arc<dyn rp_plate_solver::PlateSolveClient>>,
        default_search_radius_deg: Option<f64>,
    ) -> Self {
        self.plate_solver = client;
        self.plate_solver_default_search_radius_deg = default_search_radius_deg;
        self
    }

    /// Wire the guider-service HTTP client + operator-set guiding
    /// defaults. `None` for `client` keeps the guiding MCP tools
    /// reporting "not configured"; unset fields in `defaults` mean
    /// the per-call parameters (or the guider service's own
    /// `settling` config) decide.
    #[must_use]
    pub fn with_guider(
        mut self,
        client: Option<Arc<dyn rp_guider::GuiderClient>>,
        defaults: crate::config::GuiderDefaults,
    ) -> Self {
        self.guider = client;
        self.guider_defaults = defaults;
        self
    }

    /// Wire the derived optical-train model. The lib.rs build path
    /// calls this with the model built from `equipment.optical_trains`;
    /// tests without trains keep the empty default (no train facts).
    #[must_use]
    pub fn with_trains(mut self, trains: crate::equipment::trains::TrainModel) -> Self {
        self.trains = trains;
        self
    }

    /// Wire the per-rig centering estimates from the `centering`
    /// config block. The lib.rs build path calls this with
    /// `config.centering`; tests leave the default.
    #[must_use]
    pub const fn with_centering_config(
        mut self,
        centering: crate::config::CenteringConfig,
    ) -> Self {
        self.centering = centering;
        self
    }

    /// Wire the camera-cooling controller behind the `start_cooldown` /
    /// `start_warmup` / `get_cooling_status` tools and `do_capture`'s
    /// `cooler_setpoint_c` stamp (rp.md § Camera Cooling). Tests leave `None`.
    #[must_use]
    pub fn with_cooling(mut self, cooling: Arc<crate::cooling::CoolingController>) -> Self {
        self.cooling = Some(cooling);
        self
    }

    /// Wire the target store (rp.md § Target Store) plus its config
    /// defaults. The lib.rs build path always calls this with `Some`
    /// (it opens the store unconditionally); tests that don't need
    /// target tools leave the `None` default.
    #[must_use]
    pub fn with_target_store(
        mut self,
        store: Option<Arc<dyn rp_targets::TargetStore>>,
        defaults: crate::config::TargetStoreConfig,
    ) -> Self {
        self.target_store = store;
        self.target_store_defaults = defaults;
        self
    }

    /// Wire the published exposure model (rp.md § Published Exposure
    /// Model).
    #[must_use]
    pub fn with_exposure_model(
        mut self,
        exposure_model: crate::exposure_model::PublishedExposureModel,
    ) -> Self {
        self.exposure_model = Some(Arc::new(exposure_model));
        self
    }

    /// Wire the compiled `session.file_naming_pattern`/`directory_pattern`
    /// (rp.md § Persistence). `None` when `file_naming_pattern` is unset.
    #[must_use]
    pub fn with_naming_templates(
        mut self,
        naming_templates: Option<Arc<crate::config::naming_template::NamingTemplates>>,
    ) -> Self {
        self.naming_templates = naming_templates;
        self
    }

    /// Which camera-setting tokens `session.file_naming_pattern` carries
    /// — the settings a goal may name (rp.md § Goal camera settings).
    #[must_use]
    pub fn setting_tokens(&self) -> crate::config::naming_template::SettingTokens {
        crate::config::naming_template::SettingTokens::of(self.naming_templates.as_deref())
    }

    /// What a goal's filter and readout mode are checked against: the
    /// filter roster and the imaging cameras' readout modes (rp.md § Plan
    /// schema and validation).
    #[must_use]
    pub fn goal_roster(&self) -> crate::mcp::built_in::plan_validation::GoalRoster {
        crate::mcp::built_in::plan_validation::GoalRoster::of(&self.equipment, &self.trains)
    }

    /// Wire the Meridian Flip Watch's state (rp.md § Meridian Flip Watch).
    /// `None` when no mount is configured or the watch is off.
    #[must_use]
    pub fn with_meridian_flip(
        mut self,
        meridian_flip: Option<Arc<crate::meridian_flip::MeridianFlip>>,
    ) -> Self {
        self.meridian_flip = meridian_flip;
        self
    }

    /// What an acknowledged meridian flip needs of rp: the mount, the
    /// event bus, the motion gate and the guider.
    #[must_use]
    pub fn flip_context(&self) -> crate::meridian_flip::FlipContext {
        crate::meridian_flip::FlipContext {
            equipment: self.equipment.clone(),
            event_bus: self.event_bus.clone(),
            motion_gate: self.motion_gate.clone(),
            guider: self.guider.clone(),
        }
    }
}
