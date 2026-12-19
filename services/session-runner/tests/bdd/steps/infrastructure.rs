//! Shared BDD infrastructure helpers for the session-runner suite: the
//! process topology (`OmniSim`, focus-model for the deep-sky document,
//! rp, then session-runner, in that order — focus-model's and
//! session-runner's configs name rp's MCP endpoint) and the run
//! request every scenario posts, reused by every feature's step
//! definitions.

use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{start_rp, write_temp_config_file, McpTestClient, OmniSimHandle};
use bdd_infra::ServiceHandle;
use serde_json::Value;

use crate::world::SessionRunnerWorld;

pub async fn ensure_omnisim(world: &mut SessionRunnerWorld) {
    if world.omnisim.is_none() {
        world.omnisim = Some(OmniSimHandle::start().await);
    }
}

// --- Per-device rig primitives -------------------------------------------
//
// One `ensure_*` per device class, each idempotent and pinned to OmniSim
// device 0 with the suite's fixed ids — so every feature's composed
// equipment set (deep-sky, sky-flat, the fixture documents) is built from the same
// blocks and cannot drift. Callers `ensure_omnisim` first (these read
// its URL).

pub fn ensure_camera(world: &mut SessionRunnerWorld) {
    if !world.cameras.iter().any(|c| c.id == "main-cam") {
        world.cameras.push(bdd_infra::rp_harness::CameraConfig {
            id: "main-cam".to_string(),
            alpaca_url: world.omnisim_url(),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
    }
}

pub fn ensure_filter_wheel(world: &mut SessionRunnerWorld) {
    if world.filter_wheels.is_empty() {
        world
            .filter_wheels
            .push(bdd_infra::rp_harness::FilterWheelConfig {
                wavelengths_nm: vec![],
                id: "main-fw".to_string(),
                alpaca_url: world.omnisim_url(),
                device_number: 0,
                filters: vec![
                    "Luminance".to_string(),
                    "Red".to_string(),
                    "Green".to_string(),
                    "Blue".to_string(),
                ],
            });
    }
}

pub fn ensure_cover_calibrator(world: &mut SessionRunnerWorld) {
    if world.cover_calibrators.is_empty() {
        world
            .cover_calibrators
            .push(bdd_infra::rp_harness::CoverCalibratorConfig {
                id: "flat-panel".to_string(),
                alpaca_url: world.omnisim_url(),
                device_number: 0,
                poll_interval: Some(std::time::Duration::from_millis(100)),
            });
    }
}

pub fn ensure_mount(world: &mut SessionRunnerWorld) {
    if world.mount.is_none() {
        world.mount = Some(bdd_infra::rp_harness::MountConfig {
            alpaca_url: world.omnisim_url(),
            device_number: 0,
            settle_after_slew: None,
        });
    }
}

pub fn ensure_focuser(world: &mut SessionRunnerWorld) {
    if !world.focusers.iter().any(|f| f.id == "main-focuser") {
        world.focusers.push(bdd_infra::rp_harness::FocuserConfig {
            microns_per_step: None,
            id: "main-focuser".to_string(),
            alpaca_url: world.omnisim_url(),
            device_number: 0,
            min_position: None,
            max_position: None,
            backlash: None,
        });
    }
}

/// The default equipment set: one camera, one filter wheel, one cover
/// calibrator, all on `OmniSim` device 0. Scenarios that need less simply
/// don't reference the rest.
pub async fn configure_default_equipment(world: &mut SessionRunnerWorld) {
    ensure_omnisim(world).await;
    ensure_camera(world);
    ensure_filter_wheel(world);
    ensure_cover_calibrator(world);
}

/// Start the session-runner service under test: an ephemeral port, a
/// scenario-scoped temp `state_dir`, a temp `workflows_dir` merging the
/// package's shipped `workflows/` with the suite's purpose-built
/// documents from `tests/fixtures/workflows/` (the cucumber runner's cwd
/// is the package dir — `bdd_main!` chdirs to `BDD_PACKAGE_DIR` under
/// Bazel), and — when rp is running — `mcp_server_url` pointing at its relay,
/// with a fast `safety_poll_interval` so a safety resume lands in test
/// time.
///
/// Both directories are created once per scenario and reused when the
/// service is started again — a recovery scenario that kills and restarts
/// session-runner needs the new process to find the old one's blackboard
/// and run manifest (and resume it by itself).
pub async fn start_session_runner_service(world: &mut SessionRunnerWorld) {
    start_session_runner_service_with(world, Value::Null).await;
}

/// Like [`start_session_runner_service`], merging `extra` top-level fields
/// into the config — the rp client wiring (`mcp_server_url`,
/// `service_auth`, `ca_cert`) for the `mcp_client_auth` scenarios.
pub async fn start_session_runner_service_with(world: &mut SessionRunnerWorld, extra: Value) {
    if world.session_runner.is_some() {
        return;
    }
    let config_path = session_runner_config_path(world, extra).await;
    world.session_runner = Some(ServiceHandle::start(env!("CARGO_PKG_NAME"), &config_path).await);
}

/// Start session-runner as [`start_session_runner_service_with`] does,
/// for a configuration the service is expected to refuse: the error
/// when it exits without binding.
pub async fn try_start_session_runner_with(
    world: &mut SessionRunnerWorld,
    extra: Value,
) -> Result<(), String> {
    let config_path = session_runner_config_path(world, extra).await;
    let handle = ServiceHandle::try_start(env!("CARGO_PKG_NAME"), &config_path).await?;
    world.session_runner = Some(handle);
    Ok(())
}

/// Write the scenario's session-runner configuration and return its
/// path: the directories (created once per scenario), rp's MCP endpoint
/// through its relay when rp is running, and `extra`'s top-level fields.
/// The `mcp_client_auth` scenarios start an rp of their own, with no
/// relay, and name its endpoint in `extra`.
async fn session_runner_config_path(world: &mut SessionRunnerWorld, extra: Value) -> String {
    if world.workflows_dir.is_none() {
        let cwd = std::env::current_dir().expect("cannot read the cwd");
        let workflows_dir = tempfile::tempdir().expect("cannot create a workflows_dir");
        let mut copied = 0;
        for source in [cwd.join("workflows"), cwd.join("tests/fixtures/workflows")] {
            let entries = std::fs::read_dir(&source)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", source.display()));
            for entry in entries {
                let path = entry.expect("cannot read a workflows entry").path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    let name = path.file_name().expect("a file has a name");
                    std::fs::copy(&path, workflows_dir.path().join(name))
                        .unwrap_or_else(|e| panic!("cannot copy {}: {e}", path.display()));
                    copied += 1;
                }
            }
        }
        assert!(copied > 0, "no workflow documents found to copy");
        world.workflows_dir = Some(workflows_dir);
    }
    if world.state_dir.is_none() {
        world.state_dir = Some(tempfile::tempdir().expect("cannot create a state_dir"));
    }

    let mut config = serde_json::json!({
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "workflows_dir": world.workflows_dir.as_ref().expect("just ensured").path(),
        "state_dir": world.state_dir.as_ref().expect("just ensured").path(),
        "safety_poll_interval": "250ms",
    });
    if let (Some(_), Some(relay)) = (&world.rp, &world.rp_relay) {
        config["mcp_server_url"] = serde_json::json!(format!("{}/mcp", relay.base_url()));
    }
    if let Value::Object(extra) = extra {
        let map = config.as_object_mut().expect("config is an object");
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    write_temp_config_file("session-runner-config", &config).await
}

/// Stage the `POST /runs` body — the workflow document and its
/// parameters — that "a run is started" posts to session-runner.
pub fn stage_run(world: &mut SessionRunnerWorld, workflow: &str, parameters: Option<Value>) {
    world.run_request = Some(serde_json::json!({
        "workflow": workflow,
        "params": parameters.unwrap_or_else(|| serde_json::json!({})),
    }));
}

/// Start the real focus-model and register it with rp, before rp
/// starts: the deep-sky document names `focus_train`, and a run's
/// catalog check needs it in rp's catalog even on paths that never call
/// it. rp's relay starts first so the provider's config can name rp's
/// MCP URL; `start_rp_service` then starts rp behind it. An rp restart
/// keeps the provider and its registration.
pub async fn ensure_focus_model(world: &mut SessionRunnerWorld) {
    if world.focus_model.is_some() {
        return;
    }
    ensure_rp_relay(world).await;
    let provider = bdd_infra::rp_harness::FocusModelProvider::start(
        &format!("{}/mcp", world.rp_relay().base_url()),
        serde_json::json!({ "main": bdd_infra::rp_harness::starless_focus_train() }),
    )
    .await;
    world.plugin_configs.push(provider.registration);
    world.focus_model = Some(provider.handle);
}

/// The scenario's relay in front of rp, started once: every rp the
/// scenario starts binds a port of its own behind it.
async fn ensure_rp_relay(world: &mut SessionRunnerWorld) {
    if world.rp_relay.is_none() {
        world.rp_relay = Some(RestartRelay::start().await);
    }
}

/// Start rp behind the scenario's relay (or restart it after a kill,
/// behind the same relay — see `SessionRunnerWorld::rp_relay`).
pub async fn start_rp_service(world: &mut SessionRunnerWorld) {
    if world
        .rp
        .as_ref()
        .is_some_and(bdd_infra::ServiceHandle::is_running)
    {
        return;
    }

    ensure_rp_relay(world).await;
    let config = world.build_rp_config();
    let rp = start_rp(&config).await;
    world.rp_relay().forward_to(rp.port());
    world.rp = Some(rp);

    assert!(
        world.wait_for_rp_healthy().await,
        "rp did not become healthy within timeout"
    );

    // Seed the planner targets into rp's redb store via the `add_target`
    // MCP tool. The scenario's Given steps stage the argument objects on
    // `pending_store_targets`; rp must be healthy first.
    if !world.pending_store_targets.is_empty() {
        let mcp = McpTestClient::connect(&format!("{}/mcp", world.rp_url()))
            .await
            .expect("failed to connect MCP client to seed target store");
        for args in &world.pending_store_targets {
            mcp.call_tool("add_target", args.clone())
                .await
                .unwrap_or_else(|e| panic!("seeding add_target failed: {e}"));
        }
    }
}
