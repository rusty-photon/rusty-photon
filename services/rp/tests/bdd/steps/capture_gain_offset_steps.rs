//! BDD step definitions for `capture`'s `gain` and `offset` parameters
//! (`capture_gain_offset.feature`, rp.md § Capture Tool Details, "Gain
//! and offset"). The camera that keeps a gain and an offset is
//! `guide-simulator-alpaca`'s, in rp's roster as a plain camera: no
//! guiding train and no guider.

use bdd_infra::rp_harness::CameraConfig;
use cucumber::{given, then, when};
use guide_simulator::CameraConfig as SimCameraConfig;
use guide_simulator::SimConfig;
use guide_simulator_alpaca::{DevicesConfig, SimDevices};

use crate::steps::capture_binning_steps::call_capture;
use crate::steps::tool_steps::start_rp;
use crate::world::RpWorld;

/// The simulated camera's roster id.
const SIM_CAMERA_ID: &str = "sim-cam";

/// A small frame, so that each capture renders and downloads quickly.
pub fn devices_config() -> DevicesConfig {
    DevicesConfig {
        sim: SimConfig {
            camera: SimCameraConfig {
                width: 160,
                height: 120,
                ..SimCameraConfig::default()
            },
            ..SimConfig::default()
        },
        ..DevicesConfig::default()
    }
}

/// The simulated devices the scenario started; panics in a scenario
/// that started none.
pub const fn sim_devices(world: &RpWorld) -> &SimDevices {
    world
        .sim_devices
        .as_ref()
        .expect("the scenario runs no simulated camera")
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given("rp is running with the simulated camera")]
async fn rp_with_the_simulated_camera(world: &mut RpWorld) {
    add_the_simulated_camera(world).await;
    start_rp(world).await;
}

/// Start the simulated devices and put their camera in rp's roster as
/// `sim-cam`. rp is not started.
pub async fn add_the_simulated_camera(world: &mut RpWorld) {
    add_simulated_camera(world, devices_config()).await;
}

/// Start the simulated devices `config` describes and put their camera in
/// rp's roster as `sim-cam`. rp is not started.
pub async fn add_simulated_camera(world: &mut RpWorld, config: DevicesConfig) {
    let sim = SimDevices::start(config)
        .await
        .expect("start the simulated devices");
    world.cameras.push(CameraConfig {
        id: SIM_CAMERA_ID.to_string(),
        alpaca_url: sim.camera_url(),
        device_number: 0,
        cooler_targets_c: Vec::new(),
    });
    world.sim_devices = Some(sim);
}

#[given(
    expr = "the MCP client has captured with camera {string} for {int} ms at gain {int} and offset {int}"
)]
async fn captured_at_gain_and_offset(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: i32,
    gain: i32,
    offset: i32,
) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "gain": gain,
            "offset": offset,
        }),
    )
    .await;
    let result = world.last_tool_result.as_ref().expect("no capture result");
    assert!(
        result.is_ok(),
        "the arranging capture at gain {gain} and offset {offset} failed: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(
    expr = "the MCP client calls \"capture\" with camera {string} for {int} ms at gain {int} and offset {int}"
)]
async fn mcp_call_capture_gain_offset(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: i32,
    gain: i32,
    offset: i32,
) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "gain": gain,
            "offset": offset,
        }),
    )
    .await;
}

#[when(expr = "the MCP client calls \"capture\" with camera {string} for {int} ms at gain {int}")]
async fn mcp_call_capture_gain(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: i32,
    gain: i32,
) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "gain": gain,
        }),
    )
    .await;
}

#[when(expr = "the MCP client calls \"capture\" with camera {string} for {int} ms at offset {int}")]
async fn mcp_call_capture_offset(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: i32,
    offset: i32,
) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "offset": offset,
        }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(
    expr = "the simulated camera's last exposure should have been at gain {int} and offset {int}"
)]
fn last_exposure_at(world: &mut RpWorld, gain: i32, offset: i32) {
    let exposures = sim_devices(world).exposures();
    let last = exposures
        .last()
        .expect("the simulated camera started no exposure");
    assert_eq!(
        (last.gain, last.offset),
        (gain, offset),
        "the simulated camera exposed at gain {} and offset {}",
        last.gain,
        last.offset
    );
}

#[then("the simulated camera should have started no exposure")]
fn no_exposure_started(world: &mut RpWorld) {
    let exposures = sim_devices(world).exposures();
    assert!(
        exposures.is_empty(),
        "the simulated camera started {} exposures",
        exposures.len()
    );
}
