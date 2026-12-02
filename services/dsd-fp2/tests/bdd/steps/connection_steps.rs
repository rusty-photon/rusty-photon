//! Step definitions for `connection_lifecycle.feature`.

use ascom_alpaca::ASCOMErrorCode;
use cucumber::{given, then, when};

use crate::world::{calibrator_status_from_str, cover_status_from_str, Fp2World};

#[given("a running FP2 service")]
async fn running_fp2_service(world: &mut Fp2World) {
    world.start().await;
}

#[given("a running FP2 service whose panel is unpowered")]
async fn running_fp2_service_unpowered(world: &mut Fp2World) {
    world.start_switched(false).await;
}

#[given("a running FP2 service whose panel is powered from a switched output")]
async fn running_fp2_service_switched(world: &mut Fp2World) {
    world.start_switched(true).await;
}

#[given("a connected FP2 device")]
async fn connected_fp2_device(world: &mut Fp2World) {
    world.start().await;
    world.device().set_connected(true).await.unwrap();
}

#[when("the device is connected")]
async fn connect(world: &mut Fp2World) {
    world.device().set_connected(true).await.unwrap();
}

#[when("the device is connected and the call is captured")]
async fn connect_capture(world: &mut Fp2World) {
    world.last_error = world.device().set_connected(true).await.err();
}

#[when("the panel is powered")]
async fn power_panel(world: &mut Fp2World) {
    world.power_panel();
}

#[when("the panel loses its power")]
async fn cut_panel_power(world: &mut Fp2World) {
    world.cut_panel_power();
}

#[when("the device is disconnected")]
async fn disconnect(world: &mut Fp2World) {
    world.device().set_connected(false).await.unwrap();
}

#[then(regex = r"^the call should fail with a not-connected error naming the port (\S+)$")]
async fn assert_call_failed_not_connected_naming(world: &mut Fp2World, port: String) {
    let err = world
        .last_error
        .take()
        .expect("expected an error from the call");
    assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED, "{err}");
    assert!(
        err.message.contains(&port),
        "the error does not name the port {port}: {err}"
    );
}

#[then("the device should report connected")]
async fn assert_connected(world: &mut Fp2World) {
    assert!(
        world.device().connected().await.unwrap(),
        "expected connected, got disconnected"
    );
}

#[then("the device should report disconnected")]
async fn assert_disconnected(world: &mut Fp2World) {
    assert!(
        !world.device().connected().await.unwrap(),
        "expected disconnected, got connected"
    );
}

#[then(regex = r"^the device should eventually report (connected|disconnected)$")]
async fn assert_eventually_connected(world: &mut Fp2World, expected: String) {
    let expected = expected == "connected";
    world.wait_for_connected(expected).await;
}

#[then(regex = r"^cover_state should be (\w+)$")]
async fn assert_cover_state(world: &mut Fp2World, expected: String) {
    let actual = world.device().cover_state().await.unwrap();
    assert_eq!(actual, cover_status_from_str(&expected));
}

#[then(regex = r"^calibrator_state should be (\w+)$")]
async fn assert_calibrator_state(world: &mut Fp2World, expected: String) {
    let actual = world.device().calibrator_state().await.unwrap();
    assert_eq!(actual, calibrator_status_from_str(&expected));
}

#[then(regex = r"^cover_state should eventually be (\w+)$")]
async fn assert_eventually_cover_state(world: &mut Fp2World, expected: String) {
    world
        .wait_for_cover_state(cover_status_from_str(&expected))
        .await;
}

#[then(regex = r"^calibrator_state should eventually be (\w+)$")]
async fn assert_eventually_calibrator_state(world: &mut Fp2World, expected: String) {
    world
        .wait_for_calibrator_state(calibrator_status_from_str(&expected))
        .await;
}
