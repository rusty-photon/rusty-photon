//! BDD step definitions for `capture`'s solve of its written frame
//! (`capture_background_solve.feature`, rp.md § Capture Tool Details,
//! Solving the frame).
//!
//! Reused from elsewhere: `a stub plate solver ...` (`plate_solve_steps.rs`),
//! `rp is running with a capture rig and naming templates configured` and
//! `call_capture` (`capture_target_linkage_steps.rs`), the target store's
//! `the MCP client has added a target named ...` (`target_store_crud_steps.rs`),
//! the event stream's subscription and `the event stream delivers ...`
//! (`sse_steps.rs`), and the exposure document fetch and section steps
//! (`measure_basic_steps.rs`).

use cucumber::{then, when};
use serde_json::Value;

use crate::steps::capture_target_linkage_steps::call_capture;
use crate::world::RpWorld;

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(expr = "the MCP client captures a {int} ms light frame of the added target with solve")]
async fn capture_light_frame_with_solve(world: &mut RpWorld, duration_ms: u64) {
    let target = world
        .last_target_slug
        .clone()
        .expect("no target added yet — add one via 'the MCP client has added a target ...' first");
    call_capture(
        world,
        serde_json::json!({
            "camera_id": "main-cam",
            "duration": format!("{duration_ms}ms"),
            "target": target,
            "frame_type": "Light",
            "solve": true,
        }),
    )
    .await;
}

#[when(
    expr = "the MCP client calls \"capture\" with camera {string} for {int} ms, frame_type {string}, and solve"
)]
async fn capture_frame_type_with_solve(
    world: &mut RpWorld,
    camera_id: String,
    duration_ms: u64,
    frame_type: String,
) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "frame_type": frame_type,
            "solve": true,
        }),
    )
    .await;
}

#[when(expr = "the MCP client calls \"capture\" with camera {string} for {int} ms and solve")]
async fn capture_untyped_with_solve(world: &mut RpWorld, camera_id: String, duration_ms: u64) {
    call_capture(
        world,
        serde_json::json!({
            "camera_id": camera_id,
            "duration": format!("{duration_ms}ms"),
            "solve": true,
        }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

/// The `event_seq` of every frame of `event_type` on the stream, in
/// stream order.
async fn stream_seqs(world: &RpWorld, event_type: &str) -> Vec<u64> {
    world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription")
        .frames()
        .await
        .iter()
        .filter(|frame| frame.event_type().as_deref() == Some(event_type))
        .filter_map(|frame| frame.json().get("event_seq").and_then(Value::as_u64))
        .collect()
}

#[then(expr = "the second {string} comes before the first {string} on the event stream")]
async fn second_comes_before_first(world: &mut RpWorld, second: String, first: String) {
    let second_seqs = stream_seqs(world, &second).await;
    let first_seqs = stream_seqs(world, &first).await;
    let second_seq = *second_seqs
        .get(1)
        .unwrap_or_else(|| panic!("expected two '{second}' frames, saw {second_seqs:?}"));
    let first_seq = *first_seqs
        .first()
        .unwrap_or_else(|| panic!("expected a '{first}' frame, saw none"));
    assert!(
        second_seq < first_seq,
        "the second '{second}' (seq {second_seq}) must come before the first '{first}' \
         (seq {first_seq})"
    );
}

/// The payload of the first `event_type` frame on the stream.
async fn first_payload(world: &RpWorld, event_type: &str) -> Value {
    let frame = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription")
        .wait_for_event(event_type)
        .await
        .unwrap_or_else(|| panic!("no '{event_type}' frame on the stream"));
    frame
        .json()
        .get("payload")
        .cloned()
        .unwrap_or_else(|| panic!("'{event_type}' frame carried no payload"))
}

#[then(
    expr = "the {string} event names the captured document, the train {string} and the target {string}"
)]
async fn event_names_the_frame(
    world: &mut RpWorld,
    event_type: String,
    train_id: String,
    target: String,
) {
    let payload = first_payload(world, &event_type).await;
    let document_id = world
        .last_document_id
        .clone()
        .expect("no captured document_id recorded — did the capture call succeed?");
    assert_eq!(
        payload["document_id"],
        Value::from(document_id),
        "{payload}"
    );
    assert_eq!(payload["train_id"], Value::from(train_id), "{payload}");
    assert_eq!(payload["frame_type"], Value::from("Light"), "{payload}");
    assert_eq!(payload["frame"]["target"], Value::from(target), "{payload}");
}

#[then(expr = "the {string} event carries no {word}")]
async fn event_carries_no(world: &mut RpWorld, event_type: String, field: String) {
    let payload = first_payload(world, &event_type).await;
    assert!(
        payload.get(&field).is_some_and(Value::is_null),
        "expected '{event_type}' to carry a null '{field}': {payload}"
    );
}

#[then(expr = "the {string} event's {word} is {float} to within {float}")]
async fn event_number_within(
    world: &mut RpWorld,
    event_type: String,
    field: String,
    expected: f64,
    tolerance: f64,
) {
    let payload = first_payload(world, &event_type).await;
    let value = payload[&field]
        .as_f64()
        .unwrap_or_else(|| panic!("'{event_type}' carried no number '{field}': {payload}"));
    assert!(
        (value - expected).abs() <= tolerance,
        "expected '{event_type}' {field} {expected} ± {tolerance}, got {value}"
    );
}

#[then(expr = "the {string} event's error contains {string}")]
async fn event_error_contains(world: &mut RpWorld, event_type: String, needle: String) {
    let payload = first_payload(world, &event_type).await;
    let error = payload["error"]
        .as_str()
        .unwrap_or_else(|| panic!("'{event_type}' carried no error: {payload}"));
    assert!(
        error.contains(&needle),
        "expected '{event_type}' error to contain {needle:?}, got {error:?}"
    );
}

#[then(expr = "the event stream carries no {string} event")]
async fn stream_carries_no(world: &mut RpWorld, event_type: String) {
    let seqs = stream_seqs(world, &event_type).await;
    assert!(
        seqs.is_empty(),
        "expected no '{event_type}' frame on the stream, saw them at {seqs:?}"
    );
}

fn fetched_section<'a>(world: &'a RpWorld, section: &str) -> &'a Value {
    let doc = world
        .last_exposure_document
        .as_ref()
        .expect("no exposure document fetched");
    doc.get("sections")
        .and_then(|sections| sections.get(section))
        .unwrap_or_else(|| panic!("expected section '{section}' in the exposure document: {doc}"))
}

#[then(expr = "the exposure document should not contain a section named {string}")]
fn exposure_document_lacks_section(world: &mut RpWorld, section: String) {
    let doc = world
        .last_exposure_document
        .as_ref()
        .expect("no exposure document fetched");
    assert!(
        doc.get("sections")
            .and_then(|sections| sections.get(&section))
            .is_none(),
        "expected no section '{section}' in the exposure document: {doc}"
    );
}

#[then(expr = "the {string} section's {word} is {float} to within {float}")]
fn section_number_within(
    world: &mut RpWorld,
    section: String,
    field: String,
    expected: f64,
    tolerance: f64,
) {
    let body = fetched_section(world, &section);
    let value = body[&field]
        .as_f64()
        .unwrap_or_else(|| panic!("section '{section}' holds no number '{field}': {body}"));
    assert!(
        (value - expected).abs() <= tolerance,
        "expected section '{section}' {field} {expected} ± {tolerance}, got {value}"
    );
}

#[then(expr = "the {string} section's error contains {string}")]
fn section_error_contains(world: &mut RpWorld, section: String, needle: String) {
    let body = fetched_section(world, &section);
    let error = body["error"]
        .as_str()
        .unwrap_or_else(|| panic!("section '{section}' holds no error: {body}"));
    assert!(
        error.contains(&needle),
        "expected section '{section}' error to contain {needle:?}, got {error:?}"
    );
}
