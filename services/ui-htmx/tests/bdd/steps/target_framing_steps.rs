//! Steps for `target_framing.feature` — the review page's sky and the
//! framing view: a survey image from a real `sky-survey-camera`
//! (rendering from a stub of the survey services) with the imaging train's frame drawn
//! on it, over a real rp whose configuration records the train's camera
//! geometry.
//!
//! The sky is read as the BFF renders it: the placeholder's own `hx-get`
//! loads it, the SVG's elements carry the image, the frame and the scale
//! bar, and the camera's pointing is read back from the instance itself.
//! The framing view is driven as `framing.js` and htmx drive it: the page's
//! placeholder loads the view by its own `hx-get`, swapped in for it; a drag is
//! written into the form's `dx` and `dy`, a press of a handle into its
//! `handles`, a choice of overlap into the bar's **Overlap**, the readout
//! is the stage's own `hx-get` with the form, what it answers out of band
//! filled in as htmx fills it, **Apply** posts the form to its own
//! `hx-post` and **Save as a new target** to its button's; what they stored
//! is read back through rp's `get_target`, a mosaic's panels among it; a zoom
//! is written into the bar's `zoom`, as `framing.js` writes it. The
//! `@browser` scenarios drag, nudge and zoom the frame and press its handles
//! in a real browser, with a mouse, the keys, the bar's buttons and two
//! fingers.

use base64::Engine as _;
use bdd_infra::sky_survey_camera_harness::COLOUR_CUTOUT;
use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};

use crate::dom;
use crate::world::{UiWorld, UNREACHABLE_PORT};

/// A bound for the browser's DOM polls: about 10 s at 100 ms an iteration,
/// room for a survey frame, a page load and a readout on a busy host.
const BROWSER_POLLS: usize = 100;

/// The view's frame in a real browser once htmx has settled the view it
/// swapped in, for the page's placeholder or for a Retry. htmx takes
/// `htmx-added` off swapped-in content and fires `htmx:load` on it in one
/// task (the vendored `htmx.min.js` 2.0.4:
/// `G(e,Q.config.addedClass);kt(ue(e));Ne(f(e));he(e,"htmx:load")`), and
/// `framing.js` makes the stage draggable on that `htmx:load`; a frame under
/// a `#framing` without the class is therefore one the script drags.
const SETTLED_FRAME: &str = "#framing:not(.htmx-added) #framing-stage #frame-movable polygon.frame";

/// The most a list thumbnail's PNG is wide: twice its 132 CSS pixels.
const LIST_THUMBNAIL_PX: u32 = 264;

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

#[given("I have added this target through rp's add_target:")]
async fn added_through_add_target(world: &mut UiWorld, step: &Step) {
    let params: Value = serde_json::from_str(
        step.docstring
            .as_deref()
            .expect("the add_target parameters as a doc string"),
    )
    .expect("the add_target parameters are JSON");
    world.add_target_via_mcp(params).await;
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
        .start_survey_camera(width_px, height_px, pixel_um, focal_length_mm, None)
        .await;
}

#[given(
    expr = "a sky-survey-camera of {int} by {int} pixels of {float} µm at {float} mm showing the colour survey {string}"
)]
async fn colour_survey_camera_of(
    world: &mut UiWorld,
    width_px: u32,
    height_px: u32,
    pixel_um: f64,
    focal_length_mm: f64,
    survey: String,
) {
    world
        .start_survey_camera(width_px, height_px, pixel_um, focal_length_mm, Some(survey))
        .await;
}

#[given(
    expr = "a sky-survey-camera of {int} by {int} pixels of {float} µm at {float} mm showing the colour survey {string} from a survey that refuses cutouts wider than {float} degrees"
)]
async fn colour_survey_camera_refusing_wide_cutouts(
    world: &mut UiWorld,
    width_px: u32,
    height_px: u32,
    pixel_um: f64,
    focal_length_mm: f64,
    survey: String,
    max_width_deg: f64,
) {
    let stub =
        bdd_infra::sky_survey_camera_harness::SkyViewStub::start_refusing_wider_than(max_width_deg)
            .await;
    world
        .start_survey_camera_on(
            stub,
            (width_px, height_px, pixel_um, focal_length_mm),
            Some(survey),
        )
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

/// The framing view's page, then the view its placeholder loads.
#[when("I follow Frame… on the review page")]
async fn follow_frame(world: &mut UiWorld) {
    world.follow_link("#targets-page a.frame-open").await;
    load_framing_view(world).await;
}

/// The framing view's page, then the view its placeholder loads.
#[when(expr = "I open the framing view for {string}")]
async fn open_framing_view(world: &mut UiWorld, slug: String) {
    open_framing_page(world, slug).await;
    load_framing_view(world).await;
}

/// The framing view's page as it answers, its view not yet loaded.
#[when(expr = "I open the framing view's page for {string}")]
async fn open_framing_page(world: &mut UiWorld, slug: String) {
    world.get(&format!("/targets/{slug}/frame")).await;
}

#[when("the framing view loads its view")]
async fn load_framing_view(world: &mut UiWorld) {
    world
        .follow_framing_control("#framing[hx-trigger=\"load\"]")
        .await;
}

/// The wider survey image's slot loads, as htmx loads the slot a readout
/// answered: its own `hx-get` with the form.
#[when("the wider survey image loads")]
async fn wider_image_loads(world: &mut UiWorld) {
    world
        .follow_wider_slot("#framing-wider[hx-trigger=\"load\"]")
        .await;
}

#[when("I press Retry on the wider survey image")]
async fn retry_wider_image(world: &mut UiWorld) {
    world
        .follow_wider_slot("#framing-wider button.framing-retry")
        .await;
}

#[when("I press Retry on the framing view")]
async fn retry_framing_view(world: &mut UiWorld) {
    world
        .follow_framing_control("#framing button.framing-retry")
        .await;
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

/// A zoom as `framing.js` writes it: the part of the image the drawing
/// shows, in the bar's `zoom`, outside the drawing the readout answers, so
/// it stays while the page lasts.
#[when(expr = "I zoom the framing view to {string}")]
fn zoom_framing_view(world: &mut UiWorld, zoom: String) {
    assert!(
        dom::matches(
            &world.last_body,
            ".framing-bar input[type=hidden][name=zoom]"
        ),
        "the bar carries no zoom:\n{}",
        world.last_body
    );
    world.framing_choices.retain(|(n, _)| n != "zoom");
    world.framing_choices.push(("zoom".to_string(), zoom));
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

/// A mosaic's overlap as the operator chooses it, which the bar keeps while
/// the page lasts; the change asks for the readout, as the stage's `change
/// from:` the element that holds **Overlap** declares.
#[when(expr = "I choose the overlap {string}")]
async fn choose_overlap(world: &mut UiWorld, overlap: String) {
    let grid = dom::input(&world.last_body, "grid").expect("the bar's grid field");
    assert!(
        !grid.value.is_empty(),
        "a single frame's bar shows no Overlap to choose in"
    );
    let select = dom::select(&world.last_body, "overlap").expect("the bar's Overlap menu");
    assert!(
        select.options.contains(&overlap),
        "Overlap offers no {overlap:?}: {:?}",
        select.options
    );
    let trigger =
        dom::attr(&world.last_body, "#framing-stage", "hx-trigger").expect("the stage's trigger");
    let holder = trigger
        .split(", ")
        .find_map(|event| event.strip_prefix("change from:"))
        .unwrap_or_else(|| panic!("a change in the bar asks for no readout: {trigger:?}"));
    assert!(
        dom::matches(&world.last_body, &format!("{holder} select[name=overlap]")),
        "{holder:?} holds no Overlap:\n{}",
        world.last_body
    );
    world.framing_choices.retain(|(name, _)| name != "overlap");
    world.framing_choices.push(("overlap".to_string(), overlap));
    world.framing_readout().await;
}

/// The press a handle's sign and side name, as the form's `handles` names
/// it: `add-right`, `remove-top`.
fn handle_word(sign: &str, side: &str) -> String {
    let press = match sign {
        "+" => "add",
        "−" => "remove",
        other => panic!("a handle is + or −, not {other:?}"),
    };
    assert!(
        ["left", "right", "top", "bottom"].contains(&side),
        "a handle is on the left, right, top or bottom, not {side:?}"
    );
    format!("{press}-{side}")
}

/// A press of a handle on the frame's or grid's side as `framing.js`
/// makes it: the handle a focusable button in the drawing, its press added
/// to the form's `handles` after any the readout has not folded.
#[when(expr = "I press the framing's {string} handle on the {word}")]
fn press_handle(world: &mut UiWorld, sign: String, side: String) {
    let word = handle_word(&sign, &side);
    let css = format!(
        "#framing-live #frame-movable g.handle[data-handle={word}][role=button][tabindex=\"0\"]"
    );
    assert!(
        dom::matches(&world.last_body, &css),
        "no {sign} on the {side}:\n{}",
        world.last_body
    );
    let held = world
        .form_edits
        .iter()
        .find(|(name, _)| name == "handles")
        .map(|(_, value)| value.clone())
        .or_else(|| dom::input(&world.last_body, "handles").map(|input| input.value))
        .expect("no handles in the framing form");
    world.form_edits.retain(|(name, _)| name != "handles");
    let presses = if held.is_empty() {
        word
    } else {
        format!("{held} {word}")
    };
    world.form_edits.push(("handles".to_string(), presses));
}

/// Where rp places a mosaic's panel now, kept to compare with what the
/// framing view stores.
#[when(expr = "I note where rp places panel {int} of {string}")]
async fn note_panel(world: &mut UiWorld, number: u64, slug: String) {
    let target = world
        .rp_tool("get_target", json!({ "slug": slug }))
        .await
        .expect("get_target");
    let panel = target["panels"]
        .as_array()
        .and_then(|panels| {
            panels
                .iter()
                .find(|panel| panel["number"].as_u64() == Some(number))
        })
        .unwrap_or_else(|| panic!("rp places no panel {number}: {target}"));
    let at = |field: &str| panel["coord"][field].as_f64().expect("a centre");
    world.noted_panel = Some((number, at("ra_hours"), at("dec_degrees")));
}

#[when("I press Save as a new target")]
async fn press_save_as_new(world: &mut UiWorld) {
    world.save_framing_as_new_target().await;
}

#[when("I press Cancel")]
async fn press_cancel(world: &mut UiWorld) {
    world.follow_link("a.framing-cancel").await;
}

#[when("I follow Apply up to the review page")]
#[when("I follow Save as a new target to the new target's page")]
async fn follow_apply(world: &mut UiWorld) {
    let (_, address) = world
        .framing_navigation
        .clone()
        .expect("the framing view's answer sent the browser nowhere");
    world.get(&address).await;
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

/// The loading animation and the words of the placeholder `css`.
fn placeholder_says(world: &UiWorld, css: &str, words: &str) {
    assert!(
        dom::matches(
            &world.last_body,
            &format!("{css} .spinner[aria-hidden=\"true\"]")
        ),
        "no loading animation in {css:?}:\n{}",
        world.last_body
    );
    assert!(
        dom::text_contains(&world.last_body, css, words),
        "{css:?} does not say {words:?}:\n{}",
        world.last_body
    );
}

#[then(expr = "the sky's placeholder says {string} beside its loading animation")]
fn sky_placeholder_says(world: &mut UiWorld, words: String) {
    placeholder_says(world, "#targets-page #sky .sky-loading", &words);
}

#[then(
    expr = "the sky-survey-camera is still pointed where it starts, at RA {float} degrees Dec {float} degrees"
)]
async fn survey_camera_where_it_starts(world: &mut UiWorld, ra: f64, dec: f64) {
    survey_camera_pointed_at(world, ra, dec, 0.0).await;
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

/// The stub's cutouts are one colour throughout, so the image is that
/// colour's frame as the renderer draws it.
#[then("the survey image is the colour of the stub's cutout")]
fn survey_image_in_colour(world: &mut UiWorld) {
    assert_drawn_in_colour(world, "#sky image.survey-image", 800);
}

#[then("the thumbnail's survey image is the colour of the stub's cutout")]
fn thumbnail_survey_image_in_colour(world: &mut UiWorld) {
    assert_drawn_in_colour(world, ".thumb-sky image.survey-image", LIST_THUMBNAIL_PX);
}

/// The image at `selector` is the stub's colour, in a PNG at most `png_px`
/// wide.
fn assert_drawn_in_colour(world: &UiWorld, selector: &str, png_px: u32) {
    let href = dom::attr(&world.last_body, selector, "href")
        .unwrap_or_else(|| panic!("no survey image:\n{}", world.last_body));
    let size = |axis: &str| -> usize {
        dom::attr(&world.last_body, selector, axis)
            .expect("the image's size")
            .parse()
            .expect("whole pixels")
    };
    let (width, height) = (size("width"), size("height"));
    let pixels: Vec<i32> = COLOUR_CUTOUT
        .into_iter()
        .flat_map(|value| vec![i32::from(value); width * height])
        .collect();
    let png = rusty_photon_preview::render_rgb_png(&pixels, width, height, png_px)
        .expect("a frame that renders");
    let expected = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    );
    assert!(
        href == expected,
        "the survey image is not the cutout's colour"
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

#[then(
    expr = "the framing view's page loads its view from {string} when it loads, saying {string} beside its loading animation"
)]
fn framing_page_loads_view(world: &mut UiWorld, url: String, words: String) {
    let attr = |name: &str| dom::attr(&world.last_body, "body > #framing", name);
    assert_eq!(
        attr("hx-get").as_deref(),
        Some(url.as_str()),
        "{}",
        world.last_body
    );
    assert_eq!(attr("hx-trigger").as_deref(), Some("load"));
    assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
    placeholder_says(world, "#framing .framing-loading", &words);
}

#[then("the framing view's Apply cannot be pressed until its view loads")]
fn apply_not_pressable(world: &mut UiWorld) {
    assert!(
        dom::matches(
            &world.last_body,
            "#framing .framing-bar button.framing-apply[type=button][disabled]"
        ),
        "{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "form"),
        "a form to apply before the view: {}",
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

/// The drawing's `viewBox`, which draws the image defined once on the
/// page.
fn framing_view_box(world: &UiWorld) -> String {
    assert!(
        dom::matches(
            &world.last_body,
            "svg#framing-drawing > use[href=\"#framing-image\"]"
        ),
        "the drawing draws no image:\n{}",
        world.last_body
    );
    dom::attr(&world.last_body, "svg#framing-drawing", "viewBox")
        .unwrap_or_else(|| panic!("no drawing:\n{}", world.last_body))
}

#[then(
    expr = "the framing view shows the survey image of {int} by {int} pixels through the view {string}"
)]
fn framing_survey_image(world: &mut UiWorld, width: u32, height: u32, view: String) {
    assert_eq!(framing_view_box(world), view);
    let attr = |name: &str| {
        dom::attr(
            &world.last_body,
            "svg.framing-defs #framing-image image.survey-image",
            name,
        )
    };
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
    let attr = |name: &str| {
        dom::attr(
            &world.last_body,
            "svg.framing-defs #framing-image rect.plain-field",
            name,
        )
    };
    assert_eq!(
        attr("width"),
        Some(width.to_string()),
        "{}",
        world.last_body
    );
    assert_eq!(attr("height"), Some(height.to_string()));
    assert!(!dom::matches(&world.last_body, "#framing-image image"));
}

#[then("the framing bar offers zoom out, zoom in and Fit beside an empty zoom")]
fn framing_bar_offers_zoom(world: &mut UiWorld) {
    for zoom in ["out", "in", "fit"] {
        assert!(
            dom::matches(
                &world.last_body,
                &format!(".framing-bar .framing-zoom button[type=button][data-zoom={zoom}]")
            ),
            "no zoom {zoom} in the bar:\n{}",
            world.last_body
        );
    }
    assert_eq!(
        dom::attr(&world.last_body, ".framing-bar input[name=zoom]", "value").as_deref(),
        Some(""),
        "{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "#framing-live input[name=zoom]"),
        "the readout's drawing carries the zoom:\n{}",
        world.last_body
    );
}

#[then(expr = "the drawing fits the view {string} and zooms to no narrower than {float} pixels")]
fn drawing_fits(world: &mut UiWorld, fit: String, narrowest: f64) {
    let attr = |name: &str| {
        dom::attr(&world.last_body, "svg#framing-drawing", name)
            .unwrap_or_else(|| panic!("the drawing has no {name}:\n{}", world.last_body))
    };
    assert_eq!(attr("data-fit"), fit);
    let min_width: f64 = attr("data-min-width").parse().expect("a width");
    assert!((min_width - narrowest).abs() < 0.005, "{min_width}");
}

#[then(
    expr = "the compass and a scale bar of {float} pixels labelled {string} are drawn in the corner of the view {string}"
)]
fn compass_in_the_view(world: &mut UiWorld, length: f64, label: String, view: String) {
    let mut corner = view.split_whitespace();
    let (x, y) = (corner.next().expect("an x"), corner.next().expect("a y"));
    let corner = format!("svg#framing-drawing > g[transform=\"translate({x} {y})\"]");
    assert!(
        dom::matches(&world.last_body, &format!("{corner} > g.compass")),
        "no compass in the corner of {view:?}:\n{}",
        world.last_body
    );
    let drawn: f64 = dom::attr(
        &world.last_body,
        &format!("{corner} > g.scale-bar"),
        "data-length-px",
    )
    .unwrap_or_else(|| {
        panic!(
            "no scale bar in the corner of {view:?}:\n{}",
            world.last_body
        )
    })
    .parse()
    .expect("a length");
    assert!((drawn - length).abs() < 0.01, "the bar is {drawn} px");
    assert_eq!(
        dom::texts(&world.last_body, &format!("{corner} > g.scale-bar text")),
        [label]
    );
}

#[then(expr = "the framing view offers Retry from {string}")]
fn framing_offers_retry(world: &mut UiWorld, url: String) {
    let attr = |name: &str| dom::attr(&world.last_body, "#framing button.framing-retry", name);
    assert_eq!(
        attr("hx-get").as_deref(),
        Some(url.as_str()),
        "{}",
        world.last_body
    );
    assert_eq!(attr("hx-target").as_deref(), Some("#framing"));
    assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
}

#[then(expr = "the framing view cannot be drawn, saying {string}")]
fn framing_cannot_be_drawn(world: &mut UiWorld, needle: String) {
    assert!(
        dom::text_contains(
            &world.last_body,
            "#framing .framing-problem .banner",
            &needle
        ),
        "no problem saying {needle:?}:\n{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "button.framing-apply"),
        "{}",
        world.last_body
    );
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
        "svg#framing-drawing g.framing-saved polygon.frame.saved",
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

#[then(expr = "the framing view offers Cancel up to {string}")]
fn offers_cancel(world: &mut UiWorld, review: String) {
    assert_eq!(
        dom::attr(&world.last_body, ".framing-bar a.framing-cancel", "href"),
        Some(review)
    );
    assert!(
        dom::matches(&world.last_body, ".framing-bar a.framing-cancel[data-up]"),
        "Cancel is no link up: {}",
        world.last_body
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

#[then(expr = "Apply goes up to {string}")]
fn apply_goes_up_to(world: &mut UiWorld, review: String) {
    assert_eq!(
        world.framing_navigation,
        Some(("nav-up".to_string(), review)),
        "{}",
        world.last_body
    );
}

#[then(expr = "Save as a new target opens {string} in place of the view")]
fn new_target_opens_in_place(world: &mut UiWorld, page: String) {
    assert_eq!(
        world.framing_navigation,
        Some(("nav-replace".to_string(), page)),
        "{}",
        world.last_body
    );
}

#[then("the review page carries no banner")]
fn review_page_carries_no_banner(world: &mut UiWorld) {
    assert!(
        !dom::matches(&world.last_body, "#targets-page .banner"),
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
// Then: a mosaic and a new target
// ---------------------------------------------------------------------------

/// The grid the bar names, as its text and its `grid` field: "2 × 1" and
/// `2x1`.
fn bar_grid(world: &UiWorld, grid: &str) {
    assert_eq!(
        dom::texts(&world.last_body, ".framing-bar #framing-grid"),
        [grid],
        "{}",
        world.last_body
    );
    let field = dom::input(&world.last_body, "grid").expect("the bar's grid field");
    assert_eq!(field.value, grid.replace(" × ", "x"));
}

/// A single frame's bar: a `grid` field that is blank, and no text beside
/// it.
fn bar_without_a_grid(world: &UiWorld) {
    assert_eq!(
        dom::texts(&world.last_body, ".framing-bar #framing-grid"),
        [""],
        "{}",
        world.last_body
    );
    let field = dom::input(&world.last_body, "grid").expect("the bar's grid field");
    assert_eq!(field.value, "");
}

/// **Overlap**'s percentages, and the one chosen.
fn overlap_offers(world: &UiWorld, offered: &str, chosen: &str) {
    let select = dom::select(&world.last_body, "overlap")
        .unwrap_or_else(|| panic!("no Overlap menu:\n{}", world.last_body));
    assert_eq!(select.options.join(", "), offered);
    assert_eq!(select.selected.as_deref(), Some(chosen));
}

#[then(
    expr = "the framing bar names the grid {string} beside Overlap offering {string} with {string} chosen, and offers no menu of grids"
)]
fn bar_names_the_grid(world: &mut UiWorld, grid: String, offered: String, chosen: String) {
    bar_grid(world, &grid);
    assert!(
        !dom::matches(&world.last_body, "select[name=grid]"),
        "{}",
        world.last_body
    );
    overlap_offers(world, &offered, &chosen);
}

#[then(expr = "the framing bar names the grid {string}")]
fn bar_names_grid(world: &mut UiWorld, grid: String) {
    bar_grid(world, &grid);
}

#[then("the framing bar names no grid")]
fn bar_names_no_grid(world: &mut UiWorld) {
    bar_without_a_grid(world);
}

#[then(
    expr = "the framing bar names no grid, and holds Overlap offering {string} with {string} chosen"
)]
fn bar_names_no_grid_holding_overlap(world: &mut UiWorld, offered: String, chosen: String) {
    bar_without_a_grid(world);
    overlap_offers(world, &offered, &chosen);
}

#[then(expr = "the framing drawing offers the handles {string}")]
fn drawing_offers_handles(world: &mut UiWorld, handles: String) {
    let offered: Vec<String> = dom::elements(&world.last_body, "#frame-movable g.handle")
        .iter()
        .map(|handle| {
            handle
                .get("data-handle")
                .cloned()
                .unwrap_or_else(|| panic!("a handle that names no press: {handle:?}"))
        })
        .collect();
    assert_eq!(offered.join(", "), handles, "{}", world.last_body);
}

#[then("the framing form holds no press")]
fn form_holds_no_press(world: &mut UiWorld) {
    assert_eq!(
        dom::input(&world.last_body, "handles")
            .expect("no handles in the framing form")
            .value,
        ""
    );
}

#[then(expr = "the bar's zoom holds {string}")]
fn bar_zoom_holds(world: &mut UiWorld, zoom: String) {
    assert_eq!(
        dom::input(&world.last_body, "zoom")
            .expect("no zoom in the bar")
            .value,
        zoom
    );
}

/// Whether two polygons' corners lie within [`CORNER_TOLERANCE_PX`] of each
/// other, in order.
fn same_corners(a: &[(f64, f64)], b: &[(f64, f64)]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(p, q)| {
            (p.0 - q.0).abs() <= CORNER_TOLERANCE_PX && (p.1 - q.1).abs() <= CORNER_TOLERANCE_PX
        })
}

#[then(expr = "panel {int} to move lies where the saved frame lies")]
fn panel_over_saved_frame(world: &mut UiWorld, number: u64) {
    let points = |css: &str| {
        dom::attr(&world.last_body, css, "points")
            .unwrap_or_else(|| panic!("no {css}:\n{}", world.last_body))
    };
    let panel = points(&format!(
        "#frame-movable polygon.frame.panel[data-panel=\"{number}\"]"
    ));
    let saved = points("g.framing-saved polygon.frame.saved");
    assert!(
        same_corners(&corners(&panel), &corners(&saved)),
        "panel {number} at {panel}, the saved frame at {saved}"
    );
}

#[then(expr = "the frame to move lies where panel {int} of the saved mosaic lies")]
fn frame_over_saved_panel(world: &mut UiWorld, number: u64) {
    let (_, moving) = moving_frame(world);
    let saved = dom::attr(
        &world.last_body,
        &format!("g.framing-saved polygon.frame.saved.panel[data-panel=\"{number}\"]"),
        "points",
    )
    .unwrap_or_else(|| panic!("no saved panel {number}:\n{}", world.last_body));
    assert!(
        dom::count(&world.last_body, "#frame-movable polygon") == 1,
        "{}",
        world.last_body
    );
    assert!(
        same_corners(&moving, &corners(&saved)),
        "the frame at {moving:?}, the saved panel {number} at {saved}"
    );
}

#[then(expr = "the framing bar names the grid {string} with Overlap at {string}")]
fn bar_names_grid_at(world: &mut UiWorld, grid: String, overlap: String) {
    bar_grid(world, &grid);
    let select = dom::select(&world.last_body, "overlap").expect("the bar's Overlap menu");
    assert_eq!(select.selected, Some(overlap));
}

/// Each panel drawn in `css`: its number and its centre in rp's units.
fn drawn_panels(world: &UiWorld, css: &str) -> Vec<(u64, f64, f64)> {
    dom::elements(&world.last_body, css)
        .iter()
        .map(|panel| {
            let number = |name: &str| -> f64 {
                panel
                    .get(name)
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| panic!("a panel without {name}: {panel:?}"))
            };
            let panel_number = panel
                .get("data-panel")
                .and_then(|value| value.parse().ok())
                .unwrap_or_else(|| panic!("a panel without its number: {panel:?}"));
            (
                panel_number,
                number("data-ra-hours"),
                number("data-dec-degrees"),
            )
        })
        .collect()
}

/// The panels `css` draws are rp's: the panels `get_target` reports for
/// `slug`, in panel order, each at its centre to the 7 decimals the
/// drawing writes.
async fn panels_are_rps(world: &UiWorld, css: &str, slug: &str) {
    let reported = world
        .rp_tool("get_target", json!({ "slug": slug }))
        .await
        .expect("get_target");
    let panels = reported["panels"]
        .as_array()
        .unwrap_or_else(|| panic!("rp reports no panels: {reported}"));
    let drawn = drawn_panels(world, css);
    assert_eq!(drawn.len(), panels.len(), "{}", world.last_body);
    for ((number, ra, dec), panel) in drawn.iter().zip(panels) {
        assert_eq!(Some(*number), panel["number"].as_u64(), "{panel}");
        let at = |field: &str| panel["coord"][field].as_f64().expect("a centre");
        assert!(
            (ra - at("ra_hours")).abs() < 1e-6,
            "panel {number}: {panel}"
        );
        assert!(
            (dec - at("dec_degrees")).abs() < 1e-6,
            "panel {number}: {panel}"
        );
    }
}

#[then(expr = "the panels to move lie at the centres rp reports for the panels of {string}")]
async fn moving_panels_are_rps(world: &mut UiWorld, slug: String) {
    panels_are_rps(world, "#frame-movable polygon.frame.panel", &slug).await;
}

#[then(expr = "the sky draws the panels at the centres rp reports for the panels of {string}")]
async fn sky_panels_are_rps(world: &mut UiWorld, slug: String) {
    panels_are_rps(world, "#sky polygon.frame.panel", &slug).await;
    assert_eq!(
        dom::count(&world.last_body, "#sky text.panel-number"),
        drawn_panels(world, "#sky polygon.frame.panel").len()
    );
}

#[then(
    expr = "the {int} by {int} panels to move are numbered from the top left along each row and down the rows"
)]
fn panels_numbered_in_order(world: &mut UiWorld, columns: usize, rows: usize) {
    let in_order: Vec<u64> = (1..=(columns * rows) as u64).collect();
    panels_numbered(world, columns, rows, &in_order);
}

#[then(
    expr = "the {int} by {int} panels to move are numbered {string} along each row and down the rows"
)]
fn panels_numbered_as(world: &mut UiWorld, columns: usize, rows: usize, numbered: String) {
    panels_numbered(world, columns, rows, &numbers(&numbered));
}

/// Whether the panels to move are `wanted`, in the order they are drawn and
/// each written with its number, from the top left along each row and then
/// down the rows.
fn panels_numbered(world: &UiWorld, columns: usize, rows: usize, wanted: &[u64]) {
    let numbers = dom::elements(&world.last_body, "#frame-movable text.panel-number");
    assert_eq!(numbers.len(), columns * rows, "{}", world.last_body);
    let written: Vec<String> = wanted.iter().map(ToString::to_string).collect();
    assert_eq!(
        dom::texts(&world.last_body, "#frame-movable text.panel-number"),
        written
    );
    let at = |index: usize| -> (u64, f64, f64) {
        let number = &numbers[index];
        let read = |name: &str| -> f64 {
            number
                .get(name)
                .and_then(|value| value.parse().ok())
                .unwrap_or_else(|| panic!("a panel number without {name}: {number:?}"))
        };
        let panel = number
            .get("data-panel")
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("a panel number without its panel: {number:?}"));
        (panel, read("x"), read("y"))
    };
    for index in 0..numbers.len() {
        let (number, x, y) = at(index);
        assert_eq!(number, wanted[index], "the panels along each row");
        // North up, east left: the next along the row lies right of it,
        // the next down the column below it.
        if (index + 1) % columns != 0 {
            assert!(
                at(index + 1).1 > x,
                "panel {} is not right of {number}",
                wanted[index + 1]
            );
        }
        if index + columns < numbers.len() {
            assert!(
                at(index + columns).2 > y,
                "panel {} is not below {number}",
                wanted[index + columns]
            );
        }
    }
}

#[then(expr = "the mosaic caption reads {string}")]
fn mosaic_caption_reads(world: &mut UiWorld, caption: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#framing-live .framing-mosaic"),
        [caption]
    );
}

#[then(expr = "the drawing zooms within the widest view {string}")]
fn drawing_zooms_within(world: &mut UiWorld, widest: String) {
    assert_eq!(
        dom::attr(&world.last_body, "svg#framing-drawing", "data-widest").as_deref(),
        Some(widest.as_str()),
        "{}",
        world.last_body
    );
}

/// The form's `wider`, in the slot outside the drawing the readout answers.
fn wider_state(world: &UiWorld) -> String {
    assert!(
        dom::matches(
            &world.last_body,
            "form#framing-form #framing-wider input[type=hidden][name=wider]"
        ),
        "the form carries no wider in its slot:\n{}",
        world.last_body
    );
    assert!(
        !dom::matches(&world.last_body, "#framing-live input[name=wider]"),
        "the readout's drawing carries wider:\n{}",
        world.last_body
    );
    dom::input(&world.last_body, "wider")
        .expect("no wider in the framing form")
        .value
}

#[then("the framing view's wider survey image is not asked for yet")]
fn wider_unasked(world: &mut UiWorld) {
    assert_eq!(wider_state(world), "");
}

#[then(expr = "the framing view's wider survey image is {string}")]
fn wider_is(world: &mut UiWorld, state: String) {
    assert_eq!(wider_state(world), state);
}

#[then(
    expr = "the drawing draws the plain field over {string} under the wider survey image and the survey image"
)]
fn plain_field_under_both(world: &mut UiWorld, widest: String) {
    let order = "svg#framing-drawing > rect.plain-field:first-child \
                 + use[href=\"#framing-wider-image\"] + use[href=\"#framing-image\"]";
    assert!(
        dom::matches(&world.last_body, order),
        "the drawing draws the plain field, the wider image and the image otherwise:\n{}",
        world.last_body
    );
    let attr = |name: &str| {
        dom::attr(
            &world.last_body,
            "svg#framing-drawing > rect.plain-field",
            name,
        )
        .unwrap_or_else(|| panic!("the plain field has no {name}"))
    };
    let drawn = [attr("x"), attr("y"), attr("width"), attr("height")].join(" ");
    assert_eq!(drawn, widest);
}

#[then(expr = "the readout asks for the wider survey image from {string}, saying {string}")]
fn readout_asks_for_wider(world: &mut UiWorld, url: String, words: String) {
    assert!(
        world.wider_slot_answered,
        "the readout answered no slot:\n{}",
        world.last_body
    );
    assert_eq!(wider_state(world), "asked");
    let attr = |name: &str| dom::attr(&world.last_body, "#framing-wider", name);
    assert_eq!(attr("hx-get").as_deref(), Some(url.as_str()));
    assert_eq!(attr("hx-trigger").as_deref(), Some("load"));
    assert_eq!(attr("hx-include").as_deref(), Some("closest form"));
    assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
    assert_eq!(
        dom::texts(&world.last_body, "#framing-wider .load-waiting"),
        [words]
    );
    assert!(
        dom::matches(
            &world.last_body,
            "#framing-wider .load-waiting span.spinner"
        ),
        "no loading animation:\n{}",
        world.last_body
    );
}

#[then("the readout asks for no wider survey image")]
fn readout_asks_for_no_wider(world: &mut UiWorld) {
    assert!(
        !world.wider_slot_answered,
        "the readout answered the slot:\n{}",
        world.last_body
    );
}

#[then(
    expr = "the framing view holds the wider survey image of {int} by {int} pixels over {string}"
)]
fn holds_wider_image(world: &mut UiWorld, width: usize, height: usize, place: String) {
    assert_eq!(wider_state(world), "held");
    let image = "#framing-wider svg.framing-defs #framing-wider-image image.wider-image";
    let attr = |name: &str| {
        dom::attr(&world.last_body, image, name)
            .unwrap_or_else(|| panic!("no wider image's {name}:\n{}", world.last_body))
    };
    let drawn = [attr("x"), attr("y"), attr("width"), attr("height")].join(" ");
    assert_eq!(drawn, place);
    assert_eq!(attr("preserveAspectRatio"), "none");
    // The stub's colour cutout, rendered at its own size as the survey
    // image is.
    let pixels: Vec<i32> = COLOUR_CUTOUT
        .into_iter()
        .flat_map(|value| vec![i32::from(value); width * height])
        .collect();
    let png = rusty_photon_preview::render_rgb_png(&pixels, width, height, 2400)
        .expect("a frame that renders");
    assert!(
        attr("href")
            == format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(png)
            ),
        "the wider image is not the stub's {width} × {height} cutout"
    );
    assert!(
        dom::matches(
            &world.last_body,
            "svg#framing-drawing > use[href=\"#framing-wider-image\"]"
        ),
        "the drawing draws no wider image:\n{}",
        world.last_body
    );
}

#[then("the wider survey image's answer asks for the readout once it is swapped in")]
fn wider_answer_asks_for_readout(world: &mut UiWorld) {
    let header = |name: &str| {
        world
            .last_headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    assert_eq!(
        header("HX-Trigger-After-Swap").as_deref(),
        Some(r##"{"readout":{"target":"#framing-stage"}}"##)
    );
    assert_eq!(header("HX-Trigger"), None);
    let trigger = dom::attr(&world.last_body, "#framing-stage", "hx-trigger");
    assert!(
        trigger
            .as_deref()
            .is_some_and(|trigger| trigger.split(", ").any(|event| event == "readout")),
        "the stage takes no readout event: {trigger:?}"
    );
}

#[then(expr = "the sky-survey-camera reports a field of {float} by {float} degrees")]
async fn survey_camera_reports_field(world: &mut UiWorld, fov_x: f64, fov_y: f64) {
    let optics: Value = reqwest::Client::new()
        .get(format!("{}/sky-survey/optics", world.survey_camera_url()))
        .send()
        .await
        .expect("GET /sky-survey/optics")
        .json()
        .await
        .expect("the optics as JSON");
    let reported = |key: &str| optics[key].as_f64().expect("a field");
    assert!(
        (reported("fov_x_deg") - fov_x).abs() < 0.005
            && (reported("fov_y_deg") - fov_y).abs() < 0.005,
        "the camera reports {optics}"
    );
}

/// The four numbers of a `viewBox`.
fn rectangle(text: &str) -> [f64; 4] {
    let numbers: Vec<f64> = text
        .split_whitespace()
        .map(|n| n.parse().expect("a number"))
        .collect();
    numbers.try_into().expect("four numbers")
}

#[then("the drawing fits a view wider than the survey image that holds every handle")]
fn fit_wider_holding_handles(world: &mut UiWorld) {
    let fit = dom::attr(&world.last_body, "svg#framing-drawing", "data-fit")
        .unwrap_or_else(|| panic!("the drawing has no data-fit:\n{}", world.last_body));
    let [x, y, width, height] = rectangle(&fit);
    let image_width: f64 = dom::input(&world.last_body, "width")
        .expect("the image's width")
        .value
        .parse()
        .expect("whole pixels");
    assert!(width > image_width, "{fit} is no wider than the image");
    let handles = dom::elements(&world.last_body, "#frame-movable g.handle");
    assert!(!handles.is_empty(), "no handles:\n{}", world.last_body);
    let radii = dom::elements(
        &world.last_body,
        "#frame-movable g.handle circle.handle-hit",
    );
    for (handle, circle) in handles.iter().zip(&radii) {
        let place = handle["transform"]
            .trim_start_matches("translate(")
            .trim_end_matches(')')
            .to_string();
        let (hx, hy) = place.split_once(' ').expect("an x and a y");
        let (hx, hy): (f64, f64) = (hx.parse().unwrap(), hy.parse().unwrap());
        let radius: f64 = circle["r"].parse().unwrap();
        assert!(
            hx - radius >= x
                && hx + radius <= x + width
                && hy - radius >= y
                && hy + radius <= y + height,
            "{} at {hx}, {hy} reaches past {fit}",
            handle["data-handle"]
        );
    }
}

#[then(expr = "the readout's mosaic line reads {string}")]
fn mosaic_line_reads(world: &mut UiWorld, line: String) {
    assert_eq!(
        dom::texts(&world.last_body, "#framing-live .framing-beyond"),
        [line]
    );
}

#[then("the readout says nothing of the mosaic reaching beyond an image")]
fn no_mosaic_line(world: &mut UiWorld) {
    assert!(
        !dom::matches(&world.last_body, "#framing-live .framing-beyond"),
        "{}",
        world.last_body
    );
}

#[then(
    expr = "the framing view's wider survey image failed, saying {string}, with Retry from {string}"
)]
fn wider_failed(world: &mut UiWorld, words: String, url: String) {
    assert_eq!(wider_state(world), "failed");
    assert!(
        dom::text_contains(&world.last_body, "#framing-wider p.sky-problem", &words),
        "the slot does not say {words:?}:\n{}",
        world.last_body
    );
    let attr = |name: &str| {
        dom::attr(
            &world.last_body,
            "#framing-wider button.framing-retry",
            name,
        )
    };
    assert_eq!(attr("hx-get").as_deref(), Some(url.as_str()));
    assert_eq!(attr("hx-target").as_deref(), Some("#framing-wider"));
    assert_eq!(attr("hx-swap").as_deref(), Some("outerHTML"));
    assert_eq!(attr("hx-include").as_deref(), Some("closest form"));
}

#[then(expr = "the framing banner says {string}")]
fn framing_banner_says(world: &mut UiWorld, message: String) {
    let said: Vec<String> = dom::texts(&world.last_body, "#framing-banner .banner > span")
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect();
    assert_eq!(said, [message], "{}", world.last_body);
}

#[then(expr = "the framing banner offers Save as a new target from {string}")]
fn banner_offers_new_target(world: &mut UiWorld, action: String) {
    assert_eq!(
        dom::attr(
            &world.last_body,
            "#framing-banner button.framing-new[type=button]",
            "hx-post"
        ),
        Some(action),
        "{}",
        world.last_body
    );
}

/// The panel numbers a step names, "3, 1, 2".
fn numbers(named: &str) -> Vec<u64> {
    named
        .split(", ")
        .map(|number| {
            number
                .parse()
                .unwrap_or_else(|_| panic!("no panel number: {number:?} in {named:?}"))
        })
        .collect()
}

/// The block whole, so a field it lacks or has too many of shows: `anchor`
/// is there only for a grid that has one.
#[then(regex = r#"^the stored target "([^"]+)" is the mosaic (\{.*\})$"#)]
async fn stored_mosaic(world: &mut UiWorld, slug: String, block: String) {
    let block: Value = serde_json::from_str(&block).expect("a mosaic block");
    let target = world.target_via_mcp(&slug).await.expect("get_target");
    assert_eq!(target["mosaic"], block, "{target}");
}

#[then(
    expr = "the stored target {string} is a single frame at RA {float} hours Dec {float} degrees"
)]
async fn stored_single_at(world: &mut UiWorld, slug: String, ra: f64, dec: f64) {
    let (stored_ra, stored_dec, target) = stored_centre(world, &slug).await;
    assert!(target["mosaic"].is_null(), "{target}");
    assert_eq!((stored_ra, stored_dec), (ra, dec), "{target}");
}

/// The Light frames rp counts under `slug`, of its panel `panel` or its own
/// single frame.
async fn light_frames(world: &UiWorld, slug: &str, panel: Option<u64>) -> Value {
    let target = world
        .rp_tool("get_target", json!({ "slug": slug }))
        .await
        .expect("get_target");
    let of = match panel {
        None => &target,
        Some(number) => target["panels"]
            .as_array()
            .and_then(|panels| panels.iter().find(|p| p["number"] == number))
            .unwrap_or_else(|| panic!("rp places no panel {number}: {target}")),
    };
    of["light_frames"].clone()
}

#[then(expr = "rp counts {int} Light frames of panel {int} of {string}")]
async fn panel_light_frames(world: &mut UiWorld, count: u64, number: u64, slug: String) {
    assert_eq!(light_frames(world, &slug, Some(number)).await, count);
}

#[then(expr = "rp counts {int} Light frames of the single frame {string}")]
async fn single_light_frames(world: &mut UiWorld, count: u64, slug: String) {
    assert_eq!(light_frames(world, &slug, None).await, count);
}

#[given(expr = "each frame of {string} has its {string} and its {string} beside it")]
fn files_beside_frames(world: &mut UiWorld, slug: String, one: String, other: String) {
    for extension in [one, other] {
        world.seed_beside_frames(&slug, extension.trim_start_matches('.'));
    }
}

/// Every target's file the data directory holds, so none is left under
/// another slug.
#[then(expr = "the data directory holds {int} files, each under {string} and named for it")]
fn files_filed_under(world: &mut UiWorld, count: usize, slug: String) {
    let files = world.target_files();
    let named = format!("{slug}_");
    for file in &files {
        assert!(
            file.starts_with(&slug)
                && file
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&named)),
            "{} is not {slug}'s",
            file.display()
        );
    }
    assert_eq!(files.len(), count, "{files:?}");
}

#[then(
    expr = "the stored target {string} places its panel {int} at RA {float} hours Dec {float} degrees"
)]
async fn stored_panel_at(world: &mut UiWorld, slug: String, number: u64, ra: f64, dec: f64) {
    let target = world
        .rp_tool("get_target", json!({ "slug": slug }))
        .await
        .expect("get_target");
    let panel = target["panels"]
        .as_array()
        .and_then(|panels| {
            panels
                .iter()
                .find(|panel| panel["number"].as_u64() == Some(number))
        })
        .unwrap_or_else(|| panic!("rp places no panel {number}: {target}"));
    let at = |field: &str| panel["coord"][field].as_f64().expect("a centre");
    // Half the last digit the feature names.
    assert!((at("ra_hours") - ra).abs() < 5e-8, "{panel}");
    assert!((at("dec_degrees") - dec).abs() < 5e-8, "{panel}");
}

#[then(expr = "the stored target {string} is a single frame where rp placed its panel {int}")]
async fn stored_single_at_noted_panel(world: &mut UiWorld, slug: String, number: u64) {
    let (noted, ra, dec) = world.noted_panel.expect("no panel noted");
    assert_eq!(noted, number, "panel {noted} was noted");
    let (stored_ra, stored_dec, target) = stored_centre(world, &slug).await;
    assert!(target["mosaic"].is_null(), "{target}");
    let reported = world
        .rp_tool("get_target", json!({ "slug": slug }))
        .await
        .expect("get_target");
    assert!(
        reported.get("panels").is_none_or(Value::is_null),
        "{reported}"
    );
    // A millionth of a degree's float round trips through the form.
    assert!((stored_ra - ra).abs() < 1e-8, "{target} vs RA {ra}");
    assert!((stored_dec - dec).abs() < 1e-7, "{target} vs Dec {dec}");
}

#[then(
    expr = "the stored target {string} carries the goals, position angle, notes, scheduling and grading of {string}"
)]
async fn stored_carries(world: &mut UiWorld, slug: String, original: String) {
    let new = world.target_via_mcp(&slug).await.expect("get_target");
    let was = world.target_via_mcp(&original).await.expect("get_target");
    for field in [
        "goals",
        "position_angle_degrees",
        "notes",
        "scheduling",
        "grading",
    ] {
        assert!(!was[field].is_null(), "{original} has no {field}: {was}");
        assert_eq!(new[field], was[field], "{field}: {new}");
    }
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
            .wait_present(SETTLED_FRAME, BROWSER_POLLS)
            .await,
        "the framing view never loaded its view"
    );
}

#[when("I press Retry on the framing view in the browser")]
async fn retry_in_browser(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .click_and_wait_replaced(
                "#framing button.framing-retry",
                "#framing-stage",
                BROWSER_POLLS
            )
            .await,
        "Retry never replaced the view"
    );
    assert!(
        browser.wait_present(SETTLED_FRAME, BROWSER_POLLS).await,
        "the view Retry asked for never loaded"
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
        .attr_of("svg#framing-drawing polygon.frame.saved", "points")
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

#[when(expr = "I press the {word} arrow key where the focus is in the browser")]
async fn arrow_on_focus_in_browser(world: &mut UiWorld, way: String) {
    world.browser().press_key_on_focus(arrow(&way)).await;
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

#[when(expr = "I choose the overlap {string} in the browser")]
async fn choose_overlap_in_browser(world: &mut UiWorld, overlap: String) {
    world
        .browser()
        .choose(".framing-bar select[name=overlap]", &overlap)
        .await;
}

#[then(expr = "the browser's mosaic line says {string}")]
async fn browser_mosaic_line(world: &mut UiWorld, says: String) {
    let browser = world.browser();
    let css = "#framing-live .framing-mosaic";
    assert!(
        browser.wait_text_contains(css, &says, BROWSER_POLLS).await,
        "the mosaic line says {:?}, never {says:?}",
        browser.text_of(css).await
    );
}

#[when("I press Apply in the browser")]
async fn apply_in_browser(world: &mut UiWorld) {
    world.browser().click("button.framing-apply").await;
}

#[when("Apply's request is held in the browser")]
async fn hold_apply(world: &mut UiWorld) {
    world.browser().hold_posts().await;
}

#[when("the browser lets Apply's request go")]
async fn release_apply(world: &mut UiWorld) {
    let browser = world.browser();
    assert_eq!(browser.held_posts().await, 1, "Apply was sent once");
    browser.release_posts().await;
}

/// What the bar shows of a request that waits, and whether its **Apply**
/// is one the operator cannot press.
async fn browser_wait(world: &UiWorld) -> (String, bool) {
    let browser = world.browser();
    let disabled = browser.prop_of("button.framing-apply", "disabled").await;
    (
        browser.text_of(".framing-bar .framing-wait").await,
        disabled.as_deref() == Some("true"),
    )
}

#[then("the browser's bar says nothing of a frame in progress, and Apply can be pressed")]
async fn browser_waits_for_nothing(world: &mut UiWorld) {
    assert_eq!(browser_wait(world).await, (String::new(), false));
}

#[then(expr = "the browser's bar says {string}, and Apply cannot be pressed")]
async fn browser_bar_waits(world: &mut UiWorld, words: String) {
    // The press answers once htmx has sent the request, which marks the form.
    assert_eq!(browser_wait(world).await, (words, true));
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

// ---------------------------------------------------------------------------
// @browser: the zoom in a real browser
// ---------------------------------------------------------------------------

/// A `viewBox` as its four numbers: x, y, width and height.
fn view_numbers(view: &str) -> [f64; 4] {
    parsed_view(view).unwrap_or_else(|| panic!("{view:?} is not four numbers"))
}

/// A `viewBox` as its four numbers, or `None` when it is not four numbers —
/// as a poll reads it while a readout's `outerHTML` swap has the drawing
/// out of the page, empty.
fn parsed_view(view: &str) -> Option<[f64; 4]> {
    let numbers: Vec<f64> = view
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    numbers.try_into().ok()
}

/// What a real browser's drawing shows now: its `viewBox`, its `data-fit`,
/// and the form's `zoom` as the script last wrote it.
async fn browser_views(world: &UiWorld) -> (String, String, String) {
    let browser = world.browser();
    let view = browser
        .attr_of("svg#framing-drawing", "viewBox")
        .await
        .unwrap_or_default();
    let fit = browser
        .attr_of("svg#framing-drawing", "data-fit")
        .await
        .unwrap_or_default();
    let zoom = browser
        .prop_of(".framing-bar input[name=zoom]", "value")
        .await
        .unwrap_or_default();
    (view, fit, zoom)
}

/// Whether a poll of a real browser's drawing ([`browser_views`]) read it:
/// its `viewBox` and its `data-fit` as four numbers each, which a poll that
/// reads them on either side of a readout's swap may not.
fn drawing_read((view, fit, _): &(String, String, String)) -> bool {
    parsed_view(view).is_some() && parsed_view(fit).is_some()
}

/// Poll a real browser's drawing until `done` holds of what it shows
/// ([`browser_views`]); the last it showed either way. `done` is asked only
/// of a poll that read the drawing ([`drawing_read`]).
async fn browser_views_until(
    world: &UiWorld,
    done: impl Fn(&str, &str, &str) -> bool,
) -> ((String, String, String), bool) {
    let mut shown = browser_views(world).await;
    for _ in 0..BROWSER_POLLS {
        if drawing_read(&shown) && done(&shown.0, &shown.1, &shown.2) {
            return (shown, true);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        shown = browser_views(world).await;
    }
    let held = drawing_read(&shown) && done(&shown.0, &shown.1, &shown.2);
    (shown, held)
}

/// The transform of the group a real browser's drawing draws its compass
/// and scale bar in, once the readout has drawn them for `view`.
async fn compass_drawn_for(world: &UiWorld, view: &str) -> bool {
    let [x, y, _, _] = view_numbers(view);
    let wanted = format!("translate({x:.2} {y:.2})");
    for _ in 0..BROWSER_POLLS {
        let drawn = world
            .browser()
            .attr_of(
                "svg#framing-drawing > g[transform]:not(#frame-movable)",
                "transform",
            )
            .await;
        if drawn.as_deref() == Some(wanted.as_str()) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

fn close_to(a: f64, b: f64, within: f64) -> bool {
    (a - b).abs() <= within
}

#[when(expr = "I press the zoom's {string} in the browser")]
async fn press_zoom_in_browser(world: &mut UiWorld, button: String) {
    let zoom = match button.as_str() {
        "+" => "in",
        "−" => "out",
        "Fit" => "fit",
        other => panic!("the bar has no zoom {other:?}"),
    };
    world
        .browser()
        .click(&format!(
            ".framing-bar .framing-zoom button[data-zoom={zoom}]"
        ))
        .await;
}

#[then(
    "the browser's drawing shows half the view Fit returns to round the same centre, and the zoom holds it"
)]
async fn browser_zoomed_in(world: &mut UiWorld) {
    let ((view, fit, zoom), held) = browser_views_until(world, |view, fit, zoom| {
        let (Some([x, y, width, height]), Some([fx, fy, fw, fh])) =
            (parsed_view(view), parsed_view(fit))
        else {
            return false;
        };
        close_to(width, fw / 2.0, 0.02)
            && close_to(height, fh / 2.0, 0.02)
            && close_to(x + width / 2.0, fx + fw / 2.0, 0.02)
            && close_to(y + height / 2.0, fy + fh / 2.0, 0.02)
            && zoom == view
    })
    .await;
    assert!(
        held,
        "the drawing shows {view:?} of {fit:?}, the zoom {zoom:?}"
    );
    world.browser_zoom = Some(view);
}

#[then("the browser draws the compass in the corner of the zoom")]
async fn browser_compass_in_zoom(world: &mut UiWorld) {
    let zoom = world.browser_zoom.clone().expect("no zoom shown");
    assert!(
        compass_drawn_for(world, &zoom).await,
        "the readout never drew the compass for {zoom:?}"
    );
}

#[then("the browser's drawing still shows the zoom")]
async fn browser_still_zoomed(world: &mut UiWorld) {
    let kept = world.browser_zoom.clone().expect("no zoom shown");
    let (view, _, zoom) = browser_views(world).await;
    assert_eq!(view, kept, "the readout undid the zoom");
    assert_eq!(zoom, kept, "the form lost the zoom");
    assert!(
        compass_drawn_for(world, &kept).await,
        "the readout did not draw the compass for {kept:?}"
    );
}

#[then("the browser's drawing shows the view Fit returns to with an empty zoom")]
async fn browser_fit(world: &mut UiWorld) {
    let ((view, fit, zoom), held) =
        browser_views_until(world, |view, fit, zoom| view == fit && zoom.is_empty()).await;
    assert!(
        held,
        "the drawing shows {view:?} of {fit:?}, the zoom {zoom:?}"
    );
    assert!(
        compass_drawn_for(world, &fit).await,
        "the readout never drew the compass for {fit:?}"
    );
}

#[then("the browser's drawing shows its widest view, and the zoom holds it")]
async fn browser_at_widest(world: &mut UiWorld) {
    let mut last = (String::new(), String::new(), String::new());
    for _ in 0..BROWSER_POLLS {
        let browser = world.browser();
        let view = browser
            .attr_of("svg#framing-drawing", "viewBox")
            .await
            .unwrap_or_default();
        let widest = browser
            .attr_of("svg#framing-drawing", "data-widest")
            .await
            .unwrap_or_default();
        let zoom = browser
            .prop_of(".framing-bar input[name=zoom]", "value")
            .await
            .unwrap_or_default();
        if !widest.is_empty() && view == widest && zoom == widest {
            return;
        }
        last = (view, widest, zoom);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "the drawing shows {:?} of the widest view {:?}, the zoom {:?}",
        last.0, last.1, last.2
    );
}

#[then("the browser draws the wider survey image under the survey image, four times its size round its centre")]
async fn browser_draws_wider(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_present(
                "#framing-wider input[name=wider][value=held] ~ svg.framing-defs #framing-wider-image image",
                BROWSER_POLLS
            )
            .await,
        "the wider survey image never arrived"
    );
    assert!(
        browser
            .wait_present(
                "svg#framing-drawing > rect.plain-field:first-child \
                 + use[href=\"#framing-wider-image\"] + use[href=\"#framing-image\"]",
                BROWSER_POLLS
            )
            .await,
        "the drawing does not draw the wider image between the plain field and the image"
    );
    let wider = browser
        .rects_of("svg#framing-drawing > use[href=\"#framing-wider-image\"]")
        .await;
    let image = browser
        .rects_of("svg#framing-drawing > use[href=\"#framing-image\"]")
        .await;
    let (Some(&(wl, wt, ww, wh)), Some(&(il, it, iw, ih))) = (wider.first(), image.first()) else {
        panic!("the drawing's images have no boxes: {wider:?} {image:?}");
    };
    assert!(
        ww > 0.0 && wh > 0.0,
        "the wider image draws nothing: {wider:?}"
    );
    let engine = crate::browser::Engine::from_env();
    assert!(
        close_to(ww, 4.0 * iw, 0.02 * ww) && close_to(wh, 4.0 * ih, 0.02 * wh),
        "{engine:?}: the wider image is {ww} × {wh} on the screen, the image {iw} × {ih}"
    );
    assert!(
        close_to(wl + ww / 2.0, il + iw / 2.0, 2.0) && close_to(wt + wh / 2.0, it + ih / 2.0, 2.0),
        "{engine:?}: the wider image is not round the image's centre: {wider:?} {image:?}"
    );
}

/// The screen pixels a real browser shows an image pixel over: the drawing
/// fits its view into its box, at the view's proportions.
async fn browser_scale(world: &UiWorld) -> f64 {
    let (_, _, width, height) = world
        .browser()
        .rect_of("svg#framing-drawing")
        .await
        .expect("the drawing");
    let (view, _, _) = browser_views(world).await;
    let [_, _, view_width, view_height] = view_numbers(&view);
    (width / view_width).min(height / view_height)
}

#[then(
    expr = "the browser's readout names the move of {int} screen pixels left over the drawing's scale"
)]
async fn browser_readout_folds_the_zoomed_drag(world: &mut UiWorld, left: i64) {
    // The drag starts while the zoom's readout may still be in flight, and
    // a readout sent mid-drag folds only the part of it dragged by then,
    // the rest staying in `dx` for the readout after it. So the step waits
    // for the readout that has folded the whole drag: `dx` and `dy` back
    // at zero, no readout in flight, and a move in `east`.
    let browser = world.browser();
    let read = |name: &'static str| async move {
        browser
            .prop_of(&format!("#framing-live input[name={name}]"), "value")
            .await
    };
    let mut folded = 0.0;
    let mut state = String::new();
    let mut settled = false;
    for _ in 0..BROWSER_POLLS {
        let (east, dx, dy) = (read("east").await, read("dx").await, read("dy").await);
        // htmx marks the element that asked while its request is out.
        let asking = browser
            .attr_of("#framing-stage", "class")
            .await
            .is_some_and(|classes| {
                classes
                    .split_whitespace()
                    .any(|class| class == "htmx-request")
            });
        folded = east
            .as_deref()
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0);
        state = format!("east {east:?}, dx {dx:?}, dy {dy:?}, a readout in flight {asking}");
        settled =
            folded != 0.0 && dx.as_deref() == Some("0") && dy.as_deref() == Some("0") && !asking;
        if settled {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(settled, "the readout never folded the whole drag: {state}");
    let arcsec_per_px: f64 = browser
        .attr_of("svg#framing-drawing", "data-arcsec-per-px")
        .await
        .expect("the drawing's scale")
        .parse()
        .expect("a scale");
    let scale = browser_scale(world).await;
    // A pixel's arcseconds on the saved centre's plane, east for a drag
    // left: the image's pixels are that plane's at the image's scale.
    let expected = left as f64 / scale * arcsec_per_px / 60.0;
    assert!(
        close_to(folded, expected, 0.02),
        "the readout folded {folded}′ east; {left} screen pixels at {scale} a pixel are {expected}′ ({state})"
    );
}

#[when(
    expr = "one finger drags the frame {int} screen pixels left and a second touches {int} pixels right of it, the two spreading {int} pixels further apart, in the browser"
)]
async fn two_fingers_in_browser(world: &mut UiWorld, left: i64, apart: i64, spread: i64) {
    let (x, y, width, height) = world
        .browser()
        .rect_of("svg#framing-drawing")
        .await
        .expect("the drawing");
    // From a little left of the drawing's centre, so the fingers stay on it.
    let at = (
        (x + width / 2.0).round() as i64 - apart / 2,
        (y + height / 2.0).round() as i64,
    );
    let first = at.0 - left;
    world.browser_fingers_midpoint = Some(((first + apart / 2) as f64, at.1 as f64));
    world
        .browser()
        .touch_drag_then_spread(at, (-left, 0), apart, spread, 5)
        .await;
}

/// The point of the image a real browser's drawing shows at `screen`
/// through `view`: the drawing fits the view into its box at the view's
/// proportions, centred.
fn image_point(drawing: (f64, f64, f64, f64), view: [f64; 4], screen: (f64, f64)) -> (f64, f64) {
    let (left, top, width, height) = drawing;
    let [x, y, view_width, view_height] = view;
    let scale = (width / view_width).min(height / view_height);
    let (shown_left, shown_top) = (
        left + (width - view_width * scale) / 2.0,
        top + (height - view_height * scale) / 2.0,
    );
    (
        x + (screen.0 - shown_left) / scale,
        y + (screen.1 - shown_top) / scale,
    )
}

#[then(expr = "the browser's drawing is zoomed in {int} times round the fingers' midpoint")]
async fn browser_pinched(world: &mut UiWorld, times: u32) {
    let ((view, fit, zoom), held) = browser_views_until(world, |view, fit, zoom| {
        !zoom.is_empty() && view == zoom && view != fit
    })
    .await;
    assert!(
        held,
        "the fingers never zoomed: {view:?} of {fit:?}, the zoom {zoom:?}"
    );
    assert!(
        compass_drawn_for(world, &view).await,
        "the readout never drew the compass for {view:?}"
    );
    let (shown, whole) = (view_numbers(&view), view_numbers(&fit));
    assert!(
        close_to(shown[2], whole[2] / f64::from(times), whole[2] * 0.02),
        "{view:?} is not {times} times into {fit:?}"
    );
    let midpoint = world
        .browser_fingers_midpoint
        .expect("no fingers' midpoint");
    let drawing = world
        .browser()
        .rect_of("svg#framing-drawing")
        .await
        .expect("the drawing");
    let (before, after) = (
        image_point(drawing, whole, midpoint),
        image_point(drawing, shown, midpoint),
    );
    assert!(
        close_to(before.0, after.0, 1.0) && close_to(before.1, after.1, 1.0),
        "the point under the fingers moved from {before:?} to {after:?}"
    );
}

#[then("the browser's frame to move lies over the saved frame with nothing dragged")]
async fn browser_frame_unmoved(world: &mut UiWorld) {
    let browser = world.browser();
    let saved = browser
        .attr_of("svg#framing-drawing polygon.frame.saved", "points")
        .await
        .expect("the saved frame");
    let moving = browser
        .attr_of("#frame-movable polygon.frame", "points")
        .await
        .expect("the frame to move");
    assert_eq!(corners(&moving), corners(&saved));
    let shifted = browser.attr_of("#frame-movable", "transform").await;
    assert!(
        shifted.is_none() || shifted.as_deref() == Some("translate(0 0)"),
        "the frame is moved by {shifted:?}"
    );
    for name in ["dx", "dy", "east", "north"] {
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

// ---------------------------------------------------------------------------
// @browser: the handles in a real browser
// ---------------------------------------------------------------------------

/// Whether two boxes on the screen lie within a CSS pixel of each other.
fn same_box(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    close_to(a.0, b.0, 1.0)
        && close_to(a.1, b.1, 1.0)
        && close_to(a.2, b.2, 1.0)
        && close_to(a.3, b.3, 1.0)
}

#[when("I note where the browser draws the frame to move")]
async fn note_browser_frame(world: &mut UiWorld) {
    let drawn = world
        .browser()
        .rect_of("#frame-movable polygon.frame")
        .await;
    assert!(drawn.is_some(), "no frame to move");
    world.browser_frame_box = drawn;
}

/// The handle a sign and side name, in a real browser's drawing.
fn browser_handle(sign: &str, side: &str) -> String {
    format!(
        "#frame-movable g.handle[data-handle={}]",
        handle_word(sign, side)
    )
}

/// A finger's tap at the handle's centre.
#[when(expr = "I tap the framing's {string} handle on the {word} in the browser")]
async fn tap_handle_in_browser(world: &mut UiWorld, sign: String, side: String) {
    world
        .browser()
        .press_at_centre(&browser_handle(&sign, &side), "touch", 0)
        .await;
}

/// A mouse's click at the handle's centre, the mouse moving while its
/// button is down, as a hand's does: no drag, as long as it lets go over
/// the handle.
#[when(
    expr = "I click the framing's {string} handle on the {word} in the browser, the mouse moving {int} pixels while its button is down"
)]
async fn click_handle_in_browser(world: &mut UiWorld, sign: String, side: String, moving: i64) {
    world
        .browser()
        .press_at_centre(&browser_handle(&sign, &side), "mouse", moving)
        .await;
}

/// Enter on the handle, which focuses it first.
#[when(expr = "I press Enter on the framing's {string} handle on the {word} in the browser")]
async fn enter_on_handle_in_browser(world: &mut UiWorld, sign: String, side: String) {
    world
        .browser()
        .press_key(&browser_handle(&sign, &side), thirtyfour::Key::Enter, false)
        .await;
}

#[then(expr = "the browser's focus is on the framing's {string} handle on the {word}")]
async fn browser_focus_on_handle(world: &mut UiWorld, sign: String, side: String) {
    let word = handle_word(&sign, &side);
    let mut focused = None;
    for _ in 0..BROWSER_POLLS {
        focused = world.browser().focused_attr("data-handle").await;
        if focused.as_deref() == Some(word.as_str()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the focus is on {focused:?}, not {word}");
}

/// Poll a real browser until its bar shows `grid` with **Overlap** beside
/// it, or for `None` neither, the readout of the last press answered:
/// nothing left to fold.
async fn browser_bar_on(world: &UiWorld, grid: Option<&str>) {
    let browser = world.browser();
    let mut shown = (Vec::new(), 0, None);
    for _ in 0..BROWSER_POLLS {
        shown = (
            browser.shown_texts_of(".framing-bar #framing-grid").await,
            browser
                .shown_texts_of(".framing-bar select[name=overlap]")
                .await
                .len(),
            browser
                .prop_of("#framing-live input[name=handles]", "value")
                .await,
        );
        if shown.0.iter().map(String::as_str).eq(grid)
            && shown.1 == grid.iter().count()
            && shown.2.as_deref() == Some("")
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "the bar never showed the grid {grid:?} with nothing to fold; it shows the grids, \
         the Overlap menus and holds the presses {shown:?}"
    );
}

#[then(expr = "the browser's bar shows the grid {string} beside Overlap")]
async fn browser_bar_grid(world: &mut UiWorld, grid: String) {
    browser_bar_on(world, Some(&grid)).await;
}

/// `offered` is every control the bar shows: a choice of how the target is
/// framed would be among them.
#[then(
    expr = "the browser's bar shows no grid and no Overlap, and offers {string} and nothing else"
)]
async fn browser_bar_of_a_frame(world: &mut UiWorld, offered: String) {
    browser_bar_on(world, None).await;
    let controls = world
        .browser()
        .shown_texts_of(".framing-bar :is(a, button, input, select)")
        .await;
    assert_eq!(controls.join(", "), offered);
}

#[then(expr = "the browser's drawing numbers the panels {string}")]
async fn browser_numbers_panels(world: &mut UiWorld, numbered: String) {
    let drawn = world
        .browser()
        .texts_of("#frame-movable text.panel-number")
        .await;
    assert_eq!(drawn.join(", "), numbered);
}

/// Poll a real browser until the element matching `css` lies where the
/// frame to move was noted on the screen; whether it came to.
async fn browser_draws_where_the_frame_was(
    world: &UiWorld,
    css: &str,
) -> (Option<(f64, f64, f64, f64)>, bool) {
    let noted = world.browser_frame_box.expect("no frame noted");
    let mut drawn = None;
    for _ in 0..BROWSER_POLLS {
        drawn = world.browser().rect_of(css).await;
        if drawn.is_some_and(|drawn| same_box(drawn, noted)) {
            return (drawn, true);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    (drawn, false)
}

#[then(expr = "the browser draws panel {int} where the frame was")]
async fn browser_panel_where_the_frame_was(world: &mut UiWorld, number: u64) {
    let css = format!("#frame-movable polygon.frame.panel[data-panel=\"{number}\"]");
    let (drawn, held) = browser_draws_where_the_frame_was(world, &css).await;
    assert!(
        held,
        "panel {number} is drawn at {drawn:?}, the frame was at {:?}",
        world.browser_frame_box
    );
}

#[then("the browser draws the frame to move where it was")]
async fn browser_frame_where_it_was(world: &mut UiWorld) {
    let (drawn, held) =
        browser_draws_where_the_frame_was(world, "#frame-movable polygon.frame:not(.panel)").await;
    assert!(
        held,
        "the frame is drawn at {drawn:?}, it was at {:?}",
        world.browser_frame_box
    );
}

#[then("the browser draws each handle a twelfth of the drawing's height across")]
async fn browser_handles_sized(world: &mut UiWorld) {
    let browser = world.browser();
    let (_, _, width, height) = browser
        .rect_of("svg#framing-drawing")
        .await
        .expect("the drawing");
    let (view, _, _) = browser_views(world).await;
    let [_, _, view_width, view_height] = view_numbers(&view);
    // The drawing fits its view into its box at the view's proportions.
    let shown_height = view_height * (width / view_width).min(height / view_height);
    let wanted = shown_height / 12.0;
    let mut across = Vec::new();
    for _ in 0..BROWSER_POLLS {
        across.clear();
        for word in ["add-left", "add-right", "add-top", "add-bottom"] {
            if let Some((_, _, w, h)) = browser
                .rect_of(&format!(
                    "#frame-movable g.handle[data-handle={word}] circle.handle-hit"
                ))
                .await
            {
                across.push((w, h));
            }
        }
        if across.len() == 4
            && across
                .iter()
                .all(|&(w, h)| close_to(w, wanted, 1.0) && close_to(h, wanted, 1.0))
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the handles are {across:?} across, not {wanted} of a drawing {shown_height} high");
}
