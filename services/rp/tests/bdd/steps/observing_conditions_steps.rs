//! BDD step definitions for `get_observing_conditions` (rp.md
//! § Observing Conditions Tool Details): every configured
//! observing-conditions device read on demand.
//!
//! The weather station is the harness's [`AlpacaDeviceStub`] in its
//! observing-conditions shape, each ASCOM property answering what the
//! scenario's table scripts for it.

use cucumber::gherkin::Step;
use cucumber::{given, then};
use serde_json::Value;

use bdd_infra::rp_harness::{
    AlpacaDeviceStub, ObservingConditionsConfig, SensorAnswer, StubDevice,
};

use crate::steps::capture_rig_state_steps::assert_carries_fields;
use crate::world::RpWorld;

/// Config id of the stub-backed observing-conditions device.
const STUB_WEATHER_ID: &str = "stub-weather";

// --- Given steps ---

/// One `property | answer` row per scripted ASCOM property. An answer
/// is a number, `not implemented`, `an error`, `HTTP 500` or
/// `no answer`.
#[given("a stub Alpaca service hosting an observing conditions device answering:")]
fn stub_hosting_observing_conditions(world: &mut RpWorld, step: &Step) {
    let stub = AlpacaDeviceStub::start(StubDevice::ObservingConditions);
    let table = step.table.as_ref().expect("the step needs a data table");
    for row in table.rows.iter().skip(1) {
        stub.set_sensor(&row[0], sensor_answer(&row[1]));
    }
    world.alpaca_stub = Some(stub);
}

fn sensor_answer(cell: &str) -> SensorAnswer {
    match cell {
        "not implemented" => SensorAnswer::NotImplemented,
        "an error" => SensorAnswer::Fault,
        "HTTP 500" => SensorAnswer::HttpError,
        "no answer" => SensorAnswer::NoAnswer,
        value => SensorAnswer::Value(
            value
                .parse()
                .unwrap_or_else(|e| panic!("unknown sensor answer {value:?}: {e}")),
        ),
    }
}

#[given("rp is configured with an observing conditions device on the stub service")]
fn configured_with_stub_observing_conditions(world: &mut RpWorld) {
    let url = world
        .alpaca_stub
        .as_ref()
        .expect("no Alpaca stub — add a 'Given a stub Alpaca service hosting ...' step")
        .url();
    world.observing_conditions.push(ObservingConditionsConfig {
        id: STUB_WEATHER_ID.to_string(),
        alpaca_url: url,
        device_number: 0,
    });
}

// --- Then steps ---

#[then(regex = r#"^the tool result at "([^"]+)" should hold (\d+) entr(?:y|ies)$"#)]
fn tool_result_at_holds_entries(world: &mut RpWorld, pointer: String, count: usize) {
    let value = tool_result_at(world, &pointer);
    let entries = value
        .as_array()
        .unwrap_or_else(|| panic!("expected a list at {pointer}, got {value}"));
    assert_eq!(
        entries.len(),
        count,
        "unexpected number of entries at {pointer}: {value}"
    );
}

#[then(expr = "the tool result at {string} should carry these fields:")]
fn tool_result_at_carries_fields(world: &mut RpWorld, pointer: String, step: &Step) {
    let value = tool_result_at(world, &pointer);
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("expected an object at {pointer} in the tool result: {value}"));
    assert_carries_fields(&pointer, object, step);
}

/// The value at an RFC-6901 pointer into the last tool call's result,
/// which must have succeeded.
fn tool_result_at<'a>(world: &'a RpWorld, pointer: &str) -> &'a Value {
    let result = world
        .last_tool_result
        .as_ref()
        .expect("no tool result — add a 'When the MCP client calls ...' step first")
        .as_ref()
        .unwrap_or_else(|e| panic!("the tool call failed: {e}"));
    result
        .pointer(pointer)
        .unwrap_or_else(|| panic!("no value at {pointer} in the tool result: {result}"))
}
