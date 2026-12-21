//! Steps for `target_framing.feature` — the review page's sky and the
//! framing view: a survey image from a real `sky-survey-camera`
//! (rendering from a `SkyView` stub) with the imaging train's frame drawn
//! on it, over a real rp whose configuration records the train's camera
//! geometry.
//!
//! The sky is read as the BFF renders it: the placeholder's own `hx-get`
//! loads it, the SVG's elements carry the image, the frame and the scale
//! bar, and the camera's pointing is read back from the instance itself.
//! The framing view is driven as `framing.js` and htmx drive it: a drag is
//! written into the form's `dx` and `dy`, the readout is the stage's own
//! `hx-get` with the form, and **Apply** posts the form to its own
//! `hx-post`; what **Apply** stored is read back through rp's
//! `get_target`. The `@browser` scenario drags the frame in a real
//! Firefox.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::dom;
use crate::world::{UiWorld, UNREACHABLE_PORT};

/// A bound for the browser's DOM polls: about 10 s at 100 ms an iteration,
/// room for a survey frame, a page load and a readout on a busy host.
const BROWSER_POLLS: usize = 100;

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

#[given(
    expr = "I have added the pending target {string} at RA {float} hours Dec {float} degrees with a goal of {int} frames in filter {string} exposing {string}"
)]
async fn pending_target_with_goal_at(
    world: &mut UiWorld,
    name: String,
    ra: f64,
    dec: f64,
    count: u32,
    filter: String,
    exposure: String,
) {
    world
        .add_target_via_mcp(json!({
            "display_name": name,
            "ra_hours": ra,
            "dec_degrees": dec,
            "active": false,
            "goals": [{
                "filter": filter,
                "binning": "1x1",
                "exposure_duration": exposure,
                "desired_count": count
            }]
        }))
        .await;
}

#[given(
    expr = "a planetarium import is pending at RA {float} hours Dec {float} degrees as {string}"
)]
async fn pending_import_as(world: &mut UiWorld, ra: f64, dec: f64, slug: String) {
    let added = world
        .rp_tool(
            "add_target",
            json!({
                "ra_hours": ra,
                "dec_degrees": dec,
                "source": {
                    "kind": "planetarium-bridge",
                    "client": "couch-ipad",
                    "received_at": "2026-12-20T21:14:09Z"
                }
            }),
        )
        .await
        .expect("the import");
    assert_eq!(added["slug"], json!(slug), "{added}");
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

#[when("I follow Frame… on the review page")]
async fn follow_frame(world: &mut UiWorld) {
    world.follow_link("#targets-page a.frame-open").await;
}

#[when(expr = "I open the framing view for {string}")]
async fn open_framing_view(world: &mut UiWorld, slug: String) {
    world.get(&format!("/targets/{slug}/frame")).await;
}

/// A drag as `framing.js` writes it: its offset in the image's pixels in
/// the form's `dx` and `dy`, on top of any drag the readout has not
/// folded in.
#[when(expr = "I drag the frame by {float} by {float} image pixels")]
fn drag_frame(world: &mut UiWorld, dx: f64, dy: f64) {
    let held = |name: &str| {
        world
            .form_edits
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(
                || dom::input(&world.last_body, name).map(|input| input.value),
                |(_, value)| Some(value.clone()),
            )
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("no {name} in the framing form"))
    };
    let (now_x, now_y) = (held("dx"), held("dy"));
    world.form_edits.retain(|(n, _)| n != "dx" && n != "dy");
    world
        .form_edits
        .push(("dx".to_string(), (now_x + dx).to_string()));
    world
        .form_edits
        .push(("dy".to_string(), (now_y + dy).to_string()));
}

#[when("the readout answers")]
async fn readout_answers(world: &mut UiWorld) {
    world.framing_readout().await;
}

#[when("I press Apply")]
async fn press_apply(world: &mut UiWorld) {
    assert!(
        dom::matches(
            &world.last_body,
            "form#framing-form button.framing-apply[type=submit]"
        ),
        "no Apply in:\n{}",
        world.last_body
    );
    world.apply_framing().await;
}

#[when("I press Cancel")]
async fn press_cancel(world: &mut UiWorld) {
    world.follow_link("a.framing-cancel").await;
}

#[when("I follow Apply back to the review page")]
async fn follow_apply(world: &mut UiWorld) {
    let review = world
        .framing_redirect
        .clone()
        .expect("Apply sent the browser nowhere");
    world.get(&review).await;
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

// ---------------------------------------------------------------------------
// Then: the framing view
// ---------------------------------------------------------------------------

#[then(expr = "the framing view is a page of its own that loads {string}")]
fn framing_view_page(world: &mut UiWorld, script: String) {
    assert!(
        !dom::matches(&world.last_body, ".nav-tabs"),
        "{}",
        world.last_body
    );
    assert!(
        dom::matches(
            &world.last_body,
            &format!("head script[src=\"{script}\"][defer]")
        ),
        "{}",
        world.last_body
    );
}

#[then(expr = "the framing bar reads {string} and {string}")]
fn framing_bar(world: &mut UiWorld, target: String, train: String) {
    assert_eq!(
        dom::texts(&world.last_body, ".framing-bar .framing-target"),
        [target]
    );
    assert_eq!(
        dom::texts(&world.last_body, ".framing-bar .framing-train"),
        [train]
    );
}

/// Both layers' `viewBox`, which must be the one.
fn framing_view_box(world: &UiWorld) -> String {
    let attr = |css: &str| {
        dom::attr(&world.last_body, css, "viewBox")
            .unwrap_or_else(|| panic!("no {css}:\n{}", world.last_body))
    };
    let (image, drawing) = (attr("svg.framing-sky"), attr("svg#framing-drawing"));
    assert_eq!(
        image, drawing,
        "the two layers are drawn through different views"
    );
    image
}

#[then(
    expr = "the framing view shows the survey image of {int} by {int} pixels through the view {string}"
)]
fn framing_survey_image(world: &mut UiWorld, width: u32, height: u32, view: String) {
    assert_eq!(framing_view_box(world), view);
    let attr = |name: &str| dom::attr(&world.last_body, "svg.framing-sky image.survey-image", name);
    assert!(
        attr("href").is_some_and(|href| href.starts_with("data:image/png;base64,")),
        "{}",
        world.last_body
    );
    assert_eq!(attr("width"), Some(width.to_string()));
    assert_eq!(attr("height"), Some(height.to_string()));
}

#[then(
    expr = "the framing view shows a plain field of {int} by {int} pixels through the view {string}"
)]
fn framing_plain_field(world: &mut UiWorld, width: u32, height: u32, view: String) {
    assert_eq!(framing_view_box(world), view);
    let attr = |name: &str| dom::attr(&world.last_body, "svg.framing-sky rect.plain-field", name);
    assert_eq!(
        attr("width"),
        Some(width.to_string()),
        "{}",
        world.last_body
    );
    assert_eq!(attr("height"), Some(height.to_string()));
    assert!(!dom::matches(&world.last_body, "svg.framing-sky image"));
}

#[then(expr = "the framing view says {string}")]
fn framing_view_says(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(&world.last_body, ".framing-notes .sky-note", &needle),
        "no note saying {needle:?}:\n{}",
        world.last_body
    );
}

/// The corners of a frame polygon as an SVG `points` list.
fn corners(points: &str) -> Vec<(f64, f64)> {
    points
        .split_whitespace()
        .map(|pair| {
            let (x, y) = pair.split_once(',').expect("an x,y pair");
            (x.parse().expect("an x"), y.parse().expect("a y"))
        })
        .collect()
}

/// The frame to move: its angle and corners.
fn moving_frame(world: &UiWorld) -> (String, Vec<(f64, f64)>) {
    let attr = |name: &str| {
        dom::attr(&world.last_body, "#frame-movable polygon.frame", name)
            .unwrap_or_else(|| panic!("no frame to move's {name}:\n{}", world.last_body))
    };
    (attr("data-angle"), corners(&attr("points")))
}

#[then(expr = "the frame to move is drawn at {float} degrees over the saved frame")]
fn moving_over_saved(world: &mut UiWorld, angle: f64) {
    let (drawn, moving) = moving_frame(world);
    assert_eq!(drawn, format!("{angle:.1}"));
    let saved = dom::attr(
        &world.last_body,
        "svg.framing-sky polygon.frame.saved",
        "points",
    )
    .unwrap_or_else(|| panic!("no saved frame:\n{}", world.last_body));
    assert_eq!(moving, corners(&saved));
    assert_eq!(moving.len(), 4, "{moving:?}");
}

#[then(expr = "the frame to move is drawn at {float} degrees with its corners at these pixels:")]
fn moving_at_pixels(world: &mut UiWorld, angle: f64, step: &Step) {
    let (drawn, moving) = moving_frame(world);
    assert_eq!(drawn, format!("{angle:.1}"));
    let table = step.table.as_ref().expect("a table of corners");
    let (header, rows) = table.rows.split_first().expect("a header row");
    assert_eq!(header, &["x", "y"]);
    assert_eq!(rows.len(), moving.len(), "{moving:?}");
    for row in rows {
        let expected: (f64, f64) = (row[0].parse().unwrap(), row[1].parse().unwrap());
        assert!(
            moving.iter().any(|&(x, y)| {
                (x - expected.0).abs() <= CORNER_TOLERANCE_PX
                    && (y - expected.1).abs() <= CORNER_TOLERANCE_PX
            }),
            "no corner at {expected:?} among {moving:?}"
        );
    }
}

/// A hidden field of the framing form.
fn framing_field(world: &UiWorld, name: &str) -> f64 {
    let value = dom::input(&world.last_body, name)
        .unwrap_or_else(|| panic!("no {name} in the framing form:\n{}", world.last_body))
        .value;
    value
        .parse()
        .unwrap_or_else(|_| panic!("{name} is not a number: {value:?}"))
}

#[then(
    expr = "the framing form holds a move of {float} arcminutes east and {float} north with no drag"
)]
fn framing_form_move(world: &mut UiWorld, east: f64, north: f64) {
    let (held_east, held_north) = (framing_field(world, "east"), framing_field(world, "north"));
    assert!((held_east - east).abs() < 1e-3, "east is {held_east}");
    assert!((held_north - north).abs() < 1e-3, "north is {held_north}");
    assert_eq!(
        (framing_field(world, "dx"), framing_field(world, "dy")),
        (0.0, 0.0)
    );
}

#[then(expr = "the readout reads {string}")]
fn readout_reads(world: &mut UiWorld, line: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#framing-live .framing-centre"),
        [line]
    );
}

#[then(expr = "the readout says {string}")]
fn readout_says(world: &mut UiWorld, line: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#framing-live .framing-frames"),
        [line]
    );
}

#[then(expr = "the framing view offers Cancel back to {string}")]
fn offers_cancel(world: &mut UiWorld, review: String) {
    assert_eq!(
        dom::attr(&world.last_body, ".framing-bar a.framing-cancel", "href"),
        Some(review)
    );
    assert!(
        dom::matches(
            &world.last_body,
            ".framing-bar button.framing-apply[type=submit]"
        ),
        "{}",
        world.last_body
    );
}

#[then(expr = "Apply returns to {string}")]
fn apply_returns_to(world: &mut UiWorld, review: String) {
    assert_eq!(
        world.framing_redirect.as_deref(),
        Some(review.as_str()),
        "{}",
        world.last_body
    );
}

#[then(expr = "the review page says {string}")]
fn review_page_says(world: &mut UiWorld, message: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#targets-page .banner.ok"),
        [message]
    );
}

#[then(expr = "the review page of {string} is shown")]
fn review_page_shown(world: &mut UiWorld, name: String) {
    assert_eq!(dom::texts(&world.last_body, "#targets-page > h2"), [name]);
}

/// The stored target's centre, read back through `get_target`.
async fn stored_centre(world: &UiWorld, slug: &str) -> (f64, f64, Value) {
    let target = world.target_via_mcp(slug).await.expect("get_target");
    let coord = |field: &str| {
        target["coord"][field]
            .as_f64()
            .unwrap_or_else(|| panic!("no coord.{field} in {target}"))
    };
    (coord("ra_hours"), coord("dec_degrees"), target)
}

#[then(expr = "the stored target {string} is at RA {float} hours Dec {float} degrees")]
async fn stored_target_at(world: &mut UiWorld, slug: String, ra: f64, dec: f64) {
    let (stored_ra, stored_dec, target) = stored_centre(world, &slug).await;
    // Half the last digit the feature names: 0.18 ms of right ascension,
    // 0.2 milliarcseconds of declination.
    assert!((stored_ra - ra).abs() < 5e-8, "{target}");
    assert!((stored_dec - dec).abs() < 5e-8, "{target}");
}

#[then(expr = "the stored target {string} was last touched by {string}")]
async fn stored_target_touched_by(world: &mut UiWorld, slug: String, writer: String) {
    let target = world.target_via_mcp(&slug).await.expect("get_target");
    assert_eq!(target["updated_by"], json!(writer), "{target}");
}

// ---------------------------------------------------------------------------
// @browser: the framing view in a real browser
// ---------------------------------------------------------------------------

#[when(expr = "I open the framing view for {string} in a browser")]
async fn open_framing_in_browser(world: &mut UiWorld, slug: String) {
    world.browser_goto(&format!("/targets/{slug}/frame")).await;
    assert!(
        world
            .browser()
            .wait_present("#framing-stage #frame-movable polygon.frame", BROWSER_POLLS)
            .await,
        "the framing view never drew its frame"
    );
}

#[when(expr = "I drag the frame {int} screen pixels left and {int} down in the browser")]
async fn drag_in_browser(world: &mut UiWorld, left: i64, down: i64) {
    world
        .browser()
        .drag_by("#framing-stage", (-left, down), 5)
        .await;
}

#[then("the browser's readout names a move east and south")]
async fn browser_readout_moves(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_text_contains("#framing-live .framing-centre", "south", BROWSER_POLLS)
            .await,
        "the readout never answered the drag: {:?}",
        browser.text_of("#framing-live .framing-centre").await
    );
    let readout = browser.text_of("#framing-live .framing-centre").await;
    assert!(readout.contains("′ east and "), "{readout}");
    world.browser_readout = Some(readout);
}

#[then("the browser draws the frame to move away from the saved frame")]
async fn browser_frame_moved(world: &mut UiWorld) {
    let browser = world.browser();
    let saved = browser
        .attr_of("svg.framing-sky polygon.frame.saved", "points")
        .await
        .expect("the saved frame");
    let moving = browser
        .attr_of("#frame-movable polygon.frame", "points")
        .await
        .expect("the frame to move");
    assert_ne!(corners(&moving), corners(&saved));
    // The readout folded the drag the script wrote into the form: nothing
    // is left to fold.
    for name in ["dx", "dy"] {
        assert_eq!(
            browser
                .prop_of(&format!("#framing-live input[name={name}]"), "value")
                .await
                .as_deref(),
            Some("0"),
            "{name}"
        );
    }
}

#[when(expr = "I press the {word} arrow key in the browser")]
async fn arrow_in_browser(world: &mut UiWorld, way: String) {
    world
        .browser()
        .press_key("#framing-stage", arrow(&way), false)
        .await;
}

#[when(expr = "I press the {word} arrow key with Shift in the browser")]
async fn shift_arrow_in_browser(world: &mut UiWorld, way: String) {
    world
        .browser()
        .press_key("#framing-stage", arrow(&way), true)
        .await;
}

fn arrow(way: &str) -> thirtyfour::Key {
    match way {
        "left" => thirtyfour::Key::Left,
        "right" => thirtyfour::Key::Right,
        "up" => thirtyfour::Key::Up,
        "down" => thirtyfour::Key::Down,
        other => panic!("no {other:?} arrow key"),
    }
}

#[then(expr = "the browser's readout reads {string}")]
async fn browser_readout_reads(world: &mut UiWorld, line: String) {
    let browser = world.browser();
    let css = "#framing-live .framing-centre";
    let mut shown = String::new();
    for _ in 0..BROWSER_POLLS {
        shown = browser.text_of(css).await;
        if shown == line {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the readout reads {shown:?}, never {line:?}");
}

#[when("I press Apply in the browser")]
async fn apply_in_browser(world: &mut UiWorld) {
    world.browser().click("button.framing-apply").await;
}

#[then(expr = "the browser shows the review page saying {string}")]
async fn browser_review_says(world: &mut UiWorld, message: String) {
    let browser = world.browser();
    assert!(
        browser
            .wait_url_contains("?framing=saved", BROWSER_POLLS)
            .await,
        "Apply never returned to the review page"
    );
    assert!(
        browser
            .wait_text_contains("#targets-page .banner.ok", &message, BROWSER_POLLS)
            .await,
        "the review page never said {message:?}"
    );
}

#[then(expr = "the stored target {string} is at the centre the browser's readout named")]
async fn stored_at_browser_readout(world: &mut UiWorld, slug: String) {
    let readout = world
        .browser_readout
        .clone()
        .expect("no readout read in the browser");
    // "RA 0.8002 h · Dec +40.729° · moved …"
    let number = |after: &str, before: &str| -> f64 {
        readout
            .split_once(after)
            .and_then(|(_, rest)| rest.split_once(before))
            .and_then(|(number, _)| number.trim().parse().ok())
            .unwrap_or_else(|| panic!("no number after {after:?} in {readout:?}"))
    };
    let (ra, dec) = (number("RA ", " h"), number("Dec ", "°"));
    let (stored_ra, stored_dec, target) = stored_centre(world, &slug).await;
    // The readout shows a ten-thousandth of an hour and a thousandth of a
    // degree.
    assert!((stored_ra - ra).abs() <= 5e-5, "{readout} vs {target}");
    assert!((stored_dec - dec).abs() <= 5e-4, "{readout} vs {target}");
}
