//! Steps for `goals_editor.feature` — the review page's goal chips and
//! their editor rows, over a real rp seeded through its own tools.
//!
//! A goal is named by its place in the editor, 1-based; its fields by
//! the words the feature uses (`filter`, `form`, `exposure`, `frames`,
//! `integration`, `fallback-sub`, `binning`, `readout-mode`, `gain`, `offset`, `settings-in-use`).
//! Menus are chosen by an option's text, as an operator reads them, and
//! a choice that triggers a swap (**Other…**, any choice of **Settings
//! in use**) is sent as htmx sends it.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::dom;
use crate::world::{GoalRig, UiWorld};

/// The Given-seeded coordinates, as the targets suite seeds them.
pub const SEED_RA_HOURS: f64 = 5.5;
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
        "form" => "form",
        "integration" => "integration",
        "fallback-sub" | "fallback sub" => "fallback_sub",
        "binning" => "binning",
        "settings-in-use" => "fill",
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
/// `ordinal`'s `word` menu: on a menu with an `hx-get`, a choice that
/// fires its trigger — the `hx-trigger` filter naming it, or any choice
/// without one, since htmx triggers a `<select>` on its `change` —
/// swaps the goal's row as htmx does; any other is an edit the next save
/// or swap carries, whose `input` fires the row's own trigger.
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
    let triggers = menu.hx_get.is_some()
        && menu
            .hx_trigger
            .as_deref()
            .is_none_or(|trigger| trigger.contains(&format!("target.value=='{value}'")));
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
        row_input(world, ordinal).await;
    }
}

/// Type `text` into goal `ordinal`'s `word` input: an edit the next save
/// or swap carries, whose `input` fires the row's own trigger.
pub async fn type_into(world: &mut UiWorld, ordinal: usize, word: &str, text: &str) {
    let (name, control) = goal_control(world, ordinal, word);
    assert!(
        matches!(control, dom::Control::Input { ref kind, .. } if kind == "text"),
        "{name} takes no typing: {control:?}"
    );
    world.form_edits.push((name, text.to_string()));
    row_input(world, ordinal).await;
}

/// An edit's `input` event reaching goal `ordinal`'s element, as it
/// bubbles from the field: fire the element's own `hx-get` when its
/// `hx-trigger` listens for `input`, as htmx does once the trigger's
/// pause ends.
async fn row_input(world: &mut UiWorld, ordinal: usize) {
    let key = goal_key(world, ordinal);
    let goal = format!(r#"#goal-rows > [data-key="{key}"]"#);
    let listens = dom::attr(&world.last_body, &goal, "hx-trigger")
        .is_some_and(|trigger| trigger.split_whitespace().next() == Some("input"));
    if listens {
        world.press_goal_control(Some(&key), "", None).await;
    }
}

/// Set goal `ordinal`'s `word` the way its control takes it: choose in a
/// menu, type into an input.
pub async fn set_field(world: &mut UiWorld, ordinal: usize, word: &str, value: &str) {
    match goal_control(world, ordinal, word).1 {
        dom::Control::Select(_) => choose(world, ordinal, word, value).await,
        dom::Control::Input { .. } => type_into(world, ordinal, word, value).await,
    }
}

/// Press **Add goal**: its blank row is appended to the editor.
pub async fn add_goal(world: &mut UiWorld) {
    world
        .press_goal_control(None, "button.add-goal", None)
        .await;
}

/// The goals of a table of a header row (`filter`, `binning`,
/// `exposure`, `frames`, `integration`, `fallback sub`, `readout mode`,
/// `gain`, `offset`) and a row per goal, as rp's tool wire spells them; a
/// blank cell is a field the goal does not carry.
pub fn table_goals(step: &Step) -> Vec<Value> {
    let table = step.table.as_ref().expect("a table of goals");
    let (header, rows) = table.rows.split_first().expect("a header row");
    rows.iter()
        .map(|row| {
            let mut goal = serde_json::Map::new();
            for (column, cell) in header.iter().zip(row) {
                if cell.is_empty() {
                    continue;
                }
                let field = goal_field(column);
                let value = match field {
                    "desired_count" | "gain" | "offset" => {
                        json!(cell.parse::<i64>().expect("a whole number"))
                    }
                    _ => json!(cell),
                };
                goal.insert(field.to_string(), value);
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
            dark_exposures: Vec::new(),
        })
        .await;
}

#[given(expr = "rp restarts with its imaging camera taking binnings up to {int}")]
async fn rp_restarts_with_max_bin(world: &mut UiWorld, max_bin: u32) {
    world
        .restart_rp_with_goal_rig(|rig| rig.max_bin = max_bin)
        .await;
}

#[given(expr = "rp restarts with its imaging camera's dark exposures {string}")]
async fn rp_restarts_with_dark_exposures(world: &mut UiWorld, exposures: String) {
    world
        .restart_rp_with_goal_rig(|rig| rig.dark_exposures = names(&exposures))
        .await;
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
async fn type_into_goal(world: &mut UiWorld, text: String, ordinal: usize, word: String) {
    type_into(world, ordinal, &word, &text).await;
}

#[when("I add a goal")]
async fn press_add_goal(world: &mut UiWorld) {
    add_goal(world).await;
}

#[when(expr = "I press Remove on goal {int}")]
async fn remove_goal(world: &mut UiWorld, ordinal: usize) {
    let key = goal_key(world, ordinal);
    world
        .press_goal_control(Some(&key), "button.remove-goal", None)
        .await;
}

#[when("I press Save in the goals card")]
async fn save_from_goals_card(world: &mut UiWorld) {
    // The goals card's Save is a submit button of the review form, so it
    // submits what the page's Save submits.
    assert!(
        dom::matches(
            &world.last_body,
            r#"form#target-form #goals #goals-unsaved button[type="submit"]"#
        ),
        "no Save in the goals card:\n{}",
        world.last_body
    );
    submit_with_edits(world).await;
}

#[when("I save the review form")]
async fn save_review_form(world: &mut UiWorld) {
    submit_with_edits(world).await;
}

/// Submit the review form with the operator's edits.
async fn submit_with_edits(world: &mut UiWorld) {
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

/// The class of the part of a chip a chips table's column reads.
fn chip_part(column: &str) -> &'static str {
    match column {
        "goal" => "goal-chip-label",
        "camera" => "goal-chip-camera",
        "progress" => "goal-chip-count",
        "mark" => "goal-unsaved",
        other => panic!("no chip part for the column {other:?}"),
    }
}

#[then("the goal chips read:")]
fn goal_chips_read(world: &mut UiWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of chips");
    let (header, rows) = table.rows.split_first().expect("a header row");
    let classes: Vec<&str> = header.iter().map(|column| chip_part(column)).collect();
    let chips: Vec<Vec<String>> = dom::goals(&world.last_body)
        .into_iter()
        .filter(|goal| !goal.open)
        .map(|goal| {
            let chip = format!(r#"#goal-rows > [data-key="{}"]"#, goal.key);
            classes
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

#[then(expr = "goal {int}'s {word} menu has {string} chosen")]
fn menu_has_chosen(world: &mut UiWorld, ordinal: usize, word: String, chosen: String) {
    let (name, control) = goal_control(world, ordinal, &word);
    let dom::Control::Select(menu) = control else {
        panic!("{name} is not a menu:\n{}", world.last_body);
    };
    assert_eq!(menu.selected_label, Some(chosen), "{name}'s chosen option");
}

#[then(expr = "the goals card says {string}")]
fn goals_card_says(world: &mut UiWorld, expected: String) {
    assert_eq!(
        dom::texts(
            &world.last_body,
            "#goals #goals-unsaved .goals-unsaved-text"
        ),
        [expected],
        "the goals card's banner in:\n{}",
        world.last_body
    );
}

#[then("the goals card shows no unsaved changes")]
fn goals_card_shows_nothing_unsaved(world: &mut UiWorld) {
    assert!(
        dom::matches(&world.last_body, "#goals #goals-unsaved"),
        "no element for the banner in:\n{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "#goals-unsaved *, .goal-unsaved"),
        "unsaved changes shown in:\n{}",
        world.last_body
    );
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

// ---------------------------------------------------------------------------
// @browser: the goals editor in a real browser
// ---------------------------------------------------------------------------

/// A bound for the browser's DOM polls: about 10 s at 100 ms an
/// iteration, room for a page load and a fragment on a busy host.
const BROWSER_POLLS: usize = 100;

/// Goal `ordinal` (1-based) of the goals editor in the live DOM.
fn browser_goal(ordinal: usize) -> String {
    format!("#goal-rows > :nth-child({ordinal})")
}

/// Poll the live DOM until the text of the element matching `css` is
/// `expected`; returns the last text read.
async fn wait_text_is(world: &UiWorld, css: &str, expected: &str) -> String {
    let browser = world.browser();
    let mut text = String::new();
    for _ in 0..BROWSER_POLLS {
        text = browser.text_of(css).await;
        if text == expected {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    text
}

#[when(expr = "I open the review page for {string} in a browser")]
async fn open_review_in_browser(world: &mut UiWorld, slug: String) {
    world.browser_goto(&format!("/targets/{slug}")).await;
    assert!(
        world
            .browser()
            .wait_present("#goals #goal-rows > .goal-chip", BROWSER_POLLS)
            .await,
        "the review page's goals never appeared in the browser"
    );
    world.wait_review_sky(BROWSER_POLLS).await;
}

#[when(expr = "I open goal {int} in the browser")]
async fn open_goal_in_browser(world: &mut UiWorld, ordinal: usize) {
    let goal = browser_goal(ordinal);
    let browser = world.browser();
    assert!(
        browser
            .click_and_wait_replaced(
                &format!("{goal}.goal-chip button.goal-chip-open"),
                &goal,
                BROWSER_POLLS
            )
            .await,
        "goal {ordinal}'s chip never gave way to its editor row in the browser"
    );
    assert!(
        browser
            .wait_present(&format!("{goal}.goal-row"), BROWSER_POLLS)
            .await,
        "goal {ordinal} never opened as its row in the browser"
    );
}

#[when(expr = "I type {string} into goal {int}'s {word} in the browser")]
async fn type_into_goal_in_browser(
    world: &mut UiWorld,
    text: String,
    ordinal: usize,
    word: String,
) {
    let css = format!(
        r#"{}.goal-row input[name$="[{}]"]"#,
        browser_goal(ordinal),
        goal_field(&word)
    );
    world.browser().type_text(&css, &text).await;
}

#[when(expr = "I choose {string} in goal {int}'s {word} menu in the browser")]
async fn choose_in_browser(world: &mut UiWorld, choice: String, ordinal: usize, word: String) {
    let css = format!(
        r#"{}.goal-row select[name$="[{}]"]"#,
        browser_goal(ordinal),
        goal_field(&word)
    );
    world.browser().choose(&css, &choice).await;
}

#[then(expr = "the browser's goal {int} shows {word} {string}")]
async fn browser_goal_shows(world: &mut UiWorld, ordinal: usize, word: String, expected: String) {
    // A field's value is a property the swap's new row carries, so poll
    // until the row drawn again holds it.
    let css = format!(
        r#"{}.goal-row [name$="[{}]"]"#,
        browser_goal(ordinal),
        goal_field(&word)
    );
    let browser = world.browser();
    let mut shown = None;
    for _ in 0..BROWSER_POLLS {
        shown = browser.prop_of(&css, "value").await;
        if shown.as_deref() == Some(expected.as_str()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        shown.as_deref(),
        Some(expected.as_str()),
        "goal {ordinal}'s {word} in the browser"
    );
}

#[when(expr = "I press Done on goal {int} in the browser")]
async fn done_in_browser(world: &mut UiWorld, ordinal: usize) {
    let goal = browser_goal(ordinal);
    let browser = world.browser();
    browser
        .click(&format!("{goal}.goal-row button.goal-done"))
        .await;
    assert!(
        browser
            .wait_present(&format!("{goal}.goal-chip"), BROWSER_POLLS)
            .await,
        "goal {ordinal} never closed into its chip in the browser"
    );
}

#[when(expr = "I press Remove on goal {int} in the browser")]
async fn remove_in_browser(world: &mut UiWorld, ordinal: usize) {
    let goal = browser_goal(ordinal);
    assert!(
        world
            .browser()
            .click_and_wait_replaced(
                &format!("{goal}.goal-row button.remove-goal"),
                &format!("{goal}.goal-row"),
                BROWSER_POLLS,
            )
            .await,
        "goal {ordinal}'s row never left the page in the browser"
    );
}

#[when("I press Save in the browser's goals card")]
async fn save_goals_card_in_browser(world: &mut UiWorld) {
    world
        .browser()
        .click(r#"#goals #goals-unsaved button[type="submit"]"#)
        .await;
}

#[then(expr = "the browser's goal {int} reads {string} marked {string}")]
async fn browser_goal_reads(world: &mut UiWorld, ordinal: usize, progress: String, mark: String) {
    let goal = browser_goal(ordinal);
    let count = wait_text_is(world, &format!("{goal} .goal-chip-count"), &progress).await;
    assert_eq!(count, progress, "goal {ordinal}'s bar in the browser");
    let shown = world
        .browser()
        .text_of(&format!("{goal} .goal-unsaved"))
        .await;
    assert_eq!(shown, mark, "goal {ordinal}'s mark in the browser");
}

#[then(expr = "the browser's goals card says {string}")]
async fn browser_goals_card_says(world: &mut UiWorld, expected: String) {
    let said = wait_text_is(world, "#goals-unsaved .goals-unsaved-text", &expected).await;
    assert_eq!(said, expected, "the goals card's banner in the browser");
}

#[then(expr = "the browser's review page says {string}")]
async fn browser_review_page_says(world: &mut UiWorld, message: String) {
    assert!(
        world
            .browser()
            .wait_text_contains("#targets-page .banner.ok", &message, BROWSER_POLLS)
            .await,
        "the review page never said {message:?} in the browser"
    );
}

#[then("the browser's goals card shows no unsaved changes")]
async fn browser_goals_card_shows_nothing_unsaved(world: &mut UiWorld) {
    let source = world.browser().page_source().await;
    assert!(
        dom::matches(&source, "#goals #goals-unsaved"),
        "no element for the banner in the browser:\n{source}"
    );
    assert!(
        !dom::matches(&source, "#goals-unsaved *, .goal-unsaved"),
        "unsaved changes shown in the browser:\n{source}"
    );
}
