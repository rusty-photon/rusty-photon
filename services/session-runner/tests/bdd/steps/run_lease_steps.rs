//! BDD step definitions for a run's train lease (`run_lease.feature`,
//! design § The run's lease).
//!
//! The rig is the default equipment with its camera in one imaging
//! train, so the run's own lease has a train to hold. The steps read
//! rp's `list_train_leases` to see which lease the run holds, as an
//! operator would, and stand for another workflow and for an operator
//! with their own MCP client of rp.

use std::time::Duration;

use cucumber::{given, then, when};
use serde_json::{json, Value};

use bdd_infra::rp_harness::{McpTestClient, OpticalTrainConfig};

use crate::steps::infrastructure::{
    configure_default_equipment, ensure_mount, stage_run, start_rp_service,
    start_session_runner_service,
};
use crate::world::SessionRunnerWorld;

#[given(
    expr = "rp is running with a camera in imaging train {string} and session-runner running {string} for {int} frames"
)]
async fn rp_with_train_and_workflow(
    world: &mut SessionRunnerWorld,
    train_id: String,
    workflow: String,
    frames: u64,
) {
    configure_default_equipment(world).await;
    // The mount, so the run's lease has a mount to claim.
    ensure_mount(world);
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: train_id.clone(),
        purpose: Some("imaging".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["main-cam".to_string()],
        auto_focus: None,
    });
    let params = if workflow == "lease_named" {
        json!({ "train_id": train_id })
    } else {
        json!({ "train_id": train_id, "plan": frames })
    };
    stage_run(world, &workflow, Some(params));
    start_rp_service(world).await;
    start_session_runner_service(world).await;
}

#[given(expr = "another workflow holds rp's train lease on train {string} for holder {string}")]
async fn another_workflow_holds(world: &mut SessionRunnerWorld, train_id: String, holder: String) {
    let granted = rp(world)
        .await
        .call_tool(
            "acquire_train_lease",
            json!({
                "lease_id": "another-workflow",
                "train_ids": [train_id],
                "holder": holder,
            }),
        )
        .await;
    assert!(
        granted.is_ok(),
        "rp refused the other workflow's lease: {granted:?}"
    );
}

#[when("a run start is attempted")]
async fn attempt_start(world: &mut SessionRunnerWorld) {
    let body = world
        .run_request
        .clone()
        .expect("no run staged — the Given step must name a workflow");
    let response = reqwest::Client::new()
        .post(format!("{}/runs", world.session_runner_url()))
        .json(&body)
        .send()
        .await
        .expect("failed to POST /runs");
    world.last_api_status = Some(response.status().as_u16());
    let text = response
        .text()
        .await
        .expect("failed to read the /runs response");
    world.last_api_body = serde_json::from_str(&text).ok();
    world.last_api_text = Some(text);
}

#[then(expr = "the start is refused with status {int}")]
fn start_refused_with(world: &mut SessionRunnerWorld, status: u16) {
    assert_eq!(
        world.last_api_status,
        Some(status),
        "POST /runs answered: {:?}",
        world.last_api_text
    );
}

#[then(expr = "the refusal carries {string}")]
fn refusal_carries(world: &mut SessionRunnerWorld, expected: String) {
    let text = world.last_api_text.as_deref().unwrap_or_default();
    assert!(
        text.contains(&expected),
        "expected the refusal to carry {expected:?}, got: {text}"
    );
}

#[then(
    expr = "rp lists one train lease held by the run on train {string}, claiming the mount, within {int} seconds"
)]
async fn rp_lists_the_runs_lease(world: &mut SessionRunnerWorld, train_id: String, seconds: u64) {
    await_runs_lease(world, &train_id, seconds).await;
}

#[when(expr = "the run holds its train lease on train {string} within {int} seconds")]
async fn run_holds_its_lease(world: &mut SessionRunnerWorld, train_id: String, seconds: u64) {
    await_runs_lease(world, &train_id, seconds).await;
}

#[then(expr = "rp lists no train lease within {int} seconds")]
async fn rp_lists_no_lease(world: &mut SessionRunnerWorld, seconds: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut leases = Value::Null;
    while tokio::time::Instant::now() < deadline {
        leases = list(world).await;
        if leases.as_array().is_some_and(Vec::is_empty) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("rp still lists train leases after {seconds}s: {leases}");
}

#[when("an operator releases the run's lease by its handle")]
async fn operator_releases(world: &mut SessionRunnerWorld) {
    let holder = run_holder(world);
    let leases = list(world).await;
    let handle = leases
        .as_array()
        .into_iter()
        .flatten()
        .find(|lease| lease["holder"] == holder.as_str())
        .and_then(|lease| lease["handle"].as_str())
        .unwrap_or_else(|| panic!("no lease held by {holder:?}: {leases}"))
        .to_owned();
    let released = rp(world)
        .await
        .call_tool("release_train_lease", json!({ "handle": handle }))
        .await
        .expect("rp answers the release");
    assert_eq!(released["released"], json!(true), "{released}");
}

#[then(expr = "the run's error should contain {string}")]
async fn run_error_contains(world: &mut SessionRunnerWorld, expected: String) {
    let record = world
        .run_record()
        .await
        .expect("session-runner did not answer GET /runs/{id}");
    let error = record["outcome"]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains(&expected),
        "expected the run's error to contain {expected:?}: {record}"
    );
}

// --- Helpers -------------------------------------------------------------

async fn rp(world: &SessionRunnerWorld) -> McpTestClient {
    McpTestClient::connect(&format!("{}/mcp", world.rp_url()))
        .await
        .expect("connect to rp's MCP server")
}

async fn list(world: &SessionRunnerWorld) -> Value {
    rp(world)
        .await
        .call_tool("list_train_leases", json!({}))
        .await
        .expect("rp answers list_train_leases")["leases"]
        .clone()
}

/// The holder label of the started run's own lease.
fn run_holder(world: &SessionRunnerWorld) -> String {
    let session_id = world
        .last_api_body
        .as_ref()
        .and_then(|body| body["session_id"].as_str())
        .expect("the run was started and answered its session id");
    format!("session-runner run {session_id}")
}

/// Wait until rp lists exactly one lease, held by the run, on
/// `train_id` alone and claiming the mount.
async fn await_runs_lease(world: &SessionRunnerWorld, train_id: &str, seconds: u64) {
    let holder = run_holder(world);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut leases = Value::Null;
    while tokio::time::Instant::now() < deadline {
        leases = list(world).await;
        if let Some([lease]) = leases.as_array().map(Vec::as_slice) {
            if lease["holder"] == holder.as_str() {
                assert_eq!(lease["trains"], json!([train_id]), "{lease}");
                assert_eq!(lease["mount"], json!(true), "{lease}");
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("rp did not list one lease held by {holder:?} within {seconds}s: {leases}");
}
