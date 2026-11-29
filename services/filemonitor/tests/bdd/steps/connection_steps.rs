use crate::world::FilemonitorWorld;
use cucumber::{given, then, when};
use std::path::PathBuf;
use std::time::Duration;

/// How long the background connect may take once the pipe has delivered:
/// a bound on an answer that never comes, not an expected duration.
const CONNECT_BUDGET: Duration = Duration::from_secs(10);

#[given(expr = "a monitoring file containing {string}")]
fn monitoring_file_containing(world: &mut FilemonitorWorld, content: String) {
    world.create_temp_file(&content);
}

#[cfg(unix)]
#[given("a monitoring pipe")]
async fn monitoring_pipe(world: &mut FilemonitorWorld) {
    world.create_temp_pipe().await;
}

#[given("filemonitor is running")]
async fn filemonitor_running(world: &mut FilemonitorWorld) {
    world.start_filemonitor().await;
}

#[given(expr = "filemonitor is running and monitoring {string}")]
async fn filemonitor_running_monitoring(world: &mut FilemonitorWorld, path: String) {
    world.temp_file_path = Some(PathBuf::from(path));
    world.start_filemonitor().await;
}

#[when("I connect the device")]
async fn connect_device(world: &mut FilemonitorWorld) {
    world.monitor().set_connected(true).await.unwrap();
}

#[cfg(unix)]
#[when("a connect starts and its read waits on the pipe")]
async fn connect_starts_and_waits(world: &mut FilemonitorWorld) {
    let monitor = std::sync::Arc::clone(world.monitor());
    world.connecting = Some(tokio::spawn(async move {
        monitor.set_connected(true).await.map_err(|e| e.to_string())
    }));
    world.hold_pipe_once_read().await;
}

#[cfg(unix)]
#[when(expr = "the pipe delivers {string}")]
fn pipe_delivers(world: &mut FilemonitorWorld, content: String) {
    world.deliver_to_pipe(&content);
}

#[when("I disconnect the device")]
async fn disconnect_device(world: &mut FilemonitorWorld) {
    world.monitor().set_connected(false).await.unwrap();
}

#[when("I try to connect the device")]
async fn try_connect_device(world: &mut FilemonitorWorld) {
    match world.monitor().set_connected(true).await {
        Ok(()) => world.last_error = None,
        Err(e) => world.last_error = Some(e.to_string()),
    }
}

#[then("the device should be disconnected")]
async fn device_should_be_disconnected(world: &mut FilemonitorWorld) {
    let connected = world.monitor().connected().await.unwrap();
    assert!(!connected, "expected disconnected but device is connected");
}

#[then("the device should be connected")]
async fn device_should_be_connected(world: &mut FilemonitorWorld) {
    let connected = world.monitor().connected().await.unwrap();
    assert!(connected, "expected connected but device is disconnected");
}

#[then("connecting should fail with an error")]
fn connecting_should_fail(world: &mut FilemonitorWorld) {
    assert!(
        world.last_error.is_some(),
        "expected a connection error but none occurred"
    );
}

#[then(expr = "the device should report disconnected within {int} seconds")]
async fn device_reports_disconnected_within(world: &mut FilemonitorWorld, seconds: u64) {
    let budget = Duration::from_secs(seconds);
    let connected = tokio::time::timeout(budget, world.monitor().connected())
        .await
        .unwrap_or_else(|_| panic!("connected got no answer within {budget:?}"))
        .unwrap();
    assert!(!connected, "expected disconnected but device is connected");
}

#[then("the connect should succeed")]
async fn connect_should_succeed(world: &mut FilemonitorWorld) {
    let connecting = world.connecting.take().expect("no connect was started");
    tokio::time::timeout(CONNECT_BUDGET, connecting)
        .await
        .unwrap_or_else(|_| panic!("the connect did not return within {CONNECT_BUDGET:?}"))
        .expect("the connect task panicked")
        .unwrap();
}
