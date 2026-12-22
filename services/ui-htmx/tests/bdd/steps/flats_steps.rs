//! Steps for `flats_page.feature` — the flat-training page over
//! calibrator-flats' tools in rp's catalog.
//!
//! Each scenario seeds calibrator-flats' store before the provider
//! starts (redb admits one process at a time), starts the provider, then
//! rp with it registered, its trains' devices at an address nothing
//! answers on. What the page renders is what the real provider read from
//! the store, and stored-state assertions read back through
//! `get_flat_training` over MCP.

use std::time::Duration;

use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{
    build_calibrator_flats_config, CameraConfig, CoverCalibratorConfig, FilterWheelConfig,
    OpticalTrainConfig, RpConfigBuilder,
};
use bdd_infra::ServiceHandle;
use calibrator_flats::store::{FlatRecord, FlatStore};
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use scraper::{Html, Selector};
use serde_json::json;

use crate::dom;
use crate::world::{UiWorld, UNREACHABLE_PORT};

/// The registration name rp knows the provider by.
const PROVIDER_NAME: &str = "calibrator-flats";

/// The tools the provider offers, every one registered ungated
/// (docs/services/calibrator-flats.md § Registration in rp).
const PROVIDER_TOOLS: [&str; 4] = [
    "train_flats",
    "take_flats",
    "get_flat_training",
    "delete_flat_training",
];

/// The rp tools the provider calls — the registration's `requires_tools`.
const REQUIRED_RP_TOOLS: [&str; 13] = [
    "get_train_info",
    "get_camera_info",
    "capture",
    "compute_image_stats",
    "set_filter",
    "get_cover_state",
    "close_cover",
    "open_cover",
    "calibrator_on",
    "calibrator_off",
    "acquire_train_lease",
    "renew_train_lease",
    "release_train_lease",
];

/// The filters of train `main`'s wheel.
const WHEEL_FILTERS: [&str; 4] = ["B", "G", "R", "L"];

fn unreachable() -> String {
    format!("http://127.0.0.1:{UNREACHABLE_PORT}")
}

fn camera(id: &str) -> CameraConfig {
    CameraConfig {
        id: id.to_string(),
        alpaca_url: unreachable(),
        device_number: 0,
        cooler_targets_c: Vec::new(),
    }
}

fn train(id: &str, devices: &[&str]) -> OpticalTrainConfig {
    OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: id.to_string(),
        purpose: Some("imaging".to_string()),
        focal_length_mm: None,
        default_position_angle_degrees: None,
        devices: devices.iter().map(|d| (*d).to_string()).collect(),
    }
}

/// rp's rig: train `main` — its cover calibrator first, a filter wheel
/// and a camera — when `with_flats_train`, and train `guide`, a camera
/// alone, every device at an address nothing answers on.
fn rig(with_flats_train: bool) -> RpConfigBuilder {
    let mut builder = RpConfigBuilder::new();
    builder.add_camera(camera("guide-cam"));
    if with_flats_train {
        builder.add_camera(camera("main-cam"));
        builder.add_filter_wheel(FilterWheelConfig {
            id: "main-fw".to_string(),
            alpaca_url: unreachable(),
            device_number: 0,
            filters: WHEEL_FILTERS.iter().map(|f| (*f).to_string()).collect(),
            wavelengths_nm: Vec::new(),
        });
        builder.add_cover_calibrator(CoverCalibratorConfig {
            id: "flat-panel".to_string(),
            alpaca_url: unreachable(),
            device_number: 0,
            poll_interval: None,
        });
        builder.add_optical_train(train("main", &["flat-panel", "main-fw", "main-cam"]));
    }
    builder.add_optical_train(train("guide", &["guide-cam"]));
    builder
}

/// Start calibrator-flats on the scenario's store, then rp with it
/// registered. rp's relay starts first (testing.md §5.1), so the
/// provider's config can name rp's MCP URL before rp exists.
async fn start_provider_then_rp(world: &mut UiWorld, mut builder: RpConfigBuilder) {
    let relay = RestartRelay::start().await;
    let config = build_calibrator_flats_config(
        &format!("{}/mcp", relay.base_url()),
        &world.flats_store_path_string(),
    );
    let config_path =
        bdd_infra::rp_harness::write_temp_config_file("calibrator-flats-config", &config).await;
    let provider = ServiceHandle::start(PROVIDER_NAME, &config_path).await;
    let gate: serde_json::Map<String, serde_json::Value> = PROVIDER_TOOLS
        .iter()
        .map(|tool| ((*tool).to_string(), json!("none")))
        .collect();
    builder.add_plugin(json!({
        "name": PROVIDER_NAME,
        "type": "tool_provider",
        "mcp_server_url": format!("{}/mcp", provider.base_url()),
        "gate": gate,
        "requires_tools": REQUIRED_RP_TOOLS,
    }));
    world.calibrator_flats = Some(provider);
    world.start_rp(&builder).await;
    relay.forward_to(world.rp_port);
    world.rp_relay = Some(relay);
}

/// A seeded record's setting: `-` is `None`.
fn seeded<T: std::str::FromStr>(cell: &str) -> Option<T>
where
    T::Err: std::fmt::Debug,
{
    match cell.trim() {
        "-" => None,
        value => Some(
            value
                .parse()
                .unwrap_or_else(|e| panic!("seeded setting {value:?}: {e:?}")),
        ),
    }
}

/// `"AxB"` as its two factors.
fn binning(cell: &str) -> (u8, u8) {
    let (x, y) = cell
        .trim()
        .split_once('x')
        .unwrap_or_else(|| panic!("seeded binning {cell:?} is not AxB"));
    (x.parse().expect("binning x"), y.parse().expect("binning y"))
}

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

/// Seed calibrator-flats' store with one record per `| filter | binning |
/// readout_mode | gain | offset |` row, each trained on `main-cam` at a
/// fixed time, so the page renders the same bytes on every run.
#[given(expr = "calibrator-flats holds these flat training records for train {string}:")]
async fn stored_records(world: &mut UiWorld, train_id: String, step: &Step) {
    let table = step.table.as_ref().expect("step requires a records table");
    let mut rows = table.rows.iter();
    let header = rows.next().expect("records table must have a header");
    assert_eq!(
        header.as_slice(),
        ["filter", "binning", "readout_mode", "gain", "offset"],
        "records table header"
    );
    let store = FlatStore::open(world.flats_store_path())
        .await
        .expect("open calibrator-flats' store for seeding");
    for row in rows {
        let (bin_x, bin_y) = binning(&row[1]);
        store
            .put(FlatRecord {
                train_id: train_id.clone(),
                filter: seeded(&row[0]),
                duration: Duration::from_millis(2381),
                brightness: 4096,
                median_adu: 32_768,
                max_adu: 65_535,
                bin_x,
                bin_y,
                gain: seeded(&row[3]),
                offset: seeded(&row[4]),
                readout_mode: seeded(&row[2]),
                camera_id: "main-cam".to_string(),
                trained_at: "2026-12-18T22:24:38Z".to_string(),
            })
            .await
            .expect("seed the training record");
    }
    // `store` drops here, releasing redb's file lock before the
    // provider opens the same file.
}

#[given("a running rp with the flats trains and calibrator-flats registered")]
async fn rp_with_flats_trains_and_provider(world: &mut UiWorld) {
    start_provider_then_rp(world, rig(true)).await;
}

#[given("a running rp whose only train has no cover calibrator and calibrator-flats registered")]
async fn rp_without_flats_train(world: &mut UiWorld) {
    start_provider_then_rp(world, rig(false)).await;
}

#[given("a running rp with the flats trains and no calibrator-flats registered")]
async fn rp_without_provider(world: &mut UiWorld) {
    world.start_rp(&rig(true)).await;
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when("I open the flats page")]
async fn open_flats_page(world: &mut UiWorld) {
    world.get("/flats").await;
}

/// The `n`th (1-based) record group of `train`'s section, as HTML.
fn group_html(body: &str, train: &str, n: usize) -> String {
    let doc = Html::parse_document(body);
    let css = format!(r#"section.flats-train[data-train="{train}"] .flats-group"#);
    let selector = Selector::parse(&css).expect("group selector");
    let groups: Vec<String> = doc.select(&selector).map(|el| el.html()).collect();
    groups
        .get(n.checked_sub(1).expect("groups count from 1"))
        .cloned()
        .unwrap_or_else(|| panic!("train {train} has no group {n}:\n{body}"))
}

/// Press a delete button the way htmx would: its own rendered `hx-post`.
async fn press(world: &mut UiWorld, scope: &str, css: &str) {
    let url = dom::attr(scope, css, "hx-post")
        .unwrap_or_else(|| panic!("no {css} affordance in:\n{scope}"));
    world.post_htmx_targeting(&url, "flats-page").await;
}

#[when(expr = "I press Delete all of group {int} of train {string}")]
async fn press_delete_all(world: &mut UiWorld, n: usize, train: String) {
    let group = group_html(&world.last_body, &train, n);
    press(world, &group, "button.delete-group").await;
}

#[when(expr = "I press Delete of filter {string} in group {int} of train {string}")]
async fn press_delete_record(world: &mut UiWorld, filter: String, n: usize, train: String) {
    let group = group_html(&world.last_body, &train, n);
    let css = format!(r#"tr.flat-record[data-filter="{filter}"] button.delete-record"#);
    press(world, &group, &css).await;
}

#[when(expr = "I press Delete of the filterless record in group {int} of train {string}")]
async fn press_delete_filterless_record(world: &mut UiWorld, n: usize, train: String) {
    let group = group_html(&world.last_body, &train, n);
    press(
        world,
        &group,
        "tr.flat-record:not([data-filter]) button.delete-record",
    )
    .await;
}

#[when(
    expr = "the flat training of train {string} at readout mode {string}, gain {int} and offset {int} is deleted over MCP"
)]
async fn delete_over_mcp(
    world: &mut UiWorld,
    train: String,
    readout_mode: String,
    gain: i32,
    offset: i32,
) {
    world
        .rp_tool(
            "delete_flat_training",
            json!({ "train_id": train, "binning": "1x1", "readout_mode": readout_mode,
                    "gain": gain, "offset": offset }),
        )
        .await
        .expect("delete_flat_training over MCP failed");
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

fn train_css(train: &str) -> String {
    format!(r#"section.flats-train[data-train="{train}"]"#)
}

#[then(expr = "the flats page lists train {string}")]
fn lists_train(world: &mut UiWorld, train: String) {
    assert!(
        dom::matches(&world.last_body, &train_css(&train)),
        "no section for train {train}:\n{}",
        world.last_body
    );
}

#[then(expr = "the flats page does not list train {string}")]
fn does_not_list_train(world: &mut UiWorld, train: String) {
    assert!(
        !dom::matches(&world.last_body, &train_css(&train)),
        "a section for train {train}:\n{}",
        world.last_body
    );
}

#[then(expr = "train {string} shows {int} group(s)")]
fn group_count(world: &mut UiWorld, train: String, expected: usize) {
    let css = format!("{} .flats-group", train_css(&train));
    assert_eq!(
        dom::count(&world.last_body, &css),
        expected,
        "groups of train {train} in:\n{}",
        world.last_body
    );
}

#[then(expr = "group {int} of train {string} is headed {string}")]
fn group_heading(world: &mut UiWorld, n: usize, train: String, expected: String) {
    let group = group_html(&world.last_body, &train, n);
    assert_eq!(
        dom::texts(&group, "h3"),
        [expected],
        "heading of group {n} of train {train}:\n{group}"
    );
}

#[then(expr = "group {int} of train {string} lists the filters {string}")]
fn group_filters(world: &mut UiWorld, n: usize, train: String, expected: String) {
    let group = group_html(&world.last_body, &train, n);
    let filters = dom::texts(&group, "tr.flat-record td.filter").join(", ");
    assert_eq!(
        filters, expected,
        "filters of group {n} of train {train}:\n{group}"
    );
}

#[then(expr = "every record of train {string} has the status {string}")]
fn every_status(world: &mut UiWorld, train: String, expected: String) {
    let css = format!("{} tr.flat-record td.status", train_css(&train));
    let statuses = dom::texts(&world.last_body, &css);
    assert!(
        !statuses.is_empty() && statuses.iter().all(|s| *s == expected),
        "statuses of train {train}: {statuses:?}"
    );
}

#[then(expr = "the camera line of train {string} mentions {string}")]
fn camera_line(world: &mut UiWorld, train: String, needle: String) {
    let css = format!("{} .camera-line", train_css(&train));
    assert!(
        dom::text_contains(&world.last_body, &css, &needle),
        "camera line of train {train} does not mention {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the flats banner says {string}")]
fn banner_says(world: &mut UiWorld, expected: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#flats-page > .banner.ok"),
        [expected],
        "the banner of:\n{}",
        world.last_body
    );
}

#[then(expr = "the flats error banner mentions {string}")]
fn error_banner(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, "#flats-page > .banner.error", &needle),
        "no error banner mentioning {needle:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "calibrator-flats lists {int} record(s) for train {string}")]
async fn stored_record_count(world: &mut UiWorld, expected: usize, train: String) {
    let training = world
        .rp_tool("get_flat_training", json!({ "train_id": train }))
        .await
        .expect("get_flat_training over MCP failed");
    let records = training["records"].as_array().expect("records array");
    assert_eq!(
        records.len(),
        expected,
        "records of train {train}: {training}"
    );
}

#[then(expr = "train {string} says it has no flat training yet")]
fn no_training(world: &mut UiWorld, train: String) {
    let css = format!("{} .no-training", train_css(&train));
    assert!(
        dom::text_contains(&world.last_body, &css, "no flat training yet"),
        "train {train} does not say it has no flat training:\n{}",
        world.last_body
    );
}

#[then("the flats page says no optical train has a cover calibrator")]
fn no_calibrator(world: &mut UiWorld) {
    assert!(
        dom::text_contains(
            &world.last_body,
            ".flats-empty",
            "No optical train has a cover calibrator"
        ),
        "no empty card:\n{}",
        world.last_body
    );
}

#[then(expr = "the flats page shows the unavailable card naming {string}")]
fn unavailable(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, ".flats-unavailable", &needle),
        "no unavailable card naming {needle:?}:\n{}",
        world.last_body
    );
}
