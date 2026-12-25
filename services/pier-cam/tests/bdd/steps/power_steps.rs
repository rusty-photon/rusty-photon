//! Step definitions for `power.feature`: `OmniSim`'s switch as the power box
//! that feeds the camera, its outputs set and read by the harness, and
//! pier-cam started with a `power` block that names one of them.

use std::time::{Duration, Instant};

use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::world::{PierCamWorld, WAIT_BUDGET};

/// Whether `state`, "on" or "off", is on.
fn is_on(state: &str) -> bool {
    match state {
        "on" => true,
        "off" => false,
        other => panic!("an output is on or off, not {other:?}"),
    }
}

async fn set_output(world: &PierCamWorld, name: &str, on: bool) {
    world
        .write_omnisim_switch("connected", &[("Connected", "true")])
        .await;
    let outputs = world.omnisim_outputs().await;
    let id = outputs
        .iter()
        .position(|(reported, _)| reported == name)
        .unwrap_or_else(|| panic!("OmniSim's switch reports no {name:?}: {outputs:?}"))
        .to_string();
    let state = if on { "true" } else { "false" };
    world
        .write_omnisim_switch("setswitch", &[("Id", &id), ("State", state)])
        .await;
}

async fn output_on(world: &PierCamWorld, name: &str) -> bool {
    world
        .omnisim_outputs()
        .await
        .into_iter()
        .find_map(|(reported, on)| (reported == name).then_some(on))
        .unwrap_or_else(|| panic!("OmniSim's switch reports no {name:?}"))
}

#[given(expr = "OmniSim's output {string} is {word}")]
#[when(expr = "OmniSim's output {string} is switched {word}")]
async fn output_is_set(world: &mut PierCamWorld, name: String, state: String) {
    world.ensure_omnisim().await;
    set_output(world, &name, is_on(&state)).await;
}

/// The `power` block that names `output` on `OmniSim`'s switch.
fn power(world: &PierCamWorld, output: &str) -> Value {
    json!({ "alpaca_url": world.omnisim_url(), "output": output, "settle": "1s" })
}

#[given(expr = "pier-cam is started with its power on the output {string}")]
#[when(expr = "pier-cam is started with its power on the output {string}")]
async fn started_with_power(world: &mut PierCamWorld, output: String) {
    let power = power(world, &output);
    world
        .start_pier_cam(&[
            ("/capture/interval", json!("2s")),
            ("/capture/exposure_max", json!("1s")),
            ("/power", power),
        ])
        .await;
}

#[when(
    expr = "pier-cam is started with its power on the output {string} and its dawn {int} seconds away"
)]
async fn started_with_power_and_dawn(world: &mut PierCamWorld, output: String, seconds: i64) {
    let power = power(world, &output);
    let dawn_offset = world.move_dawn_to(seconds);
    world
        .start_pier_cam(&[
            ("/capture/interval", json!("2s")),
            ("/capture/exposure_max", json!("1s")),
            ("/night/dawn_offset", json!(dawn_offset)),
            ("/power", power),
        ])
        .await;
}

#[when("pier-cam stops")]
async fn pier_cam_stops(world: &mut PierCamWorld) {
    world.stop_pier_cam().await;
}

#[then(expr = "OmniSim's output {string} goes {word}")]
async fn output_goes(world: &mut PierCamWorld, name: String, state: String) {
    let start = Instant::now();
    while output_on(world, &name).await != is_on(&state) {
        assert!(
            start.elapsed() < WAIT_BUDGET,
            "{name:?} did not go {state} within {WAIT_BUDGET:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[then(expr = "OmniSim's output {string} stays {word} for {int} seconds")]
async fn output_stays(world: &mut PierCamWorld, name: String, state: String, seconds: u64) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        assert_eq!(
            output_on(world, &name).await,
            is_on(&state),
            "{name:?} did not stay {state}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[given(expr = "GET \\/api\\/status reports power {string}")]
#[then(expr = "GET \\/api\\/status reports power {string}")]
async fn status_reports_power(world: &mut PierCamWorld, state: String) {
    world
        .wait_for_status(&format!("power {state:?}"), |body| {
            body["power"] == state.as_str()
        })
        .await;
}
