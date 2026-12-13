//! BDD step definitions for `capture`'s `readout_mode` parameter
//! (`capture_readout_mode.feature`, rp.md § Capture Tool Details,
//! "Readout mode"). The camera that lists readout modes is
//! `guide-simulator-alpaca`'s, in rp's roster as a plain camera.

use cucumber::{given, then, when};

use crate::steps::capture_binning_steps::call_capture;
use crate::steps::capture_gain_offset_steps::{add_simulated_camera, devices_config, sim_devices};
use crate::steps::tool_steps::start_rp;
use crate::world::RpWorld;

/// A capture's `readout_mode` argument as a step spells it: a bare
/// integer is an index, anything quoted a name.
fn readout_mode_argument(spelled: &str) -> serde_json::Value {
    spelled.parse::<u64>().map_or_else(
        |_| serde_json::json!(spelled.trim_matches('"')),
        |index| serde_json::json!(index),
    )
}

async fn capture_in_mode(world: &mut RpWorld, camera_id: &str, duration_ms: i32, mode: &str) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "readout_mode": readout_mode_argument(mode),
        }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(expr = "rp is running with the simulated camera in readout modes {string} and {string}")]
async fn rp_with_the_simulated_camera_in_modes(world: &mut RpWorld, first: String, second: String) {
    let mut config = devices_config();
    config.camera.readout_modes = vec![first, second];
    add_simulated_camera(world, config).await;
    start_rp(world).await;
}

#[given(
    regex = r#"^the MCP client has captured with camera "([^"]+)" for (\d+) ms in readout mode ("[^"]+"|\d+)$"#
)]
async fn captured_in_mode(world: &mut RpWorld, camera_id: String, duration_ms: i32, mode: String) {
    capture_in_mode(world, &camera_id, duration_ms, &mode).await;
    let result = world.last_tool_result.as_ref().expect("no capture result");
    assert!(
        result.is_ok(),
        "the arranging capture in readout mode {mode} failed: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(
    regex = r#"^the MCP client calls "capture" with camera "([^"]+)" for (\d+) ms in readout mode ("[^"]+"|\d+)$"#
)]
async fn mcp_call_capture_in_mode(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: i32,
    mode: String,
) {
    capture_in_mode(world, &camera_id, duration_ms, &mode).await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(expr = "the simulated camera's last exposure should have been in readout mode {int}")]
fn last_exposure_in_mode(world: &mut RpWorld, mode: usize) {
    let exposures = sim_devices(world).exposures();
    let last = exposures
        .last()
        .expect("the simulated camera started no exposure");
    assert_eq!(
        last.readout_mode,
        Some(mode),
        "the simulated camera exposed in readout mode {:?}",
        last.readout_mode
    );
}
