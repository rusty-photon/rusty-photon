#![allow(dead_code)]
//! BDD test world for the guide-darks tool provider.
//!
//! Holds the simulated camera and mount (`guide-simulator-alpaca`, served
//! in the test process), the processes the scenarios spawn (`OmniSim`, the
//! guider, guide-darks, rp), and the harness MCP client that calls the
//! darks tools *through rp's proxy*.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bdd_infra::mcp_host_allowlist::{McpHostAllowlistState, McpHostAllowlistWorld};
use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{McpTestClient, OmniSimHandle};
use bdd_infra::tls_auth::{TlsAuthSmokeWorld, TlsAuthState};
use bdd_infra::ServiceHandle;
use cucumber::World;
use guide_simulator_alpaca::SimDevices;
use serde_json::{json, Map, Value};
use tempfile::TempDir;
use tokio::task::JoinHandle;

/// How long a step waits for a process or a device to show what the
/// scenario expects. It bounds a hang and asserts no timing
/// (docs/skills/testing.md §5.9).
pub const WAIT_BUDGET: Duration = Duration::from_secs(60);

/// The deadline of each read a step sends, well inside [`WAIT_BUDGET`] so
/// that a wait gets several attempts.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(World, derive_more::Debug)]
#[debug("GuideDarksWorld {{ .. }}")]
pub struct GuideDarksWorld {
    // --- Infrastructure handles ---
    pub omnisim: Option<OmniSimHandle>,
    pub sim: Option<SimDevices>,
    pub guider: Option<ServiceHandle>,
    /// The guider's configuration and state directory.
    pub guider_scratch: Option<TempDir>,
    /// What the scenario sets in the guider configuration's `camera`
    /// block, beyond the exposure.
    pub guider_camera: Map<String, Value>,
    pub rp: Option<ServiceHandle>,
    /// The port the provider's config names for rp: the provider's
    /// config names rp's MCP URL, and rp dials the provider at startup,
    /// so the relay's port exists first and rp binds port 0 behind it.
    pub rp_relay: Option<RestartRelay>,
    pub provider: Option<ServiceHandle>,
    /// The scenario's MCP client to rp. Dropped in the `after` hook
    /// *before* rp stops (testing.md §5.4).
    pub mcp_client: Option<McpTestClient>,

    // --- Tool-call state ---
    pub last_tool_result: Option<Result<Value, String>>,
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

impl Default for GuideDarksWorld {
    fn default() -> Self {
        Self {
            omnisim: None,
            sim: None,
            guider: None,
            guider_scratch: None,
            guider_camera: Map::new(),
            rp: None,
            rp_relay: None,
            provider: None,
            mcp_client: None,
            last_tool_result: None,
            last_tool_list: None,
            background_calls: Vec::new(),
            held_lease: None,
            tls_auth: TlsAuthState::default(),
            mcp_host_allowlist: McpHostAllowlistState::default(),
            doctor_smoke: bdd_infra::doctor_smoke::DoctorSmokeState::default(),
        }
    }
}

/// The provider's config: rp at `mcp_server_url`, the guider at
/// `guider_url`, and an ephemeral port on loopback.
pub fn provider_config(mcp_server_url: &str, guider_url: &str) -> Value {
    json!({
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "mcp_server_url": mcp_server_url,
        "guider": { "url": guider_url },
        "exposures": ["200ms"],
        "frames": 3
    })
}

impl bdd_infra::doctor_smoke::DoctorSmokeWorld for GuideDarksWorld {
    fn doctor_smoke(&mut self) -> &mut bdd_infra::doctor_smoke::DoctorSmokeState {
        &mut self.doctor_smoke
    }

    fn valid_config(&self) -> Value {
        provider_config("http://127.0.0.1:1/mcp", "http://127.0.0.1:1")
    }
}

impl McpHostAllowlistWorld for GuideDarksWorld {
    fn mcp_host_allowlist(&mut self) -> &mut McpHostAllowlistState {
        &mut self.mcp_host_allowlist
    }
}

impl TlsAuthSmokeWorld for GuideDarksWorld {
    const PROBE_PATH: &'static str = "/health";

    fn tls_auth(&mut self) -> &mut TlsAuthState {
        &mut self.tls_auth
    }

    fn base_test_config(&self) -> Value {
        // Neither rp nor the guider runs in the smoke scenarios: their
        // URLs are never dialed.
        provider_config("http://127.0.0.1:1/mcp", "http://127.0.0.1:1")
    }

    async fn start_with_tls_auth(&mut self, config: Value) {
        let handle = bdd_infra::tls_auth::spawn_service_handle(
            &mut self.tls_auth,
            env!("CARGO_PKG_NAME"),
            &config,
        )
        .await;
        self.provider = Some(handle);
    }
}

/// One client for every read the steps send the guider.
pub fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("build the steps' HTTP client")
    })
}

impl GuideDarksWorld {
    pub fn omnisim_url(&self) -> String {
        self.omnisim
            .as_ref()
            .expect("OmniSim must be started before accessing its URL")
            .base_url
            .clone()
    }

    pub const fn sim(&self) -> &SimDevices {
        self.sim
            .as_ref()
            .expect("the scenario started no simulated camera and mount")
    }

    pub fn guider_url(&self) -> String {
        self.guider
            .as_ref()
            .map(ServiceHandle::base_url)
            .expect("the scenario started no guider")
    }

    pub fn rp_mcp_url(&self) -> String {
        let rp = self.rp.as_ref().expect("the scenario started no rp");
        format!("{}/mcp", rp.base_url())
    }

    /// The scenario's MCP client.
    pub const fn mcp(&self) -> &McpTestClient {
        self.mcp_client
            .as_ref()
            .expect("no MCP client: the scenario started no rp")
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

    /// `GET path` on the guider, answered with success.
    pub async fn guider_read(&self, path: &str) -> Value {
        let url = format!("{}{path}", self.guider_url());
        read_json(&url)
            .await
            .unwrap_or_else(|e| panic!("GET {url}: {e}"))
    }

    /// Wait until the guider answers `GET path` with a body `accept`
    /// takes. Panics with the last answer when [`WAIT_BUDGET`] runs out.
    pub async fn wait_for_guider(&self, path: &str, what: &str, accept: impl Fn(&Value) -> bool) {
        let url = format!("{}{path}", self.guider_url());
        let start = Instant::now();
        let mut last = String::from("no answer yet");
        while start.elapsed() < WAIT_BUDGET {
            match read_json(&url).await {
                Ok(body) if accept(&body) => return,
                Ok(body) => last = body.to_string(),
                Err(error) => last = error,
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("GET {url} did not show {what} within {WAIT_BUDGET:?}; last answer: {last}");
    }
}

async fn read_json(url: &str) -> Result<Value, String> {
    let response = http().get(url).send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("{status}: the body is not JSON: {e}"))?;
    if status.is_success() {
        Ok(body)
    } else {
        Err(format!("{status} {body}"))
    }
}
