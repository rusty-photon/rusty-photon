//! BDD step definitions for a polar-alignment run under `rp`'s train
//! lease (docs/services/polar-align.md § The train lease).

use std::time::Duration;

use bdd_infra::rp_harness::{train_leases, McpTestClient};
use cucumber::{given, then, when};
use serde_json::json;

use crate::world::PolarAlignWorld;

/// A client of `rp` of the scenario's own, apart from the run's.
async fn rp(world: &PolarAlignWorld) -> McpTestClient {
    McpTestClient::connect(&format!("{}/mcp", world.rp_url()))
        .await
        .expect("connect to rp's MCP server")
}

#[given(expr = "the workflow {string} holds rp's train lease on train {string}")]
async fn workflow_holds_lease(world: &mut PolarAlignWorld, holder: String, train_id: String) {
    train_leases::acquire(&rp(world).await, &train_id, &holder).await;
}

#[then(
    expr = "rp lists a train lease held by {string} on train {string}, claiming the mount, within {int} seconds"
)]
async fn rp_lists_lease(
    world: &mut PolarAlignWorld,
    holder: String,
    train_id: String,
    seconds: u64,
) {
    let lease =
        train_leases::await_held_by(&rp(world).await, &holder, Duration::from_secs(seconds)).await;
    assert_eq!(lease["trains"], json!([train_id]), "{lease}");
    assert_eq!(lease["mount"], json!(true), "{lease}");
}

#[then(expr = "rp lists no train lease held by {string} within {int} seconds")]
async fn rp_lists_no_lease(world: &mut PolarAlignWorld, holder: String, seconds: u64) {
    train_leases::await_none_held_by(&rp(world).await, &holder, Duration::from_secs(seconds)).await;
}

#[when(expr = "another MCP client asks rp to slew to RA {float} hours, dec {float} degrees")]
async fn another_client_slews(world: &mut PolarAlignWorld, ra_hours: f64, dec_degrees: f64) {
    let answer = rp(world)
        .await
        .call_tool("slew", json!({ "ra": ra_hours, "dec": dec_degrees }))
        .await;
    world.other_slew = Some(answer);
}

#[then(expr = "rp refuses that slew naming the lease of {string}")]
fn slew_refused_naming(world: &mut PolarAlignWorld, holder: String) {
    let answer = world
        .other_slew
        .as_ref()
        .expect("no other client asked rp to slew");
    let Err(message) = answer else {
        panic!("rp let another client slew the mount the run holds: {answer:?}");
    };
    assert!(message.contains("is held by lease"), "{message}");
    assert!(message.contains(&format!("({holder})")), "{message}");
}

#[when(expr = "an operator releases the lease of {string} by its handle")]
async fn operator_releases(world: &mut PolarAlignWorld, holder: String) {
    train_leases::release_by_handle(&rp(world).await, &holder).await;
}

#[then("the stub plate solver should have received no solve request")]
async fn stub_received_none(world: &mut PolarAlignWorld) {
    let stub = world
        .plate_solver_stub
        .as_ref()
        .expect("plate solver stub not started");
    let requests = stub.requests().await;
    assert_eq!(requests.len(), 0, "solve requests: {requests:?}");
}
