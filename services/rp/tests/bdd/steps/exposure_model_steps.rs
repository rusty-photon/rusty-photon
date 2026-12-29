//! BDD step definitions for the published exposure model
//! (`exposure_model.feature`): publications for the simulator's camera,
//! whose identity the steps read through `get_camera_info`.

use cucumber::{then, when};
use serde_json::{json, Value};

use crate::steps::tool_steps::ensure_mcp_client;
use crate::world::RpWorld;

/// When the publications whose time the scenario does not say were fitted.
const FITTED_AT: &str = "2026-01-02T10:00:00Z";

/// The simulator camera's `(unique_id, driver_version)` as rp reports them.
async fn identity(world: &mut RpWorld) -> (String, String) {
    ensure_mcp_client(world).await;
    let info = world
        .mcp()
        .call_tool("get_camera_info", json!({ "camera_id": "main-cam" }))
        .await
        .unwrap_or_else(|e| panic!("get_camera_info failed: {e}"));
    identity_in(&info)
}

/// The identity a `get_camera_info` answer names.
fn identity_in(info: &Value) -> (String, String) {
    let text = |field: &str| {
        info[field]
            .as_str()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| panic!("get_camera_info names no {field}: {info}"))
            .to_owned()
    };
    (text("unique_id"), text("driver_version"))
}

/// Publish a document holding one mode of the camera.
async fn publish(world: &mut RpWorld, fitted_at: &str, unique_id: &str, driver_version: &str) {
    ensure_mcp_client(world).await;
    let document = json!({
        "fitted_at": fitted_at,
        "camera_modes": [{
            "unique_id": unique_id,
            "driver_version": driver_version,
            "readout_mode": "Default",
            "gain": null,
            "offset": null,
            "binning": "1x1",
            "bias_adu": 487.3,
            "conversion_gain_e_per_adu": 0.337,
            "read_noise_e": 1.3,
            "usable_well_e": 21900.0,
            "measured_at": "2026-01-02T09:30:00Z"
        }]
    });
    let result = world
        .mcp()
        .call_tool("publish_exposure_model", document)
        .await;
    world.last_tool_result = Some(result);
}

#[when(expr = "the exposure model fitted at {string} is published for the simulator's camera")]
async fn published_at(world: &mut RpWorld, fitted_at: String) {
    let (unique_id, driver_version) = identity(world).await;
    publish(world, &fitted_at, &unique_id, &driver_version).await;
}

#[when(expr = "the exposure model is published for a camera {string}")]
async fn published_for(world: &mut RpWorld, unique_id: String) {
    publish(world, FITTED_AT, &unique_id, "1.0").await;
}

#[when(
    expr = "the exposure model is published for the simulator's camera with driver version {string}"
)]
async fn published_with_driver(world: &mut RpWorld, driver_version: String) {
    let (unique_id, _) = identity(world).await;
    publish(world, FITTED_AT, &unique_id, &driver_version).await;
}

/// The sky of two filters, and in the second a typical dark level, one
/// target's, its highlight and another target's.
#[when(expr = "the sky of filters {string} and {string} is published for the simulator's camera")]
async fn sky_published(world: &mut RpWorld, first: String, second: String) {
    let (unique_id, _) = identity(world).await;
    let filter = |name: &str, scale: f64| {
        json!({
            "unique_id": unique_id, "filter": name, "scale_e_per_s_per_nl": scale,
            "extinction_mag_per_airmass": 0.061, "airmass_term": 0.37,
            "frames": 380, "moonlit_frames": 189, "fitted_at": FITTED_AT
        })
    };
    let level = |rest: Value| {
        let mut level = json!({
            "unique_id": unique_id, "filter": second, "readout_mode": "Default",
            "gain": null, "offset": null, "binning": "1x1"
        });
        for (field, value) in rest.as_object().expect("the fields of a level") {
            level[field] = value.clone();
        }
        level
    };
    let document = json!({
        "fitted_at": FITTED_AT,
        "sky_filters": [filter(&first, 0.04), filter(&second, 0.0002)],
        "typical_dark_levels": [level(json!({ "rate_e_per_s": 0.017, "targets": 6 }))],
        "target_dark_levels": [level(json!({
            "target": "vdb-34", "rate_e_per_s": 0.028, "frames": 41
        }))],
        "target_highlights": [
            level(json!({
                "target": "vdb-34", "peak_e_per_s": 0.4,
                "basis": "measured", "frames": 41, "at_least": false
            })),
            level(json!({ "target": "m31", "peak_e_per_s": 9.5, "basis": "catalogue" }))
        ]
    });
    let result = world
        .mcp()
        .call_tool("publish_exposure_model", document)
        .await;
    world.last_tool_result = Some(result);
}

#[then("the tool result names the simulator camera's unique_id and driver_version")]
fn result_names_the_identity(world: &mut RpWorld) {
    let info = world
        .last_tool_result
        .as_ref()
        .expect("no tool call was made in this scenario")
        .as_ref()
        .unwrap_or_else(|e| panic!("the tool call failed: {e}"));
    identity_in(info);
}
