//! BDD step definitions for a polar-alignment run under `rp`'s train
//! lease (docs/services/polar-align.md § The train lease).

use std::time::Duration;

use serde_json::Value;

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

/// The mount's declination and tracking as `rp` reads them.
async fn mount_state(world: &PolarAlignWorld) -> (f64, bool) {
    let rp = rp(world).await;
    let position = rp
        .call_tool("get_mount_position", json!({}))
        .await
        .expect("rp reads the mount's position");
    let tracking = rp
        .call_tool("get_tracking", json!({}))
        .await
        .expect("rp reads the mount's tracking");
    (
        position["dec"]
            .as_f64()
            .expect("the position carries a dec"),
        tracking["tracking"]
            .as_bool()
            .expect("the answer carries tracking"),
    )
}

#[given("the mount's declination and tracking are recorded")]
async fn mount_recorded(world: &mut PolarAlignWorld) {
    world.recorded_mount = Some(mount_state(world).await);
}

#[then("the mount should keep its recorded declination and tracking")]
async fn mount_kept(world: &mut PolarAlignWorld) {
    let (dec, tracking) = world
        .recorded_mount
        .expect("the mount's state was not recorded");
    let (now_dec, now_tracking) = mount_state(world).await;
    assert!(
        (now_dec - dec).abs() < 0.01,
        "the mount's declination moved from {dec} to {now_dec}"
    );
    assert_eq!(now_tracking, tracking, "the mount's tracking changed");
}

#[when(expr = "the polar-align workflow reaches the {string} phase within {int} seconds")]
async fn reaches_phase_within(world: &mut PolarAlignWorld, expected: String, seconds: u64) {
    let url = format!("{}/status", world.polar_align_url());
    let client = reqwest::Client::new();
    let mut last = Value::Null;
    let reached = tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            if let Ok(body) = client.get(&url).send().await {
                if let Ok(status) = body.json::<Value>().await {
                    if status.get("phase").and_then(Value::as_str) == Some(expected.as_str()) {
                        return;
                    }
                    last = status;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert!(
        reached.is_ok(),
        "polar-align did not reach phase '{expected}' within {seconds}s: {last}"
    );
}

#[then(expr = "the polar-align status error should not mention {string}")]
async fn error_does_not_mention(world: &mut PolarAlignWorld, needle: String) {
    let status: Value = reqwest::get(format!("{}/status", world.polar_align_url()))
        .await
        .expect("failed to GET /status")
        .json()
        .await
        .expect("failed to parse /status");
    let error = status
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        !error.contains(&needle),
        "the error mentions {needle:?}: {error}"
    );
}
