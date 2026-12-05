//! BDD step definitions for a build under `rp`'s train lease
//! (docs/services/guide-darks.md § The train lease).

use std::time::Duration;

use bdd_infra::rp_harness::{train_leases, McpTestClient};
use cucumber::{given, then};
use serde_json::json;

use crate::world::GuideDarksWorld;

/// A client of `rp` of the scenario's own, apart from the one under test.
async fn rp(world: &GuideDarksWorld) -> McpTestClient {
    McpTestClient::connect(&world.rp_mcp_url())
        .await
        .expect("connect to rp's MCP server")
}

#[given(expr = "the workflow {string} holds rp's train lease on train {string}")]
async fn workflow_holds_lease(world: &mut GuideDarksWorld, holder: String, train_id: String) {
    let lease_id = train_leases::acquire(&rp(world).await, &train_id, &holder).await;
    world.held_lease = Some(lease_id);
}

#[then(
    expr = "rp lists a train lease held by {string} on train {string}, claiming no mount, within {int} seconds"
)]
async fn rp_lists_lease(
    world: &mut GuideDarksWorld,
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
async fn rp_lists_no_lease(world: &mut GuideDarksWorld, holder: String, seconds: u64) {
    train_leases::await_none_held_by(&rp(world).await, &holder, Duration::from_secs(seconds)).await;
}
