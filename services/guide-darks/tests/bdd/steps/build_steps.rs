//! BDD step definitions for the darks tools served through rp
//! (`build_guide_darks.feature`).
//!
//! The simulated camera and mount are served in the test process. The
//! scenarios spawn, in this order: `OmniSim` (the cover calibrator, the
//! safety monitor and the imaging camera), the guider on the simulated
//! devices, guide-darks (started before rp, which dials it at startup),
//! and rp with the provider registered, on a port picked in advance,
//! since the provider's config names rp's MCP URL before rp exists. The
//! tools are called through rp's proxy with the harness MCP client, as an
//! operator's client would.

use std::time::{Duration, Instant};

use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{
    start_rp, write_temp_config_file, CameraConfig, CoverCalibratorConfig, GuiderConfig,
    McpTestClient, MountConfig, OmniSimHandle, OpticalTrainConfig, RpConfigBuilder,
    SafetyMonitorConfig,
};
use bdd_infra::ServiceHandle;
use cucumber::{given, then, when};
use guide_simulator::{
    CameraConfig as SimCameraConfig, Seeing, SimConfig, SkyConfig, SkyOffset, Star, StarField,
};
use guide_simulator_alpaca::{Device, DevicesConfig, SimDevices};
use serde_json::{json, Value};

use crate::world::{http, provider_config, GuideDarksWorld, WAIT_BUDGET};

/// The registration name rp knows the provider by.
const PROVIDER_NAME: &str = "guide-darks";

/// The tools the provider offers; the registration ungates both
/// (docs/services/guide-darks.md § Registration in rp).
const PROVIDER_TOOLS: [&str; 2] = ["build_guide_darks", "get_guide_darks"];

/// The rp tools the provider calls: the registration's `requires_tools`.
const REQUIRED_RP_TOOLS: [&str; 10] = [
    "get_train_info",
    "get_camera_info",
    "get_cover_state",
    "close_cover",
    "open_cover",
    "calibrator_off",
    "capture",
    "acquire_train_lease",
    "renew_train_lease",
    "release_train_lease",
];

/// Alpaca `CalibratorState` values (ASCOM `CalibratorStatus`).
const CALIBRATOR_OFF: i64 = 1;
/// Alpaca `CoverState` values (ASCOM `CoverStatus`).
const COVER_CLOSED: i64 = 1;
const COVER_OPEN: i64 = 3;

/// The simulated sky's seeing, as a full width at half maximum: three
/// pixels at the simulated 2″ a pixel.
const SEEING_ARCSEC: f64 = 6.0;

/// The stars of the simulated sky, in arcseconds east and north of the
/// frame's centre: at 2″ a pixel they lie at least 60 pixels apart and
/// well inside every edge of the 320 × 240 frame.
const STARS: [(f64, f64); 3] = [(0.0, 0.0), (-120.0, -60.0), (120.0, 60.0)];
const STAR_E_PER_S: f64 = 50_000.0;

/// The focal length the guider's configuration gives: with the simulated
/// camera's 2 µm pixels, 2″ a pixel.
const FOCAL_LENGTH_MM: f64 = 206.265;

// ---------------------------------------------------------------------------
// Given steps: the rig
// ---------------------------------------------------------------------------

/// A 320 × 240 camera of 2 µm pixels with `hot_pixels` hot pixels under a
/// sky of three stars, and a mount that guides at the sidereal rate, both
/// connected.
#[given(expr = "the simulated camera and mount, the camera with {int} hot pixels")]
async fn simulated_devices(world: &mut GuideDarksWorld, hot_pixels: usize) {
    let mut sim = SimConfig {
        camera: SimCameraConfig {
            width: 320,
            height: 240,
            hot_pixels,
            ..SimCameraConfig::default()
        },
        sky: SkyConfig {
            seeing: Seeing {
                fwhm_arcsec: SEEING_ARCSEC,
                ..SkyConfig::default().seeing
            },
            stars: StarField::Listed(
                STARS
                    .iter()
                    .map(|&(east, north)| Star {
                        position: SkyOffset { east, north },
                        e_per_s: STAR_E_PER_S,
                    })
                    .collect(),
            ),
            ..SkyConfig::default()
        },
        ..SimConfig::default()
    };
    sim.mount.guide_rate_ra = 1.0;
    sim.mount.guide_rate_dec = 1.0;
    let devices = SimDevices::start(DevicesConfig {
        sim,
        ..DevicesConfig::default()
    })
    .await
    .expect("start the simulated camera and mount");
    devices.set_connected(Device::Camera, true);
    devices.set_connected(Device::Mount, true);
    world.sim = Some(devices);
}

#[given("a running Alpaca simulator")]
async fn running_alpaca_simulator(world: &mut GuideDarksWorld) {
    if world.omnisim.is_none() {
        world.omnisim = Some(OmniSimHandle::start().await);
    }
}

#[given(expr = "the cover starts {word}")]
async fn cover_starts(_world: &mut GuideDarksWorld, state: String) {
    OmniSimHandle::set_cover_closed(state == "closed")
        .await
        .unwrap_or_else(|e| panic!("failed to preset the cover {state}: {e}"));
}

#[given(
    expr = "the guider's configuration sets the camera's gain to {int} and its offset to {int}"
)]
fn guider_gain_and_offset(world: &mut GuideDarksWorld, gain: i32, offset: i32) {
    world.guider_camera.insert("gain".to_owned(), json!(gain));
    world
        .guider_camera
        .insert("offset".to_owned(), json!(offset));
}

/// The guider on the simulated camera and mount, exposing for 200 ms,
/// once it has read the camera's sensor type and `UniqueID`. Its loop
/// outlasts frames that fail while a dark of rp's is still exposing on
/// the camera, as when a scenario starts the loop in the middle of a
/// build.
#[given("a guider on the simulated camera and mount")]
async fn guider_on_the_simulated_devices(world: &mut GuideDarksWorld) {
    let scratch = bdd_infra::scratch::new_dir("guide-darks-guider-")
        .expect("create the guider's scratch dir");
    let mut camera = json!({ "exposure": "200ms", "max_frame_failures": 50 });
    for (key, value) in &world.guider_camera {
        camera[key] = value.clone();
    }
    let config = json!({
        "server": { "port": 0, "bind_address": "127.0.0.1" },
        "state_dir": scratch.path().join("state"),
        "devices": {
            "camera": { "alpaca_url": world.sim().camera_url() },
            "mount": { "alpaca_url": world.sim().mount_url() },
            "poll_interval": "100ms"
        },
        "camera": camera,
        "mount": { "pulse_timeout": "10s" },
        "optics": { "focal_length_mm": FOCAL_LENGTH_MM }
    });
    let path = scratch.path().join("guider.json");
    std::fs::write(&path, config.to_string()).expect("write the guider's config");
    world.guider = Some(ServiceHandle::start("guider", &path.to_string_lossy()).await);
    world.guider_scratch = Some(scratch);
    world
        .wait_for_guider(
            "/api/v1/devices",
            "the camera's sensor type and UniqueID",
            |body| {
                !body["camera"]["sensor_type"].is_null() && !body["camera"]["unique_id"].is_null()
            },
        )
        .await;
}

/// What rp's roster and trains hold beyond the simulated mount and the
/// guider.
#[derive(Clone, Copy)]
struct Rig {
    /// The guiding train's camera is the simulator's (`OmniSim`'s), not
    /// the simulated camera the guider guides on.
    guide_camera_on_omnisim: bool,
    /// The cover calibrator is first in the guiding train.
    cover: bool,
    /// An imaging train `main` on the simulator's camera.
    imaging_train: bool,
    /// A safety monitor on the simulator.
    safety_monitor: bool,
}

const RIG: Rig = Rig {
    guide_camera_on_omnisim: false,
    cover: true,
    imaging_train: false,
    safety_monitor: false,
};

#[given(
    "rp is running with the simulated camera in a guiding train behind the cover calibrator and guide-darks registered"
)]
async fn rp_with_the_guiding_train(world: &mut GuideDarksWorld) {
    start_provider_then_rp(world, RIG).await;
}

#[given("rp is running with the simulated camera in a guiding train of its own and guide-darks registered")]
async fn rp_with_a_coverless_guiding_train(world: &mut GuideDarksWorld) {
    start_provider_then_rp(
        world,
        Rig {
            cover: false,
            ..RIG
        },
    )
    .await;
}

#[given(
    "rp is running with the simulated camera in a guiding train behind the cover calibrator, an imaging train on the simulator's camera and guide-darks registered"
)]
async fn rp_with_an_imaging_train(world: &mut GuideDarksWorld) {
    start_provider_then_rp(
        world,
        Rig {
            imaging_train: true,
            ..RIG
        },
    )
    .await;
}

#[given(
    "rp is running with the simulator's camera in a guiding train behind the cover calibrator and guide-darks registered"
)]
async fn rp_with_another_guide_camera(world: &mut GuideDarksWorld) {
    start_provider_then_rp(
        world,
        Rig {
            guide_camera_on_omnisim: true,
            ..RIG
        },
    )
    .await;
}

#[given(
    "rp is running with the simulated camera in a guiding train behind the cover calibrator, a safety monitor and guide-darks registered"
)]
async fn rp_with_a_safety_monitor(world: &mut GuideDarksWorld) {
    OmniSimHandle::set_safety_monitor_is_safe(true)
        .await
        .expect("failed to preset the safety monitor safe");
    start_provider_then_rp(
        world,
        Rig {
            safety_monitor: true,
            ..RIG
        },
    )
    .await;
}

/// The simulated camera takes no light, as behind the closed cover.
#[given("the simulated camera is covered")]
fn camera_covered(world: &mut GuideDarksWorld) {
    world.sim().set_covered(true);
}

#[given("the guider is looping")]
async fn guider_is_looping(world: &mut GuideDarksWorld) {
    ask_guider_to_loop(world).await;
    world
        .wait_for_guider("/api/v1/guiding/stats", "the state looping", |stats| {
            stats["state"] == "looping"
        })
        .await;
}

// ---------------------------------------------------------------------------
// When steps
// ---------------------------------------------------------------------------

#[when(regex = r#"^the MCP client calls "([^"]+)" with (.+)$"#)]
async fn call_tool(world: &mut GuideDarksWorld, tool: String, arguments: String) {
    let args: Value = serde_json::from_str(&arguments).expect("arguments must be JSON");
    let args = world.with_held_lease(args);
    world.last_tool_result = Some(world.mcp().call_tool(&tool, args).await);
}

#[when("the MCP client lists available tools")]
async fn list_tools(world: &mut GuideDarksWorld) {
    let tools = world
        .mcp()
        .list_tools()
        .await
        .unwrap_or_else(|e| panic!("tools/list failed: {e}"));
    world.last_tool_list = Some(tools);
}

#[when(regex = r#"^a second MCP client starts "([^"]+)" with (.+) in the background$"#)]
fn start_tool_in_background(world: &mut GuideDarksWorld, tool: String, arguments: String) {
    let args: Value = serde_json::from_str(&arguments).expect("arguments must be JSON");
    let args = world.with_held_lease(args);
    let url = world.rp_mcp_url();
    let tool_name = tool.clone();
    let handle = tokio::spawn(async move {
        let client = McpTestClient::connect(&url).await?;
        client.call_tool(&tool_name, args).await
    });
    world.background_calls.push((tool, handle));
}

/// The background call's answer becomes the scenario's last tool result.
#[when("the background build answers")]
async fn background_build_answers(world: &mut GuideDarksWorld) {
    let (tool, handle) = world
        .background_calls
        .pop()
        .expect("no background call was started in this scenario");
    let outcome = tokio::time::timeout(Duration::from_secs(180), handle)
        .await
        .unwrap_or_else(|_| panic!("{tool} did not answer within 180 s"))
        .unwrap_or_else(|e| panic!("{tool}'s task failed: {e}"));
    world.last_tool_result = Some(outcome);
}

/// Drop the most recently started background client mid-call. Aborting
/// the task drops its `McpTestClient`, which drops the HTTP request still
/// waiting on its response; rp's transport cancels the in-flight proxied
/// call when that connection goes away, and forwards
/// `notifications/cancelled` to the provider.
#[when("the second MCP client disconnects")]
async fn second_client_disconnects(world: &mut GuideDarksWorld) {
    let (_tool, handle) = world
        .background_calls
        .pop()
        .expect("no background call was started in this scenario");
    handle.abort();
    let _ = handle.await;
}

#[when(expr = "the guider's library holds a master of {string}")]
async fn library_holds(world: &mut GuideDarksWorld, exposure: String) {
    world
        .wait_for_guider(
            "/api/v1/darks",
            &format!("a master of {exposure}"),
            |library| exposures(library).contains(&exposure),
        )
        .await;
}

#[when("a client asks the guider to loop")]
async fn client_asks_to_loop(world: &mut GuideDarksWorld) {
    ask_guider_to_loop(world).await;
}

#[when("the simulated camera is uncovered")]
fn camera_uncovered(world: &mut GuideDarksWorld) {
    world.sim().set_covered(false);
}

#[when("the safety monitor reports unsafe")]
async fn safety_monitor_unsafe(_world: &mut GuideDarksWorld) {
    OmniSimHandle::set_safety_monitor_is_safe(false)
        .await
        .expect("failed to flip the safety monitor unsafe");
}

/// Poll `get_safety_status` until `overall` reads `expected`: rp's
/// enforcer has seen the flip.
#[when(expr = "the safety status reports overall {string} within {int} seconds")]
async fn safety_status_reports_overall(
    world: &mut GuideDarksWorld,
    expected: String,
    seconds: u64,
) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let status = read_safety_status(world).await;
        if status["overall"] == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "safety status never reported overall {expected:?} within {seconds}s; last: {status}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ---------------------------------------------------------------------------
// Then steps: the tool result
// ---------------------------------------------------------------------------

#[then("the tool call should succeed")]
fn tool_call_succeeds(world: &mut GuideDarksWorld) {
    if let Err(message) = world.last_result() {
        panic!("the tool call failed: {message}");
    }
}

#[then(expr = "the error message should be {string}")]
fn error_message_is(world: &mut GuideDarksWorld, expected: String) {
    assert_eq!(error_message(world), expected);
}

#[then(expr = "the error message should start with {string}")]
fn error_message_starts_with(world: &mut GuideDarksWorld, expected: String) {
    let message = error_message(world);
    assert!(
        message.starts_with(&expected),
        "error message {message:?} does not start with {expected:?}"
    );
}

#[then(expr = "the error message should contain {string}")]
fn error_message_contains(world: &mut GuideDarksWorld, expected: String) {
    let message = error_message(world);
    assert!(
        message.contains(&expected),
        "error message {message:?} does not contain {expected:?}"
    );
}

#[then(expr = "the tool result {string} should be {string}")]
fn tool_result_string(world: &mut GuideDarksWorld, pointer: String, expected: String) {
    let value = result_at(world, &pointer);
    assert_eq!(
        value.as_str(),
        Some(expected.as_str()),
        "{pointer}: {value}"
    );
}

#[then(regex = r#"^the tool result "([^"]+)" should be the JSON (.+)$"#)]
fn tool_result_json(world: &mut GuideDarksWorld, pointer: String, expected: String) {
    let expected: Value = serde_json::from_str(&expected).expect("the expected value must be JSON");
    assert_eq!(result_at(world, &pointer), expected, "{pointer}");
}

#[then(expr = "the tool result {string} should contain {string}")]
fn tool_result_contains(world: &mut GuideDarksWorld, pointer: String, needle: String) {
    let value = result_at(world, &pointer);
    let text = value
        .as_str()
        .unwrap_or_else(|| panic!("{pointer} is not a string: {value}"));
    assert!(
        text.contains(&needle),
        "{pointer} {text:?} does not contain {needle:?}"
    );
}

#[then(expr = "the tool result {string} should contain an entry mentioning {string}")]
fn tool_result_list_mentions(world: &mut GuideDarksWorld, pointer: String, needle: String) {
    let value = result_at(world, &pointer);
    let list = value
        .as_array()
        .unwrap_or_else(|| panic!("{pointer} is not a list: {value}"));
    assert!(
        list.iter()
            .any(|entry| entry.as_str().is_some_and(|s| s.contains(&needle))),
        "no entry of {pointer} mentions {needle:?}: {value}"
    );
}

/// `built` holds a master of each named exposure, in that order, each of
/// `frames` darks whose documents it lists.
#[then(regex = r"^the build should have built masters of (.+), each of (\d+) darks$")]
fn built_masters(world: &mut GuideDarksWorld, names: String, frames: u64) {
    let expected = quoted(&names);
    let built = result_at(world, "/built");
    let built = built
        .as_array()
        .unwrap_or_else(|| panic!("built is not a list: {built}"));
    let exposures: Vec<String> = built
        .iter()
        .map(|master| master["exposure"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(exposures, expected, "the masters built: {built:?}");
    for master in built {
        assert_eq!(master["frames"], frames, "{master}");
        let documents = master["documents"].as_array().expect("documents");
        assert_eq!(documents.len() as u64, frames, "{master}");
        assert!(
            master["noise_adu"].as_f64().unwrap_or_default() > 0.0,
            "{master}"
        );
        assert!(master["defects"].is_u64(), "{master}");
    }
}

/// The result of `get_guide_darks` lists a master of each named exposure,
/// shortest first.
#[then(regex = r"^the tool result should list masters of (.+)$")]
fn result_lists_masters(world: &mut GuideDarksWorld, names: String) {
    let library = world
        .last_result()
        .as_ref()
        .unwrap_or_else(|e| panic!("the tool call failed: {e}"))
        .clone();
    assert_eq!(exposures(&library), quoted(&names), "{library}");
}

#[then(expr = "the tool list should include {string}")]
fn tool_list_includes(world: &mut GuideDarksWorld, tool: String) {
    let tools = world
        .last_tool_list
        .as_ref()
        .expect("no tool list was fetched in this scenario");
    assert!(tools.contains(&tool), "tool list lacks {tool}: {tools:?}");
}

#[then(expr = "the safety status should not list {string} as gated")]
async fn safety_status_does_not_list_gated(world: &mut GuideDarksWorld, tool: String) {
    let status = read_safety_status(world).await;
    let gated = status["gated"]
        .as_array()
        .unwrap_or_else(|| panic!("no gated array in {status}"));
    assert!(
        !gated.iter().any(|t| t == &tool),
        "{tool} is in the gated list: {status}"
    );
}

// ---------------------------------------------------------------------------
// Then steps: the rig
// ---------------------------------------------------------------------------

#[then(expr = "the cover should be {word}")]
async fn cover_should_be(_world: &mut GuideDarksWorld, expected: String) {
    let target = if expected == "closed" {
        COVER_CLOSED
    } else {
        COVER_OPEN
    };
    let state = OmniSimHandle::cover_state()
        .await
        .expect("failed to read the simulator's cover state");
    assert_eq!(
        state, target,
        "expected the cover to be {expected} (CoverState {target}), got CoverState {state}"
    );
}

#[then(expr = "the cover should be open within {int} seconds")]
async fn cover_open_within(_world: &mut GuideDarksWorld, seconds: u64) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let state = OmniSimHandle::cover_state()
            .await
            .expect("failed to read the simulator's cover state");
        if state == COVER_OPEN {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the cover did not open within {seconds}s (last CoverState {state})"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[then("the calibrator panel should be off")]
async fn calibrator_panel_off(_world: &mut GuideDarksWorld) {
    let state = OmniSimHandle::calibrator_state()
        .await
        .expect("failed to read the simulator's calibrator state");
    assert_eq!(
        state, CALIBRATOR_OFF,
        "expected the panel off (CalibratorState {CALIBRATOR_OFF}), got CalibratorState {state}"
    );
}

#[then(expr = "the simulated camera should have taken {int} exposures, each at binning {int}")]
fn camera_took_exposures(world: &mut GuideDarksWorld, count: usize, binning: u8) {
    let exposures = world.sim().exposures();
    assert_eq!(exposures.len(), count, "{exposures:?}");
    assert!(
        exposures.iter().all(|exposure| exposure.bin == binning),
        "{exposures:?}"
    );
}

#[then("the simulated camera should have taken no exposure")]
fn camera_took_no_exposure(world: &mut GuideDarksWorld) {
    let exposures = world.sim().exposures();
    assert!(
        exposures.is_empty(),
        "the simulated camera exposed: {exposures:?}"
    );
}

#[then("the guider's library should hold no master")]
async fn library_holds_none(world: &mut GuideDarksWorld) {
    let library = world.guider_read("/api/v1/darks").await;
    assert!(exposures(&library).is_empty(), "{library}");
}

#[then(expr = "the guider's library should hold the master of {string} alone")]
async fn library_holds_alone(world: &mut GuideDarksWorld, exposure: String) {
    let library = world.guider_read("/api/v1/darks").await;
    assert_eq!(exposures(&library), [exposure], "{library}");
}

#[then(
    expr = "the guider's master of {string} should hold each hot pixel of the simulated camera among its defects"
)]
async fn master_holds_hot_pixels(world: &mut GuideDarksWorld, exposure: String) {
    let master = world
        .guider_read(&format!("/api/v1/darks/{exposure}"))
        .await;
    let defects = master["defect_pixels"]
        .as_array()
        .unwrap_or_else(|| panic!("no defect_pixels in {master}"));
    let hot = world.sim().hot_pixels();
    assert!(!hot.is_empty(), "the simulated camera has no hot pixel");
    for (row, col) in hot {
        assert!(
            defects.contains(&json!([col, row])),
            "the hot pixel at x {col}, y {row} is no defect of {defects:?}"
        );
    }
}

#[then(expr = "the guider's stats should report the master of {string} in use")]
async fn stats_report_in_use(world: &mut GuideDarksWorld, exposure: String) {
    world
        .wait_for_guider(
            "/api/v1/guiding/stats",
            &format!("the master of {exposure} in use"),
            |stats| stats["dark"]["exposure"] == exposure.as_str(),
        )
        .await;
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Start guide-darks, then rp with it registered, with the simulated mount
/// and the guider in rp's config and the guiding train `guide`. rp's relay
/// starts first (testing.md §5.1) so the provider's config can name rp's
/// MCP URL before rp exists.
async fn start_provider_then_rp(world: &mut GuideDarksWorld, rig: Rig) {
    let relay = RestartRelay::start().await;
    let config = provider_config(&format!("{}/mcp", relay.base_url()), &world.guider_url());
    let config_path = write_temp_config_file("guide-darks-config", &config).await;
    let provider = ServiceHandle::start(env!("CARGO_PKG_NAME"), &config_path).await;
    let provider_url = provider.base_url();
    world.provider = Some(provider);

    let omnisim = world.omnisim_url();
    let mut builder = RpConfigBuilder::new();
    builder.with_mount(MountConfig {
        alpaca_url: world.sim().mount_url(),
        device_number: 0,
        settle_after_slew: None,
    });
    builder.with_guider(GuiderConfig::url_only(world.guider_url()));
    let guide_camera = if rig.guide_camera_on_omnisim {
        omnisim.clone()
    } else {
        world.sim().camera_url()
    };
    builder.add_camera(CameraConfig {
        id: "guide-cam".to_owned(),
        alpaca_url: guide_camera,
        device_number: 0,
        cooler_targets_c: Vec::new(),
    });
    let mut devices = Vec::new();
    if rig.cover {
        builder.add_cover_calibrator(CoverCalibratorConfig {
            id: "flat-panel".to_owned(),
            alpaca_url: omnisim.clone(),
            device_number: 0,
            // OmniSim's cover sweep is seconds long; rp's 3 s default
            // poll would bound every state read by it.
            poll_interval: Some(Duration::from_millis(100)),
        });
        devices.push("flat-panel".to_owned());
    }
    devices.push("guide-cam".to_owned());
    builder.add_optical_train(train("guide", "guiding", devices));
    if rig.imaging_train {
        builder.add_camera(CameraConfig {
            id: "main-cam".to_owned(),
            alpaca_url: omnisim.clone(),
            device_number: 0,
            cooler_targets_c: Vec::new(),
        });
        builder.add_optical_train(train("main", "imaging", vec!["main-cam".to_owned()]));
    }
    if rig.safety_monitor {
        builder.add_safety_monitor(SafetyMonitorConfig {
            id: "weather-watcher".to_owned(),
            alpaca_url: omnisim,
            device_number: 0,
        });
        builder.with_safety_poll_interval(Duration::from_millis(250));
    }
    let gate: serde_json::Map<String, Value> = PROVIDER_TOOLS
        .iter()
        .map(|tool| ((*tool).to_owned(), Value::String("none".to_owned())))
        .collect();
    builder.add_plugin(json!({
        "name": PROVIDER_NAME,
        "type": "tool_provider",
        "mcp_server_url": format!("{provider_url}/mcp"),
        "gate": gate,
        "requires_tools": REQUIRED_RP_TOOLS,
    }));
    // A dark is filed under rp's `directory_pattern`, whose default
    // renders `{night_date}` from the site's local night.
    builder.with_site(47.6062, -122.3321);

    let mut rp_config = builder.build();
    // The simulated camera has no temperature sensor, and a file naming
    // pattern that names `{sensor_temp}` fails every dark of a camera that
    // reports none (rp.md § Capture Tool Details).
    rp_config["session"]["file_naming_pattern"] =
        json!("{target}_{filter}_{binning}_{frame_number}_{exposure_duration}");
    let rp = start_rp(&rp_config).await;
    relay.forward_to(rp.port());
    let rp_url = rp.base_url();
    world.rp_relay = Some(relay);
    world.rp = Some(rp);
    assert!(
        bdd_infra::rp_harness::wait_for_rp_healthy(&rp_url).await,
        "rp did not become healthy within timeout"
    );
    let client = McpTestClient::connect(&world.rp_mcp_url())
        .await
        .unwrap_or_else(|e| panic!("failed to connect the MCP client to rp: {e}"));
    world.mcp_client = Some(client);
}

fn train(id: &str, purpose: &str, devices: Vec<String>) -> OpticalTrainConfig {
    OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: id.to_owned(),
        purpose: Some(purpose.to_owned()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices,
        auto_focus: None,
    }
}

async fn ask_guider_to_loop(world: &GuideDarksWorld) {
    let url = format!("{}/api/v1/loop", world.guider_url());
    let response = http()
        .post(&url)
        .timeout(WAIT_BUDGET)
        .json(&json!({}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("POST {url}: {e}"));
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert!(status.is_success(), "POST {url} answered {status}: {body}");
}

async fn read_safety_status(world: &GuideDarksWorld) -> Value {
    world
        .mcp()
        .call_tool("get_safety_status", json!({}))
        .await
        .expect("get_safety_status must answer whatever the conditions")
}

/// The exposures of the masters a library lists, in its order.
fn exposures(library: &Value) -> Vec<String> {
    library["darks"].as_array().map_or_else(Vec::new, |darks| {
        darks
            .iter()
            .filter_map(|dark| dark["exposure"].as_str().map(str::to_owned))
            .collect()
    })
}

/// The double-quoted names of `text`, in order: `"200ms", "1s" and "2s"`.
fn quoted(text: &str) -> Vec<String> {
    text.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn error_message(world: &GuideDarksWorld) -> String {
    world
        .last_result()
        .as_ref()
        .expect_err("the tool call succeeded, so there is no error message")
        .clone()
}

/// The last successful tool result at a JSON pointer (`/built/0/exposure`).
fn result_at(world: &GuideDarksWorld, pointer: &str) -> Value {
    let value = world
        .last_result()
        .as_ref()
        .unwrap_or_else(|e| panic!("the tool call failed: {e}"));
    value
        .pointer(pointer)
        .cloned()
        .unwrap_or_else(|| panic!("no {pointer} in the tool result: {value}"))
}
