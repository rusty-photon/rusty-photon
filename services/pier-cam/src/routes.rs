//! HTTP routes (docs/services/pier-cam.md § HTTP API): `GET /health`,
//! `GET /api/status` and `GET /api/latest.jpg`.
//!
//! The setup page is merged in beside them by the builder, and the
//! `server.auth` layer `lib.rs` wraps around the whole router guards every
//! route alike.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use tracing::debug;

use crate::status::Board;

/// The latest frame's file in `data_dir`.
pub const LATEST_FILE: &str = "latest.jpg";

/// What the routes answer from.
#[derive(Debug, Clone)]
pub struct Routes {
    pub board: Board,
    pub data_dir: PathBuf,
}

/// The service's own routes.
pub fn build_router(routes: Routes) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/status", get(status))
        .route("/api/latest.jpg", get(latest))
        .with_state(Arc::new(routes))
}

/// `200` while the server runs.
async fn health() -> &'static str {
    "pier-cam healthy"
}

/// The state, the night, the camera, the exposure and gain, the last
/// frame and the frames tonight.
async fn status(State(routes): State<Arc<Routes>>) -> Json<serde_json::Value> {
    Json(routes.board.snapshot().to_json())
}

/// `<data_dir>/latest.jpg`, never cached; `404` before the first frame.
async fn latest(State(routes): State<Arc<Routes>>) -> Response {
    let path = routes.data_dir.join(LATEST_FILE);
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "image/jpeg"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-cache")]).into_response()
        }
        Err(error) => {
            debug!(path = %path.display(), %error, "latest.jpg does not read");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    use super::*;
    use crate::status::State as LoopState;

    fn router(data_dir: &std::path::Path, board: Board) -> Router {
        build_router(Routes {
            board,
            data_dir: data_dir.to_path_buf(),
        })
    }

    async fn get(router: Router, path: &str) -> axum::response::Response {
        router
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn health_answers_200_while_the_server_runs() {
        let dir = tempfile::tempdir().unwrap();
        let response = get(router(dir.path(), Board::new()), "/health").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], b"pier-cam healthy");
    }

    #[tokio::test]
    async fn the_status_answers_the_boards_state() {
        let dir = tempfile::tempdir().unwrap();
        let board = Board::new();
        board.update(|status| status.state = LoopState::WaitingForCamera);
        let response = get(router(dir.path(), board), "/api/status").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status["state"], "waiting_for_camera");
        assert_eq!(status["encoding"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn the_latest_frame_answers_404_before_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let response = get(router(dir.path(), Board::new()), "/api/latest.jpg").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_latest_frame_answers_as_a_jpeg_never_cached() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(LATEST_FILE), [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
        let response = get(router(dir.path(), Board::new()), "/api/latest.jpg").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], [0xFF, 0xD8, 0xFF, 0xD9]);
    }
}
