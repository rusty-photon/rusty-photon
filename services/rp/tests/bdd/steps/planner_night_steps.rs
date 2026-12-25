//! BDD step definitions for `get_night` (`planner_night.feature`, rp.md
//! § The Night).
//!
//! Each answer is checked against rp's own ephemeris primitives
//! (`get_sun_position`, `compute_alt_az`, `compute_moon_separation`), so
//! a step proves the read's contract (a span starts at the first step it
//! holds at) without pinning refraction to the minute, and against an
//! independent computation's times within a tolerance the feature names.

use cucumber::{given, then, when};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;

use crate::steps::target_store_crud_steps::add_target_fixture;
use crate::steps::tool_steps::ensure_mcp_client;
use crate::world::RpWorld;

/// The read's step: 5 minutes.
const STEP: SignedDuration = SignedDuration::from_mins(5);

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(
    expr = "the MCP client has added the pending target {string} at ra_hours {float} dec_degrees {float} with min_altitude_degrees {float}"
)]
async fn added_pending_target(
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
            "active": false,
            "scheduling": { "min_altitude_degrees": min_altitude_degrees }
        }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

async fn call_get_night(world: &mut RpWorld, args: Value) {
    ensure_mcp_client(world).await;
    let result = world.mcp().call_tool("get_night", args).await;
    world.last_tool_result = Some(result);
}

#[when(expr = "the MCP client calls \"get_night\" at time {string}")]
async fn get_night_at(world: &mut RpWorld, time: String) {
    call_get_night(world, serde_json::json!({ "time": time })).await;
}

#[when(expr = "the MCP client calls \"get_night\" for the night {string} at time {string}")]
async fn get_night_for(world: &mut RpWorld, night: String, time: String) {
    call_get_night(world, serde_json::json!({ "night": night, "time": time })).await;
}

#[when(
    expr = "the MCP client calls \"get_night\" at time {string} with fallback exposure filter {string}"
)]
async fn get_night_with_fallback(world: &mut RpWorld, time: String, filter: String) {
    call_get_night(
        world,
        serde_json::json!({ "time": time, "fallback_exposure": { "filter": filter } }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The last `get_night` answer.
fn night(world: &RpWorld) -> Value {
    match world.last_tool_result.as_ref() {
        Some(Ok(value)) => value.clone(),
        other => panic!("no get_night answer: {other:?}"),
    }
}

/// The answer's entry for `slug`.
fn target(world: &RpWorld, slug: &str) -> Value {
    night(world)["targets"]
        .as_array()
        .and_then(|targets| targets.iter().find(|t| t["slug"] == slug).cloned())
        .unwrap_or_else(|| panic!("no target {slug:?} in {}", night(world)))
}

fn time(value: &Value) -> Timestamp {
    value
        .as_str()
        .and_then(|text| text.parse().ok())
        .unwrap_or_else(|| panic!("{value} is not a time"))
}

fn parse(text: &str) -> Timestamp {
    text.parse()
        .unwrap_or_else(|e| panic!("{text:?} is not a time: {e}"))
}

fn shifted(at: Timestamp, by: SignedDuration) -> Timestamp {
    at.checked_add(by).expect("a time within jiff's range")
}

/// Fail unless `at` lies within `minutes` of `expected`.
fn near(what: &str, at: Timestamp, expected: &str, minutes: i64) {
    let off = at.duration_since(parse(expected)).abs();
    assert!(
        off <= SignedDuration::from_mins(minutes),
        "{what} is {at}, more than {minutes} minutes from {expected}"
    );
}

/// A primitive's numeric field at a call.
async fn primitive(world: &mut RpWorld, tool: &str, args: Value, field: &str) -> f64 {
    let value = world
        .mcp()
        .call_tool(tool, args.clone())
        .await
        .unwrap_or_else(|e| panic!("{tool} {args} failed: {e}"));
    value[field]
        .as_f64()
        .unwrap_or_else(|| panic!("{tool} {args} gave no {field}: {value}"))
}

async fn sun_altitude(world: &mut RpWorld, at: Timestamp) -> f64 {
    primitive(
        world,
        "get_sun_position",
        serde_json::json!({ "time": at.to_string() }),
        "altitude_degrees",
    )
    .await
}

async fn altitude(world: &mut RpWorld, ra: f64, dec: f64, at: Timestamp) -> f64 {
    primitive(
        world,
        "compute_alt_az",
        serde_json::json!({ "ra": ra, "dec": dec, "time": at.to_string() }),
        "altitude_degrees",
    )
    .await
}

/// The spans of an answer's list of `{from, until}`.
fn spans(value: &Value) -> Vec<(Timestamp, Timestamp)> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{value} is not a list of spans"))
        .iter()
        .map(|span| (time(&span["from"]), time(&span["until"])))
        .collect()
}

/// The coordinates the scenarios' targets were added at, by slug.
fn coordinates(slug: &str) -> (f64, f64) {
    match slug {
        "belt" | "pending-belt" => (5.5, 0.0),
        "low" => (5.5, -30.0),
        "far-field" | "bare-field" => (6.483, -47.17),
        "near-field" | "opted-field" | "done-field" => (6.483, -22.17),
        other => panic!("no coordinates for {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(expr = "the night read is the night of {string}")]
fn night_is(world: &mut RpWorld, date: String) {
    assert_eq!(night(world)["night"], date, "the night read");
}

#[then(
    expr = "the night's sunset, dark and sunrise are the steps where get_sun_position crosses the horizon and {float} degrees"
)]
async fn sun_steps(world: &mut RpWorld, limit: f64) {
    let answer = night(world);
    let sunset = time(&answer["sunset"]);
    let dark_from = time(&answer["dark_from"]);
    let dark_until = time(&answer["dark_until"]);
    let sunrise = time(&answer["sunrise"]);
    let before = shifted(sunset, -STEP);
    assert!(
        sun_altitude(world, sunset).await < 0.0 && sun_altitude(world, before).await >= 0.0,
        "sunset {sunset} is not the first step with the Sun below the horizon"
    );
    let before = shifted(dark_from, -STEP);
    assert!(
        sun_altitude(world, dark_from).await < limit && sun_altitude(world, before).await >= limit,
        "dark_from {dark_from} is not the first step with the Sun below {limit}"
    );
    let after = shifted(dark_until, STEP);
    assert!(
        sun_altitude(world, dark_until).await < limit && sun_altitude(world, after).await >= limit,
        "dark_until {dark_until} is not the last step with the Sun below {limit}"
    );
    let before = shifted(sunrise, -STEP);
    assert!(
        sun_altitude(world, sunrise).await >= 0.0 && sun_altitude(world, before).await < 0.0,
        "sunrise {sunrise} is not the first step with the Sun back at the horizon"
    );
}

#[then(expr = "the night is dark from about {string} until about {string}, within {int} minutes")]
fn dark_about(world: &mut RpWorld, from: String, until: String, minutes: i64) {
    let answer = night(world);
    near("dark_from", time(&answer["dark_from"]), &from, minutes);
    near("dark_until", time(&answer["dark_until"]), &until, minutes);
}

#[then(
    expr = "the night's sunset is about {string} and its sunrise about {string}, within {int} minutes"
)]
fn sun_about(world: &mut RpWorld, sunset: String, sunrise: String, minutes: i64) {
    let answer = night(world);
    near("sunset", time(&answer["sunset"]), &sunset, minutes);
    near("sunrise", time(&answer["sunrise"]), &sunrise, minutes);
}

#[then(expr = "the night's Moon is at least {float} lit and up across the dark")]
fn moon_lit_and_up(world: &mut RpWorld, least: f64) {
    let answer = night(world);
    let lit = answer["moon"]["illumination_fraction"]
        .as_f64()
        .unwrap_or_else(|| panic!("no illumination in {answer}"));
    assert!(lit >= least, "the Moon is {lit} lit, less than {least}");
    let (from, until) = (time(&answer["dark_from"]), time(&answer["dark_until"]));
    assert!(
        spans(&answer["moon"]["up"])
            .iter()
            .any(|(up, down)| *up <= from && until <= *down),
        "the Moon is not up across the dark {from}..{until}: {}",
        answer["moon"]
    );
}

#[then(expr = "the night's target {string} is active")]
fn target_active(world: &mut RpWorld, slug: String) {
    assert_eq!(target(world, &slug)["active"], true, "{slug} active");
}

#[then(expr = "the night's target {string} is pending")]
fn target_pending(world: &mut RpWorld, slug: String) {
    assert_eq!(target(world, &slug)["active"], false, "{slug} pending");
}

#[then(
    expr = "the windows of {string} are the dark steps where compute_alt_az puts it at or above its floor of {float} degrees"
)]
async fn windows_are_floor_steps(world: &mut RpWorld, slug: String, floor: f64) {
    let entry = target(world, &slug);
    assert_eq!(
        entry["floor_degrees"].as_f64(),
        Some(floor),
        "{slug}'s floor"
    );
    let answer = night(world);
    let (dark_from, dark_until) = (time(&answer["dark_from"]), time(&answer["dark_until"]));
    let (ra, dec) = coordinates(&slug);
    let windows = spans(&entry["windows"]);
    assert!(!windows.is_empty(), "{slug} has no window: {entry}");
    for (from, until) in windows {
        assert!(
            altitude(world, ra, dec, from).await >= floor,
            "{slug}'s window opens at {from}, below its floor"
        );
        assert!(
            altitude(world, ra, dec, until).await >= floor,
            "{slug}'s window closes at {until}, below its floor"
        );
        let before = shifted(from, -STEP);
        assert!(
            from == dark_from || altitude(world, ra, dec, before).await < floor,
            "{slug} stands above its floor in the dark at {before}, before its window opens"
        );
        let after = shifted(until, STEP);
        assert!(
            until == dark_until || altitude(world, ra, dec, after).await < floor,
            "{slug} stands above its floor in the dark at {after}, after its window closes"
        );
    }
}

#[then(
    expr = "{string} stands above its floor in one window from about {string} until about {string}, within {int} minutes"
)]
fn one_window_about(world: &mut RpWorld, slug: String, from: String, until: String, minutes: i64) {
    let windows = spans(&target(world, &slug)["windows"]);
    let [(opens, closes)] = windows[..] else {
        panic!("{slug} has the windows {windows:?}, not one");
    };
    near("the window's opening", opens, &from, minutes);
    near("the window's close", closes, &until, minutes);
}

#[then(expr = "the windows of {string} are those of {string}")]
fn same_windows(world: &mut RpWorld, slug: String, other: String) {
    assert_eq!(
        target(world, &slug)["windows"],
        target(world, &other)["windows"],
        "the windows of {slug} and {other}"
    );
}

#[then(expr = "the windows of {string} span the dark")]
fn windows_span_dark(world: &mut RpWorld, slug: String) {
    let answer = night(world);
    assert_eq!(
        spans(&target(world, &slug)["windows"]),
        [(time(&answer["dark_from"]), time(&answer["dark_until"]))],
        "the windows of {slug}"
    );
}

#[then(
    expr = "{string} transits at about {string}, {float} degrees up, within {int} minutes and {float} degrees"
)]
fn transits_about(
    world: &mut RpWorld,
    slug: String,
    at: String,
    altitude: f64,
    minutes: i64,
    degrees: f64,
) {
    let transit = target(world, &slug)["transit"].clone();
    near("the transit", time(&transit["at"]), &at, minutes);
    let up = transit["altitude_degrees"]
        .as_f64()
        .unwrap_or_else(|| panic!("no transit altitude in {transit}"));
    assert!(
        (up - altitude).abs() <= degrees,
        "{slug} transits {up} degrees up, not {altitude} within {degrees}"
    );
}

#[then(expr = "{string} has no window tonight")]
fn no_window(world: &mut RpWorld, slug: String) {
    assert!(
        spans(&target(world, &slug)["windows"]).is_empty(),
        "{slug} has a window: {}",
        target(world, &slug)
    );
}

#[then(expr = "goal {int} of {string} is held by the Moon across its windows")]
fn goal_held_across(world: &mut RpWorld, goal: usize, slug: String) {
    let entry = target(world, &slug);
    assert_eq!(
        entry["goals"][goal - 1]["moon_held"],
        entry["windows"],
        "goal {goal} of {slug}: {entry}"
    );
}

#[then(expr = "goal {int} of {string} is not held by the Moon")]
fn goal_not_held(world: &mut RpWorld, goal: usize, slug: String) {
    let entry = target(world, &slug);
    assert_eq!(
        entry["goals"][goal - 1]["moon_held"],
        serde_json::json!([]),
        "goal {goal} of {slug}: {entry}"
    );
}

#[then(expr = "{string} is held by the Moon across its windows")]
fn target_held_across(world: &mut RpWorld, slug: String) {
    let entry = target(world, &slug);
    assert!(
        !spans(&entry["windows"]).is_empty() && entry["moon_held"] == entry["windows"],
        "{slug}: {entry}"
    );
}

#[then(expr = "{string} is not held by the Moon")]
fn target_not_held(world: &mut RpWorld, slug: String) {
    let entry = target(world, &slug);
    assert_eq!(entry["moon_held"], serde_json::json!([]), "{slug}: {entry}");
}

#[then(
    expr = "the Moon separation of {string} is the least compute_moon_separation over its windows while the Moon is up"
)]
async fn least_separation(world: &mut RpWorld, slug: String) {
    let entry = target(world, &slug);
    let answer = night(world);
    let up = spans(&answer["moon"]["up"]);
    let (ra, dec) = coordinates(&slug);
    let mut least = f64::INFINITY;
    for (from, until) in spans(&entry["windows"]) {
        let mut at = from;
        while at <= until {
            if up.iter().any(|(rise, set)| *rise <= at && at <= *set) {
                let separation = primitive(
                    world,
                    "compute_moon_separation",
                    serde_json::json!({ "ra": ra, "dec": dec, "time": at.to_string() }),
                    "separation_degrees",
                )
                .await;
                least = least.min(separation);
            }
            at = shifted(at, STEP);
        }
    }
    let answered = entry["moon_separation_degrees"]
        .as_f64()
        .unwrap_or_else(|| panic!("no Moon separation in {entry}"));
    assert!(
        (answered - least).abs() < 1e-6,
        "{slug}'s Moon separation is {answered}, not the least {least}"
    );
}
