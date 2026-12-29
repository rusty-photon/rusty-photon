//! BDD step definitions for the planner's Moon avoidance
//! (`planner_moon_avoidance.feature`, `planner_moon_avoidance_config.feature`,
//! rp.md § Moon Avoidance).
//!
//! The scenarios boot rp the ordinary OmniSim/mount way
//! (`tool_steps::start_rp`), like `planner.feature`, and ask
//! `get_next_target` at a pinned time against the real ephemeris, so the
//! Moon is where the feature's description says it is.

use cucumber::gherkin::Step;
use cucumber::{given, when};
use serde_json::Value;

use crate::steps::target_store_crud_steps::add_target_fixture;
use crate::steps::target_store_goals_steps::goals_from_table;
use crate::steps::tool_steps::add_filter_wheel;
use crate::world::RpWorld;

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

/// The rig's one filter wheel, its slots named in position order from the
/// comma-separated list: the names goals carry and Moon rules key on.
#[given(expr = "rp's filter wheel names its slots {string}")]
fn filter_wheel_slots(world: &mut RpWorld, slots: String) {
    add_filter_wheel(world);
    world.filter_wheels[0].filters = slots.split(',').map(|s| s.trim().to_string()).collect();
}

/// `planner.moon_avoidance` from a `filter | distance_degrees |
/// width_days` table; a `(default)` row is the `default` rule. A fourth
/// column, `max_time_factor`, puts a budget beside each rule.
#[given("rp's planner holds goals to these Moon rules:")]
fn moon_rules(world: &mut RpWorld, step: &Step) {
    let table = step.table.as_ref().expect("a Moon rules table");
    let mut moon = serde_json::json!({});
    for row in table.rows.iter().skip(1) {
        let mut rule = serde_json::json!({
            "distance_degrees": row[1].parse::<f64>().expect("distance_degrees is a number"),
            "width_days": row[2].parse::<f64>().expect("width_days is a number"),
        });
        if let Some(budget) = row.get(3) {
            rule["max_time_factor"] =
                Value::from(budget.parse::<f64>().expect("max_time_factor is a number"));
        }
        if row[0] == "(default)" {
            moon["default"] = rule;
        } else {
            moon["filters"][row[0].as_str()] = rule;
        }
    }
    world.planner_moon_avoidance = Some(moon);
}

#[given("rp is configured with a target-store default that opts out of Moon avoidance")]
fn store_default_opts_out(world: &mut RpWorld) {
    world.target_store_config = Some(serde_json::json!({
        "default_scheduling": { "avoid_moon": false }
    }));
}

/// A store target that clears its altitude floor at any time (-90°), so
/// only the Moon decides.
async fn add_always_visible(
    world: &mut RpWorld,
    display_name: String,
    ra_hours: f64,
    dec_degrees: f64,
    avoid_moon: Option<bool>,
    goals: Option<Vec<Value>>,
) {
    let mut scheduling = serde_json::json!({ "min_altitude_degrees": -90.0 });
    if let Some(avoid_moon) = avoid_moon {
        scheduling["avoid_moon"] = Value::Bool(avoid_moon);
    }
    let mut args = serde_json::json!({
        "display_name": display_name,
        "ra_hours": ra_hours,
        "dec_degrees": dec_degrees,
        "scheduling": scheduling,
    });
    if let Some(goals) = goals {
        args["goals"] = Value::Array(goals);
    }
    add_target_fixture(world, args).await;
}

#[given(
    expr = "the MCP client has added the always-visible target {string} at ra_hours {float} dec_degrees {float} with goals:"
)]
async fn always_visible_at_with_goals(
    world: &mut RpWorld,
    display_name: String,
    ra_hours: f64,
    dec_degrees: f64,
    step: &Step,
) {
    let goals = goals_from_table(step);
    add_always_visible(
        world,
        display_name,
        ra_hours,
        dec_degrees,
        None,
        Some(goals),
    )
    .await;
}

#[given(
    expr = "the MCP client has added the always-visible target {string} at ra_hours {float} dec_degrees {float}, opted out of Moon avoidance, with goals:"
)]
async fn always_visible_opted_out_with_goals(
    world: &mut RpWorld,
    display_name: String,
    ra_hours: f64,
    dec_degrees: f64,
    step: &Step,
) {
    let goals = goals_from_table(step);
    add_always_visible(
        world,
        display_name,
        ra_hours,
        dec_degrees,
        Some(false),
        Some(goals),
    )
    .await;
}

#[given(
    expr = "the MCP client has added the always-visible target {string} at ra_hours {float} dec_degrees {float}"
)]
async fn always_visible_at(
    world: &mut RpWorld,
    display_name: String,
    ra_hours: f64,
    dec_degrees: f64,
) {
    add_always_visible(world, display_name, ra_hours, dec_degrees, None, None).await;
}

/// A minimal rp config whose `target_store.default_scheduling` sets
/// `key` to the JSON `value`, for `rp attempts to start`.
#[given(
    regex = r#"^an rp config whose target-store default scheduling sets "([^"]+)" to the JSON (.+)$"#
)]
fn config_with_default_scheduling_key(world: &mut RpWorld, key: String, value: String) {
    let value: Value = serde_json::from_str(&value).expect("the value must be JSON");
    let dir = tempfile::tempdir().expect("create temp dir for rp config");
    let config = serde_json::json!({
        "session": { "data_directory": dir.path().join("data").to_string_lossy() },
        "equipment": {},
        "target_store": { "default_scheduling": { key: value } },
        "server": { "port": 0, "bind_address": "127.0.0.1" }
    });
    let path = dir.path().join("rp.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&config).expect("serialize rp config"),
    )
    .expect("write rp config file");
    world.config_rest_path = Some(path);
    world.config_rest_dir = Some(dir);
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(
    expr = "the MCP client calls \"get_next_target\" at time {string} with fallback exposure {string} for {string}"
)]
async fn get_next_target_with_fallback(
    world: &mut RpWorld,
    time: String,
    filter: String,
    duration: String,
) {
    let result = world
        .mcp()
        .call_tool(
            "get_next_target",
            serde_json::json!({
                "time": time,
                "fallback_exposure": { "filter": filter, "duration": duration },
            }),
        )
        .await;
    world.last_tool_result = Some(result);
}
