//! BDD step definitions for `get_flats_needed` (`flats_needed.feature`,
//! rp.md § Tonight's Flats).
//!
//! The scenarios boot the `OmniSim` capture rig — train `main` of the
//! simulator's camera and filter wheel — with naming templates, a site and
//! a data directory the scenario writes frames into, each with the
//! exposure document `get_flats_needed` reads.

use bdd_infra::rp_harness::OpticalTrainConfig;
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::Value;

use crate::steps::capture_target_linkage_steps::call_capture;
use crate::steps::tool_steps::{
    add_camera, add_filter_wheel, ensure_mcp_client, ensure_omnisim, start_rp,
};
use crate::world::RpWorld;

/// The documented default `file_naming_pattern` (rp.md § Persistence).
const PATTERN: &str =
    "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}";

/// Seattle, whose time zone names the night of a frame.
const SITE: (f64, f64) = (47.6062, -122.3321);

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

/// A table cell as JSON: `-` is `null`, a number is a number, and
/// anything else is a string.
fn cell(text: &str) -> Value {
    match text.trim() {
        "-" => Value::Null,
        text => text
            .parse::<i64>()
            .map_or_else(|_| Value::String(text.to_string()), Value::from),
    }
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given("rp is running with a capture rig, naming templates and a data directory of its own")]
async fn rp_with_capture_rig_and_data_directory(world: &mut RpWorld) {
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
    world.file_naming_pattern = Some(PATTERN.to_string());
    world.site = Some(SITE);
    if world.pinned_data_directory.is_none() {
        let dir = tempfile::tempdir().expect("create temp data directory");
        world.pinned_data_directory = Some(dir.path().to_string_lossy().into_owned());
        world.pinned_data_dir_holder = Some(dir);
    }
    start_rp(world).await;
}

/// Seeds `| path | frame_type | train | started | binning | filter |
/// readout_mode | gain | offset |` rows under the data directory: an
/// empty FITS frame at `path`, and beside it the exposure document that
/// records the rest (`-` for a field the document holds as `null`).
#[given(expr = "the data directory holds these frames with their exposure documents:")]
fn frames_with_documents(world: &mut RpWorld, step: &Step) {
    let data_dir = world.data_directory();
    let table = step.table.as_ref().expect("step requires a frames table");
    let mut rows = table.rows.iter();
    let header = rows.next().expect("frames table must have a header");
    assert_eq!(
        header.as_slice(),
        [
            "path",
            "frame_type",
            "train",
            "started",
            "binning",
            "filter",
            "readout_mode",
            "gain",
            "offset"
        ],
        "frames table header"
    );
    for row in rows {
        let mut path = data_dir.clone();
        for component in row[0].trim().split('/') {
            path.push(component);
        }
        std::fs::create_dir_all(path.parent().expect("frame path must have a parent"))
            .expect("create frame directory");
        std::fs::write(&path, b"").expect("write frame");
        let document = serde_json::json!({
            "frame_type": cell(&row[1]),
            "train_id": cell(&row[2]),
            "exposure_started_at": cell(&row[3]),
            "binning": cell(&row[4]),
            "filter": cell(&row[5]),
            "readout_mode": if row[6].trim() == "-" { Value::Null } else { Value::from(0) },
            "readout_mode_name": cell(&row[6]),
            "gain": cell(&row[7]),
            "offset": cell(&row[8]),
        });
        std::fs::write(
            path.with_extension("json"),
            serde_json::to_vec(&document).expect("serialize exposure document"),
        )
        .expect("write exposure document");
    }
}

/// An empty FITS frame at `path` under the data directory, and beside it
/// the exposure document the step holds.
#[given(expr = "the data directory holds a frame at {string} with this exposure document:")]
fn frame_with_document(world: &mut RpWorld, path: String, step: &Step) {
    let document = json(step.docstring.as_ref().expect("step requires a document"));
    let frame = path
        .split('/')
        .fold(world.data_directory(), |at, component| at.join(component));
    std::fs::create_dir_all(frame.parent().expect("frame path must have a parent"))
        .expect("create frame directory");
    std::fs::write(&frame, b"").expect("write frame");
    std::fs::write(
        frame.with_extension("json"),
        serde_json::to_vec(&document).expect("serialize exposure document"),
    )
    .expect("write exposure document");
}

#[given(expr = "the filter wheel of train {string} holds {string}")]
async fn wheel_holds(world: &mut RpWorld, train_id: String, filter_name: String) {
    ensure_mcp_client(world).await;
    world
        .mcp()
        .call_tool(
            "set_filter",
            serde_json::json!({ "train_id": train_id, "filter_name": filter_name }),
        )
        .await
        .unwrap_or_else(|e| panic!("set_filter {filter_name} on train {train_id} failed: {e}"));
}

#[given(expr = "the MCP client has captured a Light frame of {string} through train {string}")]
async fn captured_light(world: &mut RpWorld, target: String, train_id: String) {
    call_capture(
        world,
        serde_json::json!({
            "train_id": train_id,
            "duration": "100ms",
            "target": target,
            "frame_type": "Light",
        }),
    )
    .await;
    let result = world.last_tool_result.as_ref().expect("no capture result");
    assert!(result.is_ok(), "the arranging capture failed: {result:?}");
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(
    expr = "the MCP client calls \"get_flats_needed\" with train {string}, count {int}, at time {string}"
)]
async fn call_flats_needed_at(world: &mut RpWorld, train_id: String, count: u32, time: String) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_flats_needed",
            serde_json::json!({ "train_id": train_id, "count": count, "time": time }),
        )
        .await;
    world.last_tool_result = Some(result);
}

#[when(
    expr = "the MCP client calls \"get_flats_needed\" with train {string}, count {int}, for the night {string}, at time {string}"
)]
async fn call_flats_needed_for_night(
    world: &mut RpWorld,
    train_id: String,
    count: u32,
    night: String,
    time: String,
) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_flats_needed",
            serde_json::json!({ "train_id": train_id, "count": count, "night": night, "time": time }),
        )
        .await;
    world.last_tool_result = Some(result);
}

#[when(expr = "the MCP client calls \"get_flats_needed\" with train {string}, count {int}")]
async fn call_flats_needed(world: &mut RpWorld, train_id: String, count: u32) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_flats_needed",
            serde_json::json!({ "train_id": train_id, "count": count }),
        )
        .await;
    world.last_tool_result = Some(result);
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(regex = r"^the flats needed should be the JSON (.+)$")]
fn flats_needed_should_be(world: &mut RpWorld, expected: String) {
    assert_eq!(
        payload(world)["settings"],
        json(&expected),
        "get_flats_needed: {}",
        payload(world)
    );
}

#[then(regex = r"^the lights skipped should be the JSON (.+)$")]
fn lights_skipped_should_be(world: &mut RpWorld, expected: String) {
    assert_eq!(
        payload(world)["skipped"],
        json(&expected),
        "get_flats_needed: {}",
        payload(world)
    );
}

#[then(expr = "the night read should be {string}")]
fn night_read(world: &mut RpWorld, expected: String) {
    assert_eq!(
        payload(world)["night"],
        Value::String(expected),
        "get_flats_needed: {}",
        payload(world)
    );
}
