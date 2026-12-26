//! Step definitions for navigation.feature: the answers that keep the
//! browser's history to the pages (what they push, what they send the
//! browser to, what they let a browser store), and, `@browser`, the
//! history a real browser keeps. The rig, the targets and the BFF come
//! from the targets, framing and stream steps.

use cucumber::{then, when};

use crate::dom;
use crate::world::{navigation_of, UiWorld};

/// A bound for the browser's DOM polls: about 10 s at 100 ms an
/// iteration, room for a page load and an htmx swap on a busy host.
const BROWSER_POLLS: usize = 100;

/// The review page's own buttons: the bar after its form, which no inbox
/// row's buttons are.
const REVIEW_ACTIONS: &str = "#targets-page > .actions";

/// A view of the framing page's that `framing.js` has settled (the
/// framing steps' wait for it).
const SETTLED_VIEW: &str = "#framing:not(.htmx-added) #framing-stage #frame-movable polygon.frame";

// ---------------------------------------------------------------------------
// The answers
// ---------------------------------------------------------------------------

#[then(expr = "the answer carries {string} {string}")]
fn answer_carries(world: &mut UiWorld, name: String, value: String) {
    assert_eq!(
        world
            .last_headers
            .get(name.as_str())
            .and_then(|header| header.to_str().ok()),
        Some(value.as_str()),
        "{:?}",
        world.last_headers
    );
}

#[then(expr = "the page loads the script {string}")]
fn page_loads_script(world: &mut UiWorld, src: String) {
    assert!(
        dom::matches(&world.last_body, &format!(r#"head script[src="{src}"]"#)),
        "no script {src} in:\n{}",
        world.last_body
    );
}

#[then("the answer pushes no address")]
fn answer_pushes_no_address(world: &mut UiWorld) {
    for header in ["HX-Push-Url", "HX-Push", "HX-Replace-Url"] {
        assert!(
            world.last_headers.get(header).is_none(),
            "{header} in {:?}",
            world.last_headers
        );
    }
}

#[then(expr = "the answer goes up to {string}")]
fn answer_goes_up_to(world: &mut UiWorld, address: String) {
    assert_eq!(
        navigation_of(&world.last_headers),
        Some(("nav-up".to_string(), address)),
        "{:?}",
        world.last_headers
    );
}

#[then(expr = "the page offers {string} up to {string}")]
fn page_offers_link_up(world: &mut UiWorld, text: String, address: String) {
    let link = format!(r#"#targets-page a[data-up][href="{address}"]"#);
    assert_eq!(
        dom::texts(&world.last_body, &link),
        [text],
        "{}",
        world.last_body
    );
}

// ---------------------------------------------------------------------------
// The review page's buttons
// ---------------------------------------------------------------------------

/// Press the review page's `button` as htmx does: its own `hx-post`, its
/// answer swapped in for its `hx-target` (`outerHTML`): the page's
/// buttons for **Pause** and **Activate**, the whole page for **Delete**.
async fn press_review_button(world: &mut UiWorld, button: &str) {
    let css = format!("{REVIEW_ACTIONS} button.{button}");
    let attr = |name: &str| {
        dom::attr(&world.last_body, &css, name)
            .unwrap_or_else(|| panic!("no {name} on {button}:\n{}", world.last_body))
    };
    let (url, target) = (attr("hx-post"), attr("hx-target"));
    assert_eq!(attr("hx-swap"), "outerHTML");
    let page = world.last_body.clone();
    world.post_htmx(&url).await;
    if target == "#review-actions" && world.last_headers.get("HX-Retarget").is_none() {
        let id = target.trim_start_matches('#');
        world.last_body = dom::replace_div_by_id(&page, id, &world.last_body);
    }
}

#[when("I press Pause on the review page")]
async fn press_review_pause(world: &mut UiWorld) {
    press_review_button(world, "pause").await;
}

#[when("I press Activate on the review page")]
async fn press_review_activate(world: &mut UiWorld) {
    press_review_button(world, "activate").await;
}

#[when("I press Delete on the review page")]
async fn press_review_delete(world: &mut UiWorld) {
    press_review_button(world, "discard").await;
}

#[then(expr = "the review page offers {word}")]
fn review_page_offers(world: &mut UiWorld, button: String) {
    let css = format!("{REVIEW_ACTIONS} button.{}", button.to_lowercase());
    assert!(dom::matches(&world.last_body, &css), "{}", world.last_body);
}

// ---------------------------------------------------------------------------
// A real browser's history
// ---------------------------------------------------------------------------

#[when("I open the targets page in a browser")]
#[when("I open the targets page in the browser")]
async fn open_targets_in_browser(world: &mut UiWorld) {
    world.browser_goto("/targets").await;
    assert!(
        world
            .browser()
            .wait_present("#targets-page", BROWSER_POLLS)
            .await,
        "the targets page never appeared in the browser"
    );
}

#[then(expr = "the browser shows the thumbnail of {string} over its part of the survey image")]
async fn browser_thumbnail_over_survey(world: &mut UiWorld, slug: String) {
    let css = format!(
        r#".target-row[data-slug="{slug}"] .thumb-sky:not([hx-get]) svg.thumb-view image.survey-image"#
    );
    assert!(
        world.browser().wait_present(&css, BROWSER_POLLS).await,
        "the thumbnail of {slug} never showed the survey image in the browser"
    );
}

#[when(expr = "I follow Review of {string} in the browser")]
async fn follow_review_in_browser(world: &mut UiWorld, slug: String) {
    let browser = world.browser();
    browser
        .click(&format!(r#".target-row[data-slug="{slug}"] a.review"#))
        .await;
    let review = format!("/targets/{slug}");
    assert_eq!(
        browser.wait_address_is(&review, BROWSER_POLLS).await,
        review
    );
    assert!(
        browser
            .wait_present(&format!("{REVIEW_ACTIONS} button"), BROWSER_POLLS)
            .await,
        "the review page of {slug} never appeared in the browser"
    );
}

#[when("I follow Frame… in the browser")]
async fn follow_frame_in_browser(world: &mut UiWorld) {
    world.wait_review_sky(BROWSER_POLLS).await;
    let browser = world.browser();
    browser.click("#targets-page a.frame-open").await;
    assert!(
        browser.wait_present(SETTLED_VIEW, BROWSER_POLLS).await,
        "the framing view never loaded its view in the browser"
    );
}

#[when("I press Cancel in the browser")]
async fn cancel_in_browser(world: &mut UiWorld) {
    world.browser().click("a.framing-cancel").await;
}

#[when("I press the browser's Back")]
async fn back_in_browser(world: &mut UiWorld) {
    world.browser().back().await;
}

#[when("I press Pause on the review page in the browser")]
async fn pause_in_browser(world: &mut UiWorld) {
    world.wait_review_sky(BROWSER_POLLS).await;
    world
        .browser()
        .click(&format!("{REVIEW_ACTIONS} button.pause"))
        .await;
}

#[when("I press Delete on the review page in the browser, accepting its confirmation")]
async fn delete_in_browser(world: &mut UiWorld) {
    world.wait_review_sky(BROWSER_POLLS).await;
    let browser = world.browser();
    browser
        .click(&format!("{REVIEW_ACTIONS} button.discard"))
        .await;
    assert!(
        browser.accept_prompt(BROWSER_POLLS).await,
        "Delete asked no confirmation in the browser"
    );
}

#[then(expr = "the browser is on {string}")]
async fn browser_is_on(world: &mut UiWorld, address: String) {
    let read = world
        .browser()
        .wait_address_is(&address, BROWSER_POLLS)
        .await;
    assert_eq!(read, address, "the browser's address");
}

#[then("the browser's review page offers Activate")]
async fn browser_review_offers_activate(world: &mut UiWorld) {
    assert!(
        world
            .browser()
            .wait_present(&format!("{REVIEW_ACTIONS} button.activate"), BROWSER_POLLS)
            .await,
        "the review page never offered Activate in the browser"
    );
}

#[then(expr = "the browser's targets page lists {string} as pending")]
async fn browser_lists_pending(world: &mut UiWorld, slug: String) {
    assert!(
        world
            .browser()
            .wait_present(
                &format!(r#"#inbox .target-row[data-slug="{slug}"]"#),
                BROWSER_POLLS
            )
            .await,
        "the targets page never listed {slug} as pending in the browser"
    );
}

#[then(expr = "the browser's targets page lists no {string}")]
async fn browser_lists_no(world: &mut UiWorld, slug: String) {
    let browser = world.browser();
    assert!(
        browser.wait_present("#targets-page", BROWSER_POLLS).await,
        "no targets page in the browser"
    );
    assert!(
        browser
            .wait_absent(
                &format!(r#".target-row[data-slug="{slug}"]"#),
                BROWSER_POLLS
            )
            .await,
        "the targets page still lists {slug} in the browser"
    );
}

#[when(expr = "I open the review page of {string} in a tab of its own in the browser")]
async fn open_review_in_tab_of_its_own(world: &mut UiWorld, slug: String) {
    let review = format!("/targets/{slug}");
    let browser = world.browser();
    assert!(
        browser.open_in_tab_of_its_own(&review, BROWSER_POLLS).await,
        "no tab of its own opened in the browser"
    );
    assert_eq!(
        browser.wait_address_is(&review, BROWSER_POLLS).await,
        review
    );
    assert!(
        browser
            .wait_present(&format!("{REVIEW_ACTIONS} button"), BROWSER_POLLS)
            .await,
        "the review page of {slug} never appeared in its tab"
    );
}

#[when(expr = "I type {string} into the review page's notes in the browser")]
async fn type_notes_in_browser(world: &mut UiWorld, notes: String) {
    world.wait_review_sky(BROWSER_POLLS).await;
    let browser = world.browser();
    browser.click("details.target-details > summary").await;
    browser.type_text("#notes", &notes).await;
}

#[then(expr = "the browser's review page still holds the notes {string}")]
async fn browser_review_holds_notes(world: &mut UiWorld, notes: String) {
    assert_eq!(
        world.browser().prop_of("#notes", "value").await.as_deref(),
        Some(notes.as_str()),
        "the review page's notes in the browser"
    );
}

#[when("I press Save as a new target in the browser")]
async fn save_as_new_in_browser(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_present("#framing-banner button.framing-new", BROWSER_POLLS)
            .await,
        "the framing banner never offered Save as a new target in the browser"
    );
    browser.click("#framing-banner button.framing-new").await;
}

#[then("the browser's review page carries no banner")]
async fn browser_review_carries_no_banner(world: &mut UiWorld) {
    let browser = world.browser();
    assert!(
        browser
            .wait_present(&format!("{REVIEW_ACTIONS} button"), BROWSER_POLLS)
            .await,
        "no review page in the browser"
    );
    assert!(
        browser.wait_absent("#targets-page .banner", 1).await,
        "the review page carries a banner in the browser"
    );
}
