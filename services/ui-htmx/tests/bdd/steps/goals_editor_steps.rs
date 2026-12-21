//! Steps for `goals_editor.feature` — the review page's goal chips and
//! their editor rows, over a real rp seeded through its own tools.
//!
//! A goal is named by its place in the editor, 1-based; its fields by
//! the words the feature uses (`filter`, `exposure`, `frames`,
//! `binning`, `camera`, `readout-mode`, `gain`, `offset`). Menus are
//! chosen by an option's text, as an operator reads them, and a choice
//! that triggers a swap (**Other…**, **Custom…**) is sent as htmx sends
//! it.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::dom;
use crate::world::{GoalRig, UiWorld};

/// The Given-seeded coordinates, as the targets suite seeds them.
const SEED_RA_HOURS: f64 = 5.5;
const SEED_DEC_DEGREES: f64 = 10.0;

/// The names in a comma-separated list.
fn names(list: &str) -> Vec<String> {
    list.split(',').map(|s| s.trim().to_string()).collect()
}

/// The goal field a feature's word names.
pub fn goal_field(word: &str) -> &'static str {
    match word {
        "filter" => "filter",
        "exposure" => "exposure_duration",
        "frames" => "desired_count",
        "binning" => "binning",
        "camera" => "camera",
        "readout-mode" | "readout mode" => "readout_mode",
        "gain" => "gain",
        "offset" => "offset",
        other => panic!("no goal field for {other:?}"),
    }
}

/// The key of the editor's `ordinal`-th goal (1-based).
pub fn goal_key(world: &UiWorld, ordinal: usize) -> String {
    let goals = dom::goals(&world.last_body);
    goals
        .get(ordinal.checked_sub(1).expect("goals count from 1"))
        .unwrap_or_else(|| panic!("no goal {ordinal} among {goals:?}:\n{}", world.last_body))
        .key
        .clone()
}

/// The control of goal `ordinal`'s field `word`.
fn goal_control(world: &UiWorld, ordinal: usize, word: &str) -> (String, dom::Control) {
    let name = format!("goal[{}][{}]", goal_key(world, ordinal), goal_field(word));
    let control = dom::control(&world.last_body, &name)
        .unwrap_or_else(|| panic!("no {name} in:\n{}", world.last_body));
    (name, control)
}

/// Choose `choice` — an option's text, or its value — in goal
/// `ordinal`'s `word` menu: a choice the menu's `hx-trigger` names swaps
/// the goal's row as htmx does; any other is an edit the next save or
/// swap carries.
pub async fn choose(world: &mut UiWorld, ordinal: usize, word: &str, choice: &str) {
    let (name, control) = goal_control(world, ordinal, word);
    let dom::Control::Select(menu) = control else {
        panic!("{name} is not a menu:\n{}", world.last_body);
    };
    let value = menu
        .labels
        .iter()
        .position(|label| label == choice)
        .or_else(|| menu.options.iter().position(|value| value == choice))
        .and_then(|index| menu.options.get(index))
        .unwrap_or_else(|| panic!("{name} offers no {choice:?}: {menu:?}"))
        .clone();
    let triggers = menu
        .hx_trigger
        .as_deref()
        .is_some_and(|trigger| trigger.contains(&format!("target.value=='{value}'")));
    if triggers {
        let key = goal_key(world, ordinal);
        world
            .press_goal_control(
                Some(&key),
                &format!(r#"select[name="{name}"]"#),
                Some((&name, &value)),
            )
            .await;
    } else {
        world.form_edits.push((name, value));
    }
}

/// Type `text` into goal `ordinal`'s `word` input.
pub fn type_into(world: &mut UiWorld, ordinal: usize, word: &str, text: &str) {
    let (name, control) = goal_control(world, ordinal, word);
    assert!(
        matches!(control, dom::Control::Input { ref kind, .. } if kind == "text"),
        "{name} takes no typing: {control:?}"
    );
    world.form_edits.push((name, text.to_string()));
}

/// Set goal `ordinal`'s `word` the way its control takes it: choose in a
/// menu, type into an input.
pub async fn set_field(world: &mut UiWorld, ordinal: usize, word: &str, value: &str) {
    match goal_control(world, ordinal, word).1 {
        dom::Control::Select(_) => choose(world, ordinal, word, value).await,
        dom::Control::Input { .. } => type_into(world, ordinal, word, value),
    }
}

/// Press **Add goal**: its blank row is appended to the editor.
pub async fn add_goal(world: &mut UiWorld) {
    world
        .press_goal_control(None, "button.add-goal", None)
        .await;
}

/// The goals of a table of a header row (`filter`, `binning`,
/// `exposure`, `frames`, `readout mode`, `gain`, `offset`) and a row per
/// goal, as rp's tool wire spells them; a blank camera setting is left
/// out.
fn table_goals(step: &Step) -> Vec<Value> {
    let table = step.table.as_ref().expect("a table of goals");
    let (header, rows) = table.rows.split_first().expect("a header row");
    rows.iter()
        .map(|row| {
            let mut goal = serde_json::Map::new();
            for (column, cell) in header.iter().zip(row) {
                let field = match column.as_str() {
                    "exposure" => "exposure_duration",
                    "frames" => "desired_count",
                    other => goal_field(other),
                };
                let value = match field {
                    "desired_count" | "gain" | "offset" if !cell.is_empty() => {
                        json!(cell.parse::<i64>().expect("a whole number"))
                    }
                    _ => json!(cell),
                };
                if !cell.is_empty() || !matches!(field, "readout_mode" | "gain" | "offset") {
                    goal.insert(field.to_string(), value);
                }
            }
            Value::Object(goal)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(
    expr = "a running rp orchestrator whose rig offers the filters {string}, binnings up to {int} and the readout modes {string}"
)]
async fn rp_on_goal_rig(world: &mut UiWorld, filters: String, max_bin: u32, modes: String) {
    world
        .start_rp_with_goal_rig(GoalRig {
            filters: names(&filters),
            max_bin,
            readout_modes: names(&modes),
        })
        .await;
}

#[given(expr = "rp restarts with its imaging camera taking binnings up to {int}")]
async fn rp_restarts_with_max_bin(world: &mut UiWorld, max_bin: u32) {
    world.restart_rp_with_goal_rig_max_bin(max_bin).await;
}

#[given(expr = "I have added the {word} target {string} with these goals:")]
async fn target_with_goals(world: &mut UiWorld, state: String, name: String, step: &Step) {
    let active = match state.as_str() {
        "active" => true,
        "pending" => false,
        other => panic!("a target is active or pending, not {other:?}"),
    };
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": SEED_DEC_DEGREES,
            "active": active,
            "goals": table_goals(step)
        }))
        .await;
}

#[given(
    expr = "the data directory holds {int} frame(s) of {string} in filter {string} binning {string} exposing {string}"
)]
fn frames_on_disk(
    world: &mut UiWorld,
    count: u32,
    slug: String,
    filter: String,
    binning: String,
    exposure: String,
) {
    world.seed_frames(&slug, &filter, &binning, &exposure, count);
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(expr = "I open goal {int}")]
async fn open_goal(world: &mut UiWorld, ordinal: usize) {
    let key = goal_key(world, ordinal);
    let chip = format!(r#"#goal-rows > [data-key="{key}"]"#);
    world.opened_chip = Some((key.clone(), dom::controls_within(&world.last_body, &chip)));
    world
        .press_goal_control(Some(&key), "button.goal-chip-open", None)
        .await;
}

#[when(expr = "I press Done on goal {int}")]
async fn close_goal(world: &mut UiWorld, ordinal: usize) {
    let key = goal_key(world, ordinal);
    world
        .press_goal_control(Some(&key), "button.goal-done", None)
        .await;
}

#[when(expr = "I choose {string} in goal {int}'s {word} menu")]
async fn choose_in_menu(world: &mut UiWorld, choice: String, ordinal: usize, word: String) {
    choose(world, ordinal, &word, &choice).await;
}

#[when(expr = "I type {string} into goal {int}'s {word}")]
fn type_into_goal(world: &mut UiWorld, text: String, ordinal: usize, word: String) {
    type_into(world, ordinal, &word, &text);
}

#[when("I add a goal")]
async fn press_add_goal(world: &mut UiWorld) {
    add_goal(world).await;
}

#[when("I save the review form")]
async fn save_review_form(world: &mut UiWorld) {
    let edits = std::mem::take(&mut world.form_edits);
    let edits: Vec<(&str, &str)> = edits
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    world.submit_rendered_form(&edits).await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then("the goal chips read:")]
fn goal_chips_read(world: &mut UiWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of chips");
    let (header, rows) = table.rows.split_first().expect("a header row");
    assert_eq!(
        header,
        &["goal", "camera", "progress"],
        "the table's columns"
    );
    let chips: Vec<Vec<String>> = dom::goals(&world.last_body)
        .into_iter()
        .filter(|goal| !goal.open)
        .map(|goal| {
            let chip = format!(r#"#goal-rows > [data-key="{}"]"#, goal.key);
            ["goal-chip-label", "goal-chip-camera", "goal-chip-count"]
                .iter()
                .map(|class| {
                    dom::texts(&world.last_body, &format!("{chip} .{class}"))
                        .pop()
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    assert_eq!(&chips, rows, "the chips in:\n{}", world.last_body);
}

#[then(expr = "the review header reads {string}")]
fn review_header_reads(world: &mut UiWorld, expected: String) {
    assert_eq!(
        dom::texts(&world.last_body, ".integration"),
        [expected],
        "the integration line in:\n{}",
        world.last_body
    );
}

#[then(expr = "goal {int} is open as its editor row")]
fn goal_is_open(world: &mut UiWorld, ordinal: usize) {
    let key = goal_key(world, ordinal);
    assert!(
        dom::matches(
            &world.last_body,
            &format!(r#"#goal-rows > .goal-row[data-key="{key}"]"#)
        ),
        "goal {ordinal} is not open:\n{}",
        world.last_body
    );
}

#[then(expr = "goal {int} rests as a chip carrying the fields it opened with")]
fn goal_rests_as_it_opened(world: &mut UiWorld, ordinal: usize) {
    let key = goal_key(world, ordinal);
    let chip = format!(r#"#goal-rows > .goal-chip[data-key="{key}"]"#);
    let (opened_key, opened) = world.opened_chip.clone().expect("no goal was opened");
    assert_eq!(key, opened_key, "goal {ordinal} is not the goal opened");
    assert_eq!(
        dom::controls_within(&world.last_body, &chip),
        opened,
        "the chip's fields in:\n{}",
        world.last_body
    );
}

#[then(expr = "goal {int}'s {word} menu offers, with {string} chosen:")]
fn menu_offers(world: &mut UiWorld, ordinal: usize, word: String, chosen: String, step: &Step) {
    let table = step.table.as_ref().expect("a table of options");
    let expected: Vec<String> = table
        .rows
        .iter()
        .map(|row| row.first().expect("an option per row").clone())
        .collect();
    let (name, control) = goal_control(world, ordinal, &word);
    let dom::Control::Select(menu) = control else {
        panic!("{name} is not a menu:\n{}", world.last_body);
    };
    assert_eq!(menu.labels, expected, "{name}'s options");
    assert_eq!(menu.selected_label, Some(chosen), "{name}'s chosen option");
}

#[then(expr = "goal {int}'s {word} is a text input showing {string}")]
fn text_input_shows(world: &mut UiWorld, ordinal: usize, word: String, expected: String) {
    let (name, control) = goal_control(world, ordinal, &word);
    match control {
        dom::Control::Input { kind, value } if kind == "text" => {
            assert_eq!(value, expected, "{name}");
        }
        other => panic!("{name} is not a text input: {other:?}"),
    }
}

#[then(expr = "goal {int} is flagged {string}")]
fn goal_is_flagged(world: &mut UiWorld, ordinal: usize, flag: String) {
    let key = goal_key(world, ordinal);
    assert!(
        dom::text_contains(
            &world.last_body,
            &format!(r#"#goal-rows > [data-key="{key}"] .goal-flag"#),
            &flag
        ),
        "goal {ordinal} carries no flag {flag:?}:\n{}",
        world.last_body
    );
}

#[then("the review page confirms the save")]
fn save_confirmed(world: &mut UiWorld) {
    assert!(
        dom::text_contains(&world.last_body, ".banner.ok", "Saved."),
        "no saved banner:\n{}",
        world.last_body
    );
}

#[then(expr = "the stored goals of {string} are:")]
async fn stored_goals_are(world: &mut UiWorld, slug: String, step: &Step) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    assert_eq!(target["goals"], Value::Array(table_goals(step)), "{target}");
}
