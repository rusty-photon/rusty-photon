//! BDD step definitions for the operation-event envelope feature
//! (`operation_events.feature`).
//!
//! These steps drive each blocking MCP operation and assert the
//! delivered webhook bodies carry the uniform envelope: a `*_started`
//! event plus a matching `*_complete` / `*_failed`, sharing one
//! `operation_id`, each with a fresh `event_id` and monotonic
//! `event_seq`, the `started_at` / `ended_at` / `elapsed_ms` timing, and
//! the deadline fields where the operation sizes one. Self-contained: the
//! webhook subscription and rp-launch steps here use a dedicated plugin
//! name so they never interact with `event_delivery.feature`'s plugin.

use std::time::Duration;

use cucumber::{given, then, when};

use bdd_infra::rp_harness::{FocuserConfig, OpticalTrainConfig, ReceivedEvent, WebhookReceiver};

use crate::world::RpWorld;

// --- Given steps -------------------------------------------------------

/// Subscribe a webhook to an operation's full `*_started` /
/// `*_complete` / `*_failed` triple. The triple naming is the contract;
/// subscribing to all three keeps a scenario robust whether the
/// operation succeeds or fails.
#[given(expr = "a webhook subscriber for the {string} operation")]
async fn webhook_subscriber_for_operation(world: &mut RpWorld, operation: String) {
    setup_webhook_receiver(world).await;
    add_event_plugin(
        world,
        vec![
            format!("{operation}_started"),
            format!("{operation}_complete"),
            format!("{operation}_failed"),
        ],
    );
}

#[given("rp is running with a mount and the operation-event plugin")]
async fn rp_with_mount_and_plugin(world: &mut RpWorld) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    let url = world.omnisim_url();
    world.mount = Some(bdd_infra::rp_harness::MountConfig {
        alpaca_url: url,
        device_number: 0,
        settle_after_slew: None,
    });
    crate::steps::tool_steps::start_rp(world).await;
}

/// rp's site is the simulator's own, so the connect check of the
/// mount's site passes and a slew across the pier is sized over the pole
/// above that site's horizon (rp.md § Slew Tool Details).
#[given("rp is running with a mount at the simulator's site and the operation-event plugin")]
async fn rp_with_mount_at_site_and_plugin(world: &mut RpWorld) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    world.site = Some(
        bdd_infra::rp_harness::OmniSimHandle::get_telescope_site()
            .await
            .expect("failed to read the simulated mount's site"),
    );
    rp_with_mount_and_plugin(world).await;
}

#[given("rp is running with a camera and the operation-event plugin")]
async fn rp_with_camera_and_plugin(world: &mut RpWorld) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    crate::steps::tool_steps::add_camera(world);
    crate::steps::tool_steps::start_rp(world).await;
}

/// The camera ends an imaging train `main`, so its frames are the
/// train's. A site lets a typed capture render the `{night_date}` of
/// its directory.
#[given("rp is running with a camera in an imaging train and the operation-event plugin")]
async fn rp_with_camera_in_train_and_plugin(world: &mut RpWorld) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    crate::steps::tool_steps::add_camera(world);
    world.site = Some((47.6062, -122.3321));
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: "main".to_string(),
        purpose: Some("imaging".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["main-cam".to_string()],
    });
    crate::steps::tool_steps::start_rp(world).await;
}

#[given("rp is running with a focuser and the operation-event plugin")]
async fn rp_with_focuser_and_plugin(world: &mut RpWorld) {
    crate::steps::tool_steps::ensure_omnisim(world).await;
    let url = world.omnisim_url();
    world.focusers.push(FocuserConfig {
        microns_per_step: None,
        id: "main-focuser".to_string(),
        alpaca_url: url,
        device_number: 0,
        min_position: None,
        max_position: None,
        backlash: None,
    });
    crate::steps::tool_steps::start_rp(world).await;
}

// --- When steps --------------------------------------------------------

#[when(expr = "the operator slews to ra {float} dec {float}")]
async fn operator_slews(world: &mut RpWorld, ra: f64, dec: f64) {
    let _ = world
        .mcp()
        .call_tool("slew", serde_json::json!({ "ra": ra, "dec": dec }))
        .await;
}

/// Slew `hours` of right ascension `direction` (`east` or `west`) of
/// where the mount points, at its declination. Right ascension grows
/// eastward, so a slew east lowers the target's hour angle by `hours`.
#[when(
    expr = "the operator slews the mount {int} hour of right ascension {word} of where it points"
)]
async fn operator_slews_by_right_ascension(world: &mut RpWorld, hours: i32, direction: String) {
    let sign: f64 = match direction.as_str() {
        "east" => 1.0,
        "west" => -1.0,
        other => panic!("expected east|west for the slew's direction, got {other}"),
    };
    let position = world
        .mcp()
        .call_tool("get_mount_position", serde_json::json!({}))
        .await
        .expect("get_mount_position should succeed before the slew");
    let ra = position["ra"]
        .as_f64()
        .unwrap_or_else(|| panic!("get_mount_position carries no ra: {position}"));
    let dec = position["dec"]
        .as_f64()
        .unwrap_or_else(|| panic!("get_mount_position carries no dec: {position}"));
    let target_ra = sign.mul_add(f64::from(hours), ra).rem_euclid(24.0);
    let _ = world
        .mcp()
        .call_tool("slew", serde_json::json!({ "ra": target_ra, "dec": dec }))
        .await;
}

#[when("the operator parks the mount")]
async fn operator_parks(world: &mut RpWorld) {
    let _ = world.mcp().call_tool("park", serde_json::json!({})).await;
}

#[when("the operator unparks the mount")]
async fn operator_unparks(world: &mut RpWorld) {
    let _ = world.mcp().call_tool("unpark", serde_json::json!({})).await;
}

#[when(expr = "the operator moves the focuser to position {int}")]
async fn operator_moves_focuser(world: &mut RpWorld, position: i32) {
    let _ = world
        .mcp()
        .call_tool(
            "move_focuser",
            serde_json::json!({ "focuser_id": "main-focuser", "position": position }),
        )
        .await;
}

#[when(expr = "the operator syncs the mount to ra {float} dec {float}")]
async fn operator_syncs(world: &mut RpWorld, ra: f64, dec: f64) {
    let _ = world
        .mcp()
        .call_tool("sync_mount", serde_json::json!({ "ra": ra, "dec": dec }))
        .await;
}

#[when(expr = "the operator captures a {int} ms frame on camera {string}")]
async fn operator_captures(world: &mut RpWorld, duration_ms: i32, camera_id: String) {
    let _ = world
        .mcp()
        .call_tool(
            "capture",
            serde_json::json!({
                "camera_id": camera_id,
                "duration": format!("{duration_ms}ms"),
            }),
        )
        .await;
}

#[when(expr = "the operator captures a {int} ms {string} frame on camera {string}")]
async fn operator_captures_typed(
    world: &mut RpWorld,
    duration_ms: i32,
    frame_type: String,
    camera_id: String,
) {
    let _ = world
        .mcp()
        .call_tool(
            "capture",
            serde_json::json!({
                "camera_id": camera_id,
                "duration": format!("{duration_ms}ms"),
                "frame_type": frame_type,
            }),
        )
        .await;
}

#[when(
    expr = "the operator captures a {int} ms {string} frame of the target {string} on camera {string}"
)]
async fn operator_captures_target(
    world: &mut RpWorld,
    duration_ms: i32,
    frame_type: String,
    target: String,
    camera_id: String,
) {
    let result = world
        .mcp()
        .call_tool(
            "capture",
            serde_json::json!({
                "camera_id": camera_id,
                "duration": format!("{duration_ms}ms"),
                "frame_type": frame_type,
                "target": target,
            }),
        )
        .await;
    assert!(result.is_ok(), "the capture failed: {result:?}");
}

// --- Then steps --------------------------------------------------------

#[then(expr = "the webhook delivers the {string} event")]
async fn webhook_delivers(world: &mut RpWorld, event_type: String) {
    assert!(
        world.wait_for_events(&event_type, 1).await,
        "expected a '{event_type}' event to be delivered"
    );
}

#[then(expr = "the webhook delivers no {string} event")]
async fn webhook_delivers_none(world: &mut RpWorld, event_type: String) {
    // Give any stray emission time to arrive before asserting absence.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let events = world.received_events.read().await;
    assert!(
        events.iter().all(|e| e.event_type != event_type),
        "expected no '{event_type}' event, but one was delivered"
    );
}

#[then(expr = "the {string} and {string} events share one operation_id")]
async fn events_share_operation_id(world: &mut RpWorld, first: String, second: String) {
    let a = find_event(world, &first).await;
    let b = find_event(world, &second).await;
    let a_id = a
        .operation_id
        .as_ref()
        .unwrap_or_else(|| panic!("'{first}' carried no operation_id"));
    let b_id = b
        .operation_id
        .as_ref()
        .unwrap_or_else(|| panic!("'{second}' carried no operation_id"));
    assert_eq!(
        a_id, b_id,
        "'{first}' and '{second}' must share one operation_id"
    );
}

#[then(expr = "the {string} and {string} events have distinct event_ids")]
async fn events_have_distinct_event_ids(world: &mut RpWorld, first: String, second: String) {
    let a = find_event(world, &first).await;
    let b = find_event(world, &second).await;
    assert!(!a.event_id.is_empty(), "'{first}' carried no event_id");
    assert_ne!(
        a.event_id, b.event_id,
        "'{first}' and '{second}' must carry distinct event_ids"
    );
}

#[then(expr = "the {string} event has a higher event_seq than the {string} event")]
async fn event_seq_higher(world: &mut RpWorld, later: String, earlier: String) {
    let l = find_event(world, &later).await;
    let e = find_event(world, &earlier).await;
    let l_seq = l
        .event_seq
        .unwrap_or_else(|| panic!("'{later}' carried no event_seq"));
    let e_seq = e
        .event_seq
        .unwrap_or_else(|| panic!("'{earlier}' carried no event_seq"));
    assert!(
        l_seq > e_seq,
        "'{later}' event_seq ({l_seq}) must exceed '{earlier}' event_seq ({e_seq})"
    );
}

#[then(expr = "the {string} event carries a started_at timestamp")]
async fn event_carries_started_at(world: &mut RpWorld, event_type: String) {
    let ev = find_event(world, &event_type).await;
    assert!(
        ev.started_at.is_some(),
        "'{event_type}' must carry started_at"
    );
    assert!(
        ev.ended_at.is_none(),
        "a started event must not carry ended_at"
    );
}

#[then(expr = "the {string} event carries ended_at and elapsed_ms")]
async fn event_carries_end_timing(world: &mut RpWorld, event_type: String) {
    let ev = find_event(world, &event_type).await;
    assert!(
        ev.started_at.is_some(),
        "'{event_type}' must echo started_at"
    );
    assert!(ev.ended_at.is_some(), "'{event_type}' must carry ended_at");
    assert!(
        ev.elapsed_ms.is_some(),
        "'{event_type}' must carry elapsed_ms"
    );
}

#[then(expr = "the {string} event reserves the deadline fields as absent")]
async fn event_reserves_deadline_fields(world: &mut RpWorld, event_type: String) {
    let ev = find_event(world, &event_type).await;
    assert!(
        ev.predicted_duration_ms.is_none(),
        "'{event_type}' must not carry predicted_duration_ms"
    );
    assert!(
        ev.max_duration_ms.is_none(),
        "'{event_type}' must not carry max_duration_ms"
    );
}

#[then(expr = "the {string} event should carry a max_duration_ms of {int}")]
async fn event_carries_max_duration(world: &mut RpWorld, event_type: String, expected: u64) {
    assert!(
        world.wait_for_events(&event_type, 1).await,
        "expected to receive '{event_type}' event within timeout"
    );
    let ev = find_event(world, &event_type).await;
    assert_eq!(
        ev.max_duration_ms,
        Some(expected),
        "'{event_type}' max_duration_ms mismatch"
    );
}

/// A deadline field within `tolerance` ms of `expected`: the simulated
/// mount's pointing, read twice, can differ by a fraction of an
/// arcsecond, and the slew's travel with it.
#[then(expr = "the {string} event should carry a {word} of {int}, give or take {int}")]
async fn event_carries_deadline_near(
    world: &mut RpWorld,
    event_type: String,
    field: String,
    expected: u64,
    tolerance: u64,
) {
    let ev = find_event(world, &event_type).await;
    let value = match field.as_str() {
        "predicted_duration_ms" => ev.predicted_duration_ms,
        "max_duration_ms" => ev.max_duration_ms,
        other => panic!("expected predicted_duration_ms|max_duration_ms, got {other}"),
    }
    .unwrap_or_else(|| panic!("'{event_type}' must carry {field}"));
    assert!(
        value.abs_diff(expected) <= tolerance,
        "'{event_type}' {field} is {value}, expected {expected} ± {tolerance}"
    );
}

#[then(expr = "the {string} event carries the deadline fields")]
async fn event_carries_deadline_fields(world: &mut RpWorld, event_type: String) {
    let ev = find_event(world, &event_type).await;
    let predicted = ev
        .predicted_duration_ms
        .unwrap_or_else(|| panic!("'{event_type}' must carry predicted_duration_ms"));
    let max = ev
        .max_duration_ms
        .unwrap_or_else(|| panic!("'{event_type}' must carry max_duration_ms"));
    assert!(
        max >= predicted,
        "'{event_type}' max_duration_ms ({max}) must be >= predicted_duration_ms ({predicted})"
    );
}

#[then(expr = "the {string} event payload includes {string}")]
async fn event_payload_includes(world: &mut RpWorld, event_type: String, field: String) {
    let ev = find_event(world, &event_type).await;
    assert!(
        ev.payload.get(&field).is_some(),
        "'{event_type}' payload must include '{field}', got: {:?}",
        ev.payload
    );
}

/// A payload field's value, given as a JSON literal (`null`, `"main"`):
/// a regex step, since a `{string}` cannot carry the quotes a JSON
/// string needs (testing.md § 2.8).
#[then(regex = r#"^the "([^"]+)" event payload at "([^"]+)" should be the JSON (.+)$"#)]
async fn event_payload_at_is_json(
    world: &mut RpWorld,
    event_type: String,
    pointer: String,
    expected: String,
) {
    let expected: serde_json::Value =
        serde_json::from_str(&expected).expect("the expected value must be JSON");
    let ev = find_event(world, &event_type).await;
    assert_eq!(
        ev.payload.pointer(&pointer),
        Some(&expected),
        "'{event_type}' payload at {pointer}, payload: {:?}",
        ev.payload
    );
}

// --- Helpers -----------------------------------------------------------

/// Return the most-recently-received event of the given type, panicking
/// (rather than hanging) if none is present. `Then the webhook delivers
/// the X event` is expected to run first and block until X arrives.
async fn find_event(world: &RpWorld, event_type: &str) -> ReceivedEvent {
    let events = world.received_events.read().await;
    events
        .iter()
        .rev()
        .find(|e| e.event_type == event_type)
        .cloned()
        .unwrap_or_else(|| panic!("no '{event_type}' event received"))
}

async fn setup_webhook_receiver(world: &mut RpWorld) {
    if world.webhook_receiver.is_some() {
        return;
    }
    // The receiver's acknowledgment body is ignored: rp reads only the status.
    let (estimated, max) = (Duration::from_secs(5), Duration::from_secs(10));
    let events = world.received_events.clone();
    world.webhook_receiver = Some(WebhookReceiver::start(events, estimated, max).await);
}

/// Register a dedicated operation-event plugin subscribed to `events`.
/// A distinct plugin name keeps this isolated from
/// `event_delivery.feature`'s `test-event-plugin`.
fn add_event_plugin(world: &mut RpWorld, events: Vec<String>) {
    let url = world
        .webhook_receiver
        .as_ref()
        .expect("webhook receiver not started")
        .url
        .clone();
    world.plugin_configs.push(serde_json::json!({
        "name": "operation-event-plugin",
        "type": "event",
        "webhook_url": url,
        "subscribes_to": events,
    }));
}
