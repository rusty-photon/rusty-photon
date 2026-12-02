//! HTTP routes (docs/services/guider.md § HTTP API).
//!
//! The camera loop's requests and reads, the dark library's,
//! `GET /api/v1/devices` and `GET /health`. The devices answer and
//! `/health` answer from the configuration and the device poll, so
//! neither costs a device call.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::multipart::{Multipart, MultipartRejection};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Serialize;
use tokio::sync::watch;

use crate::api::{read_body, ApiError, DitherBody, ErrorCode, NoFields, PauseBody, StartBody};
use crate::calibration_store::StoreBody;
use crate::config::Config;
use crate::darks::{self, Detail, Record, RecordBody};
use crate::devices::{CameraState, DevicesState, MountState, Reach};
use crate::guider::{
    AbortAnswer, CalibrateAnswer, DarksBody, Guider, MetricsBody, SelectionAnswer, SettledAnswer,
    StateAnswer, StatsBody, StoredAnswer,
};
use crate::preview;
use crate::sensor::{effective_binning, sensor_type_name};

/// What the routes answer from.
#[derive(Clone)]
pub struct AppState {
    config: Arc<Config>,
    devices: watch::Receiver<DevicesState>,
    guider: Arc<Guider>,
}

impl AppState {
    #[must_use]
    pub const fn new(
        config: Arc<Config>,
        devices: watch::Receiver<DevicesState>,
        guider: Arc<Guider>,
    ) -> Self {
        Self {
            config,
            devices,
            guider,
        }
    }
}

/// Build the router.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/api/v1/loop", post(start_loop))
        .route("/api/v1/calibrate", post(calibrate))
        .route("/api/v1/calibration", get(calibration))
        .route("/api/v1/calibration/clear", post(clear_calibration))
        .route("/api/v1/star/reselect", post(reselect))
        .route("/api/v1/guiding/start", post(start_guiding))
        .route("/api/v1/guiding/pause", post(pause))
        .route("/api/v1/guiding/resume", post(resume))
        .route("/api/v1/dither", post(dither))
        .route("/api/v1/dither/abort", post(abort_dither))
        .route("/api/v1/guiding/stop", post(stop))
        .route(
            "/api/v1/darks/{exposure}",
            put(store_dark)
                .layer(DefaultBodyLimit::max(darks::MAX_BODY_BYTES))
                .get(dark),
        )
        .route("/api/v1/darks", get(darks_list))
        .route("/api/v1/darks/clear", post(clear_darks))
        .route("/api/v1/guiding/stats", get(stats))
        .route("/api/v1/guiding/metrics", get(metrics))
        .route("/api/v1/frame/latest", get(frame_latest))
        .route("/api/v1/devices", get(devices))
        .route("/health", get(health))
        .with_state(state)
}

/// `POST /api/v1/loop`.
async fn start_loop(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<SelectionAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.start_loop().await.map(Json)
}

/// `POST /api/v1/calibrate`.
async fn calibrate(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<CalibrateAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.calibrate().await.map(Json)
}

/// `GET /api/v1/calibration`.
async fn calibration(State(state): State<AppState>) -> Json<StoreBody> {
    Json(state.guider.calibration())
}

/// `POST /api/v1/calibration/clear`.
async fn clear_calibration(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<StateAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.clear_calibration().await.map(Json)
}

/// `POST /api/v1/star/reselect`.
async fn reselect(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<SelectionAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.reselect().await.map(Json)
}

/// `POST /api/v1/guiding/start`.
async fn start_guiding(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<SettledAnswer>, ApiError> {
    let body = read_body::<StartBody>(&body)?;
    state.guider.start_guiding(body).await.map(Json)
}

/// `POST /api/v1/guiding/pause`.
async fn pause(State(state): State<AppState>, body: Bytes) -> Result<Json<StateAnswer>, ApiError> {
    let body = read_body::<PauseBody>(&body)?;
    state.guider.pause(body).await.map(Json)
}

/// `POST /api/v1/guiding/resume`.
async fn resume(State(state): State<AppState>, body: Bytes) -> Result<Json<StateAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.resume().await.map(Json)
}

/// `POST /api/v1/dither`.
async fn dither(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<SettledAnswer>, ApiError> {
    let body = read_body::<DitherBody>(&body)?;
    state.guider.dither(body).await.map(Json)
}

/// `POST /api/v1/dither/abort`: takes no turn.
async fn abort_dither(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<AbortAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    Ok(Json(state.guider.abort_dither().await))
}

/// `POST /api/v1/guiding/stop`.
async fn stop(State(state): State<AppState>, body: Bytes) -> Result<Json<StateAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.stop().await.map(Json)
}

/// `PUT /api/v1/darks/{exposure}`: a `record` part, the master's record
/// as JSON, and a `pixels` part, its pixels as Alpaca `ImageBytes`.
async fn store_dark(
    State(state): State<AppState>,
    Path(exposure): Path<String>,
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Json<StoredAnswer>, ApiError> {
    let exposure = parse_exposure(&exposure)?;
    let (record, pixels) = read_master(multipart.map_err(|e| invalid(e.body_text()))?).await?;
    let record = Record::from_body(record).map_err(invalid)?;
    if record.exposure != exposure {
        return Err(invalid(format!(
            "the record's exposure is {}, and the path's {}",
            darks::exposure_text(record.exposure),
            darks::exposure_text(exposure)
        )));
    }
    let pixels = rp_guiding::imagebytes::decode(&pixels)
        .map_err(|e| invalid(format!("the pixels are no frame: {e}")))?;
    let (rows, cols) = pixels.dim();
    let binning = u32::from(record.camera.binning);
    let (width, height) = (
        record.camera.width.checked_div(binning).unwrap_or(0),
        record.camera.height.checked_div(binning).unwrap_or(0),
    );
    if (u32::try_from(cols).ok(), u32::try_from(rows).ok()) != (Some(width), Some(height)) {
        return Err(invalid(format!(
            "the pixels are {cols} × {rows}, and the camera's {} × {} at binning {binning} is {width} × {height}",
            record.camera.width, record.camera.height
        )));
    }
    state.guider.store_dark(record, pixels).await.map(Json)
}

/// The `record` and the `pixels` of a master's body, each once and
/// nothing else.
async fn read_master(mut multipart: Multipart) -> Result<(RecordBody, Bytes), ApiError> {
    let (mut record, mut pixels) = (None, None);
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| invalid(format!("the body could not be read: {}", e.body_text())))?
    {
        let name = field.name().unwrap_or_default().to_owned();
        let bytes = field.bytes().await.map_err(|e| {
            invalid(format!(
                "the part {name:?} could not be read: {}",
                e.body_text()
            ))
        })?;
        let slot = match name.as_str() {
            "record" => &mut record,
            "pixels" => &mut pixels,
            other => {
                return Err(invalid(format!(
                    "the body has a part {other:?}, and takes only record and pixels"
                )))
            }
        };
        if slot.replace(bytes).is_some() {
            return Err(invalid(format!("the body has the part {name:?} twice")));
        }
    }
    let record = record.ok_or_else(|| invalid("the body has no record part"))?;
    let pixels = pixels.ok_or_else(|| invalid("the body has no pixels part"))?;
    let record = serde_json::from_slice::<RecordBody>(&record)
        .map_err(|e| invalid(format!("the record: {e}")))?;
    Ok((record, pixels))
}

/// `GET /api/v1/darks`.
async fn darks_list(State(state): State<AppState>) -> Json<DarksBody> {
    Json(state.guider.darks())
}

/// `GET /api/v1/darks/{exposure}`.
async fn dark(
    State(state): State<AppState>,
    Path(exposure): Path<String>,
) -> Result<Json<Detail>, ApiError> {
    state.guider.dark(parse_exposure(&exposure)?).map(Json)
}

/// `POST /api/v1/darks/clear`.
async fn clear_darks(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Json<StateAnswer>, ApiError> {
    read_body::<NoFields>(&body)?;
    state.guider.clear_darks().await.map(Json)
}

/// An exposure in a path, as a humantime duration.
fn parse_exposure(text: &str) -> Result<std::time::Duration, ApiError> {
    humantime::parse_duration(text).map_err(|e| invalid(format!("the exposure {text:?}: {e}")))
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, message)
}

/// `GET /api/v1/guiding/stats`.
async fn stats(State(state): State<AppState>) -> Json<StatsBody> {
    Json(state.guider.stats())
}

/// `GET /api/v1/guiding/metrics`.
async fn metrics(State(state): State<AppState>) -> Json<MetricsBody> {
    Json(state.guider.metrics())
}

/// `GET /api/v1/frame/latest`: the PNG is drawn off the async workers.
async fn frame_latest(State(state): State<AppState>) -> Result<Response, ApiError> {
    let latest = state.guider.latest_frame()?;
    let radius = state.config.stars.search_region_px.get();
    let png = tokio::task::spawn_blocking(move || {
        preview::render(&latest.frame, &latest.centres, radius)
    })
    .await
    .map_err(|e| {
        ApiError::new(
            ErrorCode::Internal,
            format!("drawing the frame failed: {e}"),
        )
    })?
    .map_err(|e| ApiError::new(ErrorCode::Internal, e))?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

/// `GET /api/v1/devices`.
#[derive(Debug, Serialize, PartialEq)]
struct DevicesBody {
    camera: Option<CameraBody>,
    mount: Option<MountBody>,
    /// Always `null`: the guider is a client of no rotator.
    rotator: Option<()>,
}

#[derive(Debug, Serialize, PartialEq)]
struct CameraBody {
    reachable: bool,
    connected: bool,
    unique_id: Option<String>,
    sensor_type: Option<&'static str>,
    pixel_size_um: Option<f64>,
    width: Option<u32>,
    height: Option<u32>,
    /// The effective binning (guider.md § Sensor handling).
    binning: Option<u8>,
    can_abort_exposure: Option<bool>,
}

#[derive(Debug, Serialize, PartialEq)]
struct MountBody {
    reachable: bool,
    connected: bool,
    unique_id: Option<String>,
    can_pulse_guide: Option<bool>,
}

async fn devices(State(state): State<AppState>) -> Json<DevicesBody> {
    let devices = state.devices.borrow().clone();
    Json(devices_body(&state.config, &devices))
}

fn devices_body(config: &Config, devices: &DevicesState) -> DevicesBody {
    DevicesBody {
        camera: devices
            .camera
            .as_ref()
            .map(|camera| camera_body(config, camera)),
        mount: devices.mount.as_ref().map(mount_body),
        rotator: None,
    }
}

fn camera_body(config: &Config, camera: &CameraState) -> CameraBody {
    let sensor = camera.statics.as_ref();
    CameraBody {
        reachable: camera.reach.reachable(),
        connected: camera.reach.connected(),
        unique_id: camera.unique_id.clone(),
        sensor_type: sensor.map(|sensor| sensor_type_name(sensor.sensor_type)),
        pixel_size_um: sensor.map(|sensor| sensor.pixel_size_um),
        width: sensor.map(|sensor| sensor.width),
        height: sensor.map(|sensor| sensor.height),
        binning: sensor
            .and_then(|sensor| effective_binning(sensor.sensor_type, config.camera.binning.get())),
        can_abort_exposure: sensor.map(|sensor| sensor.can_abort_exposure),
    }
}

fn mount_body(mount: &MountState) -> MountBody {
    MountBody {
        reachable: mount.reach.reachable(),
        connected: mount.reach.connected(),
        unique_id: mount.unique_id.clone(),
        can_pulse_guide: mount.statics.map(|statics| statics.can_pulse_guide),
    }
}

/// `GET /health`.
#[derive(Debug, Serialize, PartialEq, Eq)]
struct HealthBody {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<HealthBody>) {
    let devices = state.devices.borrow().clone();
    let problems = problems(&state.config, &devices);
    if problems.is_empty() {
        (
            StatusCode::OK,
            Json(HealthBody {
                status: "ok",
                message: None,
            }),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(HealthBody {
                status: "unavailable",
                message: Some(problems.join("; ")),
            }),
        )
    }
}

/// Everything that keeps the guider from guiding, configuration first:
/// what the configuration does not name, then each device that does not
/// answer, is not listed or is not connected.
fn problems(config: &Config, devices: &DevicesState) -> Vec<String> {
    let mut problems = Vec::new();
    if config.devices.camera.alpaca_url.is_none() {
        problems.push("the configuration names no camera".to_owned());
    }
    if config.devices.mount.alpaca_url.is_none() {
        problems.push("the configuration names no mount".to_owned());
    }
    if config.optics.focal_length_mm.is_none() {
        problems.push("the configuration names no focal length".to_owned());
    }
    if let Some(camera) = &devices.camera {
        problems.extend(reach_problem(
            "camera",
            "camera",
            config.devices.camera.device_number,
            camera.reach,
        ));
    }
    if let Some(mount) = &devices.mount {
        problems.extend(reach_problem(
            "mount",
            "telescope",
            config.devices.mount.device_number,
            mount.reach,
        ));
    }
    problems
}

/// What keeps a device of `kind` (the Alpaca device type its server lists
/// it as) from being used, if anything.
fn reach_problem(device: &str, kind: &str, device_number: u32, reach: Reach) -> Option<String> {
    match reach {
        Reach::NoAnswer => Some(format!("the {device} does not answer")),
        Reach::NotListed => Some(format!(
            "the {device}'s server lists no {kind} at device number {device_number}"
        )),
        Reach::NotConnected => Some(format!("the {device} is not connected")),
        Reach::Connected => None,
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use ascom_alpaca::api::camera::SensorType;

    use super::*;
    use crate::devices::{CameraSensor, MountCapabilities};

    fn config(value: serde_json::Value) -> Config {
        serde_json::from_value(value).unwrap()
    }

    fn rig() -> Config {
        config(json!({
            "devices": {
                "camera": { "alpaca_url": "http://127.0.0.1:1" },
                "mount": { "alpaca_url": "http://127.0.0.1:2", "device_number": 3 }
            },
            "optics": { "focal_length_mm": 200.0 },
            "camera": { "binning": 2 }
        }))
    }

    fn sensor(sensor_type: SensorType) -> CameraSensor {
        CameraSensor {
            sensor_type,
            pixel_size_um: 3.76,
            width: 1936,
            height: 1096,
            max_adu: 4095,
            max_bin: 4,
            can_abort_exposure: true,
        }
    }

    fn connected() -> DevicesState {
        DevicesState {
            camera: Some(CameraState {
                reach: Reach::Connected,
                unique_id: Some("cam".to_owned()),
                statics: Some(sensor(SensorType::Monochrome)),
                statics_current: true,
            }),
            mount: Some(MountState {
                reach: Reach::Connected,
                unique_id: Some("mount".to_owned()),
                statics: Some(MountCapabilities {
                    can_pulse_guide: true,
                }),
                statics_current: true,
            }),
        }
    }

    #[test]
    fn a_connected_rig_has_no_problem() {
        assert_eq!(problems(&rig(), &connected()), Vec::<String>::new());
    }

    #[test]
    fn each_reach_names_its_problem() {
        assert_eq!(
            reach_problem("camera", "camera", 0, Reach::NoAnswer).as_deref(),
            Some("the camera does not answer")
        );
        assert_eq!(
            reach_problem("mount", "telescope", 3, Reach::NotListed).as_deref(),
            Some("the mount's server lists no telescope at device number 3")
        );
        assert_eq!(
            reach_problem("camera", "camera", 0, Reach::NotConnected).as_deref(),
            Some("the camera is not connected")
        );
        assert_eq!(reach_problem("camera", "camera", 0, Reach::Connected), None);
    }

    #[test]
    fn the_configuration_gaps_come_before_the_devices() {
        let config = config(json!({
            "devices": { "camera": { "alpaca_url": "http://127.0.0.1:1" } }
        }));
        let devices = DevicesState {
            camera: Some(CameraState::default()),
            mount: None,
        };
        assert_eq!(
            problems(&config, &devices),
            [
                "the configuration names no mount",
                "the configuration names no focal length",
                "the camera does not answer"
            ]
        );
    }

    #[test]
    fn the_mount_follows_the_camera_and_names_its_device_number() {
        let mut devices = connected();
        if let Some(camera) = devices.camera.as_mut() {
            camera.reach = Reach::NotConnected;
        }
        if let Some(mount) = devices.mount.as_mut() {
            mount.reach = Reach::NotListed;
        }
        assert_eq!(
            problems(&rig(), &devices),
            [
                "the camera is not connected",
                "the mount's server lists no telescope at device number 3"
            ]
        );
    }

    #[test]
    fn a_colour_camera_is_reported_with_its_type_and_no_binning() {
        let mut devices = connected();
        if let Some(camera) = devices.camera.as_mut() {
            camera.statics = Some(sensor(SensorType::Color));
        }
        let body = serde_json::to_value(devices_body(&rig(), &devices)).unwrap();
        assert_eq!(body["camera"]["sensor_type"], json!("color"));
        assert_eq!(body["camera"]["binning"], json!(null));
    }

    #[test]
    fn the_devices_answer_carries_every_field_of_the_contract() {
        let body = serde_json::to_value(devices_body(&rig(), &connected())).unwrap();
        assert_eq!(
            body,
            json!({
                "camera": {
                    "reachable": true,
                    "connected": true,
                    "unique_id": "cam",
                    "sensor_type": "monochrome",
                    "pixel_size_um": 3.76,
                    "width": 1936,
                    "height": 1096,
                    "binning": 2,
                    "can_abort_exposure": true
                },
                "mount": {
                    "reachable": true,
                    "connected": true,
                    "unique_id": "mount",
                    "can_pulse_guide": true
                },
                "rotator": null
            })
        );
    }

    #[test]
    fn a_device_not_configured_is_null() {
        let body = serde_json::to_value(devices_body(&Config::default(), &DevicesState::default()))
            .unwrap();
        assert_eq!(
            body,
            json!({ "camera": null, "mount": null, "rotator": null })
        );
    }

    #[test]
    fn the_healthy_body_has_no_message() {
        let body = serde_json::to_value(HealthBody {
            status: "ok",
            message: None,
        })
        .unwrap();
        assert_eq!(body, json!({ "status": "ok" }));
    }
}
