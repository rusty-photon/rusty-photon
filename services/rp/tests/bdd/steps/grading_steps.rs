//! BDD step definitions for a frame's grade (`record_grading.feature`,
//! rp.md § Recording a grade): grades of the frame the scenario captured,
//! the thresholds they are judged at, and the frame's FITS file.

use std::fs::OpenOptions;
use std::time::{Duration, SystemTime};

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

/// The keywords of the grade's cards, in header order.
const GRADE_KEYS: [&str; 5] = ["RPGRADE", "RPREASON", "RPTRANSP", "RPHFRREL", "RPWORTH"];

/// The captured frame's FITS file as a scenario noted it.
#[derive(Debug)]
pub struct NotedFile {
    bytes: Vec<u8>,
    modified: SystemTime,
}

fn captured_fits(world: &RpWorld) -> &str {
    world
        .last_image_path
        .as_deref()
        .expect("no frame captured yet")
}

fn read_captured(world: &RpWorld) -> Vec<u8> {
    let path = captured_fits(world);
    std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

/// Where the grade's cards start in `bytes`; they stand next to each other.
fn cards_start(bytes: &[u8]) -> usize {
    let first = bytes
        .chunks(80)
        .position(|card| card.starts_with(b"RPGRADE "))
        .expect("no RPGRADE card");
    let keys = GRADE_KEYS.map(|key| format!("{key:<8}= "));
    for (card, key) in bytes.chunks(80).skip(first).zip(keys) {
        assert!(
            card.starts_with(key.as_bytes()),
            "no {key} card in its place"
        );
    }
    first * 80
}

/// An hour old, so that a write is told by its time whatever the
/// resolution of the file system's clock.
#[when("the captured frame's FITS file is noted as it stands")]
fn note_file(world: &mut RpWorld) {
    let path = captured_fits(world);
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap_or_else(|e| panic!("open {path}: {e}"));
    file.set_modified(SystemTime::now() - Duration::from_secs(3600))
        .expect("set the file's time");
    let modified = file.metadata().and_then(|data| data.modified());
    world.noted_fits_file = Some(NotedFile {
        bytes: read_captured(world),
        modified: modified.expect("the file's time"),
    });
}

/// A frame captured before its header had room for a grade, as far as the
/// header tells: other keywords in the cards' place.
#[when("the captured frame's FITS header has no cards for a grade")]
fn drop_cards(world: &mut RpWorld) {
    let mut bytes = read_captured(world);
    let start = cards_start(&bytes);
    for card in bytes[start..].chunks_mut(80).take(GRADE_KEYS.len()) {
        card[..2].copy_from_slice(b"XX");
    }
    std::fs::write(captured_fits(world), bytes).expect("write the frame");
}

fn write_protect(world: &RpWorld, is_protected: bool) {
    let path = captured_fits(world);
    let metadata = std::fs::metadata(path).expect("the frame's metadata");
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut permissions,
        if is_protected { 0o444 } else { 0o644 },
    );
    #[cfg(not(unix))]
    permissions.set_readonly(is_protected);
    std::fs::set_permissions(path, permissions).expect("set the frame's permissions");
}

#[when("the captured frame's FITS file is write-protected")]
fn protect(world: &mut RpWorld) {
    write_protect(world, true);
}

#[when("the captured frame's FITS file is no longer write-protected")]
fn unprotect(world: &mut RpWorld) {
    write_protect(world, false);
}

#[then("only the five cards of the grade should differ in the captured frame's FITS file")]
fn only_cards_differ(world: &mut RpWorld) {
    let now = read_captured(world);
    let noted = &world.noted_fits_file.as_ref().expect("no noted file").bytes;
    assert_eq!(now.len(), noted.len(), "the file's length");
    let start = cards_start(&now);
    let end = start + 80 * GRADE_KEYS.len();
    assert_ne!(now[start..end], noted[start..end], "the cards");
    assert!(now[..start] == noted[..start], "a byte before the cards");
    assert!(now[end..] == noted[end..], "a byte after the cards");
}

#[then("the captured frame's FITS file should not have been written to")]
fn file_untouched(world: &mut RpWorld) {
    let noted = world.noted_fits_file.as_ref().expect("no noted file");
    let modified = std::fs::metadata(captured_fits(world)).and_then(|data| data.modified());
    assert_eq!(modified.expect("the file's time"), noted.modified);
    assert!(read_captured(world) == noted.bytes, "the file's bytes");
}
