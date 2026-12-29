//! BDD step definitions for time goals and the cameras' dark exposures
//! (`target_store_time_goals.feature`, rp.md § Goal forms and § Dark
//! exposures).

use cucumber::given;
use serde_json::Value;

use crate::steps::target_store_crud_steps::{start_target_store_rp, write_target_store_config};
use crate::world::RpWorld;

/// Two imaging trains of one camera each, which nothing answers for, with
/// their `dark_exposures` configured; a blank list leaves its camera
/// without a ladder.
#[given(
    expr = "rp is running with a target store and imaging cameras whose dark exposures are {string} and {string}"
)]
async fn rp_with_dark_exposures(world: &mut RpWorld, first: String, second: String) {
    write_target_store_config(world, None);
    let path = world
        .config_rest_path
        .clone()
        .expect("the target-store config was written");
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read rp config"))
            .expect("parse rp config");
    let camera = |id: &str, exposures: &str| {
        let mut camera = serde_json::json!({
            "id": id,
            "alpaca_url": "http://127.0.0.1:1",
            "device_number": 0
        });
        if !exposures.is_empty() {
            camera["dark_exposures"] = exposures.split(',').map(str::trim).collect();
        }
        camera
    };
    config["equipment"]["cameras"] =
        serde_json::json!([camera("main-cam", &first), camera("wide-cam", &second)]);
    config["equipment"]["optical_trains"] = serde_json::json!([
        { "id": "main", "devices": ["main-cam"] },
        { "id": "wide", "devices": ["wide-cam"] }
    ]);
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&config).expect("serialize rp config"),
    )
    .expect("write rp config");
    start_target_store_rp(world).await;
}
