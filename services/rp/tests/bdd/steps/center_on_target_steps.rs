//! BDD step definitions for the `center_on_target` MCP tool.
//!
//! Shared steps live in `tool_steps.rs`:
//! - `the MCP client lists available tools`
//! - `the tool list should include {string}`
//! - `the tool call should return an error`
//! - `the error message should contain {string}`
//! - `the tool call should succeed` (in `cover_calibrator_steps.rs`)
//! - `an MCP client connected to rp`
//!
//! Shared steps live in `mount_steps.rs`:
//! - `the mount tracking is set to {word}`
//! - `the MCP client calls "sync_mount" with ra {string} dec {string}`
//! - `the MCP client calls "get_mount_position"`
//!
//! Shared steps live in `plate_solve_steps.rs`:
//! - `a stub plate solver returning a canned WCS`
//! - `a stub plate solver returning error code {string} with message {string}`
//! - `rp is running with a camera and a mount on the simulator`
//!
//! The FITS / sidecar inspection steps over the pinned data directory
//! live here:
//! - `{int} FITS files should exist in the pinned data directory`
//! - `every sidecar JSON in the pinned data directory should report binning {string}`
//! - `every sidecar JSON in the pinned data directory should contain an {string} section`
//!
//! `rp's data_directory is pinned to a fresh tempdir` is in
//! `document_http_api_steps.rs`.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{Map, Value};

use std::time::Duration;

use bdd_infra::rp_harness::{
    CameraConfig, CannedWcs, MountConfig, OmniSimHandle, OpticalTrainConfig, PlateSolverConfig,
    PlateSolverStub, StubBehavior, StubResponse,
};

use crate::steps::capture_gain_offset_steps::{add_simulated_camera, devices_config};
use crate::steps::document_http_api_steps::fetch_document;
use crate::steps::tool_steps::{
    add_camera, add_filter_wheel, ensure_mcp_client, ensure_omnisim, start_rp,
};
use crate::world::RpWorld;

// --- Given steps: stub variants unique to center_on_target ---

/// Multi-iteration scenarios need different solved coordinates per
/// solve call so the residual can decrease across iterations. The
/// stub walks the table top-to-bottom; once the queue is exhausted
/// it keeps returning the final entry (so a scenario can pin the
/// "convergent" WCS without counting exact iterations).
#[given("a stub plate solver returning these per-call WCS responses:")]
async fn stub_plate_solver_sequence(world: &mut RpWorld, step: &Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a data table of WCS responses");
    let mut responses = Vec::new();
    for row in table.rows.iter().skip(1) {
        assert_eq!(
            row.len(),
            2,
            "table row must have ra_center, dec_center: {row:?}"
        );
        responses.push(canned_wcs(&row[0], &row[1]));
    }
    start_sequence_stub(world, StubBehavior::wcs_sequence(responses)).await;
}

/// The per-call sequence with frames that do not solve among those
/// that do: a `response` of `wcs` answers with the row's center, any
/// other value is the wrapper error code the call answers with, its
/// center cells left empty.
#[given("a stub plate solver returning these per-call responses:")]
async fn stub_plate_solver_mixed_sequence(world: &mut RpWorld, step: &Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a data table of per-call responses");
    let mut responses = Vec::new();
    for row in table.rows.iter().skip(1) {
        assert_eq!(
            row.len(),
            3,
            "table row must have response, ra_center, dec_center: {row:?}"
        );
        let response = match row[0].as_str() {
            "wcs" => StubResponse::Wcs(canned_wcs(&row[1], &row[2])),
            code => StubResponse::Error {
                code: code.to_string(),
                message: stub_error_message(code).to_string(),
            },
        };
        responses.push(response);
    }
    start_sequence_stub(world, StubBehavior::Sequence(responses)).await;
}

/// The per-call sequence with each solution's pixel scale given, for a
/// rig whose frames record one and are held to it (rp.md § `plate_solve`
/// Contract, Scale check).
#[given("a stub plate solver returning these per-call solutions:")]
async fn stub_plate_solver_scaled_sequence(world: &mut RpWorld, step: &Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a data table of per-call solutions");
    let mut responses = Vec::new();
    for row in table.rows.iter().skip(1) {
        assert_eq!(
            row.len(),
            3,
            "table row must have ra_center, dec_center, pixel_scale_arcsec: {row:?}"
        );
        let pixel_scale_arcsec = row[2]
            .parse()
            .unwrap_or_else(|_| panic!("pixel_scale_arcsec must be f64, got {}", row[2]));
        responses.push(CannedWcs {
            pixel_scale_arcsec,
            ..canned_wcs(&row[0], &row[1])
        });
    }
    start_sequence_stub(world, StubBehavior::wcs_sequence(responses)).await;
}

fn canned_wcs(ra_center: &str, dec_center: &str) -> CannedWcs {
    CannedWcs {
        ra_center: ra_center
            .parse()
            .unwrap_or_else(|_| panic!("ra_center must be f64, got {ra_center}")),
        dec_center: dec_center
            .parse()
            .unwrap_or_else(|_| panic!("dec_center must be f64, got {dec_center}")),
        pixel_scale_arcsec: 1.05,
        rotation_deg: 12.3,
        solver: "stub-astap-1.0".to_string(),
        wcs_matrix: None,
    }
}

/// The message the wrapper sends with `code` (plate-solver.md § HTTP API).
fn stub_error_message(code: &str) -> &'static str {
    match code {
        "solve_failed" => "ASTAP exited with code 1",
        "solve_timeout" => "solve timed out (terminated)",
        other => panic!("no stub message for plate-solver error code {other:?}"),
    }
}

async fn start_sequence_stub(world: &mut RpWorld, behavior: StubBehavior) {
    let stub = PlateSolverStub::start(behavior).await;
    world.plate_solver = Some(PlateSolverConfig {
        url: stub.url.clone(),
        timeout: None,
        default_search_radius_deg: None,
    });
    world.plate_solver_stub = Some(stub);
}

// --- Given steps: where the target stands to the meridian ---

/// `SideOfPier` as Alpaca numbers pier West.
const PIER_WEST: f64 = 1.0;

/// Hold a right ascension at an hour angle whatever the time of day: the
/// simulated site moves in longitude, and its sidereal time with it.
#[given(
    expr = "the simulated sky holds right ascension {float} h {float} hour(s) past the meridian"
)]
async fn sky_holds_ra_past_the_meridian(world: &mut RpWorld, ra_hours: f64, hour_angle: f64) {
    hold_at_hour_angle(world, ra_hours, hour_angle).await;
}

/// A mount that tracked its target across the meridian. The slew, made
/// while the target is as far short of the meridian, lands on pier West;
/// the sync, made once the sky has moved, keeps that side and puts the
/// mount on the target.
#[given(
    expr = "the simulated mount is still on pier West for right ascension {float} h and declination {float}, {float} hour(s) past the meridian"
)]
async fn mount_on_pier_west_past_the_meridian(
    world: &mut RpWorld,
    ra_hours: f64,
    dec_degrees: f64,
    hour_angle: f64,
) {
    hold_at_hour_angle(world, ra_hours, -hour_angle).await;
    OmniSimHandle::set_telescope_tracking(true)
        .await
        .expect("failed to enable the simulated mount's tracking");
    OmniSimHandle::slew_telescope_to(ra_hours, dec_degrees, Duration::from_secs(60))
        .await
        .expect("failed to slew the simulated mount");
    hold_at_hour_angle(world, ra_hours, hour_angle).await;
    OmniSimHandle::sync_telescope_to(ra_hours, dec_degrees)
        .await
        .expect("failed to sync the simulated mount onto the target");
    let side = OmniSimHandle::get_telescope_side_of_pier()
        .await
        .expect("failed to read the simulated mount's side of pier");
    assert!(
        (side - PIER_WEST).abs() < f64::EPSILON,
        "expected the simulated mount on pier West (SideOfPier {PIER_WEST}), it reports {side}"
    );
}

/// Hold `ra_hours` at `hour_angle` hours, positive past the meridian. The
/// site the scenario began with goes back in the `after` hook.
async fn hold_at_hour_angle(world: &mut RpWorld, ra_hours: f64, hour_angle: f64) {
    ensure_omnisim(world).await;
    if world.original_telescope_site.is_none() {
        world.original_telescope_site = Some(
            OmniSimHandle::get_telescope_site()
                .await
                .expect("failed to read the simulated mount's site"),
        );
    }
    OmniSimHandle::hold_telescope_sky(ra_hours, hour_angle)
        .await
        .expect("failed to move the simulated mount's site");
}

// --- Given steps: equipment composition unique to center_on_target ---

/// The simulator's camera in train `main` with a focal length, so its
/// frames record a pixel scale, and the simulator's mount.
#[given(
    expr = "rp is running with a camera in a train of focal length {float} mm and a mount on the simulator"
)]
async fn rp_with_camera_in_a_train_and_mount(world: &mut RpWorld, focal_length_mm: f64) {
    ensure_omnisim(world).await;
    add_camera(world);
    world.mount = Some(MountConfig {
        alpaca_url: world.omnisim_url(),
        device_number: 0,
        settle_after_slew: None,
    });
    world.optical_trains.push(OpticalTrainConfig {
        id: "main".to_string(),
        purpose: None,
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        focal_length_mm: Some(focal_length_mm),
        default_position_angle_degrees: None,
        devices: vec!["main-cam".to_string()],
    });
    start_rp(world).await;
}

#[given("rp is running with an unreachable camera and a mount on the simulator")]
async fn rp_with_unreachable_camera_and_mount(world: &mut RpWorld) {
    ensure_omnisim(world).await;
    // Reserved port 1 is reliably unbound on Linux dev hosts /
    // CI runners.
    world.cameras.push(CameraConfig {
        id: "main-cam".to_string(),
        alpaca_url: "http://127.0.0.1:1".to_string(),
        device_number: 0,
        cooler_targets_c: Vec::new(),
    });
    let url = world.omnisim_url();
    world.mount = Some(MountConfig {
        alpaca_url: url,
        device_number: 0,
        settle_after_slew: None,
    });
    start_rp(world).await;
}

#[given("rp is running with a camera on the simulator and an unreachable mount")]
async fn rp_with_camera_and_unreachable_mount(world: &mut RpWorld) {
    ensure_omnisim(world).await;
    add_camera(world);
    world.mount = Some(MountConfig {
        alpaca_url: "http://127.0.0.1:1".to_string(),
        device_number: 0,
        settle_after_slew: None,
    });
    start_rp(world).await;
}

/// The train of `center_on_target_train_centering.feature`: the
/// simulator's filter wheel, then the simulated camera, which lists the
/// readout modes "Normal" and "High Gain" and keeps a gain and an offset,
/// with the simulator's mount, and the docstring as the train's
/// `centering` block.
#[given(
    expr = "rp is running with the simulated camera, a filter wheel and a mount on the simulator in train {string} centring with:"
)]
async fn rp_with_a_centring_train(world: &mut RpWorld, train_id: String, step: &Step) {
    let block = step
        .docstring
        .as_ref()
        .expect("step requires the train's centering block as a docstring");
    let centering: Value = serde_json::from_str(block)
        .unwrap_or_else(|e| panic!("the centering block is not JSON ({e}): {block}"));
    let mut config = devices_config();
    config.camera.readout_modes = vec!["Normal".to_string(), "High Gain".to_string()];
    add_simulated_camera(world, config).await;
    ensure_omnisim(world).await;
    add_filter_wheel(world);
    world.mount = Some(MountConfig {
        alpaca_url: world.omnisim_url(),
        device_number: 0,
        settle_after_slew: None,
    });
    world.optical_trains.push(OpticalTrainConfig {
        id: train_id.clone(),
        purpose: None,
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["main-fw".to_string(), "sim-cam".to_string()],
    });
    world.train_centering.push((train_id, centering));
    start_rp(world).await;
}

// --- When steps ---

/// The baseline call addressed to a train instead of a camera.
#[when(expr = "the MCP client calls center_on_target through train {string}")]
async fn mcp_call_center_on_target_through_train(world: &mut RpWorld, train_id: String) {
    let mut args = baseline_args();
    args.remove("camera_id");
    args.insert("train_id".into(), Value::String(train_id));
    call_center_on_target(world, args).await;
}

#[when(expr = "I fetch the document of center_on_target iterations[{int}]")]
async fn fetch_iteration_document(world: &mut RpWorld, index: usize) {
    let entry = recorded_iteration(world, index);
    let document_id = entry
        .get("document_id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("iteration {index} has no 'document_id': {entry:?}"))
        .to_string();
    fetch_document(world, &document_id).await;
}

#[when(
    expr = "the MCP client calls center_on_target with camera {string} ra {float} dec {float} duration {string} tolerance_arcsec {float} max_attempts {int}"
)]
async fn mcp_call_center_on_target_full(
    world: &mut RpWorld,
    camera_id: String,
    ra: f64,
    dec: f64,
    duration: String,
    tolerance_arcsec: f64,
    max_attempts: i64,
) {
    let mut args = baseline_args();
    args.insert("camera_id".into(), Value::String(camera_id));
    args.insert("ra".into(), serde_json::json!(ra));
    args.insert("dec".into(), serde_json::json!(dec));
    args.insert("duration".into(), Value::String(duration));
    args.insert(
        "tolerance_arcsec".into(),
        serde_json::json!(tolerance_arcsec),
    );
    args.insert("max_attempts".into(), serde_json::json!(max_attempts));
    call_center_on_target(world, args).await;
}

/// The baseline call with a binning bolted on: the numeric parameters
/// are the shared `baseline_args` values, so the step text carries only
/// what the scenario is about.
#[when(expr = "the MCP client calls center_on_target at binning {string}")]
async fn mcp_call_center_on_target_binned(world: &mut RpWorld, binning: String) {
    let mut args = baseline_args();
    args.insert("binning".into(), Value::String(binning));
    call_center_on_target(world, args).await;
}

#[when(expr = "the MCP client calls center_on_target omitting {string}")]
async fn mcp_call_center_on_target_omitting(world: &mut RpWorld, missing_param: String) {
    let mut args = baseline_args();
    args.remove(missing_param.as_str());
    call_center_on_target(world, args).await;
}

#[when(expr = "the MCP client calls center_on_target with override {string} set to {float}")]
async fn mcp_call_center_on_target_override(world: &mut RpWorld, field: String, value: f64) {
    let mut args = baseline_args();
    // Numeric outline: the integer-vs-float distinction matters for
    // serde — `max_attempts` is `usize`, the other fields are `f64`.
    // We dispatch on the field name so the JSON shape matches.
    let json_value = match field.as_str() {
        "max_attempts" => serde_json::json!(value as i64),
        _ => serde_json::json!(value),
    };
    args.insert(field, json_value);
    call_center_on_target(world, args).await;
}

// --- Then steps ---

#[then(expr = "the center_on_target result should report attempts {int}")]
fn center_on_target_attempts(world: &mut RpWorld, expected: i64) {
    let result = world
        .last_center_on_target_result
        .as_ref()
        .expect("no center_on_target result");
    let actual = result
        .get("attempts")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or_else(|| panic!("expected 'attempts' in result, got: {result:?}"));
    assert_eq!(actual, expected);
}

/// Reads the iterations of the last call, a success's result or the
/// structured content of its tool error alike.
#[then(expr = "the center_on_target iterations[{int}] action should be {string}")]
fn center_on_target_iteration_action(world: &mut RpWorld, index: usize, expected: String) {
    let entry = recorded_iteration(world, index);
    let actual = entry
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("iteration {index} has no 'action' field: {entry:?}"));
    assert_eq!(actual, expected);
}

#[then(expr = "the center_on_target iterations[{int}] error should contain {string}")]
fn center_on_target_iteration_error(world: &mut RpWorld, index: usize, needle: String) {
    let entry = recorded_iteration(world, index);
    let actual = entry
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("iteration {index} has no 'error' field: {entry:?}"));
    assert!(
        actual.contains(&needle),
        "expected iteration {index}'s error to contain '{needle}', got '{actual}'"
    );
}

#[then(expr = "the center_on_target error should carry {int} iteration(s)")]
fn center_on_target_error_iterations(world: &mut RpWorld, expected: usize) {
    let error = last_center_on_target_error(world);
    let content = world
        .last_center_on_target_error_content
        .as_ref()
        .unwrap_or_else(|| panic!("the tool error carries no structured content: {error}"));
    let iterations = content
        .get("iterations")
        .and_then(Value::as_array)
        .unwrap_or_else(|| {
            panic!("expected an 'iterations' array in the error's content, got: {content:?}")
        });
    assert_eq!(
        iterations.len(),
        expected,
        "expected {expected} iterations on the error, got: {iterations:?}"
    );
}

#[then("the center_on_target error should carry no iterations")]
fn center_on_target_error_carries_none(world: &mut RpWorld) {
    last_center_on_target_error(world);
    assert_eq!(
        world.last_center_on_target_error_content, None,
        "expected a tool error without structured content"
    );
}

#[then(expr = "the center_on_target result should contain {string}")]
fn center_on_target_result_field_present(world: &mut RpWorld, field: String) {
    let result = world
        .last_center_on_target_result
        .as_ref()
        .expect("no center_on_target result");
    assert!(
        result.get(&field).is_some(),
        "expected '{field}' in center_on_target result, got: {result:?}"
    );
}

/// Reads the wheel with `get_filter`, leaving the last tool result —
/// the call the scenario is about — as it was.
#[then(expr = "the filter wheel {string} should hold {string}")]
async fn filter_wheel_holds(world: &mut RpWorld, filter_wheel_id: String, expected: String) {
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "get_filter",
            serde_json::json!({ "filter_wheel_id": filter_wheel_id }),
        )
        .await
        .unwrap_or_else(|e| panic!("get_filter on {filter_wheel_id} failed: {e}"));
    let actual = result
        .get("filter_name")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("get_filter returned no 'filter_name': {result:?}"));
    assert_eq!(actual, expected, "the filter wheel {filter_wheel_id} holds");
}

#[then(expr = "the stub plate solver should have received {int} solve calls")]
async fn stub_solve_call_count(world: &mut RpWorld, expected: usize) {
    let stub = world
        .plate_solver_stub
        .as_ref()
        .expect("no plate solver stub registered for this scenario");
    let requests = stub.requests().await;
    assert_eq!(
        requests.len(),
        expected,
        "expected {} solve calls, got {}",
        expected,
        requests.len()
    );
}

#[then(expr = "the mount position should be approximately ra {float} dec {float}")]
fn mount_position_approx(world: &mut RpWorld, expected_ra: f64, expected_dec: f64) {
    let result = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .unwrap_or_else(|e| panic!("expected get_mount_position to succeed, got error: {e}"));
    let actual_ra = result
        .get("ra")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_else(|| panic!("expected 'ra' in mount position, got: {result:?}"));
    let actual_dec = result
        .get("dec")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_else(|| panic!("expected 'dec' in mount position, got: {result:?}"));
    // OmniSim's slew echo lands ~0.001° (~3.6 arcsec) off the
    // requested coordinates on both axes — the stale sidereal-time
    // offset `SLEW_ECHO_TOLERANCE` in mount_steps.rs absorbs
    // (testing.md §5.14). For the dec axis (degrees) the 0.01 cap here
    // gives ~10× slack over it; for the ra axis (hours) 0.01h = 0.15° =
    // ~540 arcsec, far above the ~0.001° / ~0.000067h offset but still
    // tight enough to distinguish the iter-1 sync-then-slew outcome
    // (≈ input ra/dec) from an iter-N solved position that lands
    // tens of arcsec — or hours, in our scenarios — away.
    assert!(
        (actual_ra - expected_ra).abs() < 0.01,
        "expected ra ≈ {expected_ra}, got {actual_ra}"
    );
    assert!(
        (actual_dec - expected_dec).abs() < 0.01,
        "expected dec ≈ {expected_dec}, got {actual_dec}"
    );
}

// --- Helpers ---

/// Entry `index` of the last call's iterations: the success result's,
/// else its tool error's structured content's.
fn recorded_iteration(world: &RpWorld, index: usize) -> &Value {
    let source = world
        .last_center_on_target_result
        .as_ref()
        .or(world.last_center_on_target_error_content.as_ref())
        .expect("no center_on_target result or error content");
    let iterations = source
        .get("iterations")
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("expected an 'iterations' array, got: {source:?}"));
    iterations.get(index).unwrap_or_else(|| {
        panic!(
            "iterations has only {} entries, asked for index {}",
            iterations.len(),
            index
        )
    })
}

/// The last call's tool error message; panics if the call succeeded.
fn last_center_on_target_error(world: &RpWorld) -> &str {
    match world.last_tool_result.as_ref().expect("no tool result") {
        Ok(v) => panic!("expected center_on_target to fail, got: {v:?}"),
        Err(e) => e,
    }
}

/// Baseline arg map representing a "valid" `center_on_target` call.
/// Individual scenarios mutate this baseline (insert override / remove
/// field) before dispatching, so that the missing-parameter and
/// numeric-range scenarios can each carve out exactly one field
/// without re-stating the whole arg list. The baseline targets the
/// canned WCS response (`10.6848°`, `41.269°`) so it converges on
/// iteration 1 of a happy-path scenario.
fn baseline_args() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("camera_id".into(), Value::String("main-cam".into()));
    // 0.7123 hours × 15 = 10.6845° — within the canned WCS's
    // 10.6848° response so a default-baseline call converges
    // immediately when reused for the missing-parameter Outline
    // (where each row drops one field; the rest must be valid so the
    // body validator reaches the missing-field check rather than
    // tripping a numeric-range check first).
    m.insert("ra".into(), serde_json::json!(0.7123_f64));
    m.insert("dec".into(), serde_json::json!(41.269_f64));
    m.insert("duration".into(), Value::String("100ms".into()));
    m.insert("tolerance_arcsec".into(), serde_json::json!(60.0_f64));
    m.insert("max_attempts".into(), serde_json::json!(5_i64));
    m
}

async fn call_center_on_target(world: &mut RpWorld, args: Map<String, Value>) {
    ensure_mcp_client(world).await;
    let (result, error_content) = world
        .mcp()
        .call_tool_with_error_content("center_on_target", Value::Object(args))
        .await;
    world.last_center_on_target_result = result.as_ref().ok().cloned();
    world.last_center_on_target_error_content = error_content;
    world.last_tool_result = Some(result);
}

// --- FITS / sidecar inspection over the pinned data directory ---

#[then(expr = "{int} FITS files should exist in the pinned data directory")]
async fn fits_files_in_pinned_dir(world: &mut RpWorld, expected: usize) {
    let dir = world
        .pinned_data_directory
        .as_ref()
        .expect("data_directory not pinned — add the 'pinned to a fresh tempdir' step");
    let count = count_extension(dir, "fits").await;
    assert_eq!(
        count, expected,
        "expected {expected} FITS files in {dir}, found {count}"
    );
}

#[then(expr = "every sidecar JSON in the pinned data directory should report binning {string}")]
async fn every_sidecar_reports_binning(world: &mut RpWorld, expected: String) {
    let dir = world
        .pinned_data_directory
        .as_ref()
        .expect("data_directory not pinned");
    let sidecars = read_sidecars(dir).await;
    assert!(
        !sidecars.is_empty(),
        "no .json sidecars in {dir} — sweep did not run"
    );
    for (path, body) in &sidecars {
        let binning = body
            .get("binning")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("sidecar {} has no binning, body: {body:?}", path.display()));
        assert_eq!(
            binning,
            expected,
            "sidecar {} was captured at the wrong binning",
            path.display()
        );
    }
}

#[then(expr = "every sidecar JSON in the pinned data directory should contain an {string} section")]
async fn every_sidecar_has_section(world: &mut RpWorld, section_name: String) {
    let dir = world
        .pinned_data_directory
        .as_ref()
        .expect("data_directory not pinned");
    let sidecars = read_sidecars(dir).await;
    assert!(
        !sidecars.is_empty(),
        "no .json sidecars in {dir} — sweep did not run"
    );
    for (path, body) in &sidecars {
        let sections = body.get("sections").unwrap_or_else(|| {
            panic!(
                "sidecar {} has no 'sections' field, body: {body:?}",
                path.display()
            )
        });
        assert!(
            sections.get(&section_name).is_some(),
            "sidecar {} missing '{section_name}' section, sections: {sections:?}",
            path.display()
        );
    }
}

async fn count_extension(dir: &str, ext: &str) -> usize {
    let mut entries = tokio::fs::read_dir(dir)
        .await
        .unwrap_or_else(|e| panic!("failed to read pinned data directory {dir:?}: {e}"));
    let mut count = 0usize;
    while let Some(entry) = entries.next_entry().await.expect("read_dir entry") {
        if entry.path().extension().and_then(|s| s.to_str()) == Some(ext) {
            count += 1;
        }
    }
    count
}

async fn read_sidecars(dir: &str) -> Vec<(std::path::PathBuf, Value)> {
    let mut entries = tokio::fs::read_dir(dir)
        .await
        .unwrap_or_else(|e| panic!("failed to read pinned data directory {dir:?}: {e}"));
    let mut out = Vec::new();
    while let Some(entry) = entries.next_entry().await.expect("read_dir entry") {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let bytes = tokio::fs::read(&path)
            .await
            .unwrap_or_else(|e| panic!("failed to read sidecar {}: {e}", path.display()));
        let body: Value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|e| panic!("failed to parse sidecar {}: {e}", path.display()));
        out.push((path, body));
    }
    out
}
