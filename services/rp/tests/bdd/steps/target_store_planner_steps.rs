//! BDD step definitions for the planner's altitude gating of
//! target-store targets (`target_store_planner.feature`, rp.md § Decision
//! Logic (inside `get_next_target`)).
//!
//! Unlike the other `target_store_*.feature` suites these scenarios boot
//! rp the ordinary OmniSim/mount way (`tool_steps::start_rp`), matching
//! `planner.feature`'s convention, since they exercise `get_next_target`
//! against a real site/ephemeris — `write_target_store_config`'s
//! lightweight no-OmniSim launcher is for the pure plan-data CRUD
//! suites that don't need a mount or site.

use cucumber::gherkin::Step;
use cucumber::given;
use serde_json::Value;

use crate::steps::target_store_crud_steps::add_target_fixture;
use crate::steps::target_store_goals_steps::goals_from_table;
use crate::world::RpWorld;

#[given(expr = "rp is configured with a target-store default minimum altitude of {float} degrees")]
fn default_min_altitude(world: &mut RpWorld, degrees: f64) {
    world.target_store_config = Some(serde_json::json!({
        "default_scheduling": { "min_altitude_degrees": degrees }
    }));
}

#[given(expr = "rp is configured with a planner Sun limit of {float} degrees")]
const fn planner_sun_limit(world: &mut RpWorld, degrees: f64) {
    world.planner_max_sun_altitude_degrees = Some(degrees);
}

#[given(expr = "rp's planner allows {string} for a new target's acquisition")]
fn planner_acquisition_margin(world: &mut RpWorld, margin: String) {
    world.planner_acquisition_margin = Some(margin);
}

/// A minimal rp config whose `planner` block sets `knob` to the JSON
/// `value`, for the config-load scenarios' `rp attempts to start`. The
/// value is the rest of the line parsed as JSON, so a row can carry a
/// string as well as a number (testing.md §2.8).
#[given(regex = r#"^an rp config whose planner sets "([^"]+)" to the JSON (.+)$"#)]
fn config_with_planner_knob(world: &mut RpWorld, knob: String, value: String) {
    let value: Value = serde_json::from_str(&value).expect("the value must be JSON");
    let dir = tempfile::tempdir().expect("create temp dir for rp config");
    let config = serde_json::json!({
        "session": { "data_directory": dir.path().join("data").to_string_lossy() },
        "equipment": {},
        "planner": { knob: value },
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

// -----------------------------------------------------------------------
// Always-/never-visible seeds for the `planner` feature. A store target
// pinned at `scheduling.min_altitude_degrees` -90 survives altitude
// elimination at any time; +90 is eliminated at any time (forcing the
// no-survivors branch). Altitude is not the planner's only cut: it
// recommends no target while the Sun is above the planner's Sun limit,
// so a scenario about what it recommends asks at a time of astronomical
// night. Coordinates are ra 0 / dec 0 — an exact transit tie between
// two such targets, so the progress tie-breaker decides. Seeded
// post-boot via the `add_target` MCP tool: targets live in the store,
// not in config.
// -----------------------------------------------------------------------

#[given(expr = "the MCP client has added the always-visible target {string}")]
async fn added_always_visible_target(world: &mut RpWorld, display_name: String) {
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": display_name,
            "ra_hours": 0.0,
            "dec_degrees": 0.0,
            "scheduling": { "min_altitude_degrees": -90.0 }
        }),
    )
    .await;
}

#[given(expr = "the MCP client has added the always-visible target {string} with goals:")]
async fn added_always_visible_target_with_goals(
    world: &mut RpWorld,
    display_name: String,
    step: &Step,
) {
    let goals = goals_from_table(step);
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": display_name,
            "ra_hours": 0.0,
            "dec_degrees": 0.0,
            "scheduling": { "min_altitude_degrees": -90.0 },
            "goals": goals
        }),
    )
    .await;
}

#[given(expr = "the MCP client has added the never-visible target {string}")]
async fn added_never_visible_target(world: &mut RpWorld, display_name: String) {
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": display_name,
            "ra_hours": 0.0,
            "dec_degrees": 0.0,
            "scheduling": { "min_altitude_degrees": 90.0 }
        }),
    )
    .await;
}

#[given(
    expr = "the MCP client has added the always-visible targets {string} and {string}, each \
            wanting {int} unfiltered {int}-second frames"
)]
async fn added_two_always_visible_targets_with_goals(
    world: &mut RpWorld,
    first: String,
    second: String,
    count: u32,
    duration_secs: u32,
) {
    for name in [first, second] {
        add_target_fixture(
            world,
            serde_json::json!({
                "display_name": name,
                "ra_hours": 0.0,
                "dec_degrees": 0.0,
                "scheduling": { "min_altitude_degrees": -90.0 },
                "goals": [{
                    "filter": "",
                    "binning": "1x1",
                    "exposure_duration": format!("{duration_secs}s"),
                    "desired_count": count
                }]
            }),
        )
        .await;
    }
}

#[given(
    expr = "the MCP client has added a target named {string} at ra_hours {float} dec_degrees {float} with min_altitude_degrees {float}"
)]
async fn added_target_with_altitude_floor(
    world: &mut RpWorld,
    display_name: String,
    ra_hours: f64,
    dec_degrees: f64,
    min_altitude_degrees: f64,
) {
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": display_name,
            "ra_hours": ra_hours,
            "dec_degrees": dec_degrees,
            "scheduling": { "min_altitude_degrees": min_altitude_degrees }
        }),
    )
    .await;
}

/// A target at `ra_hours` / `dec_degrees` with no altitude override, so
/// it takes the planner-wide floor, and the goals of the step's table.
#[given(
    expr = "the MCP client has added a target named {string} at ra_hours {float} dec_degrees {float} with goals:"
)]
async fn added_target_with_goals(
    world: &mut RpWorld,
    display_name: String,
    ra_hours: f64,
    dec_degrees: f64,
    step: &Step,
) {
    let goals = goals_from_table(step);
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": display_name,
            "ra_hours": ra_hours,
            "dec_degrees": dec_degrees,
            "goals": goals
        }),
    )
    .await;
}

// "the MCP client has added a target named {string} at ra_hours {float}
// dec_degrees {float}" (no altitude override) is reused from
// target_store_crud_steps.rs; "the MCP client calls \"get_next_target\""
// and "the result reason should be {string}" from ephemeris_steps.rs.
