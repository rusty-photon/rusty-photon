//! Steps for the real-time SSE event stream (`event_subscribe.feature`).
//!
//! Drives rp's `GET /api/events/subscribe` via
//! `bdd_infra::rp_harness::SseClient` and asserts on the parsed frames. The
//! mount setup, slew, and park triggers are reused from `mount_steps` /
//! `operation_event_steps`.

use bdd_infra::rp_harness::{SseClient, SseFrame};
use cucumber::{given, then, when};

use crate::world::RpWorld;

#[given("the operator is subscribed to the event stream")]
#[when("the operator subscribes to the event stream")]
async fn subscribe(world: &mut RpWorld) {
    let base = world.rp_url();
    world.sse_client = Some(SseClient::connect(&base, None).await);
}

#[given("the event stream delivers its cursor")]
async fn stream_delivers_cursor(world: &mut RpWorld) {
    let client = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription");
    assert!(
        client.wait_for_cursor().await.is_some(),
        "expected rp's cursor frame (an SSE id with no event) on the stream"
    );
}

#[when("the operator disconnects from the event stream")]
async fn disconnect(world: &mut RpWorld) {
    let cursor = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription to disconnect")
        .max_event_seq()
        .await;
    // Remember the highest event_seq seen so the reconnect resumes after it.
    world.sse_reconnect_cursor = cursor;
    // Dropping the client aborts its reader task and closes the connection.
    world.sse_client = None;
}

#[when("the operator reconnects to the event stream from the last received event id")]
async fn reconnect(world: &mut RpWorld) {
    let base = world.rp_url();
    let cursor = world.sse_reconnect_cursor;
    world.sse_client = Some(SseClient::connect(&base, cursor).await);
}

#[when(expr = "the event stream delivers the {string} event")]
#[then(expr = "the event stream delivers the {string} event")]
async fn stream_delivers(world: &mut RpWorld, event_type: String) {
    let client = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription");
    if client.wait_for_event(&event_type).await.is_none() {
        let seen: Vec<_> = client
            .frames()
            .await
            .iter()
            .filter_map(SseFrame::event_type)
            .collect();
        panic!("expected the SSE stream to deliver a '{event_type}' frame; saw: {seen:?}");
    }
}

#[then("the event stream leads with a stream_gap after the reconnect cursor")]
async fn stream_leads_with_gap(world: &mut RpWorld) {
    let cursor = world
        .sse_reconnect_cursor
        .expect("no reconnect cursor: the operator never disconnected");
    let client = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription");
    let Some(gap) = client.wait_for_event("stream_gap").await else {
        // A stale cursor is one above every event_seq rp has emitted; name
        // rp's own cursor so a run where it was not stale reads as such.
        panic!(
            "expected a stream_gap for reconnect cursor {cursor}; rp's cursor on this stream is {:?}",
            client.wait_for_cursor().await
        );
    };
    let first = client.frames().await.first().and_then(SseFrame::event_type);
    assert_eq!(
        first.as_deref(),
        Some("stream_gap"),
        "the stream_gap must lead the stream"
    );
    assert_eq!(
        gap.json()
            .get("requested_after")
            .and_then(serde_json::Value::as_u64),
        Some(cursor),
        "the stream_gap must name the reconnect cursor: {}",
        gap.data
    );
}

#[then(expr = "the {string} stream frame's SSE id equals its event_seq")]
async fn frame_id_equals_event_seq(world: &mut RpWorld, event_type: String) {
    let frame = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription")
        .wait_for_event(&event_type)
        .await
        .unwrap_or_else(|| panic!("no '{event_type}' frame on the stream"));
    let sse_id = frame
        .id
        .unwrap_or_else(|| panic!("'{event_type}' frame carried no SSE id"));
    let envelope_seq = frame
        .json()
        .get("event_seq")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| panic!("'{event_type}' data carried no event_seq"));
    assert_eq!(
        sse_id, envelope_seq,
        "the SSE id must equal the envelope's event_seq (the Last-Event-ID replay key)"
    );
}

#[then(expr = "the {string} and {string} stream frames share one operation_id")]
async fn frames_share_operation_id(world: &mut RpWorld, first: String, second: String) {
    let client = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription");
    let a = client
        .wait_for_event(&first)
        .await
        .unwrap_or_else(|| panic!("no '{first}' frame on the stream"));
    let b = client
        .wait_for_event(&second)
        .await
        .unwrap_or_else(|| panic!("no '{second}' frame on the stream"));
    let a_op = a
        .operation_id()
        .unwrap_or_else(|| panic!("'{first}' frame carried no operation_id"));
    let b_op = b
        .operation_id()
        .unwrap_or_else(|| panic!("'{second}' frame carried no operation_id"));
    assert_eq!(
        a_op, b_op,
        "'{first}' and '{second}' must share one operation_id"
    );
}

/// Counts the `event_type` frames ahead of the first `until` frame: the
/// stream is in `event_seq` order, so once `until` has arrived every
/// earlier event has too.
#[then(expr = "the event stream carries {int} {string} event(s) before the {string}")]
async fn stream_carries_before(
    world: &mut RpWorld,
    count: usize,
    event_type: String,
    until: String,
) {
    let client = world
        .sse_client
        .as_ref()
        .expect("no active SSE subscription");
    let frames = client.frames().await;
    let until_at = frames
        .iter()
        .position(|frame| frame.event_type().as_deref() == Some(until.as_str()))
        .unwrap_or_else(|| panic!("no '{until}' frame on the stream"));
    let seen = frames[..until_at]
        .iter()
        .filter(|frame| frame.event_type().as_deref() == Some(event_type.as_str()))
        .count();
    assert_eq!(
        seen, count,
        "expected {count} '{event_type}' frame(s) before the '{until}'"
    );
}
