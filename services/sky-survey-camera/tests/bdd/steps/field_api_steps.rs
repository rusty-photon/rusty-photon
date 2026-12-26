//! Step definitions for `field_api.feature` (contracts P8-P11): the field
//! of the next exposures, `POST /sky-survey/field`, and what the survey
//! backend is asked for under it.

use crate::world::SkySurveyCameraWorld;
use cucumber::{given, then, when};
use serde_json::Value;

/// How far a reported or requested field may lie from the one a scenario
/// names, which it names to four decimals.
const FIELD_TOLERANCE_DEG: f64 = 1e-4;

#[given(expr = "the camera's sensor is {int} by {int} pixels")]
const fn sensor_of(world: &mut SkySurveyCameraWorld, width: u32, height: u32) {
    world.sensor_width_px = Some(width);
    world.sensor_height_px = Some(height);
}

/// `POST /sky-survey/field` with `body` as it is written, its answer kept for
/// the Then steps.
async fn post_field_body(world: &mut SkySurveyCameraWorld, body: String) {
    let url = format!("{}/sky-survey/field", world.base_url());
    let client = world.http();
    let response = client
        .post(&url)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .expect("POST /sky-survey/field failed");
    world.last_http_status = Some(response.status().as_u16());
    world.last_http_body = Some(response.text().await.unwrap_or_default());
}

#[when(expr = "I POST a field of {float} degrees to the field endpoint")]
async fn post_field(world: &mut SkySurveyCameraWorld, fov_x_deg: f64) {
    post_field_body(
        world,
        serde_json::json!({ "fov_x_deg": fov_x_deg }).to_string(),
    )
    .await;
}

#[when("I POST a null field to the field endpoint")]
async fn post_null_field(world: &mut SkySurveyCameraWorld) {
    post_field_body(world, r#"{"fov_x_deg": null}"#.to_string()).await;
}

/// A body as the scenario writes it, which `{string}` cannot carry when it
/// holds quotes (testing.md §2.8).
#[when(regex = r"^I POST the field body (.+) to the field endpoint$")]
async fn post_field_as_written(world: &mut SkySurveyCameraWorld, body: String) {
    post_field_body(world, body).await;
}

#[when(expr = "I StartExposure lasting {int} seconds")]
async fn start_exposure_lasting(world: &mut SkySurveyCameraWorld, seconds: u32) {
    world
        .drive_start_exposure(1, 1, 640, 480, 0, 0, f64::from(seconds))
        .await;
    if let Some(code) = world.last_ascom_error {
        panic!("StartExposure rejected with ASCOM {code:#X}; expected to spawn task");
    }
}

/// The last response's JSON number at `key`, panicking with the body when it
/// is absent.
fn reported(world: &SkySurveyCameraWorld, key: &str) -> f64 {
    let body = world.last_http_body.as_deref().expect("no body captured");
    let value: Value = serde_json::from_str(body).expect("body is not JSON");
    value[key]
        .as_f64()
        .unwrap_or_else(|| panic!("missing {key} in {body}"))
}

#[then(expr = "the optics response reports a field {float} degrees wide")]
fn optics_reports_width(world: &mut SkySurveyCameraWorld, fov_x_deg: f64) {
    let actual = reported(world, "fov_x_deg");
    assert!(
        (actual - fov_x_deg).abs() < FIELD_TOLERANCE_DEG,
        "expected a field {fov_x_deg}° wide, got {actual}°"
    );
}

/// The pixels and the field of the last cutout the stub was asked for: from
/// `SkyView`'s `Pixels` and `Size`, or from the `NAXIS` and `CD` matrix of
/// the WCS hips2fits is asked by, each axis's plate scale the length of its
/// column of the matrix.
fn asked_cutout(world: &SkySurveyCameraWorld) -> ((u32, u32), (f64, f64)) {
    if let Some(size) = world.stub_last_param("Size") {
        let pixels = world.stub_last_pixels().expect("no Pixels parameter");
        let pair = |text: &str| -> (String, String) {
            let (a, b) = text.split_once(',').expect("a pair");
            (a.to_string(), b.to_string())
        };
        let (px_x, px_y) = pair(&pixels);
        let (deg_x, deg_y) = pair(&size);
        return (
            (px_x.parse().unwrap(), px_y.parse().unwrap()),
            (deg_x.parse().unwrap(), deg_y.parse().unwrap()),
        );
    }
    let wcs = world
        .stub_last_param("wcs")
        .expect("the stub was asked neither SkyView's Size nor hips2fits' wcs");
    let wcs: Value = serde_json::from_str(&wcs).expect("wcs is not JSON");
    let number = |key: &str| {
        wcs[key]
            .as_f64()
            .unwrap_or_else(|| panic!("no {key} in {wcs}"))
    };
    let (width, height) = (number("NAXIS1"), number("NAXIS2"));
    let scale_x = number("CD1_1").hypot(number("CD2_1"));
    let scale_y = number("CD1_2").hypot(number("CD2_2"));
    (
        (width as u32, height as u32),
        (scale_x * width, scale_y * height),
    )
}

#[then(
    expr = "the survey backend was asked for a cutout of {int} by {int} pixels over {float} by {float} degrees"
)]
fn backend_asked_for(
    world: &mut SkySurveyCameraWorld,
    width: u32,
    height: u32,
    fov_x_deg: f64,
    fov_y_deg: f64,
) {
    let (pixels, (size_x, size_y)) = asked_cutout(world);
    assert_eq!(pixels, (width, height), "the cutout's pixels");
    assert!(
        (size_x - fov_x_deg).abs() < FIELD_TOLERANCE_DEG
            && (size_y - fov_y_deg).abs() < FIELD_TOLERANCE_DEG,
        "expected a cutout of {fov_x_deg}° × {fov_y_deg}°, got {size_x}° × {size_y}°"
    );
}
