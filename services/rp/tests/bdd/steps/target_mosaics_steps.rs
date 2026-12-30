//! BDD step definitions for target mosaics (`target_mosaics.feature`,
//! `planner_mosaic_blocks.feature`, `capture_mosaic_panels.feature`;
//! rp.md § Mosaics, § Mosaic Blocks). `target_mosaic_growth.feature` runs
//! the same rig, with the steps of its files in
//! `target_mosaic_growth_steps.rs`.
//!
//! The store and planner scenarios boot rp the lightweight
//! target-store way (`write_target_store_config`), with cameras nothing
//! answers for: a mosaic's panels need only the train's field, which rp
//! reads from each camera's configured geometry. The capture scenarios
//! boot the `OmniSim` capture rig, whose camera's geometry rp reads as it
//! connects.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::Value;

use bdd_infra::rp_harness::OpticalTrainConfig;

use crate::steps::target_store_crud_steps::{
    add_target_fixture, start_target_store_rp, write_target_store_config,
};
use crate::steps::target_store_goals_steps::goals_from_table;
use crate::steps::tool_steps::{add_camera, add_filter_wheel, ensure_mcp_client, ensure_omnisim};
use crate::world::RpWorld;

/// The documented default `file_naming_pattern` (rp.md § Persistence).
const DEFAULT_PATTERN: &str =
    "{target}_{filter}_{binning}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}";

/// The site the planner scenarios judge the sky at, the planner
/// features' own.
const SITE: (f64, f64) = (51.0786, -0.2944);

// ---------------------------------------------------------------------------
// Given — configuration
// ---------------------------------------------------------------------------

/// rp with the documented naming patterns, a site, and two imaging
/// trains of cameras nothing answers for: `main`, rig2's 9576 × 6384 px of
/// 3.76 µm at 530 mm, mounted at 351.5°; and `wide`, whose camera's
/// geometry is not configured, so rp does not know its field.
#[given("rp is running with a target store, frame naming and a mosaic rig")]
async fn rp_with_mosaic_rig(world: &mut RpWorld) {
    world.file_naming_pattern = Some(DEFAULT_PATTERN.to_string());
    write_target_store_config(
        world,
        Some(vec!["Luminance".to_string(), "Red".to_string()]),
    );
    let path = world
        .config_rest_path
        .clone()
        .expect("the target-store config was written");
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read rp config"))
            .expect("parse rp config");
    let unreachable = |id: &str| {
        serde_json::json!({
            "id": id,
            "alpaca_url": "http://127.0.0.1:1",
            "device_number": 0
        })
    };
    let mut main_cam = unreachable("main-cam");
    for (key, value) in [
        ("sensor_width_px", serde_json::json!(9576)),
        ("sensor_height_px", serde_json::json!(6384)),
        ("pixel_size_x_um", serde_json::json!(3.76)),
        ("pixel_size_y_um", serde_json::json!(3.76)),
        ("max_bin_x", serde_json::json!(4)),
        ("max_bin_y", serde_json::json!(4)),
    ] {
        main_cam[key] = value;
    }
    config["equipment"]["cameras"] = serde_json::json!([main_cam, unreachable("wide-cam")]);
    config["equipment"]["optical_trains"] = serde_json::json!([
        {
            "id": "main",
            "focal_length_mm": 530.0,
            "default_position_angle_degrees": 351.5,
            "devices": ["main-fw", "main-cam"]
        },
        { "id": "wide", "focal_length_mm": 200.0, "devices": ["wide-cam"] }
    ]);
    config["site"] = serde_json::json!({
        "latitude_degrees": SITE.0,
        "longitude_degrees": SITE.1
    });
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&config).expect("serialize rp config"),
    )
    .expect("write rp config");
    start_target_store_rp(world).await;
}

/// The `OmniSim` capture rig of `capture_target_linkage.feature`, its
/// train `main` given a focal length, so rp knows its field once the
/// camera connects.
#[given("rp is running with a capture rig of known field and naming templates configured")]
pub async fn rp_with_capture_rig_of_known_field(world: &mut RpWorld) {
    ensure_omnisim(world).await;
    add_camera(world);
    add_filter_wheel(world);
    world.optical_trains.push(OpticalTrainConfig {
        telescope: None,
        aperture_mm: None,
        obstruction_mm: None,
        id: "main".to_string(),
        purpose: None,
        focal_length_mm: Some(530.0),
        default_position_angle_degrees: None,
        devices: vec!["main-fw".to_string(), "main-cam".to_string()],
    });
    world.file_naming_pattern = Some(DEFAULT_PATTERN.to_string());
    world.site = Some(SITE);
    crate::steps::tool_steps::start_rp(world).await;
}

// ---------------------------------------------------------------------------
// Given — targets
// ---------------------------------------------------------------------------

pub fn mosaic_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("the mosaic {text:?} is not JSON: {e}"))
}

fn coordinate(text: &str) -> f64 {
    text.parse()
        .unwrap_or_else(|e| panic!("{text:?} is not a coordinate: {e}"))
}

#[given(
    regex = r#"^the MCP client has added the target "([^"]+)" at ra_hours (\S+) dec_degrees (\S+) with the mosaic (\{.*\})$"#
)]
async fn added_mosaic(world: &mut RpWorld, name: String, ra: String, dec: String, mosaic: String) {
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": name,
            "ra_hours": coordinate(&ra),
            "dec_degrees": coordinate(&dec),
            "mosaic": mosaic_json(&mosaic)
        }),
    )
    .await;
}

/// A mosaic that stands above its floor at any time, for the planner's
/// scenarios, with the goals of the step's table.
#[given(
    regex = r#"^the MCP client has added the always-visible mosaic "([^"]+)" at ra_hours (\S+) dec_degrees (\S+) with the mosaic (\{.*\}) and goals:$"#
)]
async fn added_always_visible_mosaic(
    world: &mut RpWorld,
    name: String,
    ra: String,
    dec: String,
    mosaic: String,
    step: &Step,
) {
    let goals = goals_from_table(step);
    add_target_fixture(
        world,
        serde_json::json!({
            "display_name": name,
            "ra_hours": coordinate(&ra),
            "dec_degrees": coordinate(&dec),
            "scheduling": { "min_altitude_degrees": -90.0 },
            "mosaic": mosaic_json(&mosaic),
            "goals": goals
        }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

async fn call(world: &mut RpWorld, tool: &str, args: Value) {
    ensure_mcp_client(world).await;
    let result = world.mcp().call_tool(tool, args).await;
    if let Ok(ref v) = result {
        if let Some(slug) = v.get("slug").and_then(Value::as_str) {
            world.last_target_slug = Some(slug.to_string());
        }
    }
    world.last_tool_result = Some(result);
}

#[when(
    regex = r#"^the MCP client adds the target "([^"]+)" at ra_hours (\S+) dec_degrees (\S+) with the mosaic (\{.*\})$"#
)]
async fn adds_mosaic(world: &mut RpWorld, name: String, ra: String, dec: String, mosaic: String) {
    call(
        world,
        "add_target",
        serde_json::json!({
            "display_name": name,
            "ra_hours": coordinate(&ra),
            "dec_degrees": coordinate(&dec),
            "mosaic": mosaic_json(&mosaic)
        }),
    )
    .await;
}

#[when(regex = r#"^the MCP client adds the target "([^"]+)" at ra_hours (\S+) dec_degrees (\S+)$"#)]
async fn adds_target(world: &mut RpWorld, name: String, ra: String, dec: String) {
    call(
        world,
        "add_target",
        serde_json::json!({
            "display_name": name,
            "ra_hours": coordinate(&ra),
            "dec_degrees": coordinate(&dec)
        }),
    )
    .await;
}

#[when(regex = r#"^the MCP client sets the mosaic of "([^"]+)" to (\{.*\})$"#)]
async fn sets_mosaic(world: &mut RpWorld, slug: String, mosaic: String) {
    call(
        world,
        "update_target",
        serde_json::json!({ "slug": slug, "mosaic": mosaic_json(&mosaic) }),
    )
    .await;
}

#[when(expr = "the MCP client clears the mosaic of {string}")]
async fn clears_mosaic(world: &mut RpWorld, slug: String) {
    call(
        world,
        "update_target",
        serde_json::json!({ "slug": slug, "mosaic": null }),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

pub fn payload(world: &RpWorld) -> &Value {
    world
        .last_tool_result
        .as_ref()
        .expect("no tool result")
        .as_ref()
        .unwrap_or_else(|e| panic!("expected the tool call to succeed: {e}"))
}

pub fn panels(world: &RpWorld) -> &Vec<Value> {
    let payload = payload(world);
    payload
        .get("panels")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("the result carries no `panels` array: {payload}"))
}

pub fn panel(world: &RpWorld, number: u64) -> &Value {
    panels(world)
        .iter()
        .find(|p| p["number"].as_u64() == Some(number))
        .unwrap_or_else(|| panic!("no panel {number} in {:?}", panels(world)))
}

#[then(regex = r"^the fetched target's mosaic should be (\{.*\})$")]
fn fetched_mosaic(world: &mut RpWorld, mosaic: String) {
    let payload = payload(world);
    assert_eq!(
        payload["target"]["mosaic"],
        mosaic_json(&mosaic),
        "{payload}"
    );
}

#[then("the fetched target should be a single frame")]
fn fetched_single_frame(world: &mut RpWorld) {
    let payload = payload(world);
    assert_eq!(payload["target"]["mosaic"], Value::Null, "{payload}");
    assert_eq!(payload.get("panels"), None, "{payload}");
}

#[then("the target's panels should be:")]
fn panels_should_be(world: &mut RpWorld, step: &Step) {
    let table = step
        .table
        .as_ref()
        .expect("step requires a `| number | slug | display_name |` table");
    let mut rows = table.rows.iter();
    let header = rows.next().expect("panels table must have a header");
    assert_eq!(header.as_slice(), ["number", "slug", "display_name"]);
    let expected: Vec<(u64, &str, &str)> = rows
        .map(|row| {
            (
                row[0].parse().expect("number must be an integer"),
                row[1].as_str(),
                row[2].as_str(),
            )
        })
        .collect();
    let actual: Vec<(u64, &str, &str)> = panels(world)
        .iter()
        .map(|p| {
            (
                p["number"].as_u64().expect("panel number"),
                p["slug"].as_str().expect("panel slug"),
                p["display_name"].as_str().expect("panel display_name"),
            )
        })
        .collect();
    assert_eq!(actual, expected, "panels in panel order");
}

/// `(ra_hours, dec_degrees)` of a `coord` object.
pub fn radec(coord: &Value) -> (f64, f64) {
    (
        coord["ra_hours"].as_f64().expect("ra_hours"),
        coord["dec_degrees"].as_f64().expect("dec_degrees"),
    )
}

/// The position angle, east of north in [0°, 360°), of `to` seen from
/// `from`.
fn position_angle(from: (f64, f64), to: (f64, f64)) -> f64 {
    let (ra1, dec1) = ((from.0 * 15.0).to_radians(), from.1.to_radians());
    let (ra2, dec2) = ((to.0 * 15.0).to_radians(), to.1.to_radians());
    let dra = ra2 - ra1;
    (dra.sin() * dec2.cos())
        .atan2(dec1.cos() * dec2.sin() - dec1.sin() * dec2.cos() * dra.cos())
        .to_degrees()
        .rem_euclid(360.0)
}

#[then(
    expr = "panel {int} should lie at position angle {float} from the target's centre, and panel {int} at {float}"
)]
fn panels_at_position_angles(
    world: &mut RpWorld,
    first: u64,
    first_angle: f64,
    second: u64,
    second_angle: f64,
) {
    let centre = radec(&payload(world)["target"]["coord"]);
    for (number, expected) in [(first, first_angle), (second, second_angle)] {
        let actual = position_angle(centre, radec(&panel(world, number)["coord"]));
        let off = (actual - expected + 180.0).rem_euclid(360.0) - 180.0;
        assert!(
            off.abs() < 0.5,
            "panel {number} lies at {actual}° from the centre, not {expected}°"
        );
    }
}

fn listed_target<'a>(world: &'a RpWorld, slug: &str) -> &'a Value {
    world
        .last_target_list
        .as_ref()
        .expect("no target list — call list_targets first")
        .iter()
        .find(|t| t["slug"].as_str() == Some(slug))
        .unwrap_or_else(|| panic!("list_targets has no {slug:?}"))
}

#[then(expr = "the listed target {string} should have {int} panels")]
fn listed_target_panels(world: &mut RpWorld, slug: String, count: usize) {
    let target = listed_target(world, &slug);
    let panels = target["panels"]
        .as_array()
        .unwrap_or_else(|| panic!("{slug} has no `panels` array: {target}"));
    assert_eq!(panels.len(), count, "{target}");
}

#[then(expr = "the listed target {string} should have no panels")]
fn listed_target_no_panels(world: &mut RpWorld, slug: String) {
    let target = listed_target(world, &slug);
    assert_eq!(target.get("panels"), None, "{target}");
}

#[then(expr = "panel {int}'s progress should be exactly:")]
fn panel_progress_exactly(world: &mut RpWorld, number: u64, step: &Step) {
    let expected = progress_rows_from_table(step);
    let actual = panel(world, number)["progress"]
        .as_array()
        .unwrap_or_else(|| panic!("panel {number} has no `progress` array"));
    assert_eq!(actual, &expected, "panel {number}'s progress");
}

#[then(regex = r"^the recommended target's mosaic should be (\{.*\})$")]
fn recommended_mosaic(world: &mut RpWorld, mosaic: String) {
    let payload = payload(world);
    assert_eq!(
        payload["target"]["mosaic"],
        mosaic_json(&mosaic),
        "{payload}"
    );
}

#[then(regex = r"^the document's target mosaic should be (\{.*\})$")]
fn document_target_mosaic(world: &mut RpWorld, mosaic: String) {
    let doc = world
        .last_document_response_body
        .as_ref()
        .expect("no document fetched — fetch it first");
    assert_eq!(doc["target"]["mosaic"], mosaic_json(&mosaic), "{doc}");
}

/// The `| filter | binning | exposure_duration | good | total |
/// desired_count |` rows as the progress tools report them.
fn progress_rows_from_table(step: &Step) -> Vec<Value> {
    let table = step.table.as_ref().expect("step requires a progress table");
    let mut rows = table.rows.iter();
    let header = rows.next().expect("progress table must have a header");
    assert_eq!(
        header.as_slice(),
        [
            "filter",
            "binning",
            "exposure_duration",
            "good",
            "total",
            "desired_count"
        ]
    );
    rows.map(|row| {
        serde_json::json!({
            "filter": row[0],
            "binning": row[1],
            "exposure_duration": row[2],
            "good": row[3].parse::<u32>().expect("good must parse as u32"),
            "total": row[4].parse::<u32>().expect("total must parse as u32"),
            "desired_count": row[5].parse::<u32>().expect("desired_count must parse as u32"),
        })
    })
    .collect()
}
