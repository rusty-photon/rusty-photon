//! BDD step definitions for the provider's tools served through rp: rp and
//! the provider started, a tool called, its answer read.

use std::time::Duration;

use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{start_rp, wait_for_rp_healthy, write_temp_config_file, McpTestClient};
use bdd_infra::ServiceHandle;
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::world::ExposureModelWorld;

/// The rp tools the provider calls, the registration's `requires_tools`
/// (docs/services/exposure-model.md § Registration in `rp`).
const REQUIRED_RP_TOOLS: [&str; 17] = [
    "get_train_info",
    "get_camera_info",
    "get_cover_state",
    "close_cover",
    "open_cover",
    "calibrator_on",
    "calibrator_off",
    "capture",
    "publish_exposure_model",
    "get_site",
    "list_frames",
    "record_grading",
    "get_target",
    "get_target_context",
    "acquire_train_lease",
    "renew_train_lease",
    "release_train_lease",
];

pub async fn ensure_mcp_client(world: &mut ExposureModelWorld) {
    if world.mcp_client.is_none() {
        let client = McpTestClient::connect(&world.rp_mcp_url())
            .await
            .expect("connect to rp's MCP server");
        world.mcp_client = Some(client);
    }
}

async fn start_the_rp(world: &mut ExposureModelWorld) {
    let rp = start_rp(&world.build_rp_config()).await;
    world
        .rp_relay
        .as_ref()
        .expect("rp's relay starts before rp")
        .forward_to(rp.port());
    world.rp = Some(rp);
    assert!(
        wait_for_rp_healthy(&world.rp_url()).await,
        "rp did not become healthy within timeout"
    );
}

/// rp's relay starts first (testing.md §5.1), so the provider's config can
/// name rp's MCP URL before rp exists; rp dials the provider as it starts.
#[given("rp is running with the simulated train and exposure-model registered as a tool provider")]
async fn rp_and_provider_running(world: &mut ExposureModelWorld) {
    let relay = RestartRelay::start().await;
    let config = world.provider_config(&format!("{}/mcp", relay.base_url()));
    world.rp_relay = Some(relay);
    let config_path = write_temp_config_file("exposure-model-config", &config).await;
    world.exposure_model = Some(ServiceHandle::start(env!("CARGO_PKG_NAME"), &config_path).await);
    world.plugin = Some(json!({
        "name": "exposure-model",
        "type": "tool_provider",
        "mcp_server_url": format!("{}/mcp", world.exposure_model_url()),
        "gate": {
            "characterize_mode": "none", "get_camera_modes": "none",
            "grade_frames": "none",
            "fit_sky_model": "none", "get_sky_fits": "none", "predict_sky": "none",
            "collect_highlights": "none", "get_highlights": "none",
            "recommend_exposures": "none",
            "score_frames": "none", "get_model_record": "none"
        },
        "requires_tools": REQUIRED_RP_TOOLS,
    }));
    start_the_rp(world).await;
}

#[when("rp is restarted")]
async fn rp_is_restarted(world: &mut ExposureModelWorld) {
    restart_rp(world, Duration::ZERO).await;
}

/// `rp` stays away for `seconds`, as an update's restart does.
#[when(expr = "rp is restarted after {int} seconds")]
async fn rp_is_restarted_after(world: &mut ExposureModelWorld, seconds: u64) {
    restart_rp(world, Duration::from_secs(seconds)).await;
}

/// SIGTERM (Ctrl+Break on Windows), as a service manager stops the
/// service; the step returns once the process is gone.
#[when("exposure-model is stopped")]
async fn exposure_model_is_stopped(world: &mut ExposureModelWorld) {
    let mut provider = world
        .exposure_model
        .take()
        .expect("exposure-model must be started before it is stopped");
    provider.stop().await;
}

pub async fn restart_rp(world: &mut ExposureModelWorld, away: Duration) {
    // The client's open connection would hold up rp's shutdown
    // (testing.md §5.4).
    world.mcp_client = None;
    if let Some(relay) = &world.rp_relay {
        relay.refuse();
    }
    if let Some(mut rp) = world.rp.take() {
        rp.stop().await;
    }
    tokio::time::sleep(away).await;
    start_the_rp(world).await;
}

#[when(regex = r#"^the MCP client calls "([^"]+)" with (.+)$"#)]
async fn call_tool(world: &mut ExposureModelWorld, tool: String, arguments: String) {
    ensure_mcp_client(world).await;
    let args: Value = serde_json::from_str(&arguments).expect("arguments must be JSON");
    let args = world.with_held_lease(args);
    world.last_tool_result = Some(world.mcp().call_tool(&tool, args).await);
}

#[when(regex = r#"^a second MCP client starts "([^"]+)" with (.+) in the background$"#)]
fn start_tool_in_background(world: &mut ExposureModelWorld, tool: String, arguments: String) {
    let args: Value = serde_json::from_str(&arguments).expect("arguments must be JSON");
    let args = world.with_held_lease(args);
    let url = world.rp_mcp_url();
    let name = tool.clone();
    let handle = tokio::spawn(async move {
        let client = McpTestClient::connect(&url).await?;
        client.call_tool(&name, args).await
    });
    world.background_calls.push((tool, handle));
}

/// Aborting the task drops its client and the request still waiting, which
/// rp's transport meets by cancelling the proxied call.
#[when("the second MCP client disconnects")]
async fn second_client_disconnects(world: &mut ExposureModelWorld) {
    let (_tool, handle) = world
        .background_calls
        .pop()
        .expect("no background call was started in this scenario");
    handle.abort();
    handle.await.ok();
}

#[when("the MCP client lists available tools")]
async fn list_tools(world: &mut ExposureModelWorld) {
    ensure_mcp_client(world).await;
    let tools = world
        .mcp()
        .list_tools()
        .await
        .unwrap_or_else(|e| panic!("tools/list failed: {e}"));
    world.last_tool_list = Some(tools);
}

/// The last tool result at a JSON pointer (`/measured/0/binning`).
pub fn result_at(world: &ExposureModelWorld, pointer: &str) -> Value {
    let value = world
        .last_result()
        .as_ref()
        .unwrap_or_else(|e| panic!("the tool call failed: {e}"));
    value
        .pointer(pointer)
        .cloned()
        .unwrap_or_else(|| panic!("no {pointer} in the tool result: {value}"))
}

#[then("the tool call should succeed")]
fn tool_call_succeeds(world: &mut ExposureModelWorld) {
    if let Err(message) = world.last_result() {
        panic!("the tool call failed: {message}");
    }
}

#[then("the tool call should return an error")]
fn tool_call_errors(world: &mut ExposureModelWorld) {
    if let Ok(value) = world.last_result() {
        panic!("the tool call succeeded, expected an error: {value}");
    }
}

#[then(expr = "the error message should contain {string}")]
fn error_message_contains(world: &mut ExposureModelWorld, expected: String) {
    let message = world
        .last_result()
        .as_ref()
        .expect_err("the tool call succeeded, so there is no error message");
    assert!(
        message.contains(&expected),
        "error message {message:?} does not contain {expected:?}"
    );
}

/// `expected` is JSON: a string in its quotes, or `true`, `false`, `null`.
#[then(regex = r#"^the tool result "([^"]+)" should be ("[^"]*"|true|false|null)$"#)]
fn tool_result_is(world: &mut ExposureModelWorld, pointer: String, expected: String) {
    let expected: Value = serde_json::from_str(&expected).expect("the expected value is JSON");
    assert_eq!(result_at(world, &pointer), expected, "{pointer}");
}

#[then(expr = "the tool result {string} should have {int} entries")]
fn tool_result_len(world: &mut ExposureModelWorld, pointer: String, expected: usize) {
    let value = result_at(world, &pointer);
    let list = value
        .as_array()
        .unwrap_or_else(|| panic!("{pointer} is not a list: {value}"));
    assert_eq!(list.len(), expected, "{pointer}: {value}");
}

#[then(expr = "the tool result {string} should mention {string}")]
fn tool_result_mentions(world: &mut ExposureModelWorld, pointer: String, needle: String) {
    let value = result_at(world, &pointer);
    assert!(
        value.as_str().is_some_and(|text| text.contains(&needle)),
        "{pointer} does not mention {needle:?}: {value}"
    );
}

#[then(expr = "the measured mode at binning {string} should have these figures:")]
fn measured_mode_has_figures(world: &mut ExposureModelWorld, binning: String, step: &Step) {
    let measured = result_at(world, "/measured");
    let mode = measured
        .as_array()
        .and_then(|modes| modes.iter().find(|mode| mode["binning"] == binning))
        .unwrap_or_else(|| panic!("no measured mode at {binning}: {measured}"));
    let table = step.table.as_ref().expect("step requires a figures table");
    let mut rows = table.rows.iter();
    let header = rows.next().expect("the figures table must have a header");
    assert_eq!(header.as_slice(), ["figure", "value", "within_percent"]);
    for row in rows {
        let expected: f64 = row[1].parse().expect("a figure");
        let percent: f64 = row[2].parse().expect("a tolerance");
        let found = mode[row[0].as_str()]
            .as_f64()
            .unwrap_or_else(|| panic!("{} is not a number: {mode}", row[0]));
        assert!(
            (found - expected).abs() <= expected * percent / 100.0,
            "{} is {found}, not within {percent} % of {expected}: {mode}",
            row[0]
        );
    }
}

#[then(expr = "the tool list should include {string}")]
fn tool_list_includes(world: &mut ExposureModelWorld, tool: String) {
    let tools = world
        .last_tool_list
        .as_ref()
        .expect("no tool list was fetched in this scenario");
    assert!(tools.contains(&tool), "tool list lacks {tool}: {tools:?}");
}

/// Whatever the provider serves, its registration has to opt out of the
/// gate: rp gates each tool that the entry leaves out.
#[then("the safety status should list none of the provider's tools as gated")]
async fn safety_status_lists_none_gated(world: &mut ExposureModelWorld) {
    let provider = McpTestClient::connect(&format!("{}/mcp", world.exposure_model_url()))
        .await
        .expect("connect to the provider's MCP server");
    let served = provider.list_tools().await.expect("the provider's tools");
    assert!(served.len() > 1, "{served:?}");
    ensure_mcp_client(world).await;
    let status = world
        .mcp()
        .call_tool("get_safety_status", json!({}))
        .await
        .expect("get_safety_status must answer whatever the conditions");
    let gated = status["gated"]
        .as_array()
        .unwrap_or_else(|| panic!("no gated array in {status}"));
    let gated: Vec<_> = served
        .iter()
        .filter(|tool| gated.iter().any(|listed| listed == *tool))
        .collect();
    assert!(gated.is_empty(), "rp gates {gated:?}");
}
