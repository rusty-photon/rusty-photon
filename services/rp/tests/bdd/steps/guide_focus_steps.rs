//! BDD step definitions for the guide focus watch
//! (`guide_focus.feature`), and the stub guider and rotate-while-guiding
//! ladder assertions other guiding scenarios share.
//!
//! Shared steps: error assertions in `tool_steps.rs`, the stub guider's
//! Given in `guider_steps.rs`, webhook receiver in `event_steps.rs`,
//! offline-roster helpers in `rotator_steps.rs`. The stub guider's HFD
//! script drives the deterministic outcomes here: a one-value script is
//! a steady trend, a two-value script is the degradation the focus
//! watch turns into an event.

use cucumber::{given, then};
use serde_json::Value;

use crate::steps::focuser_steps::add_focuser;
use crate::steps::guider_steps::guider_stub as stub;
use crate::steps::rotator_steps::{add_offline_camera, last_rotator_result};
use crate::steps::tool_steps::{ensure_omnisim, start_rp};
use crate::world::RpWorld;

// --- Given steps: the stub guider's metrics --------------------------

#[given(expr = "the stub guider serves the HFD script {string}")]
fn stub_serves_hfd_script(world: &mut RpWorld, script: String) {
    // `lost` serves star-lost frames.
    let values: Vec<Option<f64>> = script
        .split(',')
        .map(str::trim)
        .map(|s| {
            (s != "lost").then(|| {
                s.parse()
                    .expect("HFD script values must be numbers or lost")
            })
        })
        .collect();
    stub(world).set_hfd_script_with_lost(values);
}

// --- Given steps: the watch -------------------------------------------

/// The watch needs only a guider with a `focus_watch` block — no
/// devices, no trains (`start_rp` auto-adds the simulator mount the
/// guiding block requires). Cooldown is left long so a degradation
/// fires exactly once per scenario.
#[given(expr = "rp is running with a guide focus watch of window {int} and poll interval {string}")]
async fn rp_with_focus_watch(world: &mut RpWorld, window: i64, poll_interval: String) {
    ensure_omnisim(world).await;
    set_focus_watch(world, window, &poll_interval);
    start_rp(world).await;
}

/// The watch with a guiding train configured, so the emitted event
/// carries the train's id for orchestrator wiring.
#[given(
    expr = "rp is running with guiding train {string} and a guide focus watch of window {int} and poll interval {string}"
)]
async fn rp_with_train_and_focus_watch(
    world: &mut RpWorld,
    train_id: String,
    window: i64,
    poll_interval: String,
) {
    ensure_omnisim(world).await;
    add_focuser(world, None, None, None);
    add_offline_camera(world, "guide-cam");
    world
        .optical_trains
        .push(bdd_infra::rp_harness::OpticalTrainConfig {
            telescope: None,
            aperture_mm: None,
            obstruction_mm: None,
            id: train_id,
            purpose: Some("guiding".to_string()),
            focal_length_mm: None,
            default_position_angle_degrees: None,
            devices: vec!["main-focuser".to_string(), "guide-cam".to_string()],
        });
    set_focus_watch(world, window, &poll_interval);
    start_rp(world).await;
}

fn set_focus_watch(world: &mut RpWorld, window: i64, poll_interval: &str) {
    let guider = world
        .guider
        .as_mut()
        .expect("this step expects a prior 'Given a stub guider ...' step");
    guider.focus_watch = Some(serde_json::json!({
        "window": window,
        "degrade_ratio": 1.25,
        "cooldown": "10m",
        "poll_interval": poll_interval,
    }));
}

// --- Then steps: stub guider request assertions ----------------------

#[then("the stub guider should have received a pause request with full false")]
fn stub_pause_request_full_false(world: &mut RpWorld) {
    let mut pauses = stub(world).requests_to("/guiding/pause");
    let request = pauses.pop().expect("stub guider received no pause request");
    assert_eq!(
        request.get("full").and_then(Value::as_bool),
        Some(false),
        "full mismatch in {request}"
    );
}

#[then("the stub guider should not have received a pause request")]
fn stub_no_pause_request(world: &mut RpWorld) {
    let pauses = stub(world).requests_to("/guiding/pause");
    assert!(
        pauses.is_empty(),
        "expected no pause request, got {pauses:?}"
    );
}

#[then(expr = "the stub guider should have received a {string} request")]
fn stub_received_request(world: &mut RpWorld, path_suffix: String) {
    let requests = stub(world).requests_to(&path_suffix);
    assert!(
        !requests.is_empty(),
        "expected a request to '{path_suffix}', got none; all: {:?}",
        stub(world).requests()
    );
}

#[then(expr = "the stub guider should not have received a {string} request")]
fn stub_not_received_request(world: &mut RpWorld, path_suffix: String) {
    let requests = stub(world).requests_to(&path_suffix);
    assert!(
        requests.is_empty(),
        "expected no request to '{path_suffix}', got {requests:?}"
    );
}

#[then(expr = "the stub guider should have received at least {int} {string} requests")]
fn stub_received_at_least(world: &mut RpWorld, count: usize, path_suffix: String) {
    let requests = stub(world).requests_to(&path_suffix);
    assert!(
        requests.len() >= count,
        "expected at least {count} requests to '{path_suffix}', got {}",
        requests.len()
    );
}

// --- Then steps: ladder result assertions ----------------------------

#[then(expr = "the rotator result ladder field {string} should be true")]
fn ladder_field_true(world: &mut RpWorld, field: String) {
    let ladder = &last_rotator_result(world)["guiding_ladder"];
    assert_eq!(
        ladder[&field].as_bool(),
        Some(true),
        "ladder field '{field}' in {ladder}"
    );
}

#[then(expr = "the rotator result ladder field {string} should be false")]
fn ladder_field_false(world: &mut RpWorld, field: String) {
    let ladder = &last_rotator_result(world)["guiding_ladder"];
    assert_eq!(
        ladder[&field].as_bool(),
        Some(false),
        "ladder field '{field}' in {ladder}"
    );
}

#[then(expr = "the rotator result ladder field {string} should be {float} within {float}")]
fn ladder_field_number(world: &mut RpWorld, field: String, expected: f64, tolerance: f64) {
    let ladder = &last_rotator_result(world)["guiding_ladder"];
    let actual = ladder[&field]
        .as_f64()
        .unwrap_or_else(|| panic!("expected numeric ladder field '{field}' in {ladder}"));
    assert!(
        (actual - expected).abs() <= tolerance,
        "ladder field '{field}': expected {expected} ± {tolerance}, got {actual} in {ladder}"
    );
}

#[then("the rotator result should have no guiding ladder")]
fn ladder_absent(world: &mut RpWorld) {
    let result = last_rotator_result(world);
    assert!(
        result["guiding_ladder"].is_null(),
        "expected guiding_ladder to be null in {result}"
    );
}
