#![allow(dead_code)]
//! BDD test world for the focus-model tool provider.
//!
//! Holds the three external processes (`OmniSim`, focus-model, rp) plus
//! the harness MCP client that calls the focus tools *through rp's
//! proxy*. The shared harness types come from `bdd_infra::rp_harness`;
//! everything below is the per-scenario accumulator state for this
//! service's tests.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bdd_infra::mcp_host_allowlist::{McpHostAllowlistState, McpHostAllowlistWorld};
use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{
    CameraConfig, FilterWheelConfig, FocuserConfig, GuiderConfig, GuiderStub, McpTestClient,
    MountConfig, OpticalTrainConfig, ReceivedEvent, RpConfigBuilder, WebhookReceiver,
};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use serde_json::{Map, Value};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;

/// The provider's config as the harness writes it: `rp`'s URL and the
/// scenario's store, with a short exposure so a sweep against
/// `OmniSim` is quick. A scenario that pins a contract constant sets
/// it explicitly on top.
///
/// `threshold_sigma` is pinned to
/// [`bdd_infra::rp_harness::STARLESS_THRESHOLD_SIGMA`] because the
/// scenarios need every sweep to fail `not_enough_stars`, and the
/// simulator's frames are only starless by a hair at the default
/// threshold: `OmniSim` scales the star field it renders by the
/// wall-clock duration it measured for the exposure, so a runner that
/// overshoots the requested 100 ms — a loaded macOS CI runner — hands
/// the sweep stars and a fit. The pin takes the timing out of it
/// (testing.md §5.13).
///
/// Port 0, not the omitted-block default: focus-model falls back to a
/// fixed 11173, which every concurrent instance would then fight over.
/// Nothing reads the port from the config — the harness takes it from
/// the spawned process's `bound_addr=` line.
#[must_use]
pub fn build_focus_model_config(mcp_server_url: &str, store_path: &str) -> Value {
    serde_json::json!({
        "mcp_server_url": mcp_server_url,
        "store_path": store_path,
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "trains": {
            "main": starless_train(),
            "guide": starless_train()
        }
    })
}

/// A train block whose frames read as starless: a short exposure and a
/// detection threshold no simulator frame clears.
fn starless_train() -> Value {
    serde_json::json!({
        "duration": "100ms",
        "min_area": 5,
        "max_area": 65536,
        "threshold_sigma": bdd_infra::rp_harness::STARLESS_THRESHOLD_SIGMA
    })
}

/// The site `OmniSim`'s mount reports, as latitude and longitude in
/// degrees.
const SIMULATOR_SITE: (f64, f64) = (51.0786, -0.2944);

#[derive(World, derive_more::Debug)]
#[debug("FocusModelWorld {{ .. }}")]
pub struct FocusModelWorld {
    // --- Infrastructure handles ---
    pub omnisim: Option<bdd_infra::rp_harness::OmniSimHandle>,
    pub rp: Option<ServiceHandle>,
    pub focus_model: Option<ServiceHandle>,
    pub webhook_receiver: Option<WebhookReceiver>,
    pub guider_stub: Option<GuiderStub>,
    /// The scenario's MCP client to rp. Dropped in the `after` hook
    /// *before* rp stops (testing.md §5.4).
    pub mcp_client: Option<McpTestClient>,

    // --- rp config building ---
    pub cameras: Vec<CameraConfig>,
    pub filter_wheels: Vec<FilterWheelConfig>,
    pub focusers: Vec<FocuserConfig>,
    pub optical_trains: Vec<OpticalTrainConfig>,
    pub plugin_configs: Vec<Value>,
    pub guider: Option<GuiderConfig>,
    pub mount: Option<MountConfig>,
    /// `focusers[].microns_per_step`, when the scenario pins it.
    pub focuser_microns_per_step: Option<f64>,
    /// `filter_wheels[].filters[]` entries that carry a wavelength.
    pub filter_wavelengths_nm: Vec<(String, f64)>,
    /// `optical_trains[].aperture_mm` for the train the scenario adds.
    pub aperture_mm_for_train: Option<f64>,
    /// The aperture the scenario configures in place of the reference
    /// train's, for a train that has one.
    pub configured_aperture_mm: Option<f64>,
    /// `optical_trains[].obstruction_mm` for the train the scenario
    /// adds, when the scenario configures one.
    pub obstruction_mm_for_train: Option<f64>,
    /// rp's `data_directory`, when the scenario pins a fresh one.
    pub data_dir: Option<tempfile::TempDir>,
    /// The port the provider's config names for rp: the provider's
    /// config names rp's MCP URL, and rp dials the provider at startup,
    /// so the relay's port exists first and rp binds port 0 behind it.
    pub rp_relay: Option<RestartRelay>,

    // --- focus-model config building ---
    /// Per-scenario top-level overrides layered onto
    /// [`build_focus_model_config`].
    pub provider_overrides: Map<String, Value>,
    /// Per-scenario overrides inside `trains.<id>`.
    pub train_overrides: Vec<(String, String, Value)>,
    /// Holds the scenario's redb store; seeded before the provider
    /// starts, since redb admits one process at a time.
    pub store_dir: tempfile::TempDir,

    // --- Webhook state ---
    pub received_events: Arc<RwLock<Vec<ReceivedEvent>>>,

    // --- Tool-call state ---
    pub last_tool_result: Option<Result<Value, String>>,
    pub last_tool_list: Option<Vec<String>>,
    /// Background tool calls by a second client, `(tool, task)`.
    pub background_calls: Vec<(String, JoinHandle<Result<Value, String>>)>,

    // --- TLS + auth smoke test (`auth.feature`) ---
    pub tls_auth: TlsAuthState,
    /// The status the MCP `Host` allowlist probe was answered with.
    pub mcp_host_allowlist: McpHostAllowlistState,

    /// Doctor-subcommand smoke state (staged config file + run output)
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,
}

impl Default for FocusModelWorld {
    fn default() -> Self {
        Self {
            omnisim: None,
            rp: None,
            focus_model: None,
            webhook_receiver: None,
            guider_stub: None,
            mcp_client: None,
            cameras: Vec::new(),
            filter_wheels: Vec::new(),
            focusers: Vec::new(),
            optical_trains: Vec::new(),
            plugin_configs: Vec::new(),
            guider: None,
            mount: None,
            focuser_microns_per_step: None,
            filter_wavelengths_nm: Vec::new(),
            aperture_mm_for_train: None,
            configured_aperture_mm: None,
            obstruction_mm_for_train: None,
            data_dir: None,
            rp_relay: None,
            provider_overrides: Map::new(),
            train_overrides: Vec::new(),
            store_dir: tempfile::tempdir().expect("create the scenario's store directory"),
            received_events: Arc::new(RwLock::new(Vec::new())),
            last_tool_result: None,
            last_tool_list: None,
            background_calls: Vec::new(),
            tls_auth: TlsAuthState::default(),
            mcp_host_allowlist: McpHostAllowlistState::default(),
            doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState::default(),
        }
    }
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for FocusModelWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> serde_json::Value {
        // The tls-auth smoke's base config plus a plain `server` block.
        let mut config = TlsAuthSmokeWorld::base_test_config(self);
        config["server"] = serde_json::json!({ "port": 0, "bind_address": "127.0.0.1" });
        config
    }
}

impl McpHostAllowlistWorld for FocusModelWorld {
    fn mcp_host_allowlist(&mut self) -> &mut McpHostAllowlistState {
        &mut self.mcp_host_allowlist
    }
}

impl TlsAuthSmokeWorld for FocusModelWorld {
    const PROBE_PATH: &'static str = "/health";

    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    fn base_test_config(&self) -> serde_json::Value {
        // No rp runs in the smoke scenarios: the URL is never dialed,
        // and the store opens in the scenario's own directory.
        build_focus_model_config("http://127.0.0.1:1/mcp", &self.store_path_string())
    }

    async fn start_with_tls_auth(&mut self, config: serde_json::Value) {
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.focus_model = Some(handle);
    }
}

impl FocusModelWorld {
    pub fn omnisim_url(&self) -> String {
        self.omnisim
            .as_ref()
            .expect("OmniSim must be started before accessing its URL")
            .base_url
            .clone()
    }

    pub fn rp_url(&self) -> String {
        self.rp
            .as_ref()
            .map(ServiceHandle::base_url)
            .expect("rp must be started before accessing its URL")
    }

    pub fn rp_mcp_url(&self) -> String {
        format!("{}/mcp", self.rp_url())
    }

    pub fn focus_model_url(&self) -> String {
        self.focus_model
            .as_ref()
            .map(ServiceHandle::base_url)
            .expect("focus-model must be started before accessing its URL")
    }

    /// The scenario's redb store file.
    pub fn store_path(&self) -> PathBuf {
        self.store_dir.path().join("focus-model.redb")
    }

    pub fn store_path_string(&self) -> String {
        self.store_path().to_string_lossy().into_owned()
    }

    /// The scenario's MCP client.
    pub const fn mcp(&self) -> &McpTestClient {
        self.mcp_client
            .as_ref()
            .expect("no MCP client — add an 'And an MCP client connected to rp' step")
    }

    /// The last tool result, as `Ok(value)` or `Err(message)`.
    pub const fn last_result(&self) -> &Result<Value, String> {
        self.last_tool_result
            .as_ref()
            .expect("no tool call was made in this scenario")
    }

    /// The stub guider the scenario started.
    pub const fn guider(&self) -> &GuiderStub {
        self.guider_stub
            .as_ref()
            .expect("no guider stub registered for this scenario")
    }

    /// Build the rp config JSON by feeding accumulated equipment and
    /// plugin entries through [`RpConfigBuilder`].
    pub fn build_rp_config(&self) -> Value {
        let mut builder = RpConfigBuilder::new();
        for camera in &self.cameras {
            builder.add_camera(camera.clone());
        }
        for fw in &self.filter_wheels {
            builder.add_filter_wheel(fw.clone());
        }
        for focuser in &self.focusers {
            builder.add_focuser(focuser.clone());
        }
        for train in &self.optical_trains {
            builder.add_optical_train(train.clone());
        }
        for plugin in &self.plugin_configs {
            builder.add_plugin(plugin.clone());
        }
        if let Some(mount) = &self.mount {
            builder.with_mount(mount.clone());
        }
        if let Some(guider) = &self.guider {
            builder.with_guider(guider.clone());
        }
        if let Some(dir) = &self.data_dir {
            builder.with_data_directory(dir.path().to_string_lossy().into_owned());
        }
        // The sweep captures through the train, which rp files under
        // its `directory_pattern` — whose default renders
        // `{night_date}` from the site's local night, so rp needs a
        // site. It is the simulator's mount's: a guiding-train rig
        // rosters that mount, and rp refuses to start on a mount whose
        // site disagrees with the configured one.
        builder.with_site(SIMULATOR_SITE.0, SIMULATOR_SITE.1);
        builder.build()
    }

    /// The `UniqueID` the simulator lists for its first device of
    /// `device_type` (`Camera`, `Telescope`, ...): device 0, the one rp
    /// binds.
    pub async fn simulator_unique_id(&self, device_type: &str) -> String {
        let url = format!("{}/management/v1/configureddevices", self.omnisim_url());
        let body: Value = reqwest::get(&url)
            .await
            .expect("failed to GET the simulator's configureddevices")
            .json()
            .await
            .expect("configureddevices is not JSON");
        body["Value"]
            .as_array()
            .expect("configureddevices has no Value array")
            .iter()
            .find(|device| device["DeviceType"] == device_type)
            .and_then(|device| device["UniqueID"].as_str())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| {
                panic!("the simulator lists no {device_type} with a UniqueID: {body}")
            })
            .to_string()
    }

    /// Wait for rp's `/health` endpoint to return 200.
    pub async fn wait_for_rp_healthy(&self) -> bool {
        bdd_infra::rp_harness::wait_for_rp_healthy(&self.rp_url()).await
    }

    /// Wait for at least `count` events of the given type. 40 × 250ms = 10s.
    pub async fn wait_for_events(&self, event_type: &str, count: usize) -> bool {
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let events = self.received_events.read().await;
            let matching = events.iter().filter(|e| e.event_type == event_type).count();
            if matching >= count {
                return true;
            }
        }
        false
    }
}
