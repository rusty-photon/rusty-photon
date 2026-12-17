//! Step definitions for `camera.feature`: `OmniSim`'s camera, connected and
//! disconnected by the harness as rp connects a roster camera, a camera
//! server that does not answer, and what `GET /api/status` reports of the
//! camera. The camera steps serve every feature.

use std::time::{Duration, Instant};

use bdd_infra::restart_relay::RestartRelay;
use cucumber::{given, then, when};
use serde_json::json;

use crate::world::PierCamWorld;

#[given("OmniSim's camera is connected")]
async fn camera_connected(world: &mut PierCamWorld) {
    world.ensure_omnisim().await;
    world.set_omnisim_camera_connected(true).await;
}

#[given("OmniSim's camera is not connected")]
async fn camera_not_connected(world: &mut PierCamWorld) {
    world.ensure_omnisim().await;
    world.set_omnisim_camera_connected(false).await;
}

#[when("OmniSim's camera is disconnected")]
async fn camera_disconnected(world: &mut PierCamWorld) {
    world.set_omnisim_camera_connected(false).await;
}

#[when("OmniSim's camera is connected again")]
async fn camera_reconnected(world: &mut PierCamWorld) {
    world.set_omnisim_camera_connected(true).await;
}

#[given("the camera's server does not answer")]
async fn camera_server_does_not_answer(world: &mut PierCamWorld) {
    world.camera_relay = Some(RestartRelay::start().await);
}

#[then(expr = "GET \\/api\\/status reports camera.connected {word}")]
async fn status_reports_connected(world: &mut PierCamWorld, connected: bool) {
    world
        .wait_for_status(&format!("camera.connected {connected}"), |body| {
            body["camera"]["connected"] == json!(connected)
        })
        .await;
}

#[then(expr = "OmniSim's camera reads Connected false for {int} seconds")]
async fn camera_stays_disconnected(world: &mut PierCamWorld, seconds: u64) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        assert_eq!(
            world.omnisim_camera_read("connected").await,
            Ok(json!(false)),
            "OmniSim's camera was connected"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[then("GET /api/status reports camera.unique_id as the UniqueID OmniSim lists for its camera 0")]
async fn status_reports_unique_id(world: &mut PierCamWorld) {
    let unique_id = world.omnisim_camera_unique_id().await;
    world
        .wait_for_status(&format!("camera.unique_id {unique_id:?}"), |body| {
            body["camera"]["unique_id"] == unique_id.as_str()
        })
        .await;
}
