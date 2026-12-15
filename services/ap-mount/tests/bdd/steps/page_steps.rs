//! The controller page, the state record and the service's log.

use std::time::Duration;

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::Value;
use tokio::time::sleep;

use crate::world::{json_value, ApMountWorld};

/// How long a step waits for a line the service has logged to come
/// through the service handle's stderr pipe and forwarding task, on a
/// runner that may be loaded.
const LOG_LINE_DEADLINE: Duration = Duration::from_secs(15);

/// The gap between two reads of the collected stderr while a step waits
/// on it.
const LOG_POLL_INTERVAL: Duration = Duration::from_millis(100);

fn form(step: &Step) -> Vec<(String, String)> {
    step.table.as_ref().map_or_else(Vec::new, |table| {
        table
            .rows
            .iter()
            .skip(1)
            .map(|r| (r[0].clone(), r[1].clone()))
            .collect()
    })
}

#[when("the operator opens the controller page")]
async fn operator_opens_page(world: &mut ApMountWorld) {
    world.get_page().await;
}

#[when(expr = "the operator runs {string} on the controller page")]
async fn operator_runs(world: &mut ApMountWorld, command: String) {
    world.post_page(&command, &[], None).await;
}

#[when(expr = "the operator runs {string} on the controller page with:")]
async fn operator_runs_with(world: &mut ApMountWorld, command: String, step: &Step) {
    world.post_page(&command, &form(step), None).await;
}

#[when(expr = "the operator runs {string} on the controller page from the origin {string}")]
async fn operator_runs_from(world: &mut ApMountWorld, command: String, origin: String) {
    world.post_page(&command, &[], Some(&origin)).await;
}

/// The setup page last opened links to the controller page.
#[then("the page links to the controller page")]
fn page_links_to_controller_page(world: &mut ApMountWorld) {
    let body = &world.setup_pages.last_body;
    assert!(
        bdd_infra::setup_pages::dom::hrefs(body, "a")
            .iter()
            .any(|h| h == "?controller"),
        "no link to the controller page:\n{body}"
    );
}

/// The initialization's source dropdown has no option marked selected, so
/// the placeholder shows.
#[then("the controller page selects no source")]
fn page_selects_no_source(world: &mut ApMountWorld) {
    let (_, body) = world.page.as_ref().expect("the page was not requested");
    let select = bdd_infra::setup_pages::dom::select(body, "source")
        .unwrap_or_else(|| panic!("no source dropdown:\n{body}"));
    assert_eq!(
        select.chosen.as_deref(),
        Some(""),
        "the dropdown offers {:?}",
        select.options
    );
}

#[when("the operator opens the page the redirect names")]
async fn operator_follows_redirect(world: &mut ApMountWorld) {
    world.follow_page_redirect().await;
}

#[then(expr = "the controller page does not show {string}")]
fn page_does_not_show(world: &mut ApMountWorld, text: String) {
    let (_, body) = world.page.as_ref().expect("the page was not requested");
    assert!(!body.contains(&text), "the page shows {text:?}");
}

#[then(expr = "the controller page answers {int}")]
fn page_answers(world: &mut ApMountWorld, status: u16) {
    let (got, body) = world.page.as_ref().expect("the page was not requested");
    assert_eq!(*got, status, "the page answered {got}: {body}");
}

#[then(expr = "the controller page shows {string}")]
fn page_shows(world: &mut ApMountWorld, text: String) {
    let (_, body) = world.page.as_ref().expect("the page was not requested");
    assert!(body.contains(&text), "the page does not show {text:?}");
}

/// The dotted `path` in the state record holds `value`, read once the file
/// holds what the driver's memory holds.
#[given(expr = "the state record holds {string} as {string}")]
#[then(expr = "the state record holds {string} as {string}")]
async fn state_record_holds_as(world: &mut ApMountWorld, path: String, value: String) {
    let record = world.read_state_record().await;
    let found = path
        .split('.')
        .fold(&record, |node, part| node.get(part).unwrap_or(&Value::Null));
    assert_eq!(*found, json_value(&value), "{path} in {record:#}");
}

/// For a value the poll writes, which no earlier record of the scenario
/// holds.
#[then(expr = "the state record comes to hold {string} as {string}")]
async fn state_record_comes_to_hold(world: &mut ApMountWorld, path: String, value: String) {
    world
        .wait_for_state_record(&path, &json_value(&value))
        .await;
}

/// A line the service logged at `level` naming `text`, from the stderr
/// the service handle collects; waits for the line to come through the
/// handle's pipe and forwarding task.
#[then(regex = r#"^the service log holds an? (\w+) line naming "(.*)"$"#)]
async fn log_holds(world: &mut ApMountWorld, level: String, text: String) {
    let service = world.service.as_ref().expect("the service was not started");
    let level = level.to_uppercase();
    let until = tokio::time::Instant::now() + LOG_LINE_DEADLINE;
    loop {
        if service
            .stderr_lines()
            .iter()
            .any(|l| l.contains(&level) && l.contains(&text))
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < until,
            "the service logged no {level} line naming {text:?} within {LOG_LINE_DEADLINE:?}"
        );
        sleep(LOG_POLL_INTERVAL).await;
    }
}

/// The setup page last opened draws `name` as file-only, with an entry
/// that shows `text`.
#[then(expr = "the page shows the file-only list {string} with an entry showing {string}")]
fn page_shows_file_only_list(world: &mut ApMountWorld, name: String, text: String) {
    let body = &world.setup_pages.last_body;
    let css = format!(r#"div.file-only[id="{name}"]"#);
    assert!(
        bdd_infra::setup_pages::dom::text_contains(body, &css, &text),
        "the page draws no file-only list {name:?} showing {text:?}"
    );
}
