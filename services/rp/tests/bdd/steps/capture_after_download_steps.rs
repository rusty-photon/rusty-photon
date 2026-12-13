//! Step definitions for `capture_after_download.feature`: a capture that
//! answers at its download, and the measurement of a written frame
//! (rp.md § Capture Tool Details, Answering at download and Measuring
//! the frame).

use cucumber::{then, when};

use crate::steps::tool_steps::ensure_mcp_client;
use crate::world::RpWorld;

/// A capture whose arguments beyond the camera and duration are written
/// out in the step as JSON, so the feature shows them exactly.
#[when(
    regex = r#"^the MCP client calls "capture" with camera "([^"]+)" for (\d+) ms and the JSON arguments (.+)$"#
)]
async fn capture_with_json_arguments(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: u64,
    arguments: String,
) {
    let serde_json::Value::Object(extra) =
        serde_json::from_str(&arguments).expect("the arguments must be a JSON object")
    else {
        panic!("the arguments must be a JSON object, got {arguments}");
    };
    let mut args = serde_json::json!({
        "camera_id": camera_id,
        "duration": format!("{duration_ms}ms"),
    });
    args.as_object_mut()
        .expect("a JSON object literal")
        .extend(extra);
    ensure_mcp_client(world).await;
    let result = world.mcp().call_tool("capture", args).await;
    if let Ok(ref v) = result {
        world.last_image_path = v
            .get("image_path")
            .and_then(|v| v.as_str())
            .map(String::from);
        world.last_document_id = v
            .get("document_id")
            .and_then(|v| v.as_str())
            .map(String::from);
    }
    world.last_tool_result = Some(result);
}

#[then(expr = "the {string} event should name the captured document")]
async fn event_names_the_captured_document(world: &mut RpWorld, event_type: String) {
    assert!(
        world.wait_for_events(&event_type, 1).await,
        "expected to receive '{event_type}' event within timeout"
    );
    let document_id = world
        .last_document_id
        .clone()
        .expect("no captured document_id recorded — did the capture call succeed?");
    let image_path = world
        .last_image_path
        .clone()
        .expect("no captured image_path recorded — did the capture call succeed?");
    let events = world.received_events.read().await;
    let event = events
        .iter()
        .find(|e| e.event_type == event_type)
        .unwrap_or_else(|| panic!("no '{event_type}' event found"));
    assert_eq!(
        event.payload["document_id"],
        document_id.as_str(),
        "the '{event_type}' event names another document: {:?}",
        event.payload
    );
    assert_eq!(
        event.payload["file_path"],
        image_path.as_str(),
        "the '{event_type}' event names another file: {:?}",
        event.payload
    );
}
