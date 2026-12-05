//! BDD step definitions for rp's train lease (`train_lease.feature`).
//!
//! The imaging-train rigs run on the simulator: its focuser, filter
//! wheel and camera, in one train "main". The guiding-train rigs pair
//! the simulator's focuser with the simulator's camera, behind the stub
//! guider a prior Given started, since a guiding train needs the
//! guiding config. Every grant records the lease's handle in
//! `world.lease_handles`, by its id, for the steps that read a refusal
//! or the listing: rp names a lease by its handle, never by its id.
//!
//! Shared steps live elsewhere: `the tool call should return an error`
//! and `the error message should contain {string}` in `tool_steps.rs`,
//! `the MCP client calls {string} with the JSON ...` in
//! `power_switching_steps.rs`, `the tool result at {string} should be
//! the JSON ...` in `optical_trains_steps.rs`, the stub guider's Given
//! in `guider_steps.rs`, the event waits in `event_steps.rs`, and `the
//! MCP client calls auto_focus with train {string}, step_size {int} and
//! half_width {int}` in `guide_focus_steps.rs`.

use std::time::Duration;

use cucumber::{given, then, when};
use serde_json::{json, Value};

use bdd_infra::rp_harness::OpticalTrainConfig;

use crate::steps::focuser_steps::add_focuser;
use crate::steps::motion_gate_steps::add_stub_guider;
use crate::steps::rotator_steps::{add_offline_camera, add_sim_rotator, push_train};
use crate::steps::tool_steps::{
    add_camera, add_filter_wheel, ensure_mcp_client, ensure_omnisim, start_rp,
};
use crate::world::RpWorld;

// --- Given steps: rigs ------------------------------------------------

/// The simulator's focuser, filter wheel and camera, in that optical
/// order, as imaging train `train_id`.
async fn add_imaging_rig(world: &mut RpWorld, train_id: &str) {
    ensure_omnisim(world).await;
    add_focuser(world, None, None, None);
    add_filter_wheel(world);
    add_camera(world);
    push_train(
        world,
        train_id,
        vec![
            "main-focuser".to_string(),
            "main-fw".to_string(),
            "main-cam".to_string(),
        ],
    );
}

#[given(
    expr = "rp is running with imaging train {string} of a focuser, a filter wheel and a camera on the simulator"
)]
async fn rp_with_imaging_rig(world: &mut RpWorld, train_id: String) {
    add_imaging_rig(world, &train_id).await;
    start_rp(world).await;
}

#[given(
    expr = "rp is running with imaging train {string} of a focuser, a filter wheel and a camera on the simulator and a stub guider"
)]
async fn rp_with_imaging_rig_and_guider(world: &mut RpWorld, train_id: String) {
    add_imaging_rig(world, &train_id).await;
    add_stub_guider(world, Duration::ZERO).await;
    start_rp(world).await;
}

#[given(
    expr = "rp is running with imaging train {string} of a focuser, a filter wheel and a camera on the simulator and an offline camera {string} in no train"
)]
async fn rp_with_imaging_rig_and_side_camera(
    world: &mut RpWorld,
    train_id: String,
    camera_id: String,
) {
    add_imaging_rig(world, &train_id).await;
    add_offline_camera(world, &camera_id);
    start_rp(world).await;
}

#[given(
    expr = "rp is running with imaging train {string} of a focuser and a camera on the simulator and a filter wheel in no train"
)]
async fn rp_with_a_free_wheel(world: &mut RpWorld, train_id: String) {
    ensure_omnisim(world).await;
    add_focuser(world, None, None, None);
    add_filter_wheel(world);
    add_camera(world);
    push_train(
        world,
        &train_id,
        vec!["main-focuser".to_string(), "main-cam".to_string()],
    );
    start_rp(world).await;
}

#[given(
    expr = "rp is running with guiding train {string} of a rotator and a camera on the simulator and imaging train {string} of an offline camera"
)]
async fn rp_with_guiding_rotator_and_side_train(
    world: &mut RpWorld,
    guide_id: String,
    side_id: String,
) {
    expect_stub_guider(world);
    ensure_omnisim(world).await;
    add_sim_rotator(world);
    add_camera(world);
    add_offline_camera(world, "side-cam");
    push_train(
        world,
        &guide_id,
        vec!["main-rotator".to_string(), "main-cam".to_string()],
    );
    if let Some(train) = world.optical_trains.last_mut() {
        train.purpose = Some("guiding".to_string());
    }
    push_train(world, &side_id, vec!["side-cam".to_string()]);
    start_rp(world).await;
}

#[given(expr = "rp is running with a camera-only imaging train {string} on the simulator")]
async fn rp_with_camera_only_train(world: &mut RpWorld, train_id: String) {
    ensure_omnisim(world).await;
    add_camera(world);
    push_train(world, &train_id, vec!["main-cam".to_string()]);
    start_rp(world).await;
}

/// Guiding train `train_id`: the simulator's focuser, then `camera_id`.
fn push_guiding_train(world: &mut RpWorld, train_id: &str, camera_id: &str) {
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: train_id.to_string(),
        purpose: Some("guiding".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["main-focuser".to_string(), camera_id.to_string()],
        auto_focus: None,
    });
}

#[given(
    expr = "rp is running with guiding train {string} of a focuser and a camera on the simulator"
)]
async fn rp_with_simulator_guiding_train(world: &mut RpWorld, train_id: String) {
    expect_stub_guider(world);
    ensure_omnisim(world).await;
    add_focuser(world, None, None, None);
    add_camera(world);
    push_guiding_train(world, &train_id, "main-cam");
    start_rp(world).await;
}

/// A guiding train needs the guiding config, which the stub guider's
/// Given sets: the guiding-train rigs take that stub rather than one of
/// their own, so the scenario scripts the guider it runs against.
fn expect_stub_guider(world: &RpWorld) {
    assert!(
        world.guider_stub.is_some(),
        "a guiding-train rig needs a prior 'Given a stub guider in state ...' step"
    );
}

#[given(expr = "the MCP client holds train lease {string} on train {string}")]
async fn holds_train_lease(world: &mut RpWorld, lease_id: String, train_id: String) {
    hold(
        world,
        json!({ "lease_id": lease_id, "train_ids": [train_id] }),
    )
    .await;
}

#[given(expr = "the MCP client holds train lease {string} on train {string} for holder {string}")]
async fn holds_train_lease_for(
    world: &mut RpWorld,
    lease_id: String,
    train_id: String,
    holder: String,
) {
    hold(
        world,
        json!({ "lease_id": lease_id, "train_ids": [train_id], "holder": holder }),
    )
    .await;
}

#[given(
    expr = "the MCP client holds train lease {string} on train {string} claiming the mount for holder {string}"
)]
async fn holds_train_lease_on_the_mount(
    world: &mut RpWorld,
    lease_id: String,
    train_id: String,
    holder: String,
) {
    hold(
        world,
        json!({
            "lease_id": lease_id,
            "train_ids": [train_id],
            "claim_mount": true,
            "holder": holder,
        }),
    )
    .await;
}

#[given(
    expr = "the MCP client holds train lease {string} on train {string} with idle window {string}"
)]
async fn holds_train_lease_with_idle(
    world: &mut RpWorld,
    lease_id: String,
    train_id: String,
    idle: String,
) {
    hold(
        world,
        json!({ "lease_id": lease_id, "train_ids": [train_id], "idle": idle }),
    )
    .await;
}

// --- When steps --------------------------------------------------------

#[when(
    expr = "the MCP client calls \"acquire_train_lease\" for train {string} with lease id {string}"
)]
async fn call_acquire(world: &mut RpWorld, train_id: String, lease_id: String) {
    acquire(
        world,
        json!({ "lease_id": lease_id, "train_ids": [train_id] }),
    )
    .await;
}

#[when(expr = "the MCP client releases lease {string} by its handle")]
async fn call_force_release(world: &mut RpWorld, lease_id: String) {
    let handle = handle_of(world, &lease_id);
    call(world, "release_train_lease", json!({ "handle": handle })).await;
}

/// The idle windows here are a second or two: a real wait, with no
/// call under the lease, long enough for rp's keeper to end it.
#[when(expr = "{int} seconds pass with no call under the lease")]
async fn seconds_pass(_world: &mut RpWorld, seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

#[when(expr = "the MCP client calls \"release_train_lease\" with lease id {string}")]
async fn call_release(world: &mut RpWorld, lease_id: String) {
    call(
        world,
        "release_train_lease",
        json!({ "lease_id": lease_id }),
    )
    .await;
}

#[when(
    expr = "the MCP client calls \"move_focuser\" with focuser {string} to position {int} under lease {string}"
)]
async fn call_move_under_lease(
    world: &mut RpWorld,
    focuser_id: String,
    position: i32,
    lease_id: String,
) {
    call(
        world,
        "move_focuser",
        json!({ "focuser_id": focuser_id, "position": position, "lease_id": lease_id }),
    )
    .await;
}

#[when(
    expr = "the MCP client calls \"set_filter\" with filter wheel {string} and filter {string} under lease {string}"
)]
async fn call_set_filter_under_lease(
    world: &mut RpWorld,
    filter_wheel_id: String,
    filter_name: String,
    lease_id: String,
) {
    call(
        world,
        "set_filter",
        json!({
            "filter_wheel_id": filter_wheel_id,
            "filter_name": filter_name,
            "lease_id": lease_id,
        }),
    )
    .await;
}

#[when(
    expr = "the MCP client calls \"capture\" with camera {string} for {int} ms under lease {string}"
)]
async fn call_capture_under_lease(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: i32,
    lease_id: String,
) {
    call(
        world,
        "capture",
        json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "lease_id": lease_id,
        }),
    )
    .await;
}

// --- Then steps ---------------------------------------------------------

#[then("the train lease call should succeed")]
fn call_succeeded(world: &mut RpWorld) {
    let result = world.last_tool_result.as_ref().expect("no tool result");
    assert!(
        result.is_ok(),
        "expected the call to succeed, got: {result:?}"
    );
}

#[then("the train lease result's handle should be lease- and eight hex digits")]
fn result_handle_is_well_formed(world: &mut RpWorld) {
    let handle = result_field(world, "handle");
    let handle = handle
        .as_str()
        .unwrap_or_else(|| panic!("expected the handle to be a string, got: {handle}"));
    let digits = handle
        .strip_prefix("lease-")
        .unwrap_or_else(|| panic!("expected the handle {handle:?} to start with lease-"));
    assert!(
        digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_hexdigit()),
        "expected eight hex digits after lease- in {handle:?}"
    );
}

#[then(expr = "the error message should name lease {string} by its handle and holder {string}")]
fn error_names_the_lease(world: &mut RpWorld, lease_id: String, holder: String) {
    let expected = format!("lease {} ({holder})", handle_of(world, &lease_id));
    let message = error_message(world);
    assert!(
        message.contains(&expected),
        "expected the error to contain {expected:?}, got: {message:?}"
    );
}

#[then(expr = "the error message should not carry the lease id {string}")]
fn error_does_not_carry_the_id(world: &mut RpWorld, lease_id: String) {
    let message = error_message(world);
    assert!(
        !message.contains(&format!("'{lease_id}'")) && !message.contains(&format!(" {lease_id} ")),
        "the error names the lease by its id {lease_id:?}: {message:?}"
    );
}

#[then(expr = "the listing should hold lease {string} alone, by its handle")]
fn listing_holds_the_lease(world: &mut RpWorld, lease_id: String) {
    let handle = handle_of(world, &lease_id);
    let leases = result_field(world, "leases");
    let leases = leases
        .as_array()
        .unwrap_or_else(|| panic!("expected leases to be a list, got: {leases}"));
    assert_eq!(leases.len(), 1, "expected one lease, got: {leases:?}");
    assert_eq!(
        leases[0]["handle"],
        json!(handle),
        "the listed lease: {leases:?}"
    );
}

#[then("the listing's first lease should carry an RFC 3339 granted_at")]
fn listing_carries_granted_at(world: &mut RpWorld) {
    let leases = result_field(world, "leases");
    let granted_at = &leases[0]["granted_at"];
    let text = granted_at
        .as_str()
        .unwrap_or_else(|| panic!("expected granted_at to be a string, got: {granted_at}"));
    chrono::DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|e| panic!("granted_at {text:?} is not RFC 3339: {e}"));
}

#[then(expr = "the tool result should not carry the lease id {string}")]
fn result_does_not_carry_the_id(world: &mut RpWorld, lease_id: String) {
    let result = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .unwrap_or_else(|e| panic!("expected a result, the call failed: {e}"));
    let text = result.to_string();
    assert!(
        !text.contains(&format!("\"{lease_id}\"")),
        "the result names the lease by its id {lease_id:?}: {text}"
    );
}

#[then(expr = "no {string} event arrives within {int} ms")]
async fn no_event_within(world: &mut RpWorld, event_type: String, window_ms: u64) {
    // Watch the whole window, failing at the first sighting, rather
    // than sampling once after a nap (testing.md §6.9).
    let deadline = tokio::time::Instant::now() + Duration::from_millis(window_ms);
    while tokio::time::Instant::now() < deadline {
        let seen = world
            .received_events
            .read()
            .await
            .iter()
            .any(|e| e.event_type == event_type);
        assert!(
            !seen,
            "a '{event_type}' event arrived inside the {window_ms} ms window"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// --- Helpers -------------------------------------------------------------

async fn call(world: &mut RpWorld, tool: &str, args: Value) {
    ensure_mcp_client(world).await;
    let result = world.mcp().call_tool(tool, args).await;
    world.last_tool_result = Some(result);
}

/// Call `acquire_train_lease` with `args`, recording the handle of a
/// grant by the lease's id.
async fn acquire(world: &mut RpWorld, args: Value) {
    call(world, "acquire_train_lease", args).await;
    record_lease_handle(world);
}

/// Record the handle of a grant the last tool call answered, by the
/// lease's id: the generic `the MCP client calls {string} with the
/// JSON ...` step calls this too, so a lease acquired through it is
/// named by its handle in later steps.
pub fn record_lease_handle(world: &mut RpWorld) {
    if let Some(Ok(granted)) = &world.last_tool_result {
        if let (Some(id), Some(handle)) = (granted["lease_id"].as_str(), granted["handle"].as_str())
        {
            world
                .lease_handles
                .insert(id.to_string(), handle.to_string());
        }
    }
}

/// `acquire`, expecting the grant.
async fn hold(world: &mut RpWorld, args: Value) {
    acquire(world, args.clone()).await;
    let result = world.last_tool_result.as_ref().expect("no tool result");
    assert!(
        result.is_ok(),
        "expected the train lease {args} to be granted, got: {result:?}"
    );
}

fn handle_of(world: &RpWorld, lease_id: &str) -> String {
    world
        .lease_handles
        .get(lease_id)
        .cloned()
        .unwrap_or_else(|| panic!("no handle recorded for lease {lease_id:?}: was it granted?"))
}

fn error_message(world: &RpWorld) -> &str {
    world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .expect_err("expected an error but got success")
}

fn result_field(world: &RpWorld, field: &str) -> Value {
    let result = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .unwrap_or_else(|e| panic!("expected a result, the call failed: {e}"));
    result
        .get(field)
        .cloned()
        .unwrap_or_else(|| panic!("expected '{field}' in the result, got: {result}"))
}
