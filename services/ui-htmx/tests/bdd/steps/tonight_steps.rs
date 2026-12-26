//! Step definitions for `targets_tonight.feature`: the night each row draws,
//! checked against rp's own `get_night`; tonight's order, the chips, the
//! search and the answers that draw the list as chosen; and the Imaging now
//! stream and pill, over a camera on the Alpaca simulator.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bdd_infra::rp_harness::{CameraConfig, OpticalTrainConfig, RpConfigBuilder};
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use super::goals_editor_steps::{table_goals, SEED_RA_HOURS};
use crate::browser::Engine;
use crate::dom;
use crate::world::UiWorld;

/// How many times a step polls the browser, 100 ms apart.
const BROWSER_POLLS: usize = 100;

/// The zone the suite's `Firefox` and `WebKit` run in (`TZ`, set where the
/// browser starts): half an hour off UTC, and without daylight saving, so a
/// time the script left in UTC reads wrong, whatever the date.
const BROWSER_ZONE_OFFSET: Duration = Duration::from_mins(5 * 60 + 30);

/// What the browser names that zone by.
const BROWSER_ZONE_NAME: &str = "GMT+5:30";

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(expr = "I have added the {word} target {string} at Dec {float} with these goals:")]
async fn target_at_dec_with_goals(
    world: &mut UiWorld,
    state: String,
    name: String,
    dec: f64,
    step: &Step,
) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": SEED_RA_HOURS,
            "dec_degrees": dec,
            "active": state == "active",
            "goals": table_goals(step)
        }))
        .await;
}

#[given("a running rp orchestrator with no site")]
async fn rp_without_site(world: &mut UiWorld) {
    world.start_rp_with_empty_roster().await;
}

#[given("a running rp orchestrator whose camera is on the simulator")]
async fn rp_with_simulator_camera(world: &mut UiWorld) {
    let url = world
        .omnisim
        .as_ref()
        .expect("start the Alpaca simulator first")
        .base_url
        .clone();
    let mut builder = RpConfigBuilder::new();
    builder.with_site(47.6, -122.3);
    builder.add_camera(CameraConfig {
        id: "main-cam".to_string(),
        alpaca_url: url,
        device_number: 0,
        cooler_targets_c: Vec::new(),
    });
    builder.add_optical_train(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: "main".to_string(),
        purpose: Some("imaging".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: vec!["main-cam".to_string()],
    });
    world.start_rp(&builder).await;
}

#[given("a reader on the targets list's imaging stream")]
#[when("a reader on the targets list's imaging stream")]
async fn imaging_reader(world: &mut UiWorld) {
    let url = world.ui_url("/targets/imaging");
    world.sse = Some(crate::sse_client::StreamEventsClient::connect(&url, None).await);
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when(expr = "I ask for the targets list {string}")]
async fn ask_for_list(world: &mut UiWorld, query: String) {
    world
        .get_htmx(&format!("/targets{query}"), "targets-page")
        .await;
}

#[when(expr = "I press the activate button of {string} with the controls at {string}")]
async fn activate_with_controls(world: &mut UiWorld, slug: String, controls: String) {
    let fields: Vec<(String, String)> = controls
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').expect("a key=value pair");
            (key.to_string(), value.to_string())
        })
        .collect();
    world
        .post_form_htmx(
            &format!("/targets/{slug}/active?active=true"),
            &fields,
            "targets-page",
        )
        .await;
}

#[when(expr = "rp captures a {int} ms {string} frame of {string}")]
async fn rp_captures(world: &mut UiWorld, duration_ms: u32, frame_type: String, target: String) {
    world
        .rp_tool(
            "capture",
            json!({
                "camera_id": "main-cam",
                "duration": format!("{duration_ms}ms"),
                "frame_type": frame_type,
                "target": target,
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("the capture failed: {e}"));
}

#[when(expr = "I choose the browser's {string} chip and then its {string} chip")]
async fn choose_chips(world: &mut UiWorld, first: String, second: String) {
    for (words, address) in [(first, true), (second, false)] {
        let value = chip_value(&words);
        world
            .browser()
            .click(&format!("label.chip input[value='{value}'] + span"))
            .await;
        let expected = if address && value != "all" {
            format!("/targets?show={value}")
        } else {
            "/targets".to_string()
        };
        let shown = world
            .browser()
            .wait_address_is(&expected, BROWSER_POLLS)
            .await;
        assert!(
            shown.ends_with(&expected),
            "the browser's address is {shown}, not {expected}, after the {words:?} chip"
        );
    }
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(expr = "the row of {string} draws each window rp's night gives it, in UTC")]
async fn row_draws_windows(world: &mut UiWorld, slug: String) {
    let night = night_of(world, &slug).await;
    let windows = night["windows"].as_array().expect("windows").clone();
    assert!(
        !windows.is_empty(),
        "rp's night gives {slug} no window: {night}"
    );
    let drawn = times(
        world,
        &format!(".target-row[data-slug='{slug}'] .night-text time"),
    );
    let given: Vec<SystemTime> = windows
        .iter()
        .flat_map(|window| [instant(&window["from"]), instant(&window["until"])])
        .collect();
    assert_eq!(
        drawn.len(),
        given.len(),
        "drawn {drawn:?}, rp gives {night}"
    );
    for ((datetime, text), at) in drawn.iter().zip(&given) {
        assert_eq!(
            humantime::parse_rfc3339(datetime).expect("a datetime"),
            truncated(*at),
            "drawn {datetime}, rp gives {night}"
        );
        assert_eq!(text, &time_of_day(*at, Duration::ZERO), "{datetime}");
    }
}

#[then(expr = "the row of {string} reads the Moon as rp's night gives it")]
async fn row_reads_moon(world: &mut UiWorld, slug: String) {
    let night = night_of(world, &slug).await;
    let expected = night["moon_separation_degrees"].as_f64().map_or_else(
        || "☾ down".to_string(),
        |degrees| format!("☾ {degrees:.0}°"),
    );
    let text = night_text(world, &slug);
    assert!(
        text.ends_with(&expected),
        "{text:?} does not end {expected:?}"
    );
}

#[then(expr = "each goal line of {string} marks the Moon's hold as rp's night gives it")]
async fn goal_lines_mark_holds(world: &mut UiWorld, slug: String) {
    let night = night_of(world, &slug).await;
    let goals = night["goals"].as_array().expect("goals");
    let lines = dom::count(
        &world.last_body,
        &format!(".target-row[data-slug='{slug}'] .goal-line"),
    );
    assert_eq!(lines, goals.len(), "{night}");
    for (index, goal) in goals.iter().enumerate() {
        let held = !goal["moon_held"].as_array().expect("moon_held").is_empty();
        let marked = dom::matches(
            &world.last_body,
            &format!(
                ".target-row[data-slug='{slug}'] .goal-line:nth-child({}) .goal-moon",
                index + 1
            ),
        );
        assert_eq!(marked, held, "goal {index}: rp gives {goal}");
    }
}

#[then(expr = "the row of {string} reads {string}")]
fn row_reads(world: &mut UiWorld, slug: String, words: String) {
    let text = night_text(world, &slug);
    assert_eq!(text, words);
}

#[then(expr = "the row of {string} draws no night")]
fn row_draws_no_night(world: &mut UiWorld, slug: String) {
    let cell = format!(".target-row[data-slug='{slug}'] .row-tonight");
    assert!(dom::matches(&world.last_body, &cell), "{}", world.last_body);
    assert_eq!(dom::texts(&world.last_body, &cell), [""]);
    assert!(!dom::matches(
        &world.last_body,
        &format!("{cell} .night-bar")
    ));
}

#[then(expr = "the targets head names the zone {string}")]
fn head_names_zone(world: &mut UiWorld, zone: String) {
    assert_eq!(
        dom::texts(&world.last_body, ".targets-head [data-zone]"),
        [zone]
    );
}

#[then(expr = "the targets head says {string}")]
fn head_says(world: &mut UiWorld, words: String) {
    assert!(
        dom::text_contains(&world.last_body, ".targets-head", &words),
        "{}",
        world.last_body
    );
}

#[then(expr = "the active section lists {string}")]
fn active_lists(world: &mut UiWorld, names: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#active-roster .target-row a.review"),
        listed(&names)
    );
}

#[then(expr = "the targets list shows {string}")]
fn list_shows(world: &mut UiWorld, names: String) {
    assert_eq!(
        dom::texts(&world.last_body, ".target-row a.review"),
        listed(&names)
    );
}

#[then("the targets list draws no active section")]
fn no_active_section(world: &mut UiWorld) {
    assert!(!dom::matches(&world.last_body, "#active-roster"));
}

#[then(expr = "the targets list names its address {string}")]
fn list_names_address(world: &mut UiWorld, address: String) {
    assert_eq!(
        dom::attr(&world.last_body, "#targets-page", "data-nav-address"),
        Some(address)
    );
}

#[then(expr = "the imaging stream shows the pill on the row of {string}")]
async fn stream_shows_pill(world: &mut UiWorld, slug: String) {
    world
        .sse
        .as_ref()
        .expect("connect a reader first")
        .wait_for("imaging", &format!(r#"[data-slug="{slug}"]"#))
        .await;
}

#[then(
    expr = "the imaging stream showed no pill, then the pill on {string}, then on {string}, and nothing else"
)]
async fn stream_showed_in_turn(world: &mut UiWorld, first: String, second: String) {
    let frames = world
        .sse
        .as_ref()
        .expect("connect a reader first")
        .frames()
        .await;
    let shown: Vec<String> = frames
        .iter()
        .filter(|frame| frame.event.as_deref() == Some("imaging"))
        .map(|frame| frame.data.clone())
        .collect();
    assert_eq!(shown.len(), 3, "{shown:#?}");
    assert_eq!(shown[0], "<style></style>", "{shown:#?}");
    assert!(
        shown[1].contains(&format!(r#"[data-slug="{first}"]"#)),
        "{shown:#?}"
    );
    assert!(
        shown[2].contains(&format!(r#"[data-slug="{second}"]"#)),
        "{shown:#?}"
    );
    assert!(frames.iter().all(|frame| frame.id.is_none()), "{frames:#?}");
}

#[then(expr = "the browser shows the Imaging now pill on {string} alone")]
async fn browser_shows_pill(world: &mut UiWorld, slug: String) {
    let browser = world.browser();
    let pill = format!(".target-row[data-slug='{slug}'] .imaging-pill");
    let mut shown = false;
    for _ in 0..BROWSER_POLLS {
        if browser
            .rect_of(&pill)
            .await
            .is_some_and(|rect| rect.2 > 0.0)
        {
            shown = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let engine = Engine::from_env();
    assert!(shown, "{engine:?} shows no Imaging now pill on {slug}");
    let others = browser
        .rects_of(&format!(
            ".target-row:not([data-slug='{slug}']) .imaging-pill"
        ))
        .await;
    assert!(
        others.iter().all(|rect| rect.2 == 0.0),
        "{engine:?} shows the pill on another row too: {others:?}"
    );
}

#[then(expr = "the browser's address is {string}")]
async fn browser_address(world: &mut UiWorld, address: String) {
    let shown = world
        .browser()
        .wait_address_is(&address, BROWSER_POLLS)
        .await;
    assert!(
        shown.ends_with(&address),
        "the browser's address is {shown}"
    );
}

#[then("the browser shows each of the list's times in its own zone, and names the zone")]
async fn browser_times_in_zone(world: &mut UiWorld) {
    let engine = Engine::from_env();
    let browser = world.browser();
    let zone_shown = browser
        .wait_text_contains(
            ".targets-head [data-zone]",
            BROWSER_ZONE_NAME,
            BROWSER_POLLS,
        )
        .await;
    // Safari runs in the zone of the Mac it runs on, which the suite does
    // not set: its times must only have left UTC's text behind where the
    // Mac is not on UTC, which the suite cannot know.
    if engine == Engine::Safari {
        return;
    }
    assert!(
        zone_shown,
        "{engine:?} names the zone {:?}, not {BROWSER_ZONE_NAME}",
        browser.text_of(".targets-head [data-zone]").await
    );
    let source = browser.page_source().await;
    let times = dom::elements(&source, ".target-row .night-text time");
    let texts = dom::texts(&source, ".target-row .night-text time");
    assert!(!times.is_empty(), "the list shows no time");
    for (attrs, text) in times.iter().zip(texts) {
        let at = humantime::parse_rfc3339(&attrs["datetime"]).expect("a datetime");
        assert_eq!(
            text,
            time_of_day(at, BROWSER_ZONE_OFFSET),
            "{engine:?} shows {} as {text}",
            attrs["datetime"]
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// rp's `get_night` entry for the target `slug`.
async fn night_of(world: &UiWorld, slug: &str) -> Value {
    let night = world
        .rp_tool("get_night", json!({}))
        .await
        .expect("get_night failed");
    night["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .find(|target| target["slug"] == slug)
        .cloned()
        .unwrap_or_else(|| panic!("rp's night names no {slug}: {night}"))
}

/// The Tonight cell's words of the row of `slug`.
fn night_text(world: &UiWorld, slug: &str) -> String {
    dom::texts(
        &world.last_body,
        &format!(".target-row[data-slug='{slug}'] .night-text"),
    )
    .into_iter()
    .next()
    .unwrap_or_else(|| panic!("the row of {slug} has no night text:\n{}", world.last_body))
}

/// Each `<time>` matching `css` in the answer: its `datetime` and text.
fn times(world: &UiWorld, css: &str) -> Vec<(String, String)> {
    dom::elements(&world.last_body, css)
        .into_iter()
        .map(|attrs| attrs["datetime"].clone())
        .zip(dom::texts(&world.last_body, css))
        .collect()
}

fn instant(value: &Value) -> SystemTime {
    humantime::parse_rfc3339_weak(value.as_str().expect("a time")).expect("an RFC 3339 time")
}

/// `at` cut to the second, as the list's `datetime` carries it.
fn truncated(at: SystemTime) -> SystemTime {
    let seconds = at.duration_since(UNIX_EPOCH).expect("after 1970").as_secs();
    UNIX_EPOCH + Duration::from_secs(seconds)
}

/// The time of day of `at`, `offset` east of UTC, as `HH:MM`.
fn time_of_day(at: SystemTime, offset: Duration) -> String {
    let seconds = (at + offset)
        .duration_since(UNIX_EPOCH)
        .expect("after 1970")
        .as_secs();
    format!("{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60)
}

/// A comma-separated list of names.
fn listed(names: &str) -> Vec<String> {
    names.split(", ").map(str::to_string).collect()
}

/// The query value of the chip whose words are `words`.
fn chip_value(words: &str) -> &'static str {
    match words {
        "All" => "all",
        "To review" => "review",
        "Up tonight" => "tonight",
        "Mosaics" => "mosaics",
        "Complete" => "complete",
        other => panic!("no chip reads {other:?}"),
    }
}
