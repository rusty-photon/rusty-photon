//! BDD step definitions for the flats tools under `rp`'s train lease
//! (docs/services/calibrator-flats.md § The train lease).

use std::time::Duration;

use bdd_infra::rp_harness::{train_leases, McpTestClient};
use cucumber::{given, then, when};
use serde_json::json;

use crate::world::CalibratorFlatsWorld;

/// A client of `rp` of the scenario's own, apart from the one under test.
async fn rp(world: &CalibratorFlatsWorld) -> McpTestClient {
    McpTestClient::connect(&world.rp_mcp_url())
        .await
        .expect("connect to rp's MCP server")
}

#[given(expr = "the workflow {string} holds rp's train lease on train {string}")]
async fn workflow_holds_lease(world: &mut CalibratorFlatsWorld, holder: String, train_id: String) {
    let lease_id = train_leases::acquire(&rp(world).await, &train_id, &holder).await;
    world.held_lease = Some(lease_id);
}

#[then(
    expr = "rp lists a train lease held by {string} on train {string}, claiming no mount, within {int} seconds"
)]
async fn rp_lists_lease(
    world: &mut CalibratorFlatsWorld,
    holder: String,
    train_id: String,
    seconds: u64,
) {
    let lease =
        train_leases::await_held_by(&rp(world).await, &holder, Duration::from_secs(seconds)).await;
    assert_eq!(lease["trains"], json!([train_id]), "{lease}");
    assert_eq!(lease["mount"], json!(false), "{lease}");
}

#[then(expr = "rp lists no train lease held by {string} within {int} seconds")]
async fn rp_lists_no_lease(world: &mut CalibratorFlatsWorld, holder: String, seconds: u64) {
    train_leases::await_none_held_by(&rp(world).await, &holder, Duration::from_secs(seconds)).await;
}

/// The background call's answer becomes the scenario's last tool result.
#[when("the background run answers")]
async fn background_run_answers(world: &mut CalibratorFlatsWorld) {
    let (tool, handle) = world
        .background_calls
        .pop()
        .expect("no background call was started in this scenario");
    let outcome = tokio::time::timeout(Duration::from_secs(180), handle)
        .await
        .unwrap_or_else(|_| panic!("{tool} did not answer within 180 s"))
        .unwrap_or_else(|e| panic!("{tool}'s task failed: {e}"));
    world.last_tool_result = Some(outcome);
}
