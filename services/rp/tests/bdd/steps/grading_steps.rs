//! BDD step definitions for a frame's grade (`record_grading.feature`,
//! rp.md § Recording a grade): grades of the frame the scenario captured,
//! and the thresholds they are judged at.

use cucumber::{given, then, when};
use rp_targets::TargetSlug;
use serde_json::{json, Value};

use crate::steps::capture_target_linkage_steps::call_capture;
use crate::steps::target_store_progress_steps::merge_target_store_config;
use crate::steps::tool_steps::ensure_mcp_client;
use crate::world::RpWorld;

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{text:?} is not JSON: {e}"))
}

/// Call `tool` as part of a scenario's setting.
async fn arrange(world: &RpWorld, tool: &str, arguments: Value) {
    world
        .mcp()
        .call_tool(tool, arguments)
        .await
        .unwrap_or_else(|e| panic!("fixture {tool} failed: {e}"));
}

#[given(regex = r"^rp is configured with the target-store default grading (\{.+\})$")]
fn default_grading(world: &mut RpWorld, grading: String) {
    merge_target_store_config(world, json!({ "default_grading": parsed(&grading) }));
}

/// Of the target the scenario added last.
#[given(regex = r"^the MCP client has set its grading to (\{.+\})$")]
async fn target_grading(world: &mut RpWorld, grading: String) {
    ensure_mcp_client(world).await;
    let slug = world.last_target_slug.clone().expect("no target added yet");
    let arguments = json!({ "slug": slug, "grading": parsed(&grading) });
    arrange(world, "update_target", arguments).await;
}

/// One `Light` frame of 100 ms, of a new target whose one goal is 4 such.
#[given(expr = "the MCP client has captured a Red frame of a target {string} that asks for it")]
async fn captured_frame(world: &mut RpWorld, name: String) {
    ensure_mcp_client(world).await;
    let slug = TargetSlug::from_display_name(&name).expect("a name with a slug");
    let target = json!({
        "display_name": name, "ra_hours": 0.7123, "dec_degrees": 41.2688,
        "goals": [{
            "filter": "Red", "binning": "1x1", "exposure_duration": "100ms", "desired_count": 4
        }]
    });
    arrange(world, "add_target", target).await;
    world.last_target_slug = Some(slug.as_str().to_owned());
    let filter = json!({ "train_id": "main", "filter_name": "Red" });
    arrange(world, "set_filter", filter).await;
    let light = json!({
        "train_id": "main", "duration": "100ms", "target": slug.as_str(), "frame_type": "Light"
    });
    call_capture(world, light).await;
    let result = world.last_tool_result.as_ref().expect("no capture result");
    assert!(result.is_ok(), "the arranging capture failed: {result:?}");
}

#[when(regex = r"^the MCP client records the captured frame's grade (\{.+\})$")]
async fn record_grade(world: &mut RpWorld, grade: String) {
    ensure_mcp_client(world).await;
    let document_id = world
        .last_document_id
        .clone()
        .expect("no frame captured yet");
    let arguments = json!({ "document_id": document_id, "grade": parsed(&grade) });
    world.last_tool_result = Some(world.mcp().call_tool("record_grading", arguments).await);
}

#[then(
    regex = r"^the first listed frame's grading, stored just now, should otherwise be the JSON (.+)$"
)]
fn listed_grading(world: &mut RpWorld, expected: String) {
    let listed = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .expect("expected list_frames to succeed");
    let mut grading = listed["frames"][0]["grading"].clone();
    let graded_at: jiff::Timestamp = grading
        .as_object_mut()
        .and_then(|section| section.remove("graded_at"))
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no graded_at: {listed}"))
        .parse()
        .expect("graded_at is RFC 3339");
    let age = jiff::Timestamp::now().duration_since(graded_at);
    assert!(
        (0..120).contains(&age.as_secs()),
        "graded_at {graded_at} is {age} old"
    );
    assert_eq!(grading, parsed(&expected), "the stored grade");
}
