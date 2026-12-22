//! BDD step definitions for the planner's `get_night_settings`
//! (`planner_night_settings.feature`, rp.md § Tonight's Settings).
//!
//! The scenarios boot rp the ordinary `OmniSim` way, with the simulator's
//! camera and filter wheel in the imaging train `main`, because a goal
//! that leaves a setting unset takes the one the camera holds, and an
//! unfiltered goal the filter in the wheel.

use bdd_infra::rp_harness::OpticalTrainConfig;
use cucumber::{given, then, when};
use serde_json::Value;

use crate::steps::tool_steps::{
    add_camera, add_filter_wheel, ensure_mcp_client, ensure_omnisim, start_rp,
};
use crate::world::RpWorld;

/// A file naming pattern that carries every camera setting, so that a
/// goal may name a readout mode, a gain and an offset.
const SETTINGS_PATTERN: &str =
    "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_{readout_mode}_{gain}_{offset}";

/// The site the planner scenarios judge the sky at, the planner
/// features' own.
const SITE: (f64, f64) = (51.0786, -0.2944);

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{text:?} is not JSON: {e}"))
}

/// The successful result of the scenario's last tool call.
fn payload(world: &RpWorld) -> &Value {
    world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .unwrap_or_else(|e| panic!("expected the tool call to succeed, got: {e}"))
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given("rp is running with an imaging train on the simulator and frame names that carry the camera settings")]
async fn rp_with_imaging_train_and_settings_names(world: &mut RpWorld) {
    ensure_omnisim(world).await;
    add_camera(world);
    add_filter_wheel(world);
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: "main".to_string(),
        purpose: None,
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["main-fw".to_string(), "main-cam".to_string()],
    });
    world.file_naming_pattern = Some(SETTINGS_PATTERN.to_string());
    if world.pinned_data_directory.is_none() {
        let dir = tempfile::tempdir().expect("create temp data directory");
        world.pinned_data_directory = Some(dir.path().to_string_lossy().into_owned());
        world.pinned_data_dir_holder = Some(dir);
    }
    world.site = Some(SITE);
    start_rp(world).await;
}

#[given(expr = "the filter wheel of train {string} holds {string}")]
async fn wheel_holds(world: &mut RpWorld, train_id: String, filter_name: String) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "set_filter",
            serde_json::json!({ "train_id": train_id, "filter_name": filter_name }),
        )
        .await;
    result.unwrap_or_else(|e| panic!("set_filter {filter_name} on train {train_id} failed: {e}"));
}

/// Hold the train's camera out of the reconnect supervisor and close it,
/// as `disconnect_device` does.
#[given(expr = "the camera of train {string} is disconnected")]
async fn train_camera_disconnected(world: &mut RpWorld, train_id: String) {
    ensure_mcp_client(world).await;
    let train = world
        .mcp()
        .call_tool(
            "get_train_info",
            serde_json::json!({ "train_id": train_id }),
        )
        .await
        .unwrap_or_else(|e| panic!("get_train_info {train_id} failed: {e}"));
    let camera_id = train["camera_id"]
        .as_str()
        .unwrap_or_else(|| panic!("train {train_id} has no camera: {train}"))
        .to_string();
    world
        .mcp()
        .call_tool(
            "disconnect_device",
            serde_json::json!({ "device_id": camera_id }),
        )
        .await
        .unwrap_or_else(|e| panic!("disconnect_device {camera_id} failed: {e}"));
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(expr = "the MCP client calls \"get_night_settings\" with train {string} at time {string}")]
async fn call_night_settings(world: &mut RpWorld, train_id: String, time: String) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_night_settings",
            serde_json::json!({ "train_id": train_id, "time": time }),
        )
        .await;
    world.last_tool_result = Some(result);
}

#[when(
    expr = "the MCP client calls \"get_night_settings\" with train {string}, the fallback exposure {string} for {string}, at time {string}"
)]
async fn call_night_settings_with_fallback(
    world: &mut RpWorld,
    train_id: String,
    filter: String,
    duration: String,
    time: String,
) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_night_settings",
            serde_json::json!({
                "train_id": train_id,
                "fallback_exposure": { "filter": filter, "duration": duration },
                "time": time,
            }),
        )
        .await;
    world.last_tool_result = Some(result);
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(regex = r"^the night's settings should be the JSON (.+)$")]
fn settings_should_be(world: &mut RpWorld, expected: String) {
    let settings = &payload(world)["settings"];
    assert_eq!(
        settings,
        &json(&expected),
        "get_night_settings' settings: {}",
        payload(world)
    );
}

#[then(regex = r"^the night's unresolved goals should be the JSON (.+)$")]
fn unresolved_should_be(world: &mut RpWorld, expected: String) {
    let unresolved = &payload(world)["unresolved"];
    assert_eq!(
        unresolved,
        &json(&expected),
        "get_night_settings' unresolved: {}",
        payload(world)
    );
}

#[then(expr = "the night's dark hours should start at {string}")]
fn dark_hours_start(world: &mut RpWorld, expected: String) {
    let start = payload(world)["dark_hours"]["start"]
        .as_str()
        .unwrap_or_else(|| panic!("no dark_hours.start in {}", payload(world)));
    let start: jiff::Timestamp = start
        .parse()
        .unwrap_or_else(|e| panic!("dark_hours.start {start:?} is no timestamp: {e}"));
    let expected: jiff::Timestamp = expected
        .parse()
        .unwrap_or_else(|e| panic!("{expected:?} is no timestamp: {e}"));
    assert_eq!(start, expected, "get_night_settings: {}", payload(world));
}

#[then("the night's dark hours should be null")]
fn dark_hours_null(world: &mut RpWorld) {
    assert!(
        payload(world)["dark_hours"].is_null(),
        "expected no dark hours: {}",
        payload(world)
    );
}
