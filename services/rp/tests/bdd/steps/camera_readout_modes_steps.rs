//! BDD step definitions for the cameras' readout modes in rp's
//! configuration (`camera_readout_modes.feature`, rp.md § Camera Readout
//! Modes).

use cucumber::{given, then};
use serde_json::Value;

use crate::steps::capture_gain_offset_steps::{add_simulated_camera, devices_config};
use crate::steps::rotator_steps::push_train;
use crate::steps::target_store_crud_steps::{start_target_store_rp, write_target_store_config};
use crate::world::RpWorld;

/// The camera every scenario here names: imaging train `main`'s, never
/// reached.
const UNREACHABLE_CAMERA_ID: &str = "main-cam";

fn names(list: &str) -> Vec<String> {
    list.split(',').map(|s| s.trim().to_string()).collect()
}

/// The `readout_modes` the camera entry `camera_id` holds in `config`,
/// `None` when the entry has none.
fn configured_modes(config: &Value, camera_id: &str) -> Option<Value> {
    let camera = config["equipment"]["cameras"]
        .as_array()
        .and_then(|cameras| cameras.iter().find(|c| c["id"] == camera_id))
        .unwrap_or_else(|| panic!("no camera {camera_id} in {config}"));
    camera.get("readout_modes").cloned()
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(expr = "the simulated camera lists the readout modes {string} and {string}")]
async fn simulated_camera_lists_modes(world: &mut RpWorld, first: String, second: String) {
    let mut config = devices_config();
    config.camera.readout_modes = vec![first, second];
    add_simulated_camera(world, config).await;
}

#[given(expr = "rp's configuration gives the camera {string} the readout modes {string}")]
fn configured_camera_modes(world: &mut RpWorld, camera_id: String, list: String) {
    world.camera_readout_modes.push((camera_id, names(&list)));
}

#[given(expr = "the camera {string} is the camera of imaging train {string}")]
fn camera_of_imaging_train(world: &mut RpWorld, camera_id: String, train_id: String) {
    push_train(world, &train_id, vec![camera_id]);
}

/// A camera nothing answers for, terminating the imaging train `main`,
/// with `list` configured as its readout modes: what the goal rules and
/// `get_target_context` read while the rig's cameras are powered down.
#[given(
    expr = "rp is running with a target store and an unreachable imaging camera configured with the readout modes {string}"
)]
async fn rp_with_unreachable_camera_modes(world: &mut RpWorld, list: String) {
    write_target_store_config(world, None);
    let path = world
        .config_rest_path
        .clone()
        .expect("the target-store config was written");
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read rp config"))
            .expect("parse rp config");
    config["equipment"]["cameras"] = serde_json::json!([{
        "id": UNREACHABLE_CAMERA_ID,
        "alpaca_url": "http://127.0.0.1:1",
        "device_number": 0,
        "readout_modes": names(&list)
    }]);
    config["equipment"]["optical_trains"] = serde_json::json!([
        { "id": "main", "devices": [UNREACHABLE_CAMERA_ID] }
    ]);
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&config).expect("serialize rp config"),
    )
    .expect("write rp config");
    start_target_store_rp(world).await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(expr = "rp's configuration file gives the camera {string} the readout modes {string}")]
fn configuration_file_gives_modes(world: &mut RpWorld, camera_id: String, list: String) {
    let path = world
        .config_rest_path
        .as_ref()
        .expect("rp was started from no file this scenario knows");
    let config: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read rp config"))
            .expect("parse rp config");
    assert_eq!(
        configured_modes(&config, &camera_id),
        Some(serde_json::json!(names(&list))),
        "{config}"
    );
}

#[then(expr = "the target context names the readout modes {string}")]
fn target_context_names_modes(world: &mut RpWorld, list: String) {
    let context = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .expect("expected tool call to succeed");
    assert_eq!(
        context["readout_modes"],
        serde_json::json!(names(&list)),
        "{context}"
    );
}
