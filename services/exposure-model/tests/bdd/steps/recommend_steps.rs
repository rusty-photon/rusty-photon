//! BDD step definitions for the recommended goals: the ladder they are
//! chosen from, the target store's rows, and what `rp` makes of them.

use std::time::Duration;

use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::steps::characterize_steps::{ensure_mcp_client, restart_rp, result_at};
use crate::world::ExposureModelWorld;

fn lengths(list: &str) -> Vec<String> {
    list.split(", ").map(str::to_owned).collect()
}

#[given(expr = "the simulated camera's dark exposures are {string}")]
fn dark_exposures_are(world: &mut ExposureModelWorld, list: String) {
    world.dark_exposures = lengths(&list);
}

#[when(expr = "rp is restarted with dark exposures of {string} for the simulated camera")]
async fn rp_is_restarted_with_ladder(world: &mut ExposureModelWorld, list: String) {
    world.dark_exposures = lengths(&list);
    restart_rp(world, Duration::ZERO).await;
}

#[given(expr = "rp's target store holds the catalogue's {string} as {string}")]
async fn target_store_holds_object(world: &mut ExposureModelWorld, name: String, slug: String) {
    ensure_mcp_client(world).await;
    let added = world
        .mcp()
        .call_tool("add_target", json!({ "catalog_ref": name }))
        .await
        .unwrap_or_else(|e| panic!("add_target failed: {e}"));
    assert_eq!(added["slug"], slug, "{added}");
}

/// Every goal of the last answer's recommendations, together, as they are.
#[when(expr = "the recommended goals are written to {string}")]
async fn goals_are_written(world: &mut ExposureModelWorld, slug: String) {
    let recommendations = result_at(world, "/recommendations");
    let goals: Vec<Value> = recommendations
        .as_array()
        .expect("a list of recommendations")
        .iter()
        .flat_map(|entry| entry["goals"].as_array().expect("a list of goals"))
        .cloned()
        .collect();
    world.last_tool_result = Some(
        world
            .mcp()
            .call_tool("set_goals", json!({ "slug": slug, "goals": goals }))
            .await,
    );
}

#[then(regex = r#"^the tool result "([^"]+)" should be the JSON (.+)$"#)]
fn tool_result_is_json(world: &mut ExposureModelWorld, pointer: String, expected: String) {
    let expected: Value = serde_json::from_str(&expected).expect("the expected value is JSON");
    assert_eq!(result_at(world, &pointer), expected, "{pointer}");
}

#[then(expr = "a reason of the recommendation for {string} should mention {string}")]
fn a_reason_mentions(world: &mut ExposureModelWorld, filter: String, needle: String) {
    let recommendations = result_at(world, "/recommendations");
    let entry = recommendations
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["filter"] == filter))
        .unwrap_or_else(|| panic!("no recommendation for {filter}: {recommendations}"));
    let reasons = entry["reasons"].as_array().expect("a list of reasons");
    assert!(
        reasons
            .iter()
            .any(|reason| reason.as_str().is_some_and(|text| text.contains(&needle))),
        "no reason mentions {needle:?}: {reasons:?}"
    );
}
