//! BDD step definitions for the workflow that keeps the model current:
//! a real session-runner, driving rp and the provider behind it.

use std::path::Path;
use std::time::{Duration, Instant};

use bdd_infra::rp_harness::write_temp_config_file;
use bdd_infra::ServiceHandle;
use cucumber::when;
use serde_json::{json, Value};

use crate::steps::characterize_steps::ensure_mcp_client;
use crate::world::ExposureModelWorld;

/// How long a run, or `rp`'s reading of the monitor, may take.
const WAIT: Duration = Duration::from_mins(1);
const PAUSE: Duration = Duration::from_millis(100);

#[when("rp reads the conditions as unsafe")]
async fn rp_reads_unsafe(world: &mut ExposureModelWorld) {
    ensure_mcp_client(world).await;
    let deadline = Instant::now() + WAIT;
    loop {
        let status = world
            .mcp()
            .call_tool("get_safety_status", json!({}))
            .await
            .expect("get_safety_status answers whatever the conditions");
        if status["overall"] == "unsafe" {
            return;
        }
        assert!(Instant::now() < deadline, "rp still reads {status}");
        tokio::time::sleep(PAUSE).await;
    }
}

/// `session-runner` over the workflow documents it ships.
async fn start_session_runner(world: &mut ExposureModelWorld) {
    let workflows = Path::new("../session-runner/workflows")
        .canonicalize()
        .expect("session-runner's workflow documents");
    let relay = world.rp_relay.as_ref().expect("rp must be started");
    let config = json!({
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "workflows_dir": workflows,
        "state_dir": world.runner_state_dir.path(),
        "safety_poll_interval": "250ms",
        "mcp_server_url": format!("{}/mcp", relay.base_url()),
    });
    let config = write_temp_config_file("session-runner-config", &config).await;
    world.session_runner = Some(ServiceHandle::start("session-runner", &config).await);
}

#[when(regex = r#"^the workflow "([^"]+)" runs to its end with (.+)$"#)]
async fn workflow_runs(world: &mut ExposureModelWorld, workflow: String, params: String) {
    if world.session_runner.is_none() {
        start_session_runner(world).await;
    }
    let runner = world.session_runner.as_ref().expect("just started");
    let runs = format!("{}/runs", runner.base_url());
    let params: Value = serde_json::from_str(&params).expect("the parameters are JSON");
    let http = reqwest::Client::new();
    let started = http
        .post(&runs)
        .json(&json!({ "workflow": workflow, "params": params }))
        .send()
        .await
        .expect("POST /runs");
    let status = started.status();
    let started: Value = started.json().await.expect("POST /runs answers JSON");
    assert_eq!(status.as_u16(), 202, "{started}");
    let run = format!("{runs}/{}", started["run_id"].as_str().expect("a run_id"));
    let deadline = Instant::now() + WAIT;
    loop {
        let answer = http.get(&run).send().await.expect("GET /runs/{id}");
        let record: Value = answer.json().await.expect("GET /runs/{id} answers JSON");
        match record["state"].as_str() {
            Some("complete") => return,
            Some("failed" | "stopped") => panic!("{record}"),
            _ => assert!(Instant::now() < deadline, "still going: {record}"),
        }
        tokio::time::sleep(PAUSE).await;
    }
}
