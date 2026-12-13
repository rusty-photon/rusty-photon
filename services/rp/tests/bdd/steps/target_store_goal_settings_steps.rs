//! BDD step definitions for goal camera settings
//! (`target_store_goal_settings.feature`, rp.md § Goal camera settings).

use cucumber::{given, then, when};
use serde_json::Value;

use crate::steps::target_store_crud_steps::{start_target_store_rp, write_target_store_config};
use crate::steps::tool_steps::ensure_mcp_client;
use crate::world::RpWorld;

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(expr = "rp is running with a target store and the file naming pattern {string}")]
async fn rp_with_store_and_pattern(world: &mut RpWorld, pattern: String) {
    world.file_naming_pattern = Some(pattern);
    write_target_store_config(world, None);
    start_target_store_rp(world).await;
}

/// The OmniSim/mount bootstrap's counterpart of the step above: the
/// pattern applies when a later step starts rp, and a pinned data
/// directory keeps seeded frames where that rp looks.
#[given(expr = "rp is configured with the file naming pattern {string}")]
fn configured_with_pattern(world: &mut RpWorld, pattern: String) {
    world.file_naming_pattern = Some(pattern);
    if world.pinned_data_directory.is_none() {
        let dir = tempfile::tempdir().expect("create temp data directory");
        world.pinned_data_directory = Some(dir.path().to_string_lossy().into_owned());
        world.pinned_data_dir_holder = Some(dir);
    }
}

#[given(regex = r#"^the MCP client has set the goals of "([^"]+)" to the JSON (.+)$"#)]
async fn has_set_goals(world: &mut RpWorld, slug: String, goals: String) {
    set_goals(world, &slug, &goals).await;
    let result = world
        .last_tool_result
        .as_ref()
        .expect("no set_goals result");
    assert!(result.is_ok(), "the arranging set_goals failed: {result:?}");
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(regex = r#"^the MCP client sets the goals of "([^"]+)" to the JSON (.+)$"#)]
async fn sets_goals(world: &mut RpWorld, slug: String, goals: String) {
    set_goals(world, &slug, &goals).await;
}

async fn set_goals(world: &mut RpWorld, slug: &str, goals: &str) {
    let goals: Value = serde_json::from_str(goals).expect("the goals must be JSON");
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool(
            "set_goals",
            serde_json::json!({ "slug": slug, "goals": goals }),
        )
        .await;
    world.last_tool_result = Some(result);
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(regex = r#"^the goals of "([^"]+)" should be the JSON (.+)$"#)]
async fn goals_are(world: &mut RpWorld, slug: String, expected: String) {
    let expected: Value = serde_json::from_str(&expected).expect("the expected goals must be JSON");
    ensure_mcp_client(world).await;
    let result = world
        .mcp()
        .call_tool("get_target", serde_json::json!({ "slug": slug }))
        .await
        .unwrap_or_else(|e| panic!("get_target {slug} failed: {e}"));
    assert_eq!(
        result.pointer("/target/goals"),
        Some(&expected),
        "stored goals of {slug} (result: {result})"
    );
}

#[then(regex = r"^the progress of the target should be the JSON (.+)$")]
fn progress_is(world: &mut RpWorld, expected: String) {
    let expected: Value =
        serde_json::from_str(&expected).expect("the expected progress must be JSON");
    let result = world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .expect("expected the tool call to succeed");
    assert_eq!(
        result.get("progress"),
        Some(&expected),
        "derived progress (result: {result})"
    );
}
