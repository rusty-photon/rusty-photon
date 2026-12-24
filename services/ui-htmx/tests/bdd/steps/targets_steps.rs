//! Steps for `targets_page.feature` — the targets inbox over rp's MCP
//! target tools.
//!
//! Scenarios seed the store through rp's **own** `add_target` (the
//! operator form, and the import form for provenance rows), so what the
//! page renders is what rp actually wrote — never a fixture. Stored-state
//! assertions read back through `get_target` the same way.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::json;

use crate::dom;
use crate::steps::goals_editor_steps as goals_editor;
use crate::world::UiWorld;

/// The Given-seeded coordinates for operator-created targets. Arbitrary
/// but away from the poles; operator adds never consult the catalog, so
/// the slug is the kebab-cased display name by construction.
const SEED_RA_HOURS: f64 = 5.5;
const SEED_DEC_DEGREES: f64 = 10.0;

// ---------------------------------------------------------------------------
// Given: rp fixtures
// ---------------------------------------------------------------------------

#[given(
    expr = "a running rp orchestrator with an imaging train whose default position angle is {float}"
)]
async fn rp_with_imaging_train(world: &mut UiWorld, angle: f64) {
    world.start_rp_with_imaging_train(angle).await;
}

#[given(expr = "a running rp orchestrator whose filter roster is {string} and {string}")]
async fn rp_with_filter_roster(world: &mut UiWorld, first: String, second: String) {
    world.start_rp_with_filters(&[first, second]).await;
}

#[given(expr = "a running rp orchestrator whose file naming pattern is {string}")]
async fn rp_with_file_naming_pattern(world: &mut UiWorld, pattern: String) {
    world.start_rp_with_file_naming_pattern(&pattern).await;
}

#[given(expr = "rp restarts with a filter roster of only {string}")]
async fn rp_restarts_with_filter(world: &mut UiWorld, filter: String) {
    world.restart_rp_with_filters(&[filter]).await;
}

/// The names in a comma-separated list.
fn names(list: &str) -> Vec<String> {
    list.split(',').map(|s| s.trim().to_string()).collect()
}

#[given(expr = "a running rp orchestrator whose imaging camera lists the readout modes {string}")]
async fn rp_with_readout_modes(world: &mut UiWorld, list: String) {
    world.start_rp_with_readout_modes(&names(&list)).await;
}

#[given(expr = "rp restarts with its imaging camera listing only the readout modes {string}")]
async fn rp_restarts_with_readout_modes(world: &mut UiWorld, list: String) {
    world.restart_rp_with_readout_modes(&names(&list)).await;
}

// ---------------------------------------------------------------------------
// Given: seeding the store through rp's own tools
// ---------------------------------------------------------------------------

#[given(
    expr = "a planetarium import is pending at RA {float} hours Dec {float} degrees from client {string}"
)]
async fn pending_import(world: &mut UiWorld, ra: f64, dec: f64, client: String) {
    world
        .add_target_via_mcp(json!({
            "ra_hours": ra,
            "dec_degrees": dec,
            "source": {
                "kind": "planetarium-bridge",
                "client": client,
                "received_at": "2026-07-30T21:14:09Z"
            }
        }))
        .await;
}

#[given(expr = "I have added the pending target {string}")]
async fn pending_target(world: &mut UiWorld, name: String) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": SEED_DEC_DEGREES,
            "active": false
        }))
        .await;
}

#[given(expr = "I have added the pending target {string} with position angle {float}")]
async fn pending_target_with_angle(world: &mut UiWorld, name: String, angle: f64) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": SEED_DEC_DEGREES,
            "active": false,
            "position_angle_degrees": angle
        }))
        .await;
}

#[given(expr = "I have added the pending target {string} with a goal in filter {string}")]
async fn pending_target_with_goal(world: &mut UiWorld, name: String, filter: String) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": SEED_DEC_DEGREES,
            "active": false,
            "goals": [{
                "filter": filter,
                "binning": "1x1",
                "exposure_duration": "5m",
                "desired_count": 10
            }]
        }))
        .await;
}

#[given(
    expr = "I have added the pending target {string} with a goal in filter {string} and readout mode {string}"
)]
async fn pending_target_with_goal_in_mode(
    world: &mut UiWorld,
    name: String,
    filter: String,
    readout_mode: String,
) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": SEED_DEC_DEGREES,
            "active": false,
            "goals": [{
                "filter": filter,
                "binning": "1x1",
                "exposure_duration": "5m",
                "desired_count": 10,
                "readout_mode": readout_mode
            }]
        }))
        .await;
}

#[given(expr = "I have added the active target {string}")]
async fn active_target(world: &mut UiWorld, name: String) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": SEED_DEC_DEGREES
        }))
        .await;
}

// ---------------------------------------------------------------------------
// When: driving the pages
// ---------------------------------------------------------------------------

#[when("I open the targets page")]
async fn open_targets_page(world: &mut UiWorld) {
    world.get("/targets").await;
}

#[when(expr = "I open the review page for {string}")]
async fn open_review_page(world: &mut UiWorld, slug: String) {
    world.get(&format!("/targets/{slug}")).await;
}

#[when(expr = "I save the review form with position angle {string}")]
async fn save_with_angle(world: &mut UiWorld, value: String) {
    world
        .submit_rendered_form(&[("position_angle_degrees", &value)])
        .await;
}

/// Add a goal, fill its row with `fields` (a feature's word and a value
/// each, a blank value leaving its field as the row draws it), and save
/// the form. The row's readout mode, gain and offset are fields of their
/// own.
async fn save_with_added_goal(world: &mut UiWorld, fields: &[(&str, &str)]) {
    goals_editor::add_goal(world).await;
    let ordinal = dom::goals(&world.last_body).len();
    for (word, value) in fields {
        if !value.is_empty() {
            goals_editor::set_field(world, ordinal, word, value).await;
        }
    }
    let edits = std::mem::take(&mut world.form_edits);
    let edits: Vec<(&str, &str)> = edits
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    world.submit_rendered_form(&edits).await;
}

#[when(
    expr = "I save the review form with a goal of {int} frames in filter {string} binning {string} exposing {string}"
)]
async fn save_with_goal(
    world: &mut UiWorld,
    count: u32,
    filter: String,
    binning: String,
    exposure: String,
) {
    save_with_added_goal(
        world,
        &[
            ("filter", &filter),
            ("binning", &binning),
            ("exposure", &exposure),
            ("frames", &count.to_string()),
        ],
    )
    .await;
}

/// Add one goal from a table of a header row and one row of values, a
/// blank cell leaving its field empty, and save the form.
#[when("I save the review form with this goal:")]
async fn save_with_goal_table(world: &mut UiWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of goal columns");
    let [header, values] = table.rows.as_slice() else {
        panic!("a header row and one goal row, got {:?}", table.rows);
    };
    let fields: Vec<(&str, &str)> = header
        .iter()
        .zip(values)
        .map(|(column, value)| (column.as_str(), value.as_str()))
        .collect();
    save_with_added_goal(world, &fields).await;
}

#[when(expr = "I press the activate button of {string}")]
async fn press_activate(world: &mut UiWorld, slug: String) {
    press_row_button(world, "#inbox", &slug, "activate").await;
}

#[when(expr = "I press the pause button of {string}")]
async fn press_pause(world: &mut UiWorld, slug: String) {
    press_row_button(world, "#active-roster", &slug, "pause").await;
}

#[when(expr = "I press the discard button of {string}")]
async fn press_discard(world: &mut UiWorld, slug: String) {
    press_row_button(world, "#inbox", &slug, "discard").await;
}

/// Follow a row affordance the way htmx would: read the button's own
/// rendered `hx-post` URL from the last response and POST it.
async fn press_row_button(world: &mut UiWorld, section: &str, slug: &str, button: &str) {
    let css = format!(r#"{section} .target-row[data-slug="{slug}"] button.{button}"#);
    let url = dom::attr(&world.last_body, &css, "hx-post")
        .unwrap_or_else(|| panic!("no {button} affordance for {slug}:\n{}", world.last_body));
    world.post_htmx(&url).await;
}

// ---------------------------------------------------------------------------
// Then: the rendered pages
// ---------------------------------------------------------------------------

#[then(expr = "the inbox section lists {int} pending target(s)")]
fn inbox_row_count(world: &mut UiWorld, expected: usize) {
    let n = dom::count(&world.last_body, "#inbox .target-row");
    assert_eq!(n, expected, "inbox rows in:\n{}", world.last_body);
}

#[then(expr = "the inbox section contains {string}")]
fn inbox_contains(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, "#inbox", &needle),
        "inbox does not mention {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the active section contains {string}")]
fn active_contains(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, "#active-roster", &needle),
        "active roster does not mention {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the pending row provenance mentions {string}")]
fn provenance_mentions(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, "#inbox .provenance", &needle),
        "no pending-row provenance mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the pending row shows position angle {string}")]
fn row_position_angle(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, "#inbox .position-angle", &needle),
        "no pending-row position angle {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the active row for {string} offers no discard button")]
fn active_row_no_discard(world: &mut UiWorld, slug: String) {
    let css = format!(r#"#active-roster .target-row[data-slug="{slug}"] button.discard"#);
    assert!(
        !dom::matches(&world.last_body, &css),
        "active row {slug} unexpectedly offers discard:\n{}",
        world.last_body
    );
}

#[then(expr = "the targets empty state mentions {string}")]
fn empty_state_mentions(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, ".empty-state", &needle),
        "no empty state mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the goal flag for {string} mentions {string}")]
fn goal_flag_mentions(world: &mut UiWorld, slug: String, needle: String) {
    let css = format!(r#"#inbox .target-row[data-slug="{slug}"] .goal-flag"#);
    assert!(
        dom::text_contains(&world.last_body, &css, &needle),
        "no goal flag for {slug} mentioning {needle:?}:\n{}",
        world.last_body
    );
}

/// The row of the target `slug` in the targets list.
fn row_css(slug: &str) -> String {
    format!(r#".target-row[data-slug="{slug}"]"#)
}

/// The trimmed text of the first element matching `css`, or an empty
/// string when none does.
fn text_or_empty(world: &UiWorld, css: &str) -> String {
    dom::texts(&world.last_body, css)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Each goal line of `slug`'s row, read as the table's columns name it:
/// `colour` its filter colour's class (`f-ha` reads `ha`, a filter with
/// no colour `none`), `filter`, `frames` and `camera` its parts' words,
/// `bar` its bar as `value of max`, `met` `yes` when its goal has its
/// frames, and `title` the goal's whole summary.
#[then(expr = "the goal lines of {string} read:")]
fn goal_lines_read(world: &mut UiWorld, slug: String, step: &Step) {
    let table = step.table.as_ref().expect("a table of goal lines");
    let (header, rows) = table.rows.split_first().expect("a header row");
    let lines = dom::elements(&world.last_body, &format!("{} .goal-line", row_css(&slug)));
    let read: Vec<Vec<String>> = lines
        .iter()
        .enumerate()
        .map(|(index, attrs)| {
            let line = format!(
                "{} .goals > .goal-line:nth-child({})",
                row_css(&slug),
                index + 1
            );
            let classes: Vec<&str> = attrs
                .get("class")
                .map_or(Vec::new(), |class| class.split_whitespace().collect());
            header
                .iter()
                .map(|column| match column.as_str() {
                    "colour" => classes
                        .iter()
                        .find_map(|class| class.strip_prefix("f-"))
                        .unwrap_or("none")
                        .to_string(),
                    "filter" => text_or_empty(world, &format!("{line} .goal-filter")),
                    "frames" => text_or_empty(world, &format!("{line} .goal-frames")),
                    "camera" => text_or_empty(world, &format!("{line} .goal-camera")),
                    "bar" => {
                        let bar = format!("{line} progress");
                        let value = dom::attr(&world.last_body, &bar, "value").unwrap_or_default();
                        let max = dom::attr(&world.last_body, &bar, "max").unwrap_or_default();
                        format!("{value} of {max}")
                    }
                    "met" => if classes.contains(&"met") { "yes" } else { "" }.to_string(),
                    "title" => attrs.get("title").cloned().unwrap_or_default(),
                    other => panic!("a goal line has no column {other:?}"),
                })
                .collect()
        })
        .collect();
    assert_eq!(
        &read, rows,
        "the goal lines of {slug} in:\n{}",
        world.last_body
    );
}

#[then(expr = "the integration of {string} reads {string} beside a ring at {int} %")]
fn integration_with_ring(world: &mut UiWorld, slug: String, words: String, percent: u32) {
    let row = row_css(&slug);
    assert_eq!(
        text_or_empty(world, &format!("{row} .row-integration-text")),
        words,
        "the integration of {slug} in:\n{}",
        world.last_body
    );
    assert_eq!(
        dom::attr(&world.last_body, &format!("{row} svg.ring"), "data-percent"),
        Some(percent.to_string()),
        "the ring of {slug} in:\n{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, &format!("{row} svg.ring.done")),
        "the ring of {slug} reads complete:\n{}",
        world.last_body
    );
}

#[then(expr = "the integration of {string} reads {string} beside a complete ring")]
fn integration_with_complete_ring(world: &mut UiWorld, slug: String, words: String) {
    let row = row_css(&slug);
    assert_eq!(
        text_or_empty(world, &format!("{row} .row-integration-text")),
        words,
        "the integration of {slug} in:\n{}",
        world.last_body
    );
    assert_eq!(
        dom::attr(
            &world.last_body,
            &format!("{row} svg.ring.done"),
            "data-percent"
        ),
        Some("100".to_string()),
        "the complete ring of {slug} in:\n{}",
        world.last_body
    );
}

#[then(expr = "the integration of {string} reads {string} with no ring")]
fn integration_without_ring(world: &mut UiWorld, slug: String, words: String) {
    let row = row_css(&slug);
    assert_eq!(
        text_or_empty(world, &format!("{row} .row-integration-text")),
        words,
        "the integration of {slug} in:\n{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, &format!("{row} svg.ring")),
        "{slug} draws a ring:\n{}",
        world.last_body
    );
}

#[then(expr = "the row of {string} reads the status {string}")]
fn row_status(world: &mut UiWorld, slug: String, status: String) {
    assert_eq!(
        dom::texts(&world.last_body, &format!("{} .status", row_css(&slug))),
        [status],
        "the status of {slug} in:\n{}",
        world.last_body
    );
}

#[then(expr = "the row of {string} reads no status")]
fn row_no_status(world: &mut UiWorld, slug: String) {
    assert_eq!(
        dom::texts(&world.last_body, &format!("{} .status", row_css(&slug))),
        Vec::<String>::new(),
        "the status of {slug} in:\n{}",
        world.last_body
    );
}

#[then(expr = "the targets head reads {string}")]
fn targets_head_reads(world: &mut UiWorld, expected: String) {
    assert_eq!(
        dom::texts(&world.last_body, ".targets-head .targets-stats"),
        [expected],
        "the targets head in:\n{}",
        world.last_body
    );
}

/// The frames a row's thumbnail draws: each polygon's attributes.
fn thumbnail_frames(world: &UiWorld, slug: &str) -> Vec<std::collections::HashMap<String, String>> {
    dom::elements(
        &world.last_body,
        &format!("{} .thumb polygon.frame", row_css(slug)),
    )
}

#[then(expr = "the thumbnail of {string} draws the frame of {string} at {float} degrees")]
fn thumbnail_draws_frame(world: &mut UiWorld, slug: String, train: String, angle: f64) {
    let frames = thumbnail_frames(world, &slug);
    let read: Vec<(Option<&str>, Option<&str>, bool)> = frames
        .iter()
        .map(|frame| {
            (
                frame.get("data-train").map(String::as_str),
                frame.get("data-angle").map(String::as_str),
                frame.contains_key("data-panel"),
            )
        })
        .collect();
    let angle = format!("{angle:.1}");
    assert_eq!(
        read,
        [(Some(train.as_str()), Some(angle.as_str()), false)],
        "the thumbnail of {slug} in:\n{}",
        world.last_body
    );
}

#[then(
    expr = "the thumbnail of {string} draws {int} panels of {string} at {float} degrees under the grid {string}"
)]
fn thumbnail_draws_panels(
    world: &mut UiWorld,
    slug: String,
    count: usize,
    train: String,
    angle: f64,
    grid: String,
) {
    let frames = thumbnail_frames(world, &slug);
    let angle = format!("{angle:.1}");
    let panels: Vec<String> = frames
        .iter()
        .filter(|frame| {
            frame.get("data-train") == Some(&train) && frame.get("data-angle") == Some(&angle)
        })
        .filter_map(|frame| frame.get("data-panel").cloned())
        .collect();
    let expected: Vec<String> = (1..=count).map(|n| n.to_string()).collect();
    assert_eq!(
        (frames.len(), panels),
        (count, expected),
        "the thumbnail's panels of {slug} in:\n{}",
        world.last_body
    );
    assert_eq!(
        dom::texts(
            &world.last_body,
            &format!("{} .thumb .grid-badge", row_css(&slug))
        ),
        [grid],
        "the thumbnail's grid of {slug} in:\n{}",
        world.last_body
    );
}

#[then(expr = "the thumbnail of {string} draws no frame, only the target's mark")]
fn thumbnail_draws_mark_alone(world: &mut UiWorld, slug: String) {
    let row = row_css(&slug);
    assert!(
        thumbnail_frames(world, &slug).is_empty()
            && dom::count(&world.last_body, &format!("{row} .thumb .target-mark")) == 1,
        "the thumbnail of {slug} in:\n{}",
        world.last_body
    );
}

#[then(
    expr = "the thumbnail of {string} asks for itself over the survey image from {string} once its row comes into view"
)]
fn thumbnail_asks_for_survey(world: &mut UiWorld, slug: String, path: String) {
    let css = format!("{} .thumb-sky", row_css(&slug));
    let attr = |name: &str| dom::attr(&world.last_body, &css, name);
    assert_eq!(
        (attr("hx-get"), attr("hx-trigger"), attr("hx-swap")),
        (
            Some(path),
            Some("intersect once".to_string()),
            Some("outerHTML".to_string())
        ),
        "the thumbnail of {slug} in:\n{}",
        world.last_body
    );
}

#[then(expr = "the thumbnail of {string} asks in turn with the others, as {string} queues it")]
fn thumbnail_asks_in_turn(world: &mut UiWorld, slug: String, sync: String) {
    let css = format!("{} .thumb-sky", row_css(&slug));
    assert_eq!(
        dom::attr(&world.last_body, &css, "hx-sync"),
        Some(sync),
        "the thumbnail of {slug} in:\n{}",
        world.last_body
    );
}

#[then("no thumbnail asks for a survey image")]
fn no_thumbnail_asks(world: &mut UiWorld) {
    assert!(
        !dom::matches(&world.last_body, ".thumb-sky[hx-get]"),
        "a thumbnail asks for a survey image:\n{}",
        world.last_body
    );
}

#[when(expr = "the list asks for the thumbnail of {string}")]
async fn list_asks_for_thumbnail(world: &mut UiWorld, slug: String) {
    world.follow_list_thumbnail(&slug).await;
}

#[then(
    expr = "the thumbnail answer draws the frame of {string} at {float} degrees over its part of the survey image"
)]
fn thumbnail_answer_over_survey(world: &mut UiWorld, train: String, angle: f64) {
    let body = &world.last_body;
    assert_eq!(world.last_status, Some(200), "{body}");
    assert!(
        !dom::matches(body, ".thumb-sky[hx-get]"),
        "the answer asks again:\n{body}"
    );
    let href = dom::attr(body, ".thumb-sky svg.thumb-view image.survey-image", "href")
        .unwrap_or_else(|| panic!("no survey image in:\n{body}"));
    assert!(
        href.starts_with("data:image/png;base64,"),
        "the image is not a PNG data URI: {}",
        href.get(..40).unwrap_or(&href)
    );
    let frames = dom::elements(body, ".thumb-sky svg.thumb-view polygon.frame");
    let angle = format!("{angle:.1}");
    assert_eq!(
        frames
            .iter()
            .map(|frame| (
                frame.get("data-train").cloned(),
                frame.get("data-angle").cloned()
            ))
            .collect::<Vec<_>>(),
        [(Some(train), Some(angle))],
        "the frame in:\n{body}"
    );
}

#[then("the thumbnail answer swaps nothing")]
fn thumbnail_answer_swaps_nothing(world: &mut UiWorld) {
    let reswap = world
        .last_headers
        .get("HX-Reswap")
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        (world.last_status, reswap, world.last_body.as_str()),
        (Some(200), Some("none"), ""),
        "the thumbnail answer"
    );
}

/// The four numbers of an SVG `viewBox` or the pairs of a `points` list.
fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse()
                .unwrap_or_else(|_| panic!("{part:?} is not a number"))
        })
        .collect()
}

#[then("each thumbnail shows its whole drawing at 3 : 2")]
fn thumbnails_whole_at_three_to_two(world: &mut UiWorld) {
    let rows = dom::elements(&world.last_body, ".target-row");
    assert!(
        !rows.is_empty(),
        "the list shows no row:\n{}",
        world.last_body
    );
    for row in rows {
        let slug = row.get("data-slug").cloned().unwrap_or_default();
        let view = dom::attr(
            &world.last_body,
            &format!("{} .thumb svg", row_css(&slug)),
            "viewBox",
        )
        .unwrap_or_else(|| panic!("the thumbnail of {slug} has no viewBox"));
        let [left, top, width, height] = numbers(&view)[..] else {
            panic!("the thumbnail of {slug} has the viewBox {view:?}");
        };
        assert!(
            (width / height - 1.5).abs() < 1e-6,
            "the thumbnail of {slug} is {width} by {height}, not 3 : 2"
        );
        for frame in thumbnail_frames(world, &slug) {
            let points = numbers(frame.get("points").map_or("", String::as_str));
            for pair in points.chunks(2) {
                let [x, y] = pair else {
                    panic!("{points:?} is not a list of pairs")
                };
                assert!(
                    (left..=left + width).contains(x) && (top..=top + height).contains(y),
                    "the thumbnail of {slug} at {view:?} cuts its drawing at ({x}, {y})"
                );
            }
        }
    }
}

/// The first goal's readout-mode menu: the goal open as its row.
fn first_goal_readout_mode_menu(world: &UiWorld) -> dom::SelectState {
    let name = format!("goal[{}][readout_mode]", goals_editor::goal_key(world, 1));
    dom::select(&world.last_body, &name)
        .unwrap_or_else(|| panic!("no {name} menu:\n{}", world.last_body))
}

#[then(expr = "the goal readout-mode menu offers the blank entry and then {string}")]
fn readout_mode_menu_offers(world: &mut UiWorld, list: String) {
    let select = first_goal_readout_mode_menu(world);
    let mut expected = vec![String::new()];
    expected.extend(names(&list));
    assert_eq!(select.options, expected, "the menu's option values");
}

#[then(expr = "the goal readout-mode menu has {string} chosen")]
fn readout_mode_menu_chosen(world: &mut UiWorld, mode: String) {
    let select = first_goal_readout_mode_menu(world);
    assert_eq!(select.selected, Some(mode), "the menu's chosen option");
}

#[then(expr = "the goal editor flags a goal {string}")]
fn goal_editor_flags(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(
            &world.last_body,
            "#goal-rows .goal-chip .goal-flag, #goal-rows .goal-row .goal-flag",
            &needle
        ),
        "no goal flag in the editor mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then("no goal flag is rendered")]
fn no_goal_flag(world: &mut UiWorld) {
    assert!(
        !dom::matches(&world.last_body, ".goal-flag"),
        "unexpected goal flag:\n{}",
        world.last_body
    );
}

#[then(expr = "the targets unavailable card mentions {string}")]
fn unavailable_mentions(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, ".targets-unavailable", &needle),
        "no unavailable card mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then("the targets unavailable card offers a retry link")]
fn unavailable_retry(world: &mut UiWorld) {
    assert_eq!(
        dom::texts(&world.last_body, "#targets-page button.link[data-reload]"),
        ["Retry"],
        "no retry affordance in:\n{}",
        world.last_body
    );
}

// ---------------------------------------------------------------------------
// Then: the review form
// ---------------------------------------------------------------------------

#[then("the position angle field is blank")]
fn pa_field_blank(world: &mut UiWorld) {
    let input = dom::input(&world.last_body, "position_angle_degrees")
        .unwrap_or_else(|| panic!("no position angle field:\n{}", world.last_body));
    assert_eq!(input.value, "", "position angle field not blank");
}

#[then(expr = "the position angle field shows {string}")]
fn pa_field_shows(world: &mut UiWorld, expected: String) {
    let input = dom::input(&world.last_body, "position_angle_degrees")
        .unwrap_or_else(|| panic!("no position angle field:\n{}", world.last_body));
    assert_eq!(input.value, expected, "position angle field");
}

#[then(expr = "the position angle hint mentions {string}")]
fn pa_hint_mentions(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, ".pa-hint", &needle),
        "no position-angle hint mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the position angle field has an error mentioning {string}")]
fn pa_field_error(world: &mut UiWorld, needle: String) {
    assert!(
        dom::field_error(&world.last_body, "position_angle_degrees", &needle),
        "no position-angle field error mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the review page lists a goal mentioning {string}")]
fn review_lists_goal(world: &mut UiWorld, filter: String) {
    let filters: Vec<Option<String>> = dom::goals(&world.last_body)
        .iter()
        .map(|goal| {
            dom::control(&world.last_body, &format!("goal[{}][filter]", goal.key))
                .and_then(|control| control.value())
        })
        .collect();
    assert!(
        filters.contains(&Some(filter.clone())),
        "no goal in filter {filter:?} among {filters:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the goal editor shows readout mode {string}, gain {string} and offset {string}")]
fn goal_editor_shows_settings(
    world: &mut UiWorld,
    readout_mode: String,
    gain: String,
    offset: String,
) {
    let goals = dom::goals(&world.last_body);
    assert_eq!(goals.len(), 1, "goals in:\n{}", world.last_body);
    let key = goals[0].key.clone();
    // A chip carries the settings as hidden inputs; a row as its fields.
    for (field, expected) in [
        ("readout_mode", readout_mode),
        ("gain", gain),
        ("offset", offset),
    ] {
        let name = format!("goal[{key}][{field}]");
        let control = dom::control(&world.last_body, &name)
            .unwrap_or_else(|| panic!("no {name} field:\n{}", world.last_body));
        assert_eq!(control.value(), Some(expected), "{name} field");
    }
}

#[then(expr = "the goal gain field has an error mentioning {string}")]
fn goal_gain_field_error(world: &mut UiWorld, needle: String) {
    let name = format!("goal[{}][gain]", goals_editor::goal_key(world, 1));
    assert!(
        dom::field_error(&world.last_body, &name, &needle),
        "no {name} field error mentioning {needle:?}:\n{}",
        world.last_body
    );
}

// ---------------------------------------------------------------------------
// Then: the store, read back through rp's own tools
// ---------------------------------------------------------------------------

#[then(expr = "the stored position angle of {string} is {float}")]
async fn stored_angle_is(world: &mut UiWorld, slug: String, expected: f64) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    let angle = target["position_angle_degrees"]
        .as_f64()
        .unwrap_or_else(|| {
            panic!("no position_angle_degrees on {slug}: {target}");
        });
    assert!(
        (angle - expected).abs() < f64::EPSILON,
        "stored angle of {slug}: expected {expected}, got {angle}"
    );
}

#[then(expr = "the stored position angle of {string} is cleared")]
async fn stored_angle_cleared(world: &mut UiWorld, slug: String) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    assert!(
        target["position_angle_degrees"].is_null(),
        "stored angle of {slug} not cleared: {target}"
    );
}

#[then(expr = "the stored goals of {string} have {int} entry")]
async fn stored_goal_count(world: &mut UiWorld, slug: String, expected: usize) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    let goals = target["goals"].as_array().unwrap();
    assert_eq!(goals.len(), expected, "goals of {slug}: {target}");
}

#[then(expr = "the stored goal {int} of {string} wants {int} frames in filter {string}")]
async fn stored_goal_shape(
    world: &mut UiWorld,
    index: usize,
    slug: String,
    count: u64,
    filter: String,
) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    let goal = &target["goals"][index];
    assert_eq!(goal["filter"].as_str(), Some(filter.as_str()), "{target}");
    assert_eq!(goal["desired_count"].as_u64(), Some(count), "{target}");
}

#[then(
    expr = "the stored goal {int} of {string} names readout mode {string}, gain {int} and offset {int}"
)]
async fn stored_goal_settings(
    world: &mut UiWorld,
    index: usize,
    slug: String,
    readout_mode: String,
    gain: i64,
    offset: i64,
) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    let goal = &target["goals"][index];
    assert_eq!(
        goal["readout_mode"].as_str(),
        Some(readout_mode.as_str()),
        "{target}"
    );
    assert_eq!(goal["gain"].as_i64(), Some(gain), "{target}");
    assert_eq!(goal["offset"].as_i64(), Some(offset), "{target}");
}

#[then(expr = "the store holds no goals for {string}")]
async fn stored_goals_none(world: &mut UiWorld, slug: String) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    let goals = target["goals"].as_array().unwrap();
    assert!(goals.is_empty(), "goals of {slug}: {target}");
}

#[then(expr = "the stored target {string} is active")]
async fn stored_target_active(world: &mut UiWorld, slug: String) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    assert_eq!(target["active"].as_bool(), Some(true), "{target}");
}

#[then(expr = "the stored target {string} is paused")]
#[then(expr = "the stored target {string} is pending")]
async fn stored_target_paused(world: &mut UiWorld, slug: String) {
    let target = world.target_via_mcp(&slug).await.unwrap();
    assert_eq!(target["active"].as_bool(), Some(false), "{target}");
}

#[then(expr = "the store no longer holds {string}")]
async fn store_no_longer_holds(world: &mut UiWorld, slug: String) {
    let result = world.target_via_mcp(&slug).await;
    assert!(result.is_err(), "target {slug} still present: {result:?}");
}
