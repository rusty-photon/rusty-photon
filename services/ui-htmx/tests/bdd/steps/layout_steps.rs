//! Step definitions for layout.feature (`@browser`): where a real browser
//! engine lays the pages out, read in the page as the elements' boxes and
//! the window's layout viewport, in CSS pixels
//! ([`BrowserSession::rects_of`](crate::browser::BrowserSession::rects_of)).
//! The rig, the targets and the BFF come from the goals-editor and framing
//! steps; only the browser's verbs and the measurements are here.

use cucumber::{then, when};

use crate::browser::Engine;
use crate::world::UiWorld;

/// A generous bound for browser DOM polls: ~10s at 100ms/iter, for a page
/// load and an htmx swap on a busy CI host.
const POLLS: usize = 100;

/// How far a box may stand past the box holding it before the step calls it
/// out: engines round layout to different fractions of a pixel, and the
/// fault these steps exist for misplaces a box by its whole width.
const SLACK: f64 = 1.0;

/// The Acquisition goals card: the fieldset holding the goals.
const GOALS_CARD: &str = "#target-form fieldset:has(> #goal-rows)";

/// A box in the viewport's CSS pixels: left, top, width and height.
type Rect = (f64, f64, f64, f64);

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

/// The window's layout viewport as a box at the origin.
async fn window(world: &UiWorld) -> Rect {
    let (width, height) = world.browser().viewport().await;
    (0.0, 0.0, width, height)
}

#[when(expr = "I open the review page for {string} in a browser")]
async fn open_review_in_browser(world: &mut UiWorld, slug: String) {
    world.browser_goto(&format!("/targets/{slug}")).await;
    assert!(
        world
            .browser()
            .wait_present("#goal-rows .goal-chip", POLLS)
            .await,
        "the review page for {slug} never showed a goal chip"
    );
}

#[when(expr = "I open goal {int} in the browser")]
async fn open_goal_in_browser(world: &mut UiWorld, goal: usize) {
    let chip = format!("#goal-rows > :nth-child({goal})");
    let browser = world.browser();
    assert!(
        browser
            .click_and_wait_replaced(&format!("{chip} .goal-chip-open"), &chip, POLLS)
            .await,
        "goal {goal}'s chip never gave way to its editor row"
    );
    assert!(
        browser
            .wait_present(&format!("{chip}.goal-row"), POLLS)
            .await,
        "goal {goal} never opened as its editor row"
    );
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
