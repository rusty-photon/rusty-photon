use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tracing::debug;

use crate::camera::{DeviceState, Field};
use crate::pointing::{validate_pointing, PointingSource};

/// Wire shape of `/sky-survey/position`: all angles in degrees.
#[derive(Debug, Serialize)]
struct PositionDegreesResponse {
    ra: f64,
    dec: f64,
    rotation: f64,
}

/// Wire shape of a `/sky-survey/position` write: all angles in
/// degrees; a missing `rotation` keeps the current value.
#[derive(Debug, Deserialize)]
struct PositionDegreesRequest {
    ra: f64,
    dec: f64,
    #[serde(default)]
    rotation: Option<f64>,
}

/// Wire shape of `/sky-survey/optics`: the derived optics of the field the
/// next exposure takes, which a client places its overlays on the camera's
/// frames by (docs/services/sky-survey-camera.md § Derived Quantities).
#[derive(Debug, Serialize)]
struct OpticsResponse {
    plate_scale_x_arcsec: f64,
    plate_scale_y_arcsec: f64,
    fov_x_deg: f64,
    fov_y_deg: f64,
    width_px: u32,
    height_px: u32,
}

/// Wire shape of `/sky-survey/survey`: what the frames show and whom a
/// caption credits for it.
#[derive(Debug, Serialize)]
struct SurveyResponse {
    name: String,
    backend: &'static str,
    color: bool,
    credit: &'static str,
}

#[derive(Debug, Serialize)]
struct ConflictBody {
    error: &'static str,
    reason: &'static str,
}

/// Why a `/sky-survey/field` write was refused (P9).
#[derive(Debug, Serialize)]
struct RefusalBody {
    error: &'static str,
    reason: String,
}

pub fn build_router(state: Arc<DeviceState>) -> Router {
    Router::new()
        .route(
            "/sky-survey/position",
            get(get_position).post(post_position),
        )
        .route("/sky-survey/optics", get(get_optics))
        .route("/sky-survey/field", post(post_field))
        .route("/sky-survey/survey", get(get_survey))
        .with_state(state)
}

async fn get_position(State(state): State<Arc<DeviceState>>) -> impl IntoResponse {
    // F6: returns the most recently snapshotted pointing in either
    // mode. In static mode this is the value updated by POST; in
    // follow mode it's the last successful mount read (written
    // before the survey fetch, so it reflects mount state even if
    // a later exposure step fails).
    let snap = state.last_snapshot.snapshot().await;
    Json(PositionDegreesResponse {
        ra: snap.ra_deg,
        dec: snap.dec_deg,
        rotation: snap.rotation_deg,
    })
}

/// The derived optics of the field in effect, the optics' own unless a
/// client asked for another: answered whether or not the device is
/// connected, and the optics' own while it is not (P10).
async fn get_optics(State(state): State<Arc<DeviceState>>) -> impl IntoResponse {
    let optics = &state.config.optics;
    let field = *state.field.lock();
    let (across, down) = field.plate_scales(optics);
    let size = field.size_deg(optics);
    Json(OpticsResponse {
        plate_scale_x_arcsec: across,
        plate_scale_y_arcsec: down,
        fov_x_deg: size.0,
        fov_y_deg: size.1,
        width_px: optics.sensor_width_px,
        height_px: optics.sensor_height_px,
    })
}

/// The field a write asks for at `fov_x_deg`: a width for a number, the
/// optics' own for `null`; `None` when the body leaves it out or holds
/// anything else, so a client's typo does not quietly reset the field (P9).
fn field_asked(body: &serde_json::Map<String, Value>) -> Option<Field> {
    match body.get("fov_x_deg")? {
        Value::Null => Some(Field::Optics),
        Value::Number(number) => number.as_f64().map(Field::Width),
        _ => None,
    }
}

fn refused(reason: String) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(RefusalBody {
            error: "invalid_field",
            reason,
        }),
    )
        .into_response()
}

/// `POST /sky-survey/field`: the field the next light exposures take (P8),
/// refused with 400 for a body without a number or `null` at `fov_x_deg`
/// or a field out of range, and 409 while disconnected, as a position
/// write is (P9); either way the field stands.
async fn post_field(
    State(state): State<Arc<DeviceState>>,
    body: Result<Json<serde_json::Map<String, Value>>, axum::extract::rejection::JsonRejection>,
) -> axum::response::Response {
    let Ok(Json(body)) = body else {
        return refused("the body is not a JSON object".to_string());
    };
    let Some(asked) = field_asked(&body) else {
        return refused("fov_x_deg must be a number of degrees or null".to_string());
    };
    if !state.connected.load(Ordering::Acquire) {
        return (
            StatusCode::CONFLICT,
            Json(ConflictBody {
                error: "not_connected",
                reason: "device must be connected to accept a field",
            }),
        )
            .into_response();
    }
    match asked.checked(&state.config.optics) {
        Ok(field) => {
            debug!(?field, "the next exposures take a field");
            *state.field.lock() = field;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(reason) => {
            debug!(reason, "a field refused");
            refused(reason)
        }
    }
}

/// The survey, from the configuration: answered whether or not the device
/// is connected.
async fn get_survey(State(state): State<Arc<DeviceState>>) -> impl IntoResponse {
    let survey = &state.config.survey;
    Json(SurveyResponse {
        name: survey.name.clone(),
        backend: survey.backend.id(),
        color: survey.color,
        credit: survey.backend.credit(),
    })
}

async fn post_position(
    State(state): State<Arc<DeviceState>>,
    body: Result<Json<PositionDegreesRequest>, axum::extract::rejection::JsonRejection>,
) -> impl IntoResponse {
    let Ok(Json(req)) = body else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    if !state.connected.load(Ordering::Acquire) {
        // P6: 409 when disconnected.
        return (
            StatusCode::CONFLICT,
            Json(ConflictBody {
                error: "not_connected",
                reason: "device must be connected to accept position writes",
            }),
        )
            .into_response();
    }

    // F7: in follow mode, POST arms a one-shot override that the next
    // light `StartExposure` consumes — letting test harnesses inject
    // "the camera saw something different from where the mount thinks
    // it is" without requiring the mount itself to lie about its
    // position. In static mode, POST writes the pointing directly.
    match &state.pointing_source {
        PointingSource::Static(p) => match p.update(req.ra, req.dec, req.rotation).await {
            Ok(_) => StatusCode::NO_CONTENT.into_response(),
            Err(_) => StatusCode::BAD_REQUEST.into_response(),
        },
        PointingSource::Telescope(_) => {
            // Reuse the shared validator so the static-mode write
            // path and the follow-mode one-shot override path stay
            // in lockstep on input validation. We don't actually
            // mutate `last_snapshot` here — the next exposure will
            // overwrite it from either the override or a fresh mount
            // read — but identical 400-on-bad-input semantics with
            // static mode (P4/P5) matters for clients.
            let current_rotation = state.last_snapshot.snapshot().await.rotation_deg;
            let Ok(validated) = validate_pointing(req.ra, req.dec, req.rotation, current_rotation)
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let mut guard = state.next_pointing_override.lock();
            *guard = Some(validated);
            drop(guard);
            StatusCode::NO_CONTENT.into_response()
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn body(json: &str) -> serde_json::Map<String, Value> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_field_write_carries_a_number_or_null_at_fov_x_deg() {
        assert_eq!(
            field_asked(&body(r#"{"fov_x_deg": 64.5}"#)),
            Some(Field::Width(64.5))
        );
        assert_eq!(
            field_asked(&body(r#"{"fov_x_deg": 2}"#)),
            Some(Field::Width(2.0))
        );
        assert_eq!(
            field_asked(&body(r#"{"fov_x_deg": null}"#)),
            Some(Field::Optics)
        );
    }

    #[test]
    fn a_field_write_without_a_number_or_null_carries_none() {
        for json in [
            "{}",
            r#"{"fov": 2}"#,
            r#"{"fov_x_deg": "2"}"#,
            r#"{"fov_x_deg": true}"#,
            r#"{"fov_x_deg": [2]}"#,
        ] {
            assert_eq!(field_asked(&body(json)), None, "{json}");
        }
    }

    #[test]
    fn a_number_past_f64_does_not_read_as_a_body() {
        serde_json::from_str::<serde_json::Map<String, Value>>(r#"{"fov_x_deg": 1e400}"#)
            .unwrap_err();
    }
}
