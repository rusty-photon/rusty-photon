//! BDD step definitions for Moon avoidance by the published sky model
//! (`planner_moon_model.feature`, rp.md § Moon Avoidance, The model form)
//! and for the haze hold (`planner_haze_hold.feature`, Tonight's sky).
//!
//! rp boots the lightweight target-store way, over a camera nothing answers
//! for: what the lookups need of a camera is its `unique_id`, which rp takes
//! from the configured pin until a session reads one.

use cucumber::gherkin::Step;
use cucumber::{given, when};
use serde_json::{json, Value};

use crate::steps::target_store_crud_steps::{start_target_store_rp, write_target_store_config};
use crate::steps::tool_steps::ensure_mcp_client;
use crate::world::RpWorld;

/// The camera's pinned `unique_id`, which the publications name.
const CAMERA: &str = "rig-camera";

/// The planner features' own site.
const SITE: (f64, f64) = (51.0786, -0.2944);

/// Names every camera setting, so a goal may name its readout mode.
const PATTERN: &str =
    "{target}_{filter}_{binning}_{readout_mode}_{gain}_{offset}_{frame_number}_{exposure_duration}_fpos_{filter_position}_{sensor_temp}";

const FITTED_AT: &str = "2026-01-02T10:00:00Z";

/// The published bias and conversion gain of that mode.
const BIAS_ADU: f64 = 487.3;
const GAIN_E_PER_ADU: f64 = 0.337;

/// The one camera mode the publications hold.
fn in_the_mode(mut entry: Value) -> Value {
    for (field, value) in [
        ("unique_id", json!(CAMERA)),
        ("readout_mode", json!("High Gain")),
        ("gain", json!(56)),
        ("offset", json!(30)),
        ("binning", json!("1x1")),
    ] {
        entry[field] = value;
    }
    entry
}

/// rp with a site, a wheel of Luminance, Red and Ha, and the imaging train
/// `main` over the camera, holding goals to the scenario's Moon rules.
#[given("rp is running with a rig whose camera an exposure model can describe")]
async fn rp_with_describable_rig(world: &mut RpWorld) {
    start_rig(world, false).await;
}

/// The same rig with a second imaging train, `wide`, whose camera no
/// publication names.
#[given("rp is running with a rig of two cameras, one of which an exposure model can describe")]
async fn rp_with_two_cameras(world: &mut RpWorld) {
    start_rig(world, true).await;
}

async fn start_rig(world: &mut RpWorld, second_camera: bool) {
    world.file_naming_pattern = Some(PATTERN.to_string());
    let slots = ["Luminance", "Red", "Ha"].map(str::to_string).to_vec();
    write_target_store_config(world, Some(slots));
    let path = world
        .config_rest_path
        .clone()
        .expect("the target-store config was written");
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read rp config"))
            .expect("parse rp config");
    config["equipment"]["cameras"] = json!([{
        "id": "main-cam", "alpaca_url": "http://127.0.0.1:1", "device_number": 0,
        "unique_id": CAMERA,
        "sensor_width_px": 9576, "sensor_height_px": 6384,
        "pixel_size_x_um": 3.76, "pixel_size_y_um": 3.76,
        "max_bin_x": 4, "max_bin_y": 4
    }]);
    config["equipment"]["optical_trains"] = json!([{
        "id": "main", "focal_length_mm": 530.0, "devices": ["main-fw", "main-cam"]
    }]);
    if second_camera {
        for (list, entry) in [
            (
                "cameras",
                json!({ "id": "wide-cam", "alpaca_url": "http://127.0.0.1:1", "device_number": 0 }),
            ),
            (
                "optical_trains",
                json!({ "id": "wide", "focal_length_mm": 200.0, "devices": ["wide-cam"] }),
            ),
        ] {
            config["equipment"][list]
                .as_array_mut()
                .expect("a list of equipment")
                .push(entry);
        }
    }
    config["site"] = json!({ "latitude_degrees": SITE.0, "longitude_degrees": SITE.1 });
    if let Some(moon) = &world.planner_moon_avoidance {
        config["planner"] = json!({ "moon_avoidance": moon });
    }
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&config).expect("serialize rp config"),
    )
    .expect("write rp config");
    start_target_store_rp(world).await;
}

/// A target's own dark level, which the publication of the sky after it
/// holds.
#[given(expr = "the target {string} has the published dark level {float} in {string}")]
fn own_dark_level(world: &mut RpWorld, target: String, rate: f64, filter: String) {
    world.target_dark_levels.push(in_the_mode(json!({
        "target": target, "filter": filter, "rate_e_per_s": rate, "frames": 41
    })));
}

/// Publish the camera's one mode and the sky of the table's filters; a
/// blank scale is a filter too few moonlit frames fix one for.
#[given("the rig's camera has this published sky:")]
async fn published_sky(world: &mut RpWorld, step: &Step) {
    let table = step.table.as_ref().expect("a table of filters");
    let number = |text: &str| -> f64 {
        text.parse()
            .unwrap_or_else(|e| panic!("{text:?} is not a number: {e}"))
    };
    let mut filters = Vec::new();
    let mut typical = Vec::new();
    for row in table.rows.iter().skip(1) {
        let [filter, scale, rate] = row.as_slice() else {
            panic!("a row names a filter, its scale and its typical dark level: {row:?}");
        };
        filters.push(json!({
            "unique_id": CAMERA, "filter": filter,
            "scale_e_per_s_per_nl": (!scale.is_empty()).then(|| number(scale)),
            "extinction_mag_per_airmass": 0.061, "airmass_term": 0.37,
            "frames": 380, "moonlit_frames": 189, "fitted_at": FITTED_AT
        }));
        typical.push(in_the_mode(json!({
            "filter": filter, "rate_e_per_s": number(rate), "targets": 6
        })));
    }
    let document = json!({
        "fitted_at": FITTED_AT,
        "camera_modes": [in_the_mode(json!({
            "driver_version": "0.1.0", "bias_adu": BIAS_ADU,
            "conversion_gain_e_per_adu": GAIN_E_PER_ADU, "read_noise_e": 1.3,
            "usable_well_e": 21900.0, "measured_at": FITTED_AT
        }))],
        "sky_filters": filters,
        "typical_dark_levels": typical,
        "target_dark_levels": world.target_dark_levels
    });
    ensure_mcp_client(world).await;
    world
        .mcp()
        .call_tool("publish_exposure_model", document)
        .await
        .unwrap_or_else(|e| panic!("publish_exposure_model failed: {e}"));
}

#[given(expr = "rp's planner has a haze hold of {string}")]
fn haze_hold(world: &mut RpWorld, hold: String) {
    world
        .planner_moon_avoidance
        .get_or_insert_with(|| json!({}))["haze_hold"] = json!(hold);
}

/// Frames in the publications' camera mode, each with the background a sky
/// of `sky_e_per_s` leaves in 300 s. The FITS files are empty: the planner
/// reads the names and the documents beside them.
#[given(expr = "rp took these 300 s Red frames in the night of {string}:")]
fn frames_taken(world: &mut RpWorld, step: &Step, night: String) {
    let data = world.data_directory();
    let table = step.table.as_ref().expect("a table of frames");
    for (number, row) in table.rows.iter().enumerate().skip(1) {
        let [target, started, sky] = row.as_slice() else {
            panic!("a row names a target, a start and a sky: {row:?}");
        };
        let sky: f64 = sky.parse().expect("sky_e_per_s is a number");
        let directory = data.join(target).join(&night).join("Light");
        std::fs::create_dir_all(&directory).expect("create the frames' directory");
        let frame = directory.join(format!(
            "{target}_Red_1x1_HighGain_56_30_{number:04}_5m_fpos_1_-10C_{number:08x}.fits"
        ));
        std::fs::write(&frame, b"").expect("write the frame");
        let document = json!({
            "exposure_started_at": started, "duration": "5m", "frame_type": "Light",
            "camera_id": "main-cam", "train_id": "main", "filter": "Red",
            "binning": "1x1", "readout_mode": 1, "readout_mode_name": "High Gain",
            "gain": 56, "offset": 30, "target": { "slug": target },
            "sections": { "image_analysis": {
                "background_mean": sky.mul_add(300.0 / GAIN_E_PER_ADU, BIAS_ADU)
            } }
        });
        std::fs::write(frame.with_extension("json"), document.to_string())
            .expect("write the frame's document");
    }
}

/// Stop rp and start it on the same config, data directory and store. The
/// client goes first: its open stream would hold up rp's shutdown.
#[when("rp is restarted over the same rig")]
async fn restart_over_the_same_rig(world: &mut RpWorld) {
    world.mcp_client = None;
    if let Some(mut handle) = world.rp.take() {
        handle.stop().await;
    }
    start_target_store_rp(world).await;
    ensure_mcp_client(world).await;
}
