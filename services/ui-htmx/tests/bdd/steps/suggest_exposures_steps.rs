//! Steps for `suggest_exposures.feature` — the framing view's **Suggest
//! exposures** over the real `exposure-model`, reached through rp's catalog.
//!
//! Each scenario seeds the provider's store through its own library before
//! the provider starts (redb admits one process at a time), starts the
//! provider, then rp with it registered, its camera and wheel at an address
//! nothing answers on. The panel's controls are pressed as htmx presses
//! them: a control's own `hx-get` or `hx-post` with the fields it includes,
//! the answer filled in where the control or the answer says.

use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::ServiceHandle;
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use exposure_model::store::ExposureModelStore;
use serde_json::{json, Value};
use tempfile::TempDir;

use crate::dom;
use crate::steps::goals_editor_steps::table_goals;
use crate::world::{UiWorld, GOAL_RIG_PATTERN};

/// The registration name rp knows the provider by.
const PROVIDER_NAME: &str = "exposure-model";

/// The tools the provider offers, every one registered ungated
/// (docs/services/exposure-model.md § Registration in `rp`).
const PROVIDER_TOOLS: [&str; 11] = [
    "characterize_mode",
    "get_camera_modes",
    "grade_frames",
    "fit_sky_model",
    "get_sky_fits",
    "predict_sky",
    "collect_highlights",
    "get_highlights",
    "recommend_exposures",
    "score_frames",
    "get_model_record",
];

/// The rp tools the provider calls — the registration's `requires_tools`.
const REQUIRED_RP_TOOLS: [&str; 17] = [
    "get_train_info",
    "get_camera_info",
    "get_cover_state",
    "close_cover",
    "open_cover",
    "calibrator_on",
    "calibrator_off",
    "capture",
    "publish_exposure_model",
    "get_site",
    "list_frames",
    "record_grading",
    "get_target",
    "get_target_context",
    "acquire_train_lease",
    "renew_train_lease",
    "release_train_lease",
];

/// The `UniqueID` the store's records are kept under.
const CAMERA_UNIQUE_ID: &str = "suggest-exposures-camera";

/// The camera's `dark_exposures`, the ladder a sub is chosen from.
const DARK_EXPOSURES: [&str; 5] = ["30s", "1m", "2m", "5m", "10m"];

/// A bound for the browser's DOM polls: about 10 s at 100 ms an iteration.
const BROWSER_POLLS: usize = 100;

fn suggestion(filter: &str) -> String {
    format!(r#"#exposures-answer .suggestion[data-filter="{filter}"]"#)
}

/// The class of the card's line a feature names.
fn line_class(line: &str) -> &'static str {
    match line {
        "sky" => "suggestion-sky",
        "read noise" => "suggestion-read-noise",
        "target" => "suggestion-target",
        "stars" => "suggestion-stars",
        "overhead" => "suggestion-overhead",
        other => panic!("a suggestion has no line {other:?}"),
    }
}

fn names(list: &str) -> Vec<String> {
    list.split(',')
        .map(|name| name.trim().to_string())
        .collect()
}

/// The provider's store, opened to seed it: nothing else may have it open.
async fn seeded_store(world: &mut UiWorld) -> ExposureModelStore {
    ExposureModelStore::open(world.exposure_store_path())
        .await
        .expect("open exposure-model's store for seeding")
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(
    expr = "exposure-model holds the imaging camera measured at {string}, gain {int} and offset {int}"
)]
async fn measured_camera(world: &mut UiWorld, readout_mode: String, gain: i32, offset: i32) {
    let record = serde_json::from_value(json!({
        "camera_id": "main-cam", "unique_id": CAMERA_UNIQUE_ID, "driver_version": "1.0",
        "readout_mode": readout_mode, "gain": gain, "offset": offset, "binning": "1x1",
        "bias_adu": 487.3, "conversion_gain_e_per_adu": 0.337, "read_noise_e": 1.3,
        "temporal_noise_e": 1.2, "usable_well_e": 21000.0, "saturation_adu": 62800.0,
        "max_adu": 65535, "brightness": 40, "levels": [],
        "measured_at": "2026-12-28T17:20:03Z"
    }))
    .expect("a camera mode's record");
    world.measured_mode = Some((readout_mode, gain, offset));
    seeded_store(world)
        .await
        .put(record)
        .await
        .expect("seed the camera mode");
}

#[given("exposure-model holds a sky with these typical dark levels:")]
async fn fitted_sky(world: &mut UiWorld, step: &Step) {
    let (readout_mode, gain, offset) = world
        .measured_mode
        .clone()
        .expect("the camera's mode is seeded first");
    let table = step.table.as_ref().expect("a table of dark levels");
    let levels: Vec<(&str, f64)> = table
        .rows
        .iter()
        .skip(1)
        .map(|row| (row[0].as_str(), row[1].parse().expect("a rate")))
        .collect();
    let filters: Vec<Value> = levels
        .iter()
        .map(|(filter, _)| {
            json!({ "filter": filter, "scale_e_per_s_per_nl": 0.012, "frames": 120,
                    "moonlit_frames": 60, "typical_airmass": 1.3, "typical_moonlight_nl": 0.0,
                    "typical_hfr_px": 1.4 })
        })
        .collect();
    let dark: Vec<Value> = levels
        .iter()
        .map(|(filter, rate)| {
            json!({ "filter": filter, "readout_mode": readout_mode, "gain": gain,
                    "offset": offset, "binning": "1x1", "rate_e_per_s": rate, "targets": 3 })
        })
        .collect();
    let record = serde_json::from_value(json!({
        "train_id": "main", "camera_id": "main-cam", "unique_id": CAMERA_UNIQUE_ID,
        "fitted_at": "2026-12-28T18:00:00Z",
        "frames": { "read": 360, "used": 360, "moonlit": 180, "no_sky_temperature": 0,
                    "left_out": [] },
        "airmass_term": 0.45, "airmass_term_fitted": true,
        "extinction_mag_per_airmass": 0.12, "extinction_fitted": true,
        "residuals": { "rms_ln": 0.02, "median_abs_ln": 0.01, "outliers": 0 },
        "filters": filters, "typical_dark_levels": dark
    }))
    .expect("a sky fit's record");
    seeded_store(world)
        .await
        .put_sky_fit(record)
        .await
        .expect("seed the sky fit");
}

/// rp on the framing suite's rig with a filter wheel in the train, whose
/// camera lists the store's measured mode and a ladder of dark exposures.
fn rig(world: &mut UiWorld, filters: &str, pattern: &str) -> Value {
    let modes = world.measured_mode.iter().map(|(mode, _, _)| mode.clone());
    let modes = modes.collect();
    let ladder = DARK_EXPOSURES.map(str::to_string).to_vec();
    let mut config = world.suggest_rig_config(names(filters), modes, ladder);
    config["session"]["file_naming_pattern"] = json!(pattern);
    config
}

/// Start the provider on the scenario's store, then rp with it registered.
/// rp's relay starts first (testing.md §5.1), so the provider's config can
/// name rp's MCP URL before rp exists.
async fn start_provider_then_rp(world: &mut UiWorld, mut config: Value) {
    let relay = RestartRelay::start().await;
    let provider_config = json!({
        "mcp_server_url": format!("{}/mcp", relay.base_url()),
        "store_path": world.exposure_store_path(),
        "server": { "port": 0, "bind_address": "127.0.0.1" }
    });
    let config_path =
        bdd_infra::rp_harness::write_temp_config_file("exposure-model-config", &provider_config)
            .await;
    let provider = ServiceHandle::start(PROVIDER_NAME, &config_path).await;
    let gate: serde_json::Map<String, Value> = PROVIDER_TOOLS
        .iter()
        .map(|tool| ((*tool).to_string(), json!("none")))
        .collect();
    let plugin = json!({
        "name": PROVIDER_NAME,
        "type": "tool_provider",
        "mcp_server_url": format!("{}/mcp", provider.base_url()),
        "gate": gate,
        "requires_tools": REQUIRED_RP_TOOLS,
    });
    match config["plugins"].as_array_mut() {
        Some(plugins) => plugins.push(plugin),
        None => config["plugins"] = json!([plugin]),
    }
    world.exposure_model = Some(provider);
    world.start_rp_with_config(&config).await;
    relay.forward_to(world.rp_port);
    world.rp_relay = Some(relay);
}

#[given(
    expr = "a running rp orchestrator with exposure-model registered, whose wheel holds {string}"
)]
async fn rp_with_provider(world: &mut UiWorld, filters: String) {
    let config = rig(world, &filters, GOAL_RIG_PATTERN);
    start_provider_then_rp(world, config).await;
}

#[given(
    expr = "a running rp orchestrator with exposure-model registered, whose wheel holds {string} and whose file naming pattern is {string}"
)]
async fn rp_with_provider_and_pattern(world: &mut UiWorld, filters: String, pattern: String) {
    let config = rig(world, &filters, &pattern);
    start_provider_then_rp(world, config).await;
}

/// The provider on a store of its own that holds nothing.
#[given(
    expr = "a running rp orchestrator with an exposure-model that has measured nothing registered, whose wheel holds {string}"
)]
async fn rp_with_empty_provider(world: &mut UiWorld, filters: String) {
    let config = rig(world, &filters, GOAL_RIG_PATTERN);
    world.exposure_store = Some(TempDir::new().expect("a store directory of its own"));
    start_provider_then_rp(world, config).await;
}

#[given(expr = "a running rp orchestrator without exposure-model, whose wheel holds {string}")]
async fn rp_without_provider(world: &mut UiWorld, filters: String) {
    let config = rig(world, &filters, GOAL_RIG_PATTERN);
    world.start_rp_with_config(&config).await;
}

#[given(expr = "I have added the catalogue's {string} as a pending target")]
async fn catalogue_target(world: &mut UiWorld, name: String) {
    world
        .add_target_via_mcp(json!({ "catalog_ref": name, "active": false }))
        .await;
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when("I press Suggest exposures")]
async fn press_suggest(world: &mut UiWorld) {
    world
        .press_exposures_control("button.framing-suggest", &[])
        .await;
}

#[when("I close the suggestion")]
async fn close_suggestion(world: &mut UiWorld) {
    world
        .press_exposures_control("button.exposures-close", &[])
        .await;
}

/// `ratio` is each filter's parts, `L 4, R 1`; a filter it does not name is
/// left blank.
#[when(expr = "I ask for {string} in the ratio {string}")]
async fn ask(world: &mut UiWorld, total: String, ratio: String) {
    let parts: Vec<(String, String)> = names(&ratio)
        .iter()
        .map(|entry| {
            let (filter, parts) = entry.split_once(' ').expect("a filter and its parts");
            (format!("parts[{filter}]"), parts.to_string())
        })
        .collect();
    let mut fields = dom::controls_within(&world.last_body, "#exposures-form");
    for (name, value) in &mut fields {
        if name == "total" {
            value.clone_from(&total);
        } else if name.starts_with("parts[") {
            *value = parts
                .iter()
                .find(|(part, _)| part == name)
                .map_or_default(|(_, parts)| parts.clone());
        }
    }
    for (name, _) in &parts {
        assert!(
            fields.iter().any(|(field, _)| field == name),
            "the form has no {name}: {fields:?}"
        );
    }
    world.kept_goals.clear();
    world
        .press_exposures_control("form#exposures-form", &fields)
        .await;
}

#[when(expr = "I {word} the target's goal {int}")]
fn keep_or_drop(world: &mut UiWorld, choice: String, ordinal: usize) {
    let keep = match choice.as_str() {
        "keep" => true,
        "drop" => false,
        other => panic!("a goal is kept or dropped, not {other:?}"),
    };
    world.kept_goals.insert(ordinal, keep);
}

#[when("I apply the suggested goals")]
async fn apply(world: &mut UiWorld) {
    let mut fields = dom::controls_within(&world.last_body, "#exposures-apply");
    let boxes: Vec<String> = dom::elements(&world.last_body, "#exposures-apply input[name=keep]")
        .into_iter()
        .map(|input| input["value"].clone())
        .collect();
    for (ordinal, keep) in &world.kept_goals {
        let value = &boxes[ordinal - 1];
        fields.retain(|(name, field)| name != "keep" || field != value);
        if *keep {
            fields.push(("keep".to_string(), value.clone()));
        }
    }
    world
        .press_exposures_control("form#exposures-apply", &fields)
        .await;
}

#[when(expr = "{string} is given these goals elsewhere:")]
async fn goals_elsewhere(world: &mut UiWorld, slug: String, step: &Step) {
    world
        .rp_tool(
            "set_goals",
            json!({ "slug": slug, "goals": table_goals(step) }),
        )
        .await
        .expect("set_goals over MCP failed");
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then("the framing view offers no Suggest exposures")]
fn no_button(world: &mut UiWorld) {
    assert!(
        dom::matches(&world.last_body, "button.framing-apply:not([disabled])"),
        "the view is not drawn:\n{}",
        world.last_body
    );
    assert!(
        !world.last_body.contains("Suggest exposures"),
        "{}",
        world.last_body
    );
}

#[then("the framing view shows no suggestion")]
fn no_panel(world: &mut UiWorld) {
    assert!(
        dom::matches(&world.last_body, "#framing-exposures"),
        "{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "#framing-exposures *"),
        "{}",
        world.last_body
    );
}

#[then(expr = "the suggestion's form asks for {string}")]
fn form_asks(world: &mut UiWorld, label: String) {
    let labels = dom::texts(&world.last_body, "#exposures-form label");
    assert!(labels.contains(&label), "{labels:?}");
}

#[then("the suggestion's ratio reads:")]
fn ratio_reads(world: &mut UiWorld, step: &Step) {
    let read: Vec<Vec<String>> = dom::controls_within(&world.last_body, "#exposures-form")
        .into_iter()
        .filter_map(|(name, parts)| {
            let filter = name.strip_prefix("parts[")?.strip_suffix(']')?.to_string();
            Some(vec![filter, parts])
        })
        .collect();
    let table = step.table.as_ref().expect("a table of parts");
    assert_eq!(read, table.rows[1..]);
}

#[then(expr = "the suggestions are headed {string}, {string} and {string}")]
fn headed(world: &mut UiWorld, first: String, second: String, third: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#exposures-answer .suggestion h3"),
        [first, second, third]
    );
}

#[then(expr = "the suggestion for {string} has the goal {string}")]
fn has_goal(world: &mut UiWorld, filter: String, goal: String) {
    let goals = dom::texts(
        &world.last_body,
        &format!("{} .suggestion-goal", suggestion(&filter)),
    );
    assert!(goals.contains(&goal), "{goals:?} in:\n{}", world.last_body);
}

#[then(expr = "the suggestion for {string} has a goal for star cores")]
fn has_star_cores(world: &mut UiWorld, filter: String) {
    let css = format!("{} .suggestion-goals li", suggestion(&filter));
    let goals = dom::texts(&world.last_body, &css);
    assert!(
        goals.len() == 2 && goals[1].starts_with("Star cores: "),
        "{goals:?}"
    );
}

/// The stored goals but the ones the provider suggests for star cores: a
/// fixed goal naming the camera's settings. How many such frames it asks
/// for, and how short, is the provider's own to test.
#[then(expr = "the stored goals of {string}, star cores aside, are:")]
async fn stored_goals_aside(world: &mut UiWorld, slug: String, step: &Step) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    let (cores, goals): (Vec<&Value>, Vec<&Value>) = target["goals"]
        .as_array()
        .expect("goals")
        .iter()
        .partition(|goal| goal["desired_count"].is_u64() && goal["readout_mode"].is_string());
    assert!(!cores.is_empty(), "no star cores were suggested: {target}");
    assert_eq!(goals, table_goals(step).iter().collect::<Vec<_>>());
}

/// The card's line, as its text.
fn card_line(world: &UiWorld, filter: &str, line: &str) -> String {
    let css = format!("{} .{}", suggestion(filter), line_class(line));
    dom::texts(&world.last_body, &css)
        .pop()
        .unwrap_or_else(|| panic!("no {css} in:\n{}", world.last_body))
}

#[then(expr = "the suggestion for {string} says {string} of its {string}")]
fn says(world: &mut UiWorld, filter: String, words: String, line: String) {
    let text = card_line(world, &filter, &line);
    assert!(text.contains(&words), "{line}: {text}");
}

#[then(expr = "the suggestion for {string} says {string} of its {string}, as an estimate")]
fn says_as_estimate(world: &mut UiWorld, filter: String, words: String, line: String) {
    let text = card_line(world, &filter, &line);
    assert!(text.contains(&words), "{line}: {text}");
    let mark = format!("{} .{} .estimate", suggestion(&filter), line_class(&line));
    assert_eq!(dom::texts(&world.last_body, &mark), ["estimate"], "{text}");
}

#[then(expr = "the suggestion for {string} gives reasons")]
fn gives_reasons(world: &mut UiWorld, filter: String) {
    let css = format!("{} .suggestion-reasons li", suggestion(&filter));
    assert!(
        dom::count(&world.last_body, &css) > 1,
        "{}",
        world.last_body
    );
}

#[then(
    expr = "the suggestion for {string} has no goal and says its mode and sub are the operator's to set"
)]
fn no_goal(world: &mut UiWorld, filter: String) {
    let card = suggestion(&filter);
    assert!(!dom::matches(
        &world.last_body,
        &format!("{card} .suggestion-goal")
    ));
    assert!(
        dom::text_contains(&world.last_body, &card, "yours to set in the goals editor"),
        "{}",
        world.last_body
    );
    assert!(
        dom::text_contains(&world.last_body, &card, "the model has no sky for it"),
        "{}",
        world.last_body
    );
}

#[then("the suggestion lists the target's goals:")]
fn lists_goals(world: &mut UiWorld, step: &Step) {
    let html = &world.last_body;
    let row = "#exposures-apply .held-goal";
    let read: Vec<Vec<String>> = (1..=dom::count(html, row))
        .map(|ordinal| {
            let row = format!("{row}:nth-child({ordinal})");
            let part = |css: &str| {
                dom::texts(html, &format!("{row} {css}"))
                    .pop()
                    .unwrap_or_default()
            };
            let kept = dom::matches(html, &format!("{row} input[name=keep][checked]"));
            vec![
                part(".held-goal-words"),
                if kept { "yes" } else { "no" }.to_string(),
                part(".held-goal-frames"),
                part(".held-goal-dropped"),
            ]
        })
        .collect();
    let table = step.table.as_ref().expect("a table of goals");
    assert_eq!(read, table.rows[1..], "in:\n{html}");
}

#[then("the suggestion says the goals are saved")]
fn says_saved(world: &mut UiWorld) {
    assert!(
        dom::text_contains(
            &world.last_body,
            "#exposures-answer .banner.ok",
            "Goals saved"
        ),
        "{}",
        world.last_body
    );
    assert!(!dom::matches(&world.last_body, "#exposures-apply"));
    let after = world
        .last_headers
        .get("hx-trigger-after-swap")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert_eq!(after, r##"{"readout":{"target":"#framing-stage"}}"##);
}

fn assert_refused(world: &UiWorld, words: &str) {
    assert!(
        dom::text_contains(&world.last_body, "#exposures-banner .banner.error", words),
        "no refusal mentioning {words:?} in:\n{}",
        world.last_body
    );
    assert!(dom::matches(
        &world.last_body,
        "#exposures-answer .suggestion"
    ));
}

#[then(expr = "the suggestion says rp refused the goals, mentioning {string}")]
fn says_refused(world: &mut UiWorld, words: String) {
    assert_refused(world, "rp refused the goals: ");
    assert_refused(world, &words);
}

#[then("the suggestion says the target's goals changed")]
fn says_changed(world: &mut UiWorld) {
    assert_refused(world, "goals have changed since");
}

#[then(expr = "there is no suggestion, only {string}")]
fn no_suggestion(world: &mut UiWorld, words: String) {
    assert!(
        dom::text_contains(&world.last_body, "#exposures-answer .banner.error", &words),
        "no {words:?} in:\n{}",
        world.last_body
    );
    assert!(!dom::matches(
        &world.last_body,
        "#exposures-answer .suggestion"
    ));
    assert!(!dom::matches(&world.last_body, "#exposures-apply"));
}

#[then("the suggestion says it is for the saved framing")]
fn says_saved_framing(world: &mut UiWorld) {
    assert!(
        dom::text_contains(
            &world.last_body,
            "#exposures-answer",
            "for the saved framing"
        ),
        "{}",
        world.last_body
    );
}

#[then(expr = "the goals editor's chips are for {string}")]
fn chips_are_for(world: &mut UiWorld, filters: String) {
    let read: Vec<String> = dom::controls_within(&world.last_body, "#goal-rows")
        .into_iter()
        .filter(|(name, _)| name.ends_with("[filter]"))
        .map(|(_, filter)| filter)
        .collect();
    assert_eq!(read, names(&filters));
}

// ---------------------------------------------------------------------------
// @browser: the suggestion in a real browser
// ---------------------------------------------------------------------------

#[when("I press Suggest exposures in the browser")]
async fn press_suggest_in_browser(world: &mut UiWorld) {
    let browser = world.browser();
    browser.click("button.framing-suggest").await;
    assert!(
        browser
            .wait_present(
                "#framing-exposures .exposures:not(.htmx-added) #exposures-form",
                BROWSER_POLLS
            )
            .await,
        "the panel never opened"
    );
}

#[then("the browser's suggestion panel lies inside the window, over the view")]
async fn panel_inside_window(world: &mut UiWorld) {
    let browser = world.browser();
    let (width, height) = browser.viewport().await;
    let (left, top, w, h) = browser
        .rect_of("#framing-exposures .exposures")
        .await
        .unwrap();
    assert!(
        left >= -1.0 && top >= -1.0 && left + w <= width + 1.0 && top + h <= height + 1.0,
        "the panel ({left}, {top}, {w} by {h}) reaches past the window ({width} by {height})"
    );
    let (_, _, stage_w, stage_h) = browser.rect_of("#framing-stage").await.unwrap();
    assert!(
        stage_w > w && stage_h > 100.0,
        "the drawing is {stage_w} by {stage_h} under a panel {w} wide"
    );
}

#[then(
    expr = "the browser's suggestion panel covers the framing's Apply in windows {int}, {int} and {int} pixels wide"
)]
async fn panel_covers_apply(world: &mut UiWorld, first: u32, second: u32, third: u32) {
    let browser = world.browser();
    for width in [third, second, first] {
        browser.set_window_width(width).await;
        let (panel, ..) = browser
            .rect_of("#framing-exposures .exposures")
            .await
            .unwrap();
        let (apply, ..) = browser.rect_of("button.framing-apply").await.unwrap();
        assert!(
            apply >= panel,
            "in a window {width} pixels wide the framing's Apply starts at {apply}, left of \
             the panel at {panel}"
        );
    }
}

#[when(expr = "I ask for {string} in the browser, with {int} part of {string}")]
async fn ask_in_browser(world: &mut UiWorld, total: String, parts: u32, filter: String) {
    let browser = world.browser();
    browser
        .type_text("#exposures-form input[name=total]", &total)
        .await;
    browser
        .type_text(
            &format!(r#"#exposures-form input[name="parts[{filter}]"]"#),
            &parts.to_string(),
        )
        .await;
    browser.click("#exposures-form button[type=submit]").await;
    // htmx binds what it swapped in as it takes `htmx-added` off it; a button pressed
    // before that submits its form natively and leaves the page.
    assert!(
        browser
            .wait_present(
                "#exposures-answer #exposures-apply:not(.htmx-added)",
                BROWSER_POLLS
            )
            .await,
        "no suggestion: {}",
        browser.text_of("#exposures-answer").await
    );
}

#[then(expr = "the browser's suggestions are for {string}")]
async fn browser_suggestions(world: &mut UiWorld, filters: String) {
    for (index, filter) in names(&filters).iter().enumerate() {
        let css = format!(".suggestion:nth-of-type({})", index + 1);
        assert_eq!(
            world.browser().attr_of(&css, "data-filter").await.as_ref(),
            Some(filter)
        );
    }
}

#[then(expr = "the browser's goal {int} of the target reads {string}")]
async fn browser_held_goal(world: &mut UiWorld, ordinal: usize, fate: String) {
    let css = format!("#exposures-apply .held-goal:nth-child({ordinal}) .held-goal-fate");
    // WebDriver reads an element's rendered text: the word the stylesheet
    // hides is not in it.
    assert!(
        world
            .browser()
            .wait_text_contains(&css, &fate, BROWSER_POLLS)
            .await,
        "{:?}",
        world.browser().text_of(&css).await
    );
    assert_eq!(world.browser().text_of(&css).await, fate);
}

#[when(expr = "I press Keep on the target's goal {int} in the browser")]
async fn press_keep(world: &mut UiWorld, ordinal: usize) {
    world
        .browser()
        .click(&format!(
            "#exposures-apply .held-goal:nth-child({ordinal}) input[name=keep]"
        ))
        .await;
}

#[when("I press Apply these goals in the browser")]
async fn apply_in_browser(world: &mut UiWorld) {
    world.browser().click("button.exposures-apply").await;
}

#[then("the browser's suggestion says the goals are saved, the framing view still there")]
async fn browser_saved(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_text_contains("#exposures-answer .banner.ok", "Goals saved", BROWSER_POLLS)
            .await,
        "{}",
        browser.text_of("#framing-exposures").await
    );
    assert!(
        browser
            .wait_present("#framing-live svg", BROWSER_POLLS)
            .await
    );
}

#[when("I follow the browser's link to the goals editor")]
async fn follow_to_editor(world: &mut UiWorld) {
    world.browser().click("#exposures-answer a[data-up]").await;
}

#[then(expr = "the browser's goals editor holds chips for {string}")]
async fn browser_chips(world: &mut UiWorld, filters: String) {
    let filters = names(&filters);
    let browser = world.browser();
    let last = format!("#goal-rows > .goal-chip:nth-child({})", filters.len());
    assert!(
        browser.wait_present(&last, BROWSER_POLLS).await,
        "no {last}"
    );
    for (index, filter) in filters.iter().enumerate() {
        let css = format!(
            r#"#goal-rows > .goal-chip:nth-child({}) input[name$="[filter]"]"#,
            index + 1
        );
        assert_eq!(browser.prop_of(&css, "value").await.as_ref(), Some(filter));
    }
}

#[when("the BFF stops while the browser's page is open")]
async fn bff_stops(world: &mut UiWorld) {
    world.stop_bff().await;
}

#[when("I press Suggest in the browser")]
async fn press_suggest_again(world: &mut UiWorld) {
    world
        .browser()
        .click("#exposures-form button[type=submit]")
        .await;
}

#[then("the browser's suggestion shows no lost connection")]
async fn no_lost_connection(world: &mut UiWorld) {
    // The rendered text: what the stylesheet hides is not in it.
    assert_eq!(world.browser().text_of(".exposures-lost").await, "");
}

#[then(expr = "the browser's suggestion says the connection ended, {string}")]
async fn lost_connection(world: &mut UiWorld, words: String) {
    let browser = world.browser();
    for text in ["The connection ended", &words] {
        assert!(
            browser
                .wait_text_contains("#framing-exposures .exposures", text, BROWSER_POLLS)
                .await,
            "{}",
            browser.text_of("#framing-exposures").await
        );
    }
}

#[then("the browser's Suggest button can be pressed again")]
async fn suggest_enabled(world: &mut UiWorld) {
    assert!(
        world
            .browser()
            .wait_present("#exposures-form button:not(:disabled)", BROWSER_POLLS)
            .await
    );
}
