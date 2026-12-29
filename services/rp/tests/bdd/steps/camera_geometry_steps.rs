//! BDD step definitions for the cameras' geometry in rp's configuration
//! (`camera_geometry.feature`, rp.md § Recorded Camera Geometry).

use cucumber::{given, then};
use serde_json::Value;

use crate::steps::capture_gain_offset_steps::{add_simulated_camera, devices_config};
use crate::steps::target_store_crud_steps::{start_target_store_rp, write_target_store_config};
use crate::world::RpWorld;

/// The camera every unreachable scenario here names: imaging train
/// `main`'s, never reached.
const UNREACHABLE_CAMERA_ID: &str = "main-cam";

/// How close a reported field of view must come to the one the feature
/// names, in degrees: the feature states four decimals.
const FIELD_TOLERANCE_DEG: f64 = 1e-4;

/// rp's configuration file as JSON.
fn configuration_file(world: &RpWorld) -> Value {
    let path = world
        .config_rest_path
        .as_ref()
        .expect("rp was started from no file this scenario knows");
    serde_json::from_str(&std::fs::read_to_string(path).expect("read rp config"))
        .expect("parse rp config")
}

/// The entry of the camera `camera_id` in `config`.
fn camera_entry<'a>(config: &'a Value, camera_id: &str) -> &'a Value {
    config["equipment"]["cameras"]
        .as_array()
        .and_then(|cameras| cameras.iter().find(|c| c["id"] == camera_id))
        .unwrap_or_else(|| panic!("no camera {camera_id} in {config}"))
}

/// The last tool result, which the scenario expects to have succeeded.
fn last_result(world: &RpWorld) -> &Value {
    world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .expect("expected tool call to succeed")
}

/// The train `train_id` in a `get_target_context` result.
fn context_train<'a>(context: &'a Value, train_id: &str) -> &'a Value {
    context["trains"]
        .as_array()
        .and_then(|trains| trains.iter().find(|t| t["train_id"] == train_id))
        .unwrap_or_else(|| panic!("no train {train_id} in {context}"))
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(
    expr = "the simulated camera reports {int} by {int} pixels of {float} microns and bins up to {int}"
)]
async fn simulated_camera_geometry(
    world: &mut RpWorld,
    width: usize,
    height: usize,
    pixel_size_um: f64,
    max_bin: u8,
) {
    let mut config = devices_config();
    config.sim.camera.width = width;
    config.sim.camera.height = height;
    config.camera.pixel_size_um = pixel_size_um;
    config.camera.max_bin = max_bin;
    add_simulated_camera(world, config).await;
}

/// A camera nothing answers for, terminating the imaging train `main` of
/// focal length `focal_length_mm`, with its geometry configured: what the
/// goal rules and `get_target_context` read while the rig's cameras are
/// powered down.
#[given(
    expr = "rp is running with a target store and an unreachable imaging camera of {int} by {int} pixels of {float} microns binning up to {int}, on a train of {float} mm"
)]
async fn rp_with_unreachable_camera_geometry(
    world: &mut RpWorld,
    width: u32,
    height: u32,
    pixel_size_um: f64,
    max_bin: u8,
    focal_length_mm: f64,
) {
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
        "sensor_width_px": width,
        "sensor_height_px": height,
        "pixel_size_x_um": pixel_size_um,
        "pixel_size_y_um": pixel_size_um,
        "max_bin_x": max_bin,
        "max_bin_y": max_bin
    }]);
    config["equipment"]["optical_trains"] = serde_json::json!([{
        "id": "main",
        "focal_length_mm": focal_length_mm,
        "devices": [UNREACHABLE_CAMERA_ID]
    }]);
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

#[then(
    expr = "rp's configuration file gives the camera {string} {int} by {int} pixels of {float} microns and binning up to {int}"
)]
fn configuration_file_gives_geometry(
    world: &mut RpWorld,
    camera_id: String,
    width: u32,
    height: u32,
    pixel_size_um: f64,
    max_bin: u8,
) {
    let config = configuration_file(world);
    let camera = camera_entry(&config, &camera_id);
    assert_eq!(camera["sensor_width_px"], width, "{camera}");
    assert_eq!(camera["sensor_height_px"], height, "{camera}");
    assert_eq!(camera["pixel_size_x_um"], pixel_size_um, "{camera}");
    assert_eq!(camera["pixel_size_y_um"], pixel_size_um, "{camera}");
    assert_eq!(camera["max_bin_x"], max_bin, "{camera}");
    assert_eq!(camera["max_bin_y"], max_bin, "{camera}");
}

#[then(expr = "the target context names the binnings {string}")]
fn target_context_names_binnings(world: &mut RpWorld, list: String) {
    let context = last_result(world);
    let binnings: Vec<String> = list.split(',').map(|s| s.trim().to_string()).collect();
    assert_eq!(
        context["binnings"],
        serde_json::json!(binnings),
        "{context}"
    );
}

#[then("the target context names no binnings")]
fn target_context_names_no_binnings(world: &mut RpWorld) {
    let context = last_result(world);
    assert_eq!(context["binnings"], serde_json::json!([]), "{context}");
}

#[then(
    expr = "the target context gives the train {string} a field of view of {float} by {float} degrees"
)]
fn target_context_gives_field(world: &mut RpWorld, train_id: String, width: f64, height: f64) {
    let context = last_result(world);
    let field = &context_train(context, &train_id)["field_of_view_degrees"];
    let reported_width = field["width"]
        .as_f64()
        .unwrap_or_else(|| panic!("{context}"));
    let reported_height = field["height"]
        .as_f64()
        .unwrap_or_else(|| panic!("{context}"));
    assert!(
        (reported_width - width).abs() < FIELD_TOLERANCE_DEG,
        "width {reported_width}, expected {width}: {context}"
    );
    assert!(
        (reported_height - height).abs() < FIELD_TOLERANCE_DEG,
        "height {reported_height}, expected {height}: {context}"
    );
}

#[then(expr = "the target context gives the train {string} no field of view")]
fn target_context_gives_no_field(world: &mut RpWorld, train_id: String) {
    let context = last_result(world);
    assert_eq!(
        context_train(context, &train_id)["field_of_view_degrees"],
        Value::Null,
        "{context}"
    );
}

#[then(expr = "the target context gives the train {string} pixels of {float} arcseconds")]
fn target_context_gives_scale(world: &mut RpWorld, train_id: String, arcsec: f64) {
    let context = last_result(world);
    let scale = context_train(context, &train_id)["pixel_scale_arcsec"]
        .as_f64()
        .unwrap_or_else(|| panic!("no pixel scale in {context}"));
    assert!((scale - arcsec).abs() < 1e-4, "{scale} is not {arcsec}");
}

#[then(expr = "the target context gives the train {string} no pixel scale")]
fn target_context_gives_no_scale(world: &mut RpWorld, train_id: String) {
    let context = last_result(world);
    assert_eq!(
        context_train(context, &train_id)["pixel_scale_arcsec"],
        Value::Null,
        "{context}"
    );
}

#[then(expr = "the target context gives the train {string} no rotator")]
fn target_context_gives_no_rotator(world: &mut RpWorld, train_id: String) {
    let context = last_result(world);
    assert_eq!(
        context_train(context, &train_id)["rotator_id"],
        Value::Null,
        "{context}"
    );
}
