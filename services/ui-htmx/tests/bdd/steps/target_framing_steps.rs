//! Steps for `target_framing.feature` — the review page's sky: a survey
//! image from a real `sky-survey-camera` (rendering from a `SkyView`
//! stub) with the imaging train's frame drawn on it, over a real rp whose
//! configuration records the train's camera geometry.
//!
//! The sky is read as the BFF renders it: the placeholder's own `hx-get`
//! loads it, the SVG's elements carry the image, the frame and the scale
//! bar, and the camera's pointing is read back from the instance itself.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::dom;
use crate::world::{UiWorld, UNREACHABLE_PORT};

/// How far a drawn corner may lie from the pixel the projection puts it
/// at: the SVG writes coordinates to a hundredth of a pixel.
const CORNER_TOLERANCE_PX: f64 = 0.05;

// ---------------------------------------------------------------------------
// Given
// ---------------------------------------------------------------------------

#[given(
    expr = "a running rp orchestrator whose imaging train {string} at {float} mm has a camera of {int} by {int} pixels of {float} µm mounted at {float} degrees"
)]
async fn rp_with_framing_train(
    world: &mut UiWorld,
    train: String,
    focal_length_mm: f64,
    width_px: u32,
    height_px: u32,
    pixel_um: f64,
    angle: f64,
) {
    world
        .start_rp_with_framing_train(
            &train,
            focal_length_mm,
            Some((width_px, height_px, pixel_um)),
            Some(angle),
        )
        .await;
}

#[given(
    expr = "a running rp orchestrator whose imaging train {string} at {float} mm has a camera whose geometry is not recorded"
)]
async fn rp_with_unrecorded_camera(world: &mut UiWorld, train: String, focal_length_mm: f64) {
    world
        .start_rp_with_framing_train(&train, focal_length_mm, None, Some(351.5))
        .await;
}

#[given(
    expr = "I have added the pending target {string} at RA {float} hours Dec {float} degrees with position angle {float}"
)]
async fn pending_target_at(world: &mut UiWorld, name: String, ra: f64, dec: f64, angle: f64) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": ra,
            "dec_degrees": dec,
            "active": false,
            "position_angle_degrees": angle
        }))
        .await;
}

#[given(expr = "a sky-survey-camera of {int} by {int} pixels of {float} µm at {float} mm")]
async fn survey_camera_of(
    world: &mut UiWorld,
    width_px: u32,
    height_px: u32,
    pixel_um: f64,
    focal_length_mm: f64,
) {
    world
        .start_survey_camera(width_px, height_px, pixel_um, focal_length_mm)
        .await;
}

#[given("a BFF pointed at rp and at the sky-survey-camera")]
async fn bff_with_survey_camera(world: &mut UiWorld) {
    let url = world.survey_camera_url();
    world.start_bff_with_rp_and_survey_camera(&url).await;
}

#[given("a BFF pointed at rp and at a survey camera nothing answers at")]
async fn bff_with_unreachable_survey_camera(world: &mut UiWorld) {
    world
        .start_bff_with_rp_and_survey_camera(&format!("http://127.0.0.1:{UNREACHABLE_PORT}"))
        .await;
}

// ---------------------------------------------------------------------------
// When
// ---------------------------------------------------------------------------

#[when("the review page loads its sky")]
async fn load_sky(world: &mut UiWorld) {
    world.follow_sky_control("#sky[hx-trigger=\"load\"]").await;
}

#[when("I press Retry on the sky")]
async fn retry_sky(world: &mut UiWorld) {
    world.follow_sky_control("#sky button.sky-retry").await;
}

// ---------------------------------------------------------------------------
// Then
// ---------------------------------------------------------------------------

#[then(expr = "the review page loads its sky from {string} when it loads")]
fn review_page_loads_sky(world: &mut UiWorld, url: String) {
    let attr = |name: &str| dom::attr(&world.last_body, "#targets-page #sky", name);
    assert_eq!(
        attr("hx-get").as_deref(),
        Some(url.as_str()),
        "{}",
        world.last_body
    );
    assert_eq!(attr("hx-trigger").as_deref(), Some("load"));
    assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
}

#[then(
    expr = "the sky-survey-camera is pointed at RA {float} degrees Dec {float} degrees at rotation {float}"
)]
async fn survey_camera_pointed_at(world: &mut UiWorld, ra: f64, dec: f64, rotation: f64) {
    let url = format!("{}/sky-survey/position", world.survey_camera_url());
    let position: Value = reqwest::get(&url)
        .await
        .expect("GET /sky-survey/position")
        .json()
        .await
        .expect("the position is JSON");
    for (field, expected) in [("ra", ra), ("dec", dec), ("rotation", rotation)] {
        let value = position[field]
            .as_f64()
            .unwrap_or_else(|| panic!("no {field} in {position}"));
        assert!(
            (value - expected).abs() < 1e-9,
            "{field} is {value}, not {expected}: {position}"
        );
    }
}

/// The SVG's `viewBox`: the image's own pixels.
fn view_box(world: &UiWorld) -> String {
    dom::attr(&world.last_body, "#sky svg.sky-view", "viewBox")
        .unwrap_or_else(|| panic!("no sky drawn:\n{}", world.last_body))
}

#[then(expr = "the sky shows the survey image of {int} by {int} pixels")]
fn sky_shows_survey_image(world: &mut UiWorld, width: u32, height: u32) {
    assert_eq!(view_box(world), format!("0 0 {width} {height}"));
    let attr = |name: &str| dom::attr(&world.last_body, "#sky image.survey-image", name);
    let href = attr("href").unwrap_or_else(|| panic!("no survey image:\n{}", world.last_body));
    assert!(
        href.starts_with("data:image/png;base64,"),
        "the image is not a PNG data URI: {}",
        href.get(..40).unwrap_or(&href)
    );
    assert_eq!(attr("width"), Some(width.to_string()));
    assert_eq!(attr("height"), Some(height.to_string()));
    assert!(
        !dom::matches(&world.last_body, "#sky rect.plain-field"),
        "{}",
        world.last_body
    );
}

#[then(expr = "the sky shows a plain field of {int} by {int} pixels")]
fn sky_shows_plain_field(world: &mut UiWorld, width: u32, height: u32) {
    assert_eq!(view_box(world), format!("0 0 {width} {height}"));
    assert!(
        dom::matches(&world.last_body, "#sky rect.plain-field"),
        "{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "#sky image"),
        "{}",
        world.last_body
    );
}

/// The frame's polygon: its train, its angle and its corners.
fn frame(world: &UiWorld) -> (String, String, Vec<(f64, f64)>) {
    let attr = |name: &str| {
        dom::attr(&world.last_body, "#sky polygon.frame", name)
            .unwrap_or_else(|| panic!("no frame's {name}:\n{}", world.last_body))
    };
    let corners = attr("points")
        .split_whitespace()
        .map(|pair| {
            let (x, y) = pair.split_once(',').expect("an x,y pair");
            (x.parse().expect("an x"), y.parse().expect("a y"))
        })
        .collect();
    (attr("data-train"), attr("data-angle"), corners)
}

#[then(expr = "the frame of {string} is drawn at {float} degrees")]
fn frame_drawn_at(world: &mut UiWorld, train: String, angle: f64) {
    let (drawn_train, drawn_angle, corners) = frame(world);
    assert_eq!(drawn_train, train);
    assert_eq!(drawn_angle, format!("{angle:.1}"));
    assert_eq!(corners.len(), 4, "{corners:?}");
}

#[then(
    expr = "the frame of {string} is drawn at {float} degrees with its corners at these pixels:"
)]
fn frame_drawn_at_pixels(world: &mut UiWorld, train: String, angle: f64, step: &Step) {
    frame_drawn_at(world, train, angle);
    let (_, _, corners) = frame(world);
    let table = step.table.as_ref().expect("a table of corners");
    let (header, rows) = table.rows.split_first().expect("a header row");
    assert_eq!(header, &["x", "y"]);
    assert_eq!(rows.len(), corners.len(), "{corners:?}");
    for row in rows {
        let expected: (f64, f64) = (row[0].parse().unwrap(), row[1].parse().unwrap());
        assert!(
            corners.iter().any(|&(x, y)| {
                (x - expected.0).abs() <= CORNER_TOLERANCE_PX
                    && (y - expected.1).abs() <= CORNER_TOLERANCE_PX
            }),
            "no corner at {expected:?} among {corners:?}"
        );
    }
}

#[then("the sky draws no frame")]
fn sky_draws_no_frame(world: &mut UiWorld) {
    assert_eq!(
        dom::count(&world.last_body, "#sky polygon"),
        0,
        "{}",
        world.last_body
    );
}

#[then(expr = "the sky carries a compass and a scale bar of {float} pixels labelled {string}")]
fn sky_compass_and_scale_bar(world: &mut UiWorld, length: f64, label: String) {
    assert!(
        dom::matches(&world.last_body, "#sky g.compass"),
        "{}",
        world.last_body
    );
    let drawn: f64 = dom::attr(&world.last_body, "#sky g.scale-bar", "data-length-px")
        .unwrap_or_else(|| panic!("no scale bar:\n{}", world.last_body))
        .parse()
        .expect("a length");
    assert!((drawn - length).abs() < 0.01, "the bar is {drawn} px");
    assert_eq!(
        dom::texts(&world.last_body, "#sky g.scale-bar text"),
        [label]
    );
}

#[then(expr = "the sky's caption reads {string}")]
fn sky_caption(world: &mut UiWorld, caption: String) {
    assert_eq!(dom::texts(&world.last_body, "#sky .sky-caption"), [caption]);
}

#[then(expr = "the sky says {string}")]
fn sky_says(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, "#sky .sky-note", &needle),
        "no note saying {needle:?}:\n{}",
        world.last_body
    );
}

#[then("the sky offers no Retry")]
fn sky_offers_no_retry(world: &mut UiWorld) {
    assert!(
        !dom::matches(&world.last_body, "#sky button.sky-retry"),
        "{}",
        world.last_body
    );
}

#[then(expr = "the sky offers Retry from {string}")]
fn sky_offers_retry(world: &mut UiWorld, url: String) {
    let attr = |name: &str| dom::attr(&world.last_body, "#sky button.sky-retry", name);
    assert_eq!(
        attr("hx-get").as_deref(),
        Some(url.as_str()),
        "{}",
        world.last_body
    );
    assert_eq!(attr("hx-target").as_deref(), Some("#sky"));
    assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
}

#[then(expr = "the name, angle and notes are folded under the summary {string}")]
fn details_folded(world: &mut UiWorld, summary: String) {
    assert_eq!(
        dom::texts(
            &world.last_body,
            "#target-form details.target-details > summary"
        ),
        [summary]
    );
    assert!(
        !dom::matches(&world.last_body, "details.target-details[open]"),
        "{}",
        world.last_body
    );
    for field in ["display_name", "position_angle_degrees"] {
        assert!(
            dom::matches(
                &world.last_body,
                &format!("details.target-details input[name=\"{field}\"]")
            ),
            "{field} is not in the disclosure:\n{}",
            world.last_body
        );
    }
    assert!(
        dom::matches(
            &world.last_body,
            "details.target-details textarea[name=\"notes\"]"
        ),
        "{}",
        world.last_body
    );
}

#[then(expr = "the position angle hint says {string}")]
fn pa_rotator_line(world: &mut UiWorld, line: String) {
    assert_eq!(dom::texts(&world.last_body, ".pa-rotator"), [line]);
}
