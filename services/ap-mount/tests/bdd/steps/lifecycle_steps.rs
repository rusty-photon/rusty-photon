//! The service's life: its configuration and state record, its start,
//! reload and restart, a client's connect, the link and the controller's
//! power, and the five events of the tenet-3 matrix.

use std::time::Duration;

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::{json, Value};
use tokio::time::sleep;

use bdd_infra::setup_pages;

use crate::world::{json_value, set_path, ApMountWorld};

#[given(expr = "the configuration sets {string} to {string}")]
#[when(expr = "the configuration sets {string} to {string}")]
fn configuration_sets(world: &mut ApMountWorld, path: String, value: String) {
    set_path(world.config_mut(), &path, json_value(&value));
}

/// A value too shaped for a quoted string, a table of the guard's among
/// them: the docstring is JSON.
#[given(expr = "the configuration sets {string} to:")]
fn configuration_sets_to_docstring(world: &mut ApMountWorld, path: String, step: &Step) {
    let text = step.docstring.as_ref().expect("a docstring");
    let value: Value = serde_json::from_str(text).expect("the docstring is JSON");
    set_path(world.config_mut(), &path, value);
}

#[given("the state record holds:")]
fn state_record_holds(world: &mut ApMountWorld, step: &Step) {
    let text = step.docstring.as_ref().expect("a docstring");
    world.state_record = Some(serde_json::from_str(text).expect("the record is JSON"));
}

#[given("a running ap-mount service")]
async fn running_service(world: &mut ApMountWorld) {
    world.ensure_running().await;
}

#[when("the service starts")]
async fn service_starts(world: &mut ApMountWorld) {
    world.mark = 0;
    world.start_service().await;
}

#[when("the service starts and fails")]
async fn service_starts_and_fails(world: &mut ApMountWorld) {
    world.try_start_service().await;
}

#[then(expr = "the start fails, naming {string}")]
fn start_fails_naming(world: &mut ApMountWorld, named: String) {
    let failure = world
        .start_failure
        .as_ref()
        .expect("the service started, where the scenario expects it to fail");
    assert!(
        failure.contains(&named),
        "the start's failure does not name {named:?}: {failure}"
    );
}

#[given("a client is connected")]
#[when("a client is connected")]
#[when("a client connects")]
async fn client_connects(world: &mut ApMountWorld) {
    world.ensure_running().await;
    let result = world.mount().set_connected(true).await;
    world.record(result);
}

#[when("a client disconnects")]
async fn client_disconnects(world: &mut ApMountWorld) {
    let result = world.mount().set_connected(false).await;
    world.record(result);
}

/// The link drops, and the step returns once the driver has seen it
/// (`ApMountWorld::wait_until_outage_seen`).
#[given("the link drops")]
#[when("the link drops")]
async fn link_drops(world: &mut ApMountWorld) {
    world.put_state(&json!({"link": "dropped"})).await;
    world.wait_until_outage_seen().await;
}

#[given("the link comes back")]
#[when("the link comes back")]
async fn link_comes_back(world: &mut ApMountWorld) {
    let before = world.last_connection().await;
    world.put_state(&json!({"link": "up"})).await;
    world.wait_for_handshake_after(before).await;
}

/// The link comes up on a transport no start has published: nothing
/// reconnects to it, so the step waits for no handshake.
#[when("the controller becomes reachable")]
async fn controller_becomes_reachable(world: &mut ApMountWorld) {
    world.put_state(&json!({"link": "up"})).await;
}

#[when("the link drops and comes back")]
async fn link_drops_and_comes_back(world: &mut ApMountWorld) {
    link_drops(world).await;
    // An outage the driver sees: its conduit closes and a read in it fails.
    sleep(Duration::from_secs(1)).await;
    link_comes_back(world).await;
}

#[given("the controller's power is cut")]
#[when("the controller's power is cut")]
async fn power_cut(world: &mut ApMountWorld) {
    world.put_state(&json!({"power": "cut"})).await;
}

#[given("the controller's power comes back")]
#[when("the controller's power comes back")]
async fn power_back(world: &mut ApMountWorld) {
    let before = world.last_connection().await;
    world.put_state(&json!({"power": "on"})).await;
    world.wait_for_handshake_after(before).await;
}

/// `value`'s leaves as the controls a page's form sends for them: each
/// under its dotted path from `prefix`, a string as itself, a number as its
/// JSON, and a boolean as a checkbox, which a form sends ticked as `on`
/// and leaves out unticked.
fn form_fields(prefix: &str, value: &Value, out: &mut Vec<(String, Option<String>)>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                form_fields(&format!("{prefix}.{key}"), child, out);
            }
        }
        Value::String(text) => out.push((prefix.to_owned(), Some(text.clone()))),
        Value::Bool(true) => out.push((prefix.to_owned(), Some("on".to_owned()))),
        Value::Bool(false) => out.push((prefix.to_owned(), None)),
        other => out.push((prefix.to_owned(), Some(other.to_string()))),
    }
}

/// Submits the setup page at `path` as its own form would, with `fields`
/// set (a `None` unticks a box), and waits for the reload the save makes:
/// a new connection's handshake, read through the new server once it has
/// announced its port, whose client then replaces the one built for the
/// old port.
async fn save(world: &mut ApMountWorld, path: &str, fields: Vec<(String, Option<String>)>) {
    let before = world.last_connection().await;
    setup_pages::submit_with(&mut world.setup_pages, path, None, move |_, controls| {
        for (name, value) in fields {
            controls.retain(|(k, _)| *k != name);
            if let Some(value) = value {
                controls.push((name, value));
            }
        }
    })
    .await;
    assert_eq!(
        world.setup_pages.last_status,
        Some(200),
        "the save to {path} was refused:\n{}",
        world.setup_pages.last_body
    );
    world.wait_for_handshake_after(before).await;
    world.follow_port().await;
}

/// The two descriptions a reload alternates between, so each save changes
/// a field no scenario sets and the service reloads whatever else it holds.
const DESCRIPTIONS: [&str; 2] = [
    "Astro-Physics GTO mount (GTOCP4/5/6)",
    "Astro-Physics GTO mount (GTOCP4/5/6), reloaded",
];

/// A setup-page save that reloads the service in process, carrying the
/// scenario's whole configuration: the `transport` section through the
/// server page where it differs from what the service loaded, then the
/// `mount` section through the mount's page, each submitted as the page's
/// own form would send it, the description alternated so the save always
/// changes a field. The simulator lives as long as the process, so each
/// reload's new transport opens a new connection to the same controller,
/// and the step returns once that connection has carried its handshake.
pub async fn reload(world: &mut ApMountWorld) {
    let config = world
        .config
        .clone()
        .unwrap_or_else(crate::world::default_config);
    let applied = world
        .applied_config
        .clone()
        .unwrap_or_else(crate::world::default_config);
    if config["transport"] != applied["transport"] {
        let mut fields = Vec::new();
        let kind = config["transport"]["kind"]
            .as_str()
            .unwrap_or("tcp")
            .to_owned();
        if let Value::Object(map) = &config["transport"] {
            for (key, value) in map.iter().filter(|(k, _)| *k != "kind") {
                form_fields(&format!("transport:{kind}.{key}"), value, &mut fields);
            }
        }
        fields.push(("transport.kind".to_owned(), Some(kind)));
        save(world, "/setup", fields).await;
    }
    let description = if applied["mount"]["description"] == json!(DESCRIPTIONS[1]) {
        DESCRIPTIONS[0]
    } else {
        DESCRIPTIONS[1]
    };
    set_path(world.config_mut(), "mount.description", json!(description));
    let mount = world.config.clone().unwrap_or_default()["mount"].clone();
    let mut fields = Vec::new();
    form_fields("mount", &mount, &mut fields);
    save(world, "/setup/v1/telescope/0/setup", fields).await;
    world.applied_config.clone_from(&world.config);
}

/// The reload a save made since the note has opened its new connection and
/// carried the handshake, read through the new server, whose port the
/// client then follows.
#[then("the reload has carried its handshake")]
async fn reload_carried_handshake(world: &mut ApMountWorld) {
    world
        .wait_for_handshake_after(world.connection_at_note)
        .await;
    world.follow_port().await;
}

#[given("a setup-page save reloads the service")]
#[when("a setup-page save reloads the service")]
async fn setup_page_save_reloads(world: &mut ApMountWorld) {
    world.ensure_running().await;
    reload(world).await;
}

#[given("the service restarts")]
#[when("the service restarts")]
async fn service_restarts(world: &mut ApMountWorld) {
    world.stop_service().await;
    world.start_service().await;
}

/// One of the tenet-3 matrix's five events, in the state already seeded.
///
/// A start, and a connect after a failed start, judge the whole log: the
/// service is started (for the second, with the link down, so the start at
/// startup sends nothing and the connect runs it once the link is up), and
/// the window runs to two of the poll's ticks after the start or the
/// connect.
///
/// For a connect, a reconnect or a reload the service is started first,
/// and the note is taken only once its start is behind it: the service
/// serves Telescope 0 only after its handshake and its start's own work
/// (`docs/services/ap-mount.md` § Start), and the poll's first tick after
/// that is in the log. The window the cell judges then runs to two of the
/// poll's ticks after the event, counted in the log, not timed.
///
/// The start's own stops (`:Q#` for a move, `:RT9#` for an uninitialized
/// controller's tracking) have changed the state by the note, so a
/// reconnect and a reload put the matrix state back with a state patch
/// before the event meets it: a reconnect while the link is down, so that
/// the new connection's handshake and the poll's first tick on it are the
/// first to see it, and a reload after the note, so that the old poll's
/// stop, should it come first, still falls in the window. A connect's cell
/// is nothing, whatever the start sent before it, so the connect meets the
/// state the start left.
#[when(expr = "the event {string} happens")]
async fn event_happens(world: &mut ApMountWorld, event: String) {
    if event == "start" {
        world.mark = 0;
        world.parked_at_event = world.seed.get("mount") == Some(&json!("parked"));
        world.start_service().await;
        let served = world.log_len().await;
        world.wait_for_ticks_after(served, 2).await;
        return;
    }
    if event == "connect after a failed start" {
        // The start at boot finds the link down and sends nothing; the
        // connect then runs the start, its own work included.
        world.mark = 0;
        world.parked_at_event = world.seed.get("mount") == Some(&json!("parked"));
        world.seed(&json!({"link": "dropped"}));
        world.start_service().await;
        world.put_state(&json!({"link": "up"})).await;
        world.mount().set_connected(true).await.expect("connect");
        let after = world.log_len().await;
        world.wait_for_ticks_after(after, 2).await;
        return;
    }
    world.start_service().await;
    let served = world.log_len().await;
    world.wait_for_ticks_after(served, 1).await;
    world.note().await;
    let matrix_state = Value::Object(world.seed.clone());
    match event.as_str() {
        "connect" => {
            world.mount().set_connected(true).await.expect("connect");
        }
        "reconnect" => {
            link_drops(world).await;
            // An outage the driver sees: its conduit closes and a read in
            // it fails.
            sleep(Duration::from_secs(1)).await;
            world.put_state(&matrix_state).await;
            link_comes_back(world).await;
        }
        "reload" => {
            world.put_state(&matrix_state).await;
            reload(world).await;
        }
        other => panic!("no event named {other:?}"),
    }
    let after = world.log_len().await;
    world.wait_for_ticks_after(after, 2).await;
}
