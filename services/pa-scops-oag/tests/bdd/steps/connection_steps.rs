//! Step definitions for `connection_lifecycle.feature`

use crate::world::ScopsWorld;
use cucumber::{given, then, when};

#[given("a running focuser service")]
async fn running_focuser_service(world: &mut ScopsWorld) {
    world.start_focuser().await;
}

#[given("a running focuser service whose Scops OAG is unpowered")]
async fn running_focuser_service_whose_scops_oag_is_unpowered(world: &mut ScopsWorld) {
    world.start_focuser_unpowered().await;
}

#[when("I connect the device")]
async fn connect_device(world: &mut ScopsWorld) {
    world.focuser().set_connected(true).await.unwrap();
}

#[when("I try to connect the device")]
async fn try_connect_device(world: &mut ScopsWorld) {
    match world.focuser().set_connected(true).await {
        Ok(()) => {
            world.last_error = None;
            world.last_error_code = None;
        }
        Err(e) => {
            world.last_error = Some(e.to_string());
            world.last_error_code = Some(e.code.raw());
        }
    }
}

#[when("the Scops OAG is powered")]
fn the_scops_oag_is_powered(world: &mut ScopsWorld) {
    world.power_focuser();
}

#[when("I disconnect the device")]
async fn disconnect_device(world: &mut ScopsWorld) {
    world.focuser().set_connected(false).await.unwrap();
}

#[then("the device should be disconnected")]
async fn device_should_be_disconnected(world: &mut ScopsWorld) {
    assert!(!world.focuser().connected().await.unwrap());
}

#[then("the device should be connected")]
async fn device_should_be_connected(world: &mut ScopsWorld) {
    assert!(world.focuser().connected().await.unwrap());
}

#[then(expr = "the error message should contain {string}")]
fn error_message_should_contain(world: &mut ScopsWorld, expected: String) {
    let message = world
        .last_error
        .as_deref()
        .expect("expected an error but none occurred");
    assert!(
        message.contains(&expected),
        "expected the error message to contain {expected:?}, got: {message}"
    );
}
