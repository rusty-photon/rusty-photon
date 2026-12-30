//! BDD step definitions for the planner's meridian hold
//! (`planner_meridian_hold.feature`, rp.md § Decision Logic bullet 5).
//!
//! The scenarios reuse the planner, target-store, mosaic and
//! Moon-avoidance steps; this module holds the steps that are the hold's
//! own.

use bdd_infra::rp_harness::MountConfig;
use cucumber::{given, when};

use crate::steps::target_mosaics_steps::rp_with_capture_rig_of_known_field;
use crate::steps::tool_steps::{ensure_mcp_client, ensure_omnisim};
use crate::world::RpWorld;

#[given(
    expr = "rp's planner holds a new target from {string} ahead of its transit to {string} past it"
)]
fn planner_meridian_hold(world: &mut RpWorld, before: String, after: String) {
    world.planner_meridian_hold = Some(serde_json::json!({ "before": before, "after": after }));
}

/// The capture rig of `capture_mosaic_panels.feature`, whose train `main`
/// has a known field once its camera connects, with the simulator's mount
/// beside it and a data directory a scenario can put frames in.
#[given("rp is running with a mount on the simulator and a train that images mosaics")]
async fn rp_with_mount_and_mosaic_train(world: &mut RpWorld) {
    ensure_omnisim(world).await;
    world.mount = Some(MountConfig {
        alpaca_url: world.omnisim_url(),
        device_number: 0,
        settle_after_slew: None,
    });
    let dir = tempfile::tempdir().expect("create temp data directory");
    world.pinned_data_directory = Some(dir.path().to_string_lossy().into_owned());
    world.pinned_data_dir_holder = Some(dir);
    rp_with_capture_rig_of_known_field(world).await;
}

#[when(
    expr = "the MCP client calls \"get_next_target\" to acquire its current target {string} again at time {string}"
)]
async fn call_next_target_to_reacquire(world: &mut RpWorld, current: String, time: String) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_next_target",
            serde_json::json!({ "current_target": current, "reacquire": true, "time": time }),
        )
        .await;
    world.last_tool_result = Some(result);
}

#[when(
    expr = "the MCP client calls \"get_next_target\" with train {string} and current target {string} at time {string}"
)]
async fn call_next_target_with_train_and_current(
    world: &mut RpWorld,
    train_id: String,
    current: String,
    time: String,
) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_next_target",
            serde_json::json!({ "train_id": train_id, "current_target": current, "time": time }),
        )
        .await;
    world.last_tool_result = Some(result);
}
