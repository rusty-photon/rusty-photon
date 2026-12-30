//! BDD step definitions for Moon avoidance by the published sky model
//! (`planner_moon_model.feature`, rp.md § Moon Avoidance, The model form)
//! and for the haze hold (`planner_haze_hold.feature`, Tonight's sky), and
//! for the sub length the planner chooses (`planner_sub_length.feature`,
//! rp.md § The Sub Length).
//!
//! rp boots the lightweight target-store way, over a camera nothing answers
//! for: what the lookups need of a camera is its `unique_id`, which rp takes
//! from the configured pin until a session reads one.

use cucumber::gherkin::Step;
use cucumber::{given, then, when};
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
    start_rig(world, false, "").await;
}

/// The same rig with a second imaging train, `wide`, whose camera no
/// publication names.
#[given("rp is running with a rig of two cameras, one of which an exposure model can describe")]
async fn rp_with_two_cameras(world: &mut RpWorld) {
    start_rig(world, true, "").await;
}

/// The first rig, whose camera's `dark_exposures` are `ladder`'s, comma
/// separated.
#[given(expr = "rp is running with a rig whose described camera has darks of {string}")]
async fn rp_with_a_ladder(world: &mut RpWorld, ladder: String) {
    start_rig(world, false, &ladder).await;
}

async fn start_rig(world: &mut RpWorld, second_camera: bool, ladder: &str) {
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
    let rungs: Vec<&str> = ladder
        .split(',')
        .map(str::trim)
        .filter(|rung| !rung.is_empty())
        .collect();
    if !rungs.is_empty() {
        config["equipment"]["cameras"][0]["dark_exposures"] = json!(rungs);
    }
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

/// How bright the target is, which the publication of the sky after it
/// holds.
#[given(expr = "the target {string} has the published highlight {float} in {string}")]
fn own_highlight(world: &mut RpWorld, target: String, peak: f64, filter: String) {
    world.target_highlights.push(in_the_mode(json!({
        "target": target, "filter": filter, "peak_e_per_s": peak, "basis": "catalogue"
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
        "target_dark_levels": world.target_dark_levels,
        "target_highlights": world.target_highlights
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

/// Frames of 5 minutes, each with the background a sky of `sky_e_per_s`
/// leaves.
#[given(expr = "rp took these 300 s Red frames in the night of {string}:")]
fn frames_taken(world: &mut RpWorld, step: &Step, night: String) {
    let table = step.table.as_ref().expect("a table of frames");
    for (number, row) in table.rows.iter().enumerate().skip(1) {
        let [target, started, sky] = row.as_slice() else {
            panic!("a row names a target, a start and a sky: {row:?}");
        };
        FrameRow {
            target,
            started,
            exposure: "5m",
            sky,
            peak: "",
        }
        .write(world, &night, number);
    }
}

/// Frames with the background a sky of `sky_e_per_s` leaves, blank for one
/// not measured, and of a sized catalogue object whose brightest region
/// collects `peak_e_per_s`, 0 for one the frame does not show, blank for a
/// target of no catalogue object. A peak "with a full core" stands over
/// pixels past the usable well.
#[given(expr = "rp took these Red frames in the night of {string}:")]
fn frames_of_lengths_taken(world: &mut RpWorld, step: &Step, night: String) {
    let table = step.table.as_ref().expect("a table of frames");
    for (number, row) in table.rows.iter().enumerate().skip(1) {
        let [target, started, exposure, sky, peak] = row.as_slice() else {
            panic!("a row names a target, a start, an exposure, a sky and a peak: {row:?}");
        };
        FrameRow {
            target,
            started,
            exposure,
            sky,
            peak,
        }
        .write(world, &night, number);
    }
}

/// A frame of one of the tables, its figures as the table writes them.
struct FrameRow<'a> {
    target: &'a str,
    started: &'a str,
    exposure: &'a str,
    sky: &'a str,
    peak: &'a str,
}

impl FrameRow<'_> {
    /// Write the frame in the publications' camera mode, as rp leaves it. The
    /// FITS file is empty: the planner reads its name and the document beside
    /// it.
    fn write(&self, world: &RpWorld, night: &str, number: usize) {
        let Self {
            target,
            started,
            exposure,
            sky,
            peak,
        } = *self;
        let length = humantime::parse_duration(exposure).expect("an exposure");
        let adu = |e_per_s: &str| -> f64 {
            let rate: f64 = e_per_s.parse().expect("a rate in e⁻/s");
            rate * length.as_secs_f64() / GAIN_E_PER_ADU
        };
        let directory = world
            .data_directory()
            .join(target)
            .join(night)
            .join("Light");
        std::fs::create_dir_all(&directory).expect("create the frames' directory");
        let frame = directory.join(format!(
            "{target}_Red_1x1_HighGain_56_30_{number:04}_{exposure}_fpos_1_-10C_{number:08x}.fits"
        ));
        std::fs::write(&frame, b"").expect("write the frame");
        let mut document = json!({
            "exposure_started_at": started, "duration": exposure, "frame_type": "Light",
            "camera_id": "main-cam", "train_id": "main", "filter": "Red",
            "binning": "1x1", "readout_mode": 1, "readout_mode_name": "High Gain",
            "gain": 56, "offset": 30, "target": { "slug": target }, "sections": {}
        });
        if !sky.is_empty() {
            let background = BIAS_ADU + adu(sky);
            document["sections"]["image_analysis"] = json!({ "background_mean": background });
            if !peak.is_empty() {
                let core = peak.strip_suffix(" with a full core");
                document["target"]["catalog_object"] = json!({ "size_arcmin": 10.0 });
                document["sections"]["image_analysis"]["target_highlight"] = json!({
                    "peak_adu": background + adu(core.unwrap_or(peak)), "clip_level_adu": 65535,
                    "footprint_pixels": 40_000, "pixels_at_usable_well": if core.is_some() { 9 } else { 0 },
                    "star_radius_px": 1.9
                });
            }
        }
        std::fs::write(frame.with_extension("json"), document.to_string())
            .expect("write the frame's document");
    }
}

#[then(expr = "the tool result should have no {string}")]
fn result_has_no(world: &mut RpWorld, field: String) {
    let result = world.last_tool_result.as_ref().expect("a tool call");
    let value = result.as_ref().expect("the call succeeded");
    assert!(value.get(&field).is_none(), "{field} is in {value}");
}

#[then("the first goal's subs span the first target's windows")]
fn subs_span_the_windows(world: &mut RpWorld) {
    let result = world.last_tool_result.as_ref().expect("a tool call");
    let target = &result.as_ref().expect("the call succeeded")["targets"][0];
    let spans = |list: &Value| -> Vec<(Value, Value)> {
        list.as_array()
            .unwrap_or_else(|| panic!("no list of spans in {target}"))
            .iter()
            .map(|span| (span["from"].clone(), span["until"].clone()))
            .collect()
    };
    let windows = spans(&target["windows"]);
    assert!(!windows.is_empty(), "no windows in {target}");
    assert_eq!(spans(&target["goals"][0]["subs"]), windows);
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
