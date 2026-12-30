//! Step definitions for layout.feature (`@browser`): where a real browser
//! engine lays the pages out, read in the page as the elements' boxes and
//! the window's layout viewport, in CSS pixels
//! ([`BrowserSession::rects_of`](crate::browser::BrowserSession::rects_of)).
//! The rig, the targets, the BFF and the browser's verbs on the review
//! page come from the goals-editor and framing steps; only the
//! measurements are here.

use cucumber::{given, then, when};

use crate::browser::Engine;
use crate::world::{Rect, UiWorld};

/// How far a box may stand past the box holding it before the step calls it
/// out: engines round layout to different fractions of a pixel, and the
/// fault these steps exist for misplaces a box by its whole width.
const SLACK: f64 = 1.0;

/// The targets list's gap between its columns, in CSS pixels.
const COLUMN_GAP: f64 = 18.0;

/// How many times a step polls the browser, 100 ms apart, for what an htmx
/// answer swaps in.
const BROWSER_POLLS: usize = 100;

/// The Acquisition goals card: the fieldset holding the goals.
const GOALS_CARD: &str = "#target-form fieldset:has(> #goal-rows)";

/// Fail unless `inner` has an area and lies within `outer`, give or take
/// [`SLACK`], naming the engine and both boxes.
fn assert_within(what: &str, inner: Rect, around: &str, outer: Rect) {
    let (left, top, width, height) = inner;
    let (o_left, o_top, o_width, o_height) = outer;
    let engine = Engine::from_env();
    assert!(
        width > SLACK && height > SLACK,
        "{engine:?} lays {what} out with no area: {inner:?} (left, top, width, height)"
    );
    assert!(
        left >= o_left - SLACK
            && top >= o_top - SLACK
            && left + width <= o_left + o_width + SLACK
            && top + height <= o_top + o_height + SLACK,
        "{engine:?} lays {what} at {inner:?}, outside {around} at {outer:?} \
         (left, top, width, height)"
    );
}

/// The Acquisition goals card's box.
async fn goals_card(world: &UiWorld) -> Rect {
    world
        .browser()
        .rect_of(GOALS_CARD)
        .await
        .expect("the review page has no Acquisition goals card")
}

/// Whether two boxes share any area, give or take [`SLACK`].
fn overlap(a: Rect, b: Rect) -> bool {
    a.0 + a.2 > b.0 + SLACK
        && b.0 + b.2 > a.0 + SLACK
        && a.1 + a.3 > b.1 + SLACK
        && b.1 + b.3 > a.1 + SLACK
}

/// The window's layout viewport as a box at the origin.
async fn window(world: &UiWorld) -> Rect {
    let (width, height) = world.browser().viewport().await;
    (0.0, 0.0, width, height)
}

#[then("the browser lays every goal chip inside the Acquisition goals card")]
async fn chips_inside_card(world: &mut UiWorld) {
    let card = goals_card(world).await;
    let browser = world.browser();
    let chips = browser.rects_of("#goal-rows > .goal-chip").await;
    let buttons = browser
        .rects_of("#goal-rows > .goal-chip .goal-chip-open")
        .await;
    assert!(!chips.is_empty(), "the review page shows no goal chip");
    assert_eq!(
        buttons.len(),
        chips.len(),
        "each goal chip has the button that opens it"
    );
    for (index, (chip, button)) in chips.into_iter().zip(buttons).enumerate() {
        let goal = index + 1;
        assert_within(&format!("goal {goal}'s chip"), chip, "the goals card", card);
        assert_within(
            &format!("goal {goal}'s chip button"),
            button,
            "the goals card",
            card,
        );
    }
}

#[then(expr = "the browser lays goal {int}'s editor row inside the Acquisition goals card")]
async fn row_inside_card(world: &mut UiWorld, goal: usize) {
    let card = goals_card(world).await;
    let row_css = format!("#goal-rows > :nth-child({goal}).goal-row");
    let browser = world.browser();
    let row = browser
        .rect_of(&row_css)
        .await
        .unwrap_or_else(|| panic!("goal {goal} is not open as its editor row"));
    assert_within(
        &format!("goal {goal}'s editor row"),
        row,
        "the goals card",
        card,
    );
    let parts = browser
        .rects_of(&format!(
            "{row_css} > .goal-field, {row_css} > .goal-row-actions"
        ))
        .await;
    assert!(!parts.is_empty(), "goal {goal}'s editor row has no fields");
    for (index, part) in parts.into_iter().enumerate() {
        assert_within(
            &format!("field {} of goal {goal}'s editor row", index + 1),
            part,
            "the editor row",
            row,
        );
    }
}

/// What is below the review page's sky, by name and selector, top down.
const BELOW_SKY: [(&str, &str); 3] = [
    ("Frame…", "#targets-page a.frame-open"),
    ("the goals card", GOALS_CARD),
    ("Delete", "#targets-page button.discard"),
];

/// The boxes of what is below the review page's sky, each by its name.
async fn below_sky(world: &UiWorld) -> Vec<(&'static str, Rect)> {
    let mut boxes = Vec::new();
    for (name, css) in BELOW_SKY {
        let rect = world
            .browser()
            .rect_of(css)
            .await
            .unwrap_or_else(|| panic!("the review page has no {name}"));
        boxes.push((name, rect));
    }
    boxes
}

#[given("the survey keeps its cutouts waiting")]
fn survey_holds(world: &mut UiWorld) {
    world.skyview.as_ref().expect("no survey stub").hold();
}

#[when(expr = "I open the review page for {string} in a browser, its sky still on its way")]
async fn open_review_without_sky(world: &mut UiWorld, slug: String) {
    world.browser_goto(&format!("/targets/{slug}")).await;
    assert!(
        world
            .browser()
            .wait_present("#sky.awaiting.htmx-request", BROWSER_POLLS)
            .await,
        "the review page never asked for its sky in the browser"
    );
    world.below_placeholder = below_sky(world).await;
    assert!(
        world
            .browser()
            .wait_present("#sky.awaiting.htmx-request", 1)
            .await,
        "the sky landed while the survey kept its cutout waiting"
    );
}

#[when("the survey answers its cutouts and the sky lands in the browser")]
async fn survey_releases(world: &mut UiWorld) {
    world.skyview.as_ref().expect("no survey stub").release();
    world.wait_review_sky(BROWSER_POLLS).await;
    assert!(
        world
            .browser()
            .rect_of("#sky .sky-view image")
            .await
            .is_some(),
        "the sky landed without its survey image"
    );
}

#[then(
    "the browser lays Frame…, the goals card and Delete where they were under the sky's placeholder"
)]
async fn below_sky_stays(world: &mut UiWorld) {
    let engine = Engine::from_env();
    let landed = below_sky(world).await;
    assert_eq!(landed.len(), world.below_placeholder.len());
    for ((name, after), (_, before)) in landed.iter().zip(&world.below_placeholder) {
        assert!(
            (after.1 - before.1).abs() <= SLACK,
            "{engine:?} lays {name} at {after:?} once the sky has landed, not at {before:?} \
             where it was under the placeholder (left, top, width, height)"
        );
    }
}

#[then("the browser lays the framing bar across the top of the window")]
async fn framing_bar_on_top(world: &mut UiWorld) {
    let window = window(world).await;
    let bar = world
        .browser()
        .rect_of("header.framing-bar")
        .await
        .expect("the framing view has no bar");
    assert_within("the framing bar", bar, "the window", window);
    let engine = Engine::from_env();
    assert!(
        bar.1.abs() <= SLACK && (bar.2 - window.2).abs() <= SLACK,
        "{engine:?} lays the framing bar at {bar:?}, not across the top of the window {window:?}"
    );
}

#[then("the browser lays the framing drawing below the bar, filling the rest of the window")]
async fn framing_drawing_fills(world: &mut UiWorld) {
    let window = window(world).await;
    let browser = world.browser();
    let bar = browser
        .rect_of("header.framing-bar")
        .await
        .expect("the framing view has no bar");
    let drawing = browser
        .rect_of("svg#framing-drawing")
        .await
        .expect("the framing view has no drawing");
    assert_within("the framing drawing", drawing, "the window", window);
    let engine = Engine::from_env();
    let (left, top, width, height) = drawing;
    assert!(
        top >= bar.1 + bar.3 - SLACK,
        "{engine:?} lays the framing drawing at {drawing:?}, over the bar at {bar:?}"
    );
    assert!(
        left.abs() <= SLACK
            && (width - window.2).abs() <= SLACK
            && (top + height - window.3).abs() <= SLACK,
        "{engine:?} lays the framing drawing at {drawing:?}, short of the window {window:?} \
         it fills below the bar"
    );
}

#[then("the browser shows the framing readout inside the drawing")]
async fn framing_readout_shows(world: &mut UiWorld) {
    let browser = world.browser();
    let drawing = browser
        .rect_of("svg#framing-drawing")
        .await
        .expect("the framing view has no drawing");
    let readout = browser
        .rect_of("#framing-live .framing-readout")
        .await
        .expect("the framing view has no readout");
    assert_within("the framing readout", readout, "the drawing", drawing);
    let centre = browser.text_of("#framing-live .framing-centre").await;
    assert!(
        centre.starts_with("RA "),
        "the framing readout shows {centre:?}, not the centre"
    );
}

#[then(
    "the browser lays the framing banner on a line of its own below the bar's controls, as wide as they reach"
)]
async fn framing_banner_own_line(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_present("#framing-banner .banner", BROWSER_POLLS)
            .await,
        "the framing banner never said anything in the browser"
    );
    let bar = browser
        .rect_of("header.framing-bar")
        .await
        .expect("the framing view has no bar");
    let banner = browser
        .rect_of("#framing-banner")
        .await
        .expect("the framing bar has no banner");
    // The words of a waiting Apply are no control, and lie over the drawing.
    let controls = browser
        .rects_of("header.framing-bar > :not(#framing-banner, .framing-wait)")
        .await;
    assert!(!controls.is_empty(), "the framing bar has no controls");
    assert_within("the framing banner", banner, "the framing bar", bar);
    let left = controls.iter().map(|c| c.0).fold(f64::INFINITY, f64::min);
    let right = controls
        .iter()
        .map(|c| c.0 + c.2)
        .fold(f64::NEG_INFINITY, f64::max);
    let bottom = controls
        .iter()
        .map(|c| c.1 + c.3)
        .fold(f64::NEG_INFINITY, f64::max);
    let engine = Engine::from_env();
    assert!(
        banner.1 >= bottom - SLACK,
        "{engine:?} lays the framing banner at {banner:?} beside the bar's controls, \
         which reach down to {bottom}"
    );
    assert!(
        (banner.0 - left).abs() <= SLACK && (banner.0 + banner.2 - right).abs() <= SLACK,
        "{engine:?} lays the framing banner at {banner:?}, not across the bar's controls \
         from {left} to {right}"
    );
}

#[then(
    "the browser lays Save as a new target inside the framing banner, clear of Cancel and Apply"
)]
async fn framing_new_inside_banner(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_present("#framing-banner button.framing-new", BROWSER_POLLS)
            .await,
        "the framing banner never offered Save as a new target in the browser"
    );
    let banner = browser
        .rect_of("#framing-banner .banner")
        .await
        .expect("the framing banner says nothing");
    let button = browser
        .rect_of("#framing-banner button.framing-new")
        .await
        .expect("the framing banner offers no Save as a new target");
    assert_within("Save as a new target", button, "the framing banner", banner);
    let engine = Engine::from_env();
    for (name, css) in [
        ("Cancel", "header.framing-bar a.framing-cancel"),
        ("Apply", "header.framing-bar button.framing-apply"),
    ] {
        let control = browser
            .rect_of(css)
            .await
            .unwrap_or_else(|| panic!("the framing bar has no {name}"));
        assert!(
            !overlap(button, control),
            "{engine:?} lays Save as a new target at {button:?} over {name} at {control:?}"
        );
    }
}

/// The parts of a row of the targets list, left to right, by name and
/// selector within the row.
const ROW_PARTS: [(&str, &str); 4] = [
    ("the thumbnail", ".thumb"),
    ("the target", ".who"),
    ("the goals", ".goals"),
    ("the integration", ".row-integration"),
];

#[then(
    "the browser lays each target row's thumbnail, target, goals and integration side by side inside the row, none over another"
)]
async fn target_rows_side_by_side(world: &mut UiWorld) {
    let browser = world.browser();
    let rows = browser.rects_of(".target-row").await;
    assert!(!rows.is_empty(), "the targets list shows no row");
    let engine = Engine::from_env();
    // Every row has one of each part, so each part's boxes, in document
    // order, are the rows' in order.
    let mut parts = Vec::new();
    for (name, css) in ROW_PARTS {
        let rects = browser.rects_of(&format!(".target-row {css}")).await;
        assert_eq!(
            rects.len(),
            rows.len(),
            "{engine:?}: the targets list's {} rows have {} of {name}",
            rows.len(),
            rects.len()
        );
        parts.push((name, rects));
    }
    for (index, row) in rows.iter().enumerate() {
        let boxes: Vec<(&str, Rect)> = parts
            .iter()
            .map(|(name, rects)| (*name, rects[index]))
            .collect();
        for (name, part) in &boxes {
            assert_within(name, *part, "its row", *row);
        }
        for pair in boxes.windows(2) {
            let [(left_name, left), (right_name, right)] = pair else {
                unreachable!("windows of two")
            };
            assert!(
                !overlap(*left, *right) && left.0 < right.0,
                "{engine:?} lays {right_name} of row {} at {right:?}, not right of {left_name} \
                 at {left:?} (left, top, width, height)",
                index + 1
            );
        }
    }
}

#[then(expr = "the browser draws each goal's bar at least {int} pixels long")]
async fn goal_bars_long(world: &mut UiWorld, least: u32) {
    let bars = world
        .browser()
        .rects_of(".target-row .goal-line progress")
        .await;
    assert!(!bars.is_empty(), "the targets list draws no goal bar");
    let engine = Engine::from_env();
    for bar in bars {
        assert!(
            bar.2 >= f64::from(least),
            "{engine:?} draws a goal's bar {:.1} pixels long at {bar:?}",
            bar.2
        );
    }
}

/// How much narrower than its window an engine may give its layout
/// viewport: a vertical scroll bar's width.
const SCROLL_BAR: f64 = 20.0;

/// Whether a layout viewport `viewport` wide is a window `width` wide's,
/// give or take a vertical scroll bar ([`SCROLL_BAR`]).
fn viewport_of(viewport: f64, width: u32) -> bool {
    viewport <= f64::from(width) && viewport >= f64::from(width) - SCROLL_BAR
}

/// Size the window before the scenario opens a page in it: GTK 4 sizes a
/// window only before it shows it, so `WebKitGTK` on GTK 4 takes no size
/// once a page has opened. GTK 3 applies a size after `WebDriver` answers,
/// so the step waits, as long as a browser step waits for a swap, for the
/// viewport to take it.
#[when(expr = "the browser's window is {int} pixels wide")]
async fn window_width(world: &mut UiWorld, width: u32) {
    world.ensure_browser().await;
    let browser = world.browser();
    browser.set_window_width(width).await;
    let mut viewport = browser.viewport().await.0;
    for _ in 0..BROWSER_POLLS {
        if viewport_of(viewport, width) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        viewport = browser.viewport().await.0;
    }
    let engine = Engine::from_env();
    assert!(
        viewport_of(viewport, width),
        "{engine:?} gives a window {width} pixels wide a viewport {viewport} wide"
    );
}

#[then(
    "the browser lays each target row's goals under its thumbnail and its target, across the row, and its integration beside the target"
)]
async fn target_rows_goals_under(world: &mut UiWorld) {
    let browser = world.browser();
    let rows = browser.rects_of(".target-row").await;
    assert!(!rows.is_empty(), "the targets list shows no row");
    let engine = Engine::from_env();
    let part = |rects: &[Rect], index: usize, name: &str| {
        *rects
            .get(index)
            .unwrap_or_else(|| panic!("row {} of the targets list has no {name}", index + 1))
    };
    let thumbs = browser.rects_of(".target-row .thumb").await;
    let whos = browser.rects_of(".target-row .who").await;
    let goals = browser.rects_of(".target-row .goals").await;
    let integrations = browser.rects_of(".target-row .row-integration").await;
    for (index, row) in rows.iter().enumerate() {
        let (thumb, who) = (
            part(&thumbs, index, "thumbnail"),
            part(&whos, index, "target"),
        );
        let (goal, integration) = (
            part(&goals, index, "goals"),
            part(&integrations, index, "integration"),
        );
        for (name, rect) in [
            ("the thumbnail", thumb),
            ("the target", who),
            ("the goals", goal),
            ("the integration", integration),
        ] {
            assert_within(name, rect, "its row", *row);
        }
        let above = (thumb.1 + thumb.3).max(who.1 + who.3);
        assert!(
            goal.1 >= above - SLACK && goal.0 <= thumb.0 + SLACK && goal.2 >= row.2 * 0.8,
            "{engine:?} lays the goals of row {} at {goal:?}, not across the row under the \
             thumbnail at {thumb:?} and the target at {who:?} (left, top, width, height)",
            index + 1
        );
        assert!(
            !overlap(who, integration) && integration.0 > who.0 && integration.1 < goal.1,
            "{engine:?} lays the integration of row {} at {integration:?}, not beside the \
             target at {who:?} (left, top, width, height)",
            index + 1
        );
    }
}

#[then("the browser lays every goal's words and camera settings inside its row's goals")]
async fn goal_words_inside_goals(world: &mut UiWorld) {
    let browser = world.browser();
    let columns = browser.rects_of(".target-row .goals").await;
    let words = browser
        .rects_of(".target-row .goal-line .goal-frames, .target-row .goal-line .goal-camera")
        .await;
    assert!(!words.is_empty(), "the targets list shows no goal's words");
    let engine = Engine::from_env();
    for word in words {
        let (left, top, width, height) = word;
        let inside = columns.iter().any(|&(c_left, c_top, c_width, c_height)| {
            left >= c_left - SLACK
                && top >= c_top - SLACK
                && left + width <= c_left + c_width + SLACK
                && top + height <= c_top + c_height + SLACK
        });
        assert!(
            inside,
            "{engine:?} lays a goal's words at {word:?}, outside its row's goals at {columns:?} \
             (left, top, width, height)"
        );
    }
}

#[then("the browser lays each goal's camera settings under its words")]
async fn goal_camera_under_words(world: &mut UiWorld) {
    let browser = world.browser();
    let words = browser
        .rects_of(".target-row .goal-line .goal-frames")
        .await;
    let cameras = browser
        .rects_of(".target-row .goal-line .goal-camera")
        .await;
    assert!(!words.is_empty(), "the targets list shows no goal's words");
    assert_eq!(
        words.len(),
        cameras.len(),
        "the scenario wants camera settings on every goal line"
    );
    let engine = Engine::from_env();
    for (word, camera) in words.into_iter().zip(cameras) {
        assert!(
            camera.1 >= word.1 + word.3 - SLACK,
            "{engine:?} lays a goal's camera settings at {camera:?}, beside its words at {word:?} \
             rather than under them (left, top, width, height)"
        );
    }
}

#[then("the browser leaves the column gap between each row's thumbnail and its target")]
async fn thumbnail_apart_from_target(world: &mut UiWorld) {
    let browser = world.browser();
    let thumbs = browser.rects_of(".target-row .thumb").await;
    let targets = browser.rects_of(".target-row .who").await;
    assert!(!thumbs.is_empty(), "the targets list shows no row");
    assert_eq!(
        thumbs.len(),
        targets.len(),
        "a row lacks its thumbnail or its target"
    );
    let engine = Engine::from_env();
    for (thumb, target) in thumbs.into_iter().zip(targets) {
        let gap = target.0 - (thumb.0 + thumb.2);
        assert!(
            gap >= COLUMN_GAP - SLACK,
            "{engine:?} leaves {gap} pixels between a row's thumbnail at {thumb:?} and its target \
             at {target:?}, not the column gap of {COLUMN_GAP} (left, top, width, height)"
        );
    }
}

#[then("the browser starts every row's goals at one x, in line with the head's label")]
async fn goals_aligned(world: &mut UiWorld) {
    let browser = world.browser();
    let goals = browser.rects_of(".target-row .goals").await;
    let label = browser
        .rect_of(".targets-list .list-head span:nth-child(3)")
        .await
        .expect("the list has no head label over its goals");
    assert!(goals.len() > 1, "the scenario wants more than one row");
    let engine = Engine::from_env();
    for column in goals {
        assert!(
            (column.0 - label.0).abs() <= SLACK,
            "{engine:?} starts a row's goals at x {} and the head's label at x {} (left, top, \
             width, height: {column:?}, {label:?})",
            column.0,
            label.0
        );
    }
}
