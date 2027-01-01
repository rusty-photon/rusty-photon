#![allow(dead_code)]
//! BDD test world for the exposure-model tool provider.
//!
//! Holds the simulated devices, the two external processes
//! (exposure-model, rp) and the harness MCP client that calls the
//! provider's tools *through rp's proxy*. The shared harness types come from `bdd_infra::rp_harness`;
//! everything below is the per-scenario accumulator state for this
//! service's tests.

use std::time::Duration;

use bdd_infra::mcp_host_allowlist::{McpHostAllowlistState, McpHostAllowlistWorld};
use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{
    CameraConfig, CoverCalibratorConfig, FilterWheelConfig, McpTestClient, OpticalTrainConfig,
    RpConfigBuilder, SafetyMonitorConfig,
};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use crate::sim::SimRig;
use crate::sky::Sky;

#[derive(World, derive_more::Debug)]
#[debug("ExposureModelWorld {{ .. }}")]
pub struct ExposureModelWorld {
    // --- Infrastructure handles ---
    /// The camera, the flat panel and the safety monitor.
    pub sim: Option<SimRig>,
    pub rp: Option<ServiceHandle>,
    pub exposure_model: Option<ServiceHandle>,
    /// Runs the workflow documents it ships.
    pub session_runner: Option<ServiceHandle>,
    pub runner_state_dir: tempfile::TempDir,
    /// The scenario's MCP client to rp. Dropped in the `after` hook
    /// *before* rp stops (testing.md §5.4).
    pub mcp_client: Option<McpTestClient>,

    // --- rp config building ---
    /// Whether rp polls the simulated safety monitor.
    pub monitored: bool,
    /// The names of the train's filter wheel, which no server answers for;
    /// empty for a train without one.
    pub filters: Vec<String>,
    /// The sky the light frames in rp's data directory were taken under.
    pub sky: Option<Sky>,
    /// The provider's registration, once it runs.
    pub plugin: Option<Value>,
    /// rp's data directory, kept across its restarts.
    pub data_dir: tempfile::TempDir,
    /// The port the provider's config names for rp: the provider's
    /// config names rp's MCP URL, and rp dials the provider at startup,
    /// so the relay's port exists first and rp binds port 0 behind it.
    pub rp_relay: Option<RestartRelay>,

    /// The simulated camera's ladder of sub lengths; empty for a camera
    /// without one.
    pub dark_exposures: Vec<String>,
    /// The frames taken after the month's, which number them.
    pub later_frames: u32,

    /// Holds the scenario's redb store.
    pub store_dir: tempfile::TempDir,

    // --- Tool-call state ---
    pub last_tool_result: Option<Result<Value, String>>,
    /// The last result before a run of frames was taken.
    pub result_before_the_run: Option<Result<Value, String>>,
    pub last_tool_list: Option<Vec<String>>,
    /// Background tool calls by a second client, `(tool, task)`.
    pub background_calls: Vec<(String, JoinHandle<Result<Value, String>>)>,
    /// The id of the train lease the scenario took for a caller, which
    /// tool arguments name as `"the held lease"`.
    pub held_lease: Option<String>,

    // --- TLS + auth smoke test (`auth.feature`) ---
    pub tls_auth: TlsAuthState,
    /// The status the MCP `Host` allowlist probe was answered with.
    pub mcp_host_allowlist: McpHostAllowlistState,

    /// Doctor-subcommand smoke state (staged config file + run output)
    pub doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState,
}

impl Default for ExposureModelWorld {
    fn default() -> Self {
        Self {
            sim: None,
            rp: None,
            exposure_model: None,
            session_runner: None,
            runner_state_dir: tempfile::tempdir().expect("create session-runner's state directory"),
            mcp_client: None,
            monitored: false,
            filters: Vec::new(),
            sky: None,
            plugin: None,
            data_dir: tempfile::tempdir().expect("create rp's data directory"),
            rp_relay: None,
            dark_exposures: Vec::new(),
            later_frames: 0,
            store_dir: tempfile::tempdir().expect("create the scenario's store directory"),
            last_tool_result: None,
            result_before_the_run: None,
            last_tool_list: None,
            background_calls: Vec::new(),
            held_lease: None,
            tls_auth: TlsAuthState::default(),
            mcp_host_allowlist: McpHostAllowlistState::default(),
            doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState::default(),
        }
    }
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for ExposureModelWorld {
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

impl McpHostAllowlistWorld for ExposureModelWorld {
    fn mcp_host_allowlist(&mut self) -> &mut McpHostAllowlistState {
        &mut self.mcp_host_allowlist
    }
}

impl TlsAuthSmokeWorld for ExposureModelWorld {
    const PROBE_PATH: &'static str = "/health";

    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    fn base_test_config(&self) -> serde_json::Value {
        // No rp runs in the smoke scenarios: the URL is never dialed,
        // and the store opens in the scenario's own directory.
        self.provider_config("http://127.0.0.1:1/mcp")
    }

    async fn start_with_tls_auth(&mut self, config: serde_json::Value) {
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.exposure_model = Some(handle);
    }
}

impl ExposureModelWorld {
    pub const fn sim(&self) -> &SimRig {
        self.sim
            .as_ref()
            .expect("no simulated camera — add a 'a simulated camera behind a flat panel' step")
    }

    /// The provider's config for an rp at `mcp_server_url`: exposures
    /// short enough for a scenario, and port 0 rather than the service's
    /// fixed one, which concurrent suites would fight over.
    pub fn provider_config(&self, mcp_server_url: &str) -> Value {
        json!({
            "mcp_server_url": mcp_server_url,
            "store_path": self.store_dir.path().join("exposure-model.redb"),
            "server": { "port": 0, "bind_address": "127.0.0.1" },
            "characterize": { "bias_pairs": 1, "min_exposure": "5ms", "max_exposure": "5s" }
        })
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

    pub fn exposure_model_url(&self) -> String {
        self.exposure_model
            .as_ref()
            .map(ServiceHandle::base_url)
            .expect("exposure-model must be started before accessing its URL")
    }

    /// The scenario's MCP client.
    pub const fn mcp(&self) -> &McpTestClient {
        self.mcp_client
            .as_ref()
            .expect("no MCP client — add an 'And an MCP client connected to rp' step")
    }

    /// `arguments` with a `lease_id` of `"the held lease"` naming the
    /// lease the scenario took for a caller.
    pub fn with_held_lease(&self, mut arguments: Value) -> Value {
        if arguments["lease_id"] == "the held lease" {
            let id = self
                .held_lease
                .clone()
                .expect("no lease is held — add a 'the workflow … holds rp's train lease' step");
            arguments["lease_id"] = Value::String(id);
        }
        arguments
    }

    /// The last tool result, as `Ok(value)` or `Err(message)`.
    pub const fn last_result(&self) -> &Result<Value, String> {
        self.last_tool_result
            .as_ref()
            .expect("no tool call was made in this scenario")
    }

    /// rp's config: the simulated camera behind the simulated panel in
    /// the train `main`, and the provider registered.
    pub fn build_rp_config(&self) -> Value {
        let url = self.sim().url();
        let mut builder = RpConfigBuilder::new();
        builder.add_camera(CameraConfig {
            id: "main-cam".to_owned(),
            alpaca_url: url.clone(),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
        builder.add_cover_calibrator(CoverCalibratorConfig {
            id: "flat-panel".to_owned(),
            alpaca_url: url.clone(),
            device_number: 0,
            poll_interval: Some(Duration::from_millis(20)),
        });
        let mut devices = vec!["flat-panel".to_owned(), "main-cam".to_owned()];
        if !self.filters.is_empty() {
            builder.add_filter_wheel(FilterWheelConfig {
                id: "main-fw".to_owned(),
                alpaca_url: url.clone(),
                device_number: 0,
                filters: self.filters.clone(),
                wavelengths_nm: Vec::new(),
            });
            devices.insert(1, "main-fw".to_owned());
        }
        builder.add_optical_train(OpticalTrainConfig {
            id: "main".to_owned(),
            purpose: Some("imaging".to_owned()),
            telescope: None,
            aperture_mm: None,
            obstruction_mm: None,
            focal_length_mm: Some(530.0),
            default_position_angle_degrees: None,
            devices,
        });
        if self.monitored {
            builder.add_safety_monitor(SafetyMonitorConfig {
                id: "roof".to_owned(),
                alpaca_url: url,
                device_number: 0,
            });
            builder.with_safety_poll_interval(Duration::from_millis(100));
        }
        if let Some(plugin) = &self.plugin {
            builder.add_plugin(plugin.clone());
        }
        // rp files the bias frames under its `directory_pattern`, whose
        // default renders `{night_date}` from the site's local night.
        builder.with_site(47.6062, -122.3321);
        builder.data_directory = Some(self.data_dir.path().to_string_lossy().into_owned());
        let mut config = builder.build();
        // rp takes a goal with camera settings only when its frames' names
        // carry them.
        config["session"]["file_naming_pattern"] = json!(
            "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}"
        );
        if !self.dark_exposures.is_empty() {
            config["equipment"]["cameras"][0]["dark_exposures"] = json!(self.dark_exposures);
        }
        config
    }
}
