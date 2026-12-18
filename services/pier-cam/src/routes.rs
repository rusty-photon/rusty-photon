//! HTTP routes (docs/services/pier-cam.md § HTTP API and § The page).
//!
//! The page and its latest frame's panel, `GET /health`, `GET /api/status`,
//! `GET /api/latest.jpg`, which serves the latest frame the frames' writer
//! copied to `<data_dir>/latest.jpg`, and the nights kept: their list, a
//! night's frames, each frame and its preview, and the night's video.
//!
//! A `{night}` that is not a kept night, and a `{file}` that is not one of
//! its frames, answer `404`, and so does a segment that does not decode:
//! [`crate::nights`] finds each by its name before any path is joined. A
//! file retention removes between its finding and its opening answers
//! `404` too. A
//! frame, a preview and a video are served from their files by tower-http's
//! `ServeFile`, which answers a `Range` request with `206` and a conditional
//! one with `304`. Once written they never change, so they are sent as
//! immutable; what changes, the page, the lists, the status and the latest
//! frame, is sent `no-cache`.
//!
//! The setup page is merged in beside them by the builder, and the
//! `server.auth` layer `lib.rs` wraps around the whole router guards every
//! route alike.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use tower_http::services::ServeFile;
use tracing::debug;

use crate::frames::{self, LATEST_FILE};
use crate::nights::{self, kept_night, FrameFile};
use crate::page::{self, PageSettings, LATEST_PANEL};
use crate::status::Board;

/// The caching of what never changes once written: a frame, a preview, a
/// video.
const IMMUTABLE: &str = "max-age=31536000, immutable";
/// The caching of what changes, and of what is not there yet.
const NO_CACHE: &str = "no-cache";

/// What the routes answer from.
#[derive(Debug, Clone)]
pub struct Routes {
    pub board: Board,
    pub data_dir: PathBuf,
    pub page: PageSettings,
}

/// The service's own routes.
pub fn build_router(routes: Routes) -> Router {
    Router::new()
        .route("/", get(page))
        .route(&format!("/{LATEST_PANEL}"), get(latest_panel))
        .route("/health", get(health))
        .route("/api/status", get(status))
        .route("/api/latest.jpg", get(latest))
        .route("/api/nights", get(list_nights))
        .route("/api/nights/{night}/frames", get(night_frames))
        .route("/api/nights/{night}/frames/{file}", get(frame))
        .route("/api/nights/{night}/previews/{file}", get(preview))
        .route("/api/nights/{night}/video", get(video))
        .with_state(Arc::new(routes))
}

/// `body`, sent `no-cache`.
fn no_cache(body: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, NO_CACHE)], body).into_response()
}

/// `404`, sent `no-cache`: what is not there may be soon, as a video is at
/// dawn.
fn not_found() -> Response {
    no_cache(StatusCode::NOT_FOUND)
}

/// `read` on tokio's blocking pool: its answer, or `500` when its task
/// ends without one.
async fn blocking<T: Send + 'static>(
    read: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(read).await.map_err(|error| {
        debug!(%error, "a read of data_dir ended without an answer");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

/// The page.
async fn page(State(routes): State<Arc<Routes>>) -> Response {
    let status = routes.board.snapshot();
    let data_dir = routes.data_dir.clone();
    let read = blocking(move || (latest_version(&data_dir), nights::list(&data_dir))).await;
    let (latest, listed) = match read {
        Ok(read) => read,
        Err(response) => return response,
    };
    let listed = listed.unwrap_or_else(|error| {
        debug!(%error, "data_dir does not read; the page lists no night");
        Vec::new()
    });
    no_cache(page::page(&status, latest.as_deref(), &listed, routes.page))
}

/// The latest frame's panel, which the page fetches again every interval,
/// naming the clock's night and the newest night with a video.
async fn latest_panel(State(routes): State<Arc<Routes>>) -> Response {
    let status = routes.board.snapshot();
    let data_dir = routes.data_dir.clone();
    match blocking(move || (latest_version(&data_dir), nights::newest_video(&data_dir))).await {
        Ok((latest, newest_video)) => {
            no_cache(page::latest_panel(&status, latest.as_deref(), newest_video))
        }
        Err(response) => response,
    }
}

/// The version of `latest.jpg`, which changes each time the file does: the
/// time it was last written, in nanoseconds. `None` before the first frame.
fn latest_version(data_dir: &FsPath) -> Option<String> {
    let modified = std::fs::metadata(data_dir.join(LATEST_FILE))
        .and_then(|meta| meta.modified())
        .ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(since.as_nanos().to_string())
}

/// `200` while the server runs.
async fn health() -> &'static str {
    "pier-cam healthy"
}

/// The state, the night, the camera, the exposure and gain, the last
/// frame, and the frames tonight: the frames the night the clock holds keeps
/// in its `frames.jsonl`, so the count holds across a restart.
async fn status(State(routes): State<Arc<Routes>>) -> Response {
    let status = routes.board.snapshot();
    let tonight = match status.window {
        Some(window) => frames::kept(&routes.data_dir, window.night).await,
        None => 0,
    };
    no_cache(Json(status.to_json(tonight)))
}

/// `<data_dir>/latest.jpg`, never cached; `404` before the first frame.
async fn latest(State(routes): State<Arc<Routes>>) -> Response {
    let path = routes.data_dir.join(LATEST_FILE);
    match tokio::fs::read(&path).await {
        Ok(bytes) => no_cache(([(header::CONTENT_TYPE, "image/jpeg")], bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => not_found(),
        Err(error) => {
            debug!(path = %path.display(), %error, "latest.jpg does not read");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Every night kept, newest first.
async fn list_nights(State(routes): State<Arc<Routes>>) -> Response {
    let data_dir = routes.data_dir.clone();
    match blocking(move || nights::list(&data_dir)).await {
        Ok(Ok(listed)) => no_cache(Json(listed)),
        Ok(Err(error)) => {
            debug!(path = %routes.data_dir.display(), %error, "data_dir does not read");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(response) => response,
    }
}

/// The night's frames, in the order they were taken.
async fn night_frames(
    State(routes): State<Arc<Routes>>,
    night: Result<Path<String>, PathRejection>,
) -> Response {
    let Ok(Path(night)) = night else {
        return not_found();
    };
    let data_dir = routes.data_dir.clone();
    let read = blocking(move || {
        kept_night(&data_dir, &night).map(|night| nights::frames(&data_dir, night))
    })
    .await;
    match read {
        Ok(Some(listed)) => no_cache(Json(listed)),
        Ok(None) => not_found(),
        Err(response) => response,
    }
}

/// One frame of the night.
async fn frame(
    State(routes): State<Arc<Routes>>,
    names: Result<Path<(String, String)>, PathRejection>,
    request: Request,
) -> Response {
    frame_file(&routes, names, FrameFile::Frame, request).await
}

/// One frame's preview.
async fn preview(
    State(routes): State<Arc<Routes>>,
    names: Result<Path<(String, String)>, PathRejection>,
    request: Request,
) -> Response {
    frame_file(&routes, names, FrameFile::Preview, request).await
}

/// The `which` of the frame `names` names, a night and a file.
async fn frame_file(
    routes: &Routes,
    names: Result<Path<(String, String)>, PathRejection>,
    which: FrameFile,
    request: Request,
) -> Response {
    let Ok(Path((night, file))) = names else {
        return not_found();
    };
    let data_dir = routes.data_dir.clone();
    let found = blocking(move || {
        kept_night(&data_dir, &night)
            .and_then(|night| nights::frame_file(&data_dir, night, &file, which))
    })
    .await;
    match found {
        Ok(Some(path)) => serve(&path, request).await,
        Ok(None) => not_found(),
        Err(response) => response,
    }
}

/// The night's video; `404` before it is made.
async fn video(
    State(routes): State<Arc<Routes>>,
    night: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    let Ok(Path(night)) = night else {
        return not_found();
    };
    let data_dir = routes.data_dir.clone();
    let found = blocking(move || {
        kept_night(&data_dir, &night).and_then(|night| nights::video(&data_dir, night))
    })
    .await;
    match found {
        Ok(Some(path)) => serve(&path, request).await,
        Ok(None) => not_found(),
        Err(response) => response,
    }
}

/// The file at `path` as `request` asks for it: whole, a range of it, or
/// `304` when the browser holds it already. Its type is its extension's.
async fn serve(path: &FsPath, request: Request) -> Response {
    match ServeFile::new(path).try_call(request).await {
        Ok(response) => {
            let mut response = response.map(Body::new);
            let caching = match response.status() {
                StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::NOT_MODIFIED => {
                    IMMUTABLE
                }
                _ => NO_CACHE,
            };
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(caching));
            response
        }
        // Found, then gone before it opened: retention removed its night.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => not_found(),
        Err(error) => {
            debug!(path = %path.display(), %error, "a file of the night does not read");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
