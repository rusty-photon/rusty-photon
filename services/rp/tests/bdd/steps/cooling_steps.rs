//! BDD step definitions for the camera-cooling feature
//! (`camera_cooling.feature`). The `start_cooldown` / `start_warmup`
//! calls go through the generic `the MCP client calls tool {string}`
//! step (`tool_steps.rs`) and the webhook steps are shared with
//! `event_steps.rs`; this file adds the ladder-configured camera
//! Givens, the `cameras` result assertions, the numeric event/document
//! assertions, and the direct simulator cooler-state checks. The ambient
//! preflight's Givens (`camera_cooling_ambient.feature`) script a weather
//! station and a train focuser probe on the harness's Alpaca stubs.

use std::time::Duration;

use cucumber::{given, then, when};

use bdd_infra::rp_harness::{
    AlpacaDeviceStub, CameraConfig, CoolingOverrides, FocuserConfig, FocuserProbe,
    ObservingConditionsConfig, SensorAnswer, StubDevice,
};

use crate::world::RpWorld;

/// Config id of the camera every cooling scenario cools.
const CAMERA_ID: &str = "main-cam";

/// How long a step waiting on rp's log gives the line to arrive — a
/// floor, not an estimate: the wait ends as soon as the line is there.
const LOG_BUDGET: Duration = Duration::from_secs(15);

// --- Given steps ---

#[given("cooling is tuned for test speed")]
const fn cooling_tuned_for_test_speed(world: &mut RpWorld) {
    world.cooling_overrides = Some(CoolingOverrides::fast());
}

#[given(expr = "rp is running with a camera with cooler targets {string} on the simulator")]
async fn rp_running_with_cooled_camera(world: &mut RpWorld, targets: String) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    add_camera_with_targets(world, parse_ladder(&targets));
    crate::steps::tool_steps::start_rp(world).await;
}

/// A ladder written as comma-separated degrees.
fn parse_ladder(targets: &str) -> Vec<i32> {
    targets
        .split(',')
        .map(|s| {
            s.trim()
                .parse()
                .unwrap_or_else(|e| panic!("bad cooler target {s:?}: {e}"))
        })
        .collect()
}

#[given(
    expr = "rp is running with imaging train {string} of a camera with cooler targets {string} on the simulator"
)]
async fn rp_running_with_cooled_camera_in_train(
    world: &mut RpWorld,
    train_id: String,
    targets: String,
) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    add_camera_with_targets(world, parse_ladder(&targets));
    crate::steps::rotator_steps::push_train(world, &train_id, vec!["main-cam".to_string()]);
    crate::steps::tool_steps::start_rp(world).await;
}

/// The camera with the ladder and a `cooler_max_delta_c`, in an imaging
/// train behind every focuser the scenario configured, so a focuser
/// probe given earlier is in the camera's train.
#[given(
    expr = "rp is running with a camera with cooler targets {string} and a cooler max delta of {float} °C on the simulator"
)]
async fn rp_running_with_preflight_camera(world: &mut RpWorld, targets: String, delta_c: f64) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    add_camera_with_targets(world, parse_ladder(&targets));
    world
        .cooler_max_delta_c
        .push((CAMERA_ID.to_string(), delta_c));
    if !world.focusers.is_empty() {
        let mut devices: Vec<String> = world.focusers.iter().map(|f| f.id.clone()).collect();
        devices.push(CAMERA_ID.to_string());
        crate::steps::rotator_steps::push_train(world, "main", devices);
    }
    crate::steps::tool_steps::start_rp(world).await;
}

#[given(expr = "a weather station reporting {float} °C, updated {float} seconds ago")]
fn weather_station_updated(world: &mut RpWorld, temperature_c: f64, age_s: f64) {
    add_weather_station(world, temperature_c, SensorAnswer::Value(age_s));
}

#[given(expr = "a weather station reporting {float} °C, whose update age answers HTTP 500")]
fn weather_station_without_age(world: &mut RpWorld, temperature_c: f64) {
    add_weather_station(world, temperature_c, SensorAnswer::HttpError);
}

/// An observing-conditions stub answering `Temperature` and
/// `TimeSinceLastUpdate`, configured as rp's weather device.
fn add_weather_station(world: &mut RpWorld, temperature_c: f64, age: SensorAnswer) {
    let stub = AlpacaDeviceStub::start(StubDevice::ObservingConditions);
    stub.set_sensor("Temperature", SensorAnswer::Value(temperature_c));
    stub.set_sensor("TimeSinceLastUpdate", age);
    world.observing_conditions.push(ObservingConditionsConfig {
        id: "stub-weather".to_string(),
        alpaca_url: stub.url(),
        device_number: 0,
    });
    world.ambient_stubs.push(stub);
}

/// A focuser stub whose probe reads `temperature_c`; the camera step
/// puts it in the camera's train.
#[given(expr = "a focuser probe in the camera's train reporting {float} °C")]
fn focuser_probe_in_train(world: &mut RpWorld, temperature_c: f64) {
    let stub = AlpacaDeviceStub::start(StubDevice::Focuser);
    stub.set_focuser_probe(FocuserProbe::Reading(temperature_c));
    world.focusers.push(FocuserConfig {
        microns_per_step: None,
        id: "stub-focuser".to_string(),
        alpaca_url: stub.url(),
        device_number: 0,
        min_position: None,
        max_position: None,
        backlash: None,
    });
    world.ambient_stubs.push(stub);
}

#[given("rp is running with a camera with no cooler targets on the simulator")]
async fn rp_running_with_uncooled_camera(world: &mut RpWorld) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    add_camera_with_targets(world, Vec::new());
    crate::steps::tool_steps::start_rp(world).await;
}

fn add_camera_with_targets(world: &mut RpWorld, ladder: Vec<i32>) {
    let url = world.omnisim_url();
    world.cameras.push(CameraConfig {
        id: CAMERA_ID.to_string(),
        alpaca_url: url,
        device_number: 0,
        cooler_targets_c: ladder,
    });
}

// --- When steps ---

/// Wait until the cooldown task has actually switched the simulator
/// camera's cooler on. The warm-up scenario calls `start_warmup` right
/// after `start_cooldown`; without this barrier the warm-up can race
/// the cooldown's first device command and the scenario would assert
/// on an arbitrary interleaving instead of the ramp contract.
#[when("the camera cooler becomes on")]
async fn camera_cooler_becomes_on(world: &mut RpWorld) {
    for _ in 0..40 {
        if omnisim_cooler_on(world).await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("the simulator camera cooler did not turn on within timeout");
}

/// Another Alpaca client switches the simulator camera's cooler, as a
/// client outside rp does, so rp holds no record of it.
#[when(expr = "another client switches the simulator camera's cooler {word}")]
async fn another_client_switches_cooler(world: &mut RpWorld, state: String) {
    let on = match state.as_str() {
        "on" => true,
        "off" => false,
        other => panic!("the cooler switches on or off, not {other:?}"),
    };
    let base = world.omnisim_url();
    let client = reqwest::Client::new();
    client
        .put(format!("{base}/api/v1/camera/0/connected"))
        .form(&[("Connected", "true"), ("ClientID", "9090")])
        .send()
        .await
        .expect("failed to connect to the simulator camera");
    let body: serde_json::Value = client
        .put(format!("{base}/api/v1/camera/0/cooleron"))
        .form(&[
            ("CoolerOn", if on { "true" } else { "false" }),
            ("ClientID", "9090"),
        ])
        .send()
        .await
        .expect("failed to write CoolerOn to the simulator")
        .json()
        .await
        .expect("CoolerOn write response is not JSON");
    assert_eq!(
        body.get("ErrorNumber").and_then(serde_json::Value::as_i64),
        Some(0),
        "CoolerOn write failed: {body}"
    );
    assert_eq!(
        omnisim_cooler_on(world).await,
        on,
        "the simulator cooler did not switch {state}"
    );
}

// --- Then steps ---

/// The `cameras` list both cooling tools answer with: the ladder cameras
/// `start_cooldown` is driving, the commanded cameras `start_warmup` is
/// ramping.
fn result_cameras(world: &RpWorld) -> Vec<String> {
    let value = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .unwrap_or_else(|e| panic!("expected a successful tool call, got: {e:?}"));
    value
        .get("cameras")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("tool result carries no `cameras` array: {value}"))
        .iter()
        .map(|c| {
            c.as_str()
                .unwrap_or_else(|| panic!("`cameras` entry is not a string: {c}"))
                .to_string()
        })
        .collect()
}

#[then(expr = "the tool result cameras should be exactly {string}")]
fn result_cameras_exactly(world: &mut RpWorld, expected: String) {
    let expected: Vec<String> = expected.split(',').map(|s| s.trim().to_string()).collect();
    assert_eq!(result_cameras(world), expected);
}

#[then("the tool result cameras should be empty")]
fn result_cameras_empty(world: &mut RpWorld) {
    let cameras = result_cameras(world);
    assert!(cameras.is_empty(), "expected no cameras, got {cameras:?}");
}

#[then(expr = "the {string} event payload field {string} should be the number {float}")]
async fn event_payload_field_number(
    world: &mut RpWorld,
    event_type: String,
    field: String,
    expected: f64,
) {
    let events = world.received_events.read().await;
    let event = events
        .iter()
        .find(|e| e.event_type == event_type)
        .unwrap_or_else(|| panic!("no '{event_type}' event received"));
    let actual = event
        .payload
        .get(&field)
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_else(|| {
            panic!(
                "'{event_type}' payload field '{field}' missing or not a number: {}",
                event.payload
            )
        });
    assert!(
        (actual - expected).abs() < 1e-6,
        "'{event_type}' payload field '{field}' is {actual}, expected {expected}"
    );
}

#[then("the camera cooler should be on")]
async fn camera_cooler_should_be_on(world: &mut RpWorld) {
    assert!(
        omnisim_cooler_on(world).await,
        "expected the simulator camera cooler to be on"
    );
}

#[then("the camera cooler should be off")]
async fn camera_cooler_should_be_off(world: &mut RpWorld) {
    assert!(
        !omnisim_cooler_on(world).await,
        "expected the simulator camera cooler to be off"
    );
}

/// A line rp logged at `level` naming `text`, from the stderr its
/// service handle collects; waits for the line to arrive.
#[then(expr = "rp's log holds a {word} line naming {string}")]
async fn rp_log_holds(world: &mut RpWorld, level: String, text: String) {
    let rp = world.rp.as_ref().expect("rp was not started");
    let started = tokio::time::Instant::now();
    loop {
        if rp
            .stderr_lines()
            .iter()
            .any(|line| line.contains(&level) && line.contains(&text))
        {
            return;
        }
        assert!(
            started.elapsed() < LOG_BUDGET,
            "rp logged no {level} line naming {text:?} within {LOG_BUDGET:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[then(expr = "the document field {string} should be the number {float}")]
fn document_field_number(world: &mut RpWorld, field: String, expected: f64) {
    let doc = world
        .last_document_response_body
        .as_ref()
        .expect("no document fetched — add an 'I fetch the document ...' step first");
    let actual = doc
        .get(&field)
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_else(|| panic!("document field '{field}' missing or not a number: {doc}"));
    assert!(
        (actual - expected).abs() < 1e-6,
        "document field '{field}' is {actual}, expected {expected}"
    );
}

#[then(expr = "the document should carry a numeric {string}")]
fn document_has_numeric_field(world: &mut RpWorld, field: String) {
    let doc = world
        .last_document_response_body
        .as_ref()
        .expect("no document fetched — add an 'I fetch the document ...' step first");
    assert!(
        doc.get(&field)
            .and_then(serde_json::Value::as_f64)
            .is_some(),
        "document field '{field}' missing or not a number: {doc}"
    );
}

// --- Helpers ---

/// Read `CoolerOn` straight from the simulator camera — the
/// device-level ground truth the scenarios assert against (connecting
/// first: `OmniSim` rejects cooler reads on a disconnected device, and
/// rp's own connection does not make the state readable for other
/// clients).
async fn omnisim_cooler_on(world: &RpWorld) -> bool {
    let base = world.omnisim_url();
    let client = reqwest::Client::new();
    client
        .put(format!("{base}/api/v1/camera/0/connected"))
        .form(&[("Connected", "true"), ("ClientID", "9090")])
        .send()
        .await
        .expect("failed to connect to the simulator camera");
    let body: serde_json::Value = client
        .get(format!("{base}/api/v1/camera/0/cooleron?ClientID=9090"))
        .send()
        .await
        .expect("failed to read CoolerOn from the simulator")
        .json()
        .await
        .expect("CoolerOn response is not JSON");
    assert_eq!(
        body.get("ErrorNumber").and_then(serde_json::Value::as_i64),
        Some(0),
        "CoolerOn read failed: {body}"
    );
    body.get("Value")
        .and_then(serde_json::Value::as_bool)
        .expect("CoolerOn response carries no boolean Value")
}
