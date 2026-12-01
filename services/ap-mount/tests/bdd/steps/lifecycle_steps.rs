//! The service's life: its configuration and state record, its start,
//! reload and restart, a client's connect, the link and the controller's
//! power, and the four events of the tenet-3 matrix.

use std::time::Duration;

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
use serde_json::json;
use tokio::time::sleep;

use crate::world::{json_value, set_path, ApMountWorld, POLLING_INTERVAL};

#[given(expr = "the configuration sets {string} to {string}")]
#[when(expr = "the configuration sets {string} to {string}")]
fn configuration_sets(world: &mut ApMountWorld, path: String, value: String) {
    set_path(world.config_mut(), &path, json_value(&value));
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

#[given("the link drops")]
#[when("the link drops")]
async fn link_drops(world: &mut ApMountWorld) {
    world.put_state(&json!({"link": "dropped"})).await;
}

#[given("the link comes back")]
#[when("the link comes back")]
async fn link_comes_back(world: &mut ApMountWorld) {
    let before = world.last_connection().await;
    world.put_state(&json!({"link": "up"})).await;
    world.wait_for_handshake_after(before).await;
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

/// A setup-page save that changes a field: the in-process reload. The
/// simulator lives as long as the process, so the reload's new transport
/// opens a new connection to the same controller.
pub async fn reload(world: &mut ApMountWorld) {
    let config = world
        .config
        .clone()
        .unwrap_or_else(crate::world::default_config);
    let settle = if config["mount"]["settle_after_slew"] == json!("1s") {
        "2s"
    } else {
        "1s"
    };
    let response = reqwest::Client::new()
        .post(format!("{}/setup/v1/telescope/0/setup", world.base_url()))
        .header("Origin", world.base_url())
        .form(&[("mount.settle_after_slew", settle)])
        .send()
        .await
        .expect("POST the mount's setup page");
    assert!(
        response.status().is_success() || response.status().is_redirection(),
        "the save answered {}",
        response.status()
    );
    set_path(world.config_mut(), "mount.settle_after_slew", json!(settle));
    sleep(POLLING_INTERVAL * 4).await;
}

#[given("a setup-page save reloads the service")]
#[when("a setup-page save reloads the service")]
async fn setup_page_save_reloads(world: &mut ApMountWorld) {
    world.ensure_running().await;
    reload(world).await;
}

#[when("the service restarts")]
async fn service_restarts(world: &mut ApMountWorld) {
    world.stop_service().await;
    world.start_service().await;
}

/// One of the tenet-3 matrix's four events, in the state already seeded.
/// The note is taken just before the event, so the frames after it are
/// the event's and the poll's.
#[when(expr = "the event {string} happens")]
async fn event_happens(world: &mut ApMountWorld, event: String) {
    if event == "start" {
        world.mark = 0;
        world.parked_at_event = world.seed.get("mount") == Some(&json!("parked"));
        world.start_service().await;
        sleep(POLLING_INTERVAL * 2).await;
        return;
    }
    world.start_service().await;
    sleep(POLLING_INTERVAL * 2).await;
    world.parked_at_event = world.state().await["parked"] == json!(true);
    world.note().await;
    match event.as_str() {
        "connect" => {
            world.mount().set_connected(true).await.expect("connect");
        }
        "reconnect" => link_drops_and_comes_back(world).await,
        "reload" => reload(world).await,
        other => panic!("no event named {other:?}"),
    }
    sleep(POLLING_INTERVAL * 2).await;
}
