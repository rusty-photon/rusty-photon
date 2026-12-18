//! The routes' answers, through the router without a listener, against a
//! data directory of the test's own.

use std::path::Path as FsPath;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt as _;

use super::*;
use crate::night::NightWindow;
use crate::status::State as LoopState;

const NIGHT: &str = "2026-12-15";
const FRAME: &str = "20261216T030000Z.jpg";
const SECOND_FRAME: &str = "20261216T030100Z.jpg";
const VIDEO_BYTES: usize = 1000;

const SETTINGS: PageSettings = PageSettings {
    interval: Duration::from_secs(60),
    fps: 30,
};

fn router(data_dir: &FsPath, board: Board) -> Router {
    build_router(Routes {
        board,
        data_dir: data_dir.to_path_buf(),
        page: SETTINGS,
    })
}

async fn send(router: Router, request: Request<Body>) -> Response {
    router.oneshot(request).await.unwrap()
}

async fn get(router: Router, path: &str) -> Response {
    send(router, Request::get(path).body(Body::empty()).unwrap()).await
}

async fn body(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec()
}

async fn json(response: Response) -> serde_json::Value {
    serde_json::from_slice(&body(response).await).unwrap()
}

fn header_of(response: &Response, name: header::HeaderName) -> &str {
    response
        .headers()
        .get(&name)
        .unwrap_or_else(|| panic!("no {name}: {:?}", response.headers()))
        .to_str()
        .unwrap()
}

/// The bytes of the night's video in the fixture.
fn video_bytes() -> Vec<u8> {
    (0..VIDEO_BYTES)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect()
}

fn line(time: &str, file: &str) -> String {
    format!(r#"{{"time":"{time}","exposure_s":55.0,"gain":300,"mean":0.5,"file":"{file}"}}"#)
}

/// A data directory that keeps the night `NIGHT`, with two frames and their
/// previews, and, when `with_video`, its video. `state.json` and
/// `latest.jpg` sit beside it, as the service keeps them.
fn data_dir(with_video: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let night = dir.path().join(NIGHT);
    std::fs::create_dir_all(night.join("frames/preview")).unwrap();
    std::fs::write(night.join("night.json"), b"{}").unwrap();
    for file in [FRAME, SECOND_FRAME] {
        std::fs::write(night.join("frames").join(file), format!("frame {file}")).unwrap();
        std::fs::write(
            night.join("frames/preview").join(file),
            format!("preview {file}"),
        )
        .unwrap();
    }
    std::fs::write(
        night.join("frames.jsonl"),
        format!(
            "{}\n{}\n",
            line("2026-12-16T03:00:00.000Z", FRAME),
            line("2026-12-16T03:01:00.000Z", SECOND_FRAME)
        ),
    )
    .unwrap();
    if with_video {
        std::fs::write(night.join(format!("{NIGHT}.mp4")), video_bytes()).unwrap();
    }
    std::fs::write(dir.path().join("state.json"), b"{}").unwrap();
    std::fs::write(dir.path().join(LATEST_FILE), b"latest").unwrap();
    dir
}

fn window() -> NightWindow {
    NightWindow {
        night: NIGHT.parse().unwrap(),
        dusk: "2026-12-16T00:30:00Z".parse().unwrap(),
        dawn: "2026-12-16T12:45:00Z".parse().unwrap(),
    }
}

#[tokio::test]
async fn health_answers_200_while_the_server_runs() {
    let dir = tempfile::tempdir().unwrap();
    let response = get(router(dir.path(), Board::new()), "/health").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await, b"pier-cam healthy");
}

#[tokio::test]
async fn the_status_answers_the_boards_state_never_cached() {
    let dir = tempfile::tempdir().unwrap();
    let board = Board::new();
    board.update(|status| status.state = LoopState::WaitingForCamera);
    let response = get(router(dir.path(), board), "/api/status").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
    let status = json(response).await;
    assert_eq!(status["state"], "waiting_for_camera");
    assert_eq!(status["encoding"], serde_json::Value::Null);
}

#[tokio::test]
async fn the_frames_tonight_are_the_lines_of_the_nights_frames_jsonl() {
    let dir = data_dir(false);
    // Another night's frames are not tonight's.
    let other = dir.path().join("2026-12-14");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join(frames::FRAMES_FILE),
        format!(
            "{}\n",
            line("2026-12-15T03:00:00.000Z", "20261215T030000Z.jpg")
        ),
    )
    .unwrap();
    let board = Board::new();
    board.update(|status| status.window = Some(window()));
    let status = json(get(router(dir.path(), board), "/api/status").await).await;
    assert_eq!(status["frames_tonight"], 2);
}

#[tokio::test]
async fn the_latest_frame_answers_404_before_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let response = get(router(dir.path(), Board::new()), "/api/latest.jpg").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
}

#[tokio::test]
async fn the_latest_frame_answers_as_a_jpeg_never_cached() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(LATEST_FILE), [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    let response = get(router(dir.path(), Board::new()), "/api/latest.jpg").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CONTENT_TYPE), "image/jpeg");
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
    assert_eq!(body(response).await, [0xFF, 0xD8, 0xFF, 0xD9]);
}

#[tokio::test]
async fn the_nights_are_listed_newest_first_with_their_frames_and_video_never_cached() {
    let dir = data_dir(true);
    let ahead = dir.path().join("2026-12-16");
    std::fs::create_dir_all(&ahead).unwrap();
    std::fs::write(ahead.join("night.json"), b"{}").unwrap();
    let response = get(router(dir.path(), Board::new()), "/api/nights").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
    assert_eq!(
        json(response).await,
        serde_json::json!([
            { "night": "2026-12-16", "frames": 0, "video": false, "video_bytes": null },
            { "night": NIGHT, "frames": 2, "video": true, "video_bytes": VIDEO_BYTES },
        ])
    );
}

#[tokio::test]
async fn a_data_directory_that_does_not_read_answers_500_for_the_nights() {
    let dir = tempfile::tempdir().unwrap();
    let response = get(
        router(&dir.path().join("missing"), Board::new()),
        "/api/nights",
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn the_nights_frames_are_listed_in_order_with_each_frames_fields() {
    let dir = data_dir(false);
    let response = get(
        router(dir.path(), Board::new()),
        &format!("/api/nights/{NIGHT}/frames"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
    assert_eq!(
        json(response).await,
        serde_json::json!([
            {
                "file": FRAME, "time": "2026-12-16T03:00:00.000Z",
                "exposure_s": 55.0, "gain": 300, "mean": 0.5,
            },
            {
                "file": SECOND_FRAME, "time": "2026-12-16T03:01:00.000Z",
                "exposure_s": 55.0, "gain": 300, "mean": 0.5,
            },
        ])
    );
}

#[tokio::test]
async fn a_frame_and_its_preview_answer_as_immutable_jpegs() {
    let dir = data_dir(false);
    for (route, prefix) in [("frames", "frame"), ("previews", "preview")] {
        let response = get(
            router(dir.path(), Board::new()),
            &format!("/api/nights/{NIGHT}/{route}/{FRAME}"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{route}");
        assert_eq!(header_of(&response, header::CONTENT_TYPE), "image/jpeg");
        assert_eq!(header_of(&response, header::CACHE_CONTROL), IMMUTABLE);
        assert_eq!(
            body(response).await,
            format!("{prefix} {FRAME}").as_bytes(),
            "{route}"
        );
    }
}

#[tokio::test]
async fn a_frame_the_browser_holds_answers_304() {
    let dir = data_dir(false);
    let path = format!("/api/nights/{NIGHT}/frames/{FRAME}");
    let first = get(router(dir.path(), Board::new()), &path).await;
    let modified = header_of(&first, header::LAST_MODIFIED).to_owned();
    let request = Request::get(&path)
        .header(header::IF_MODIFIED_SINCE, modified)
        .body(Body::empty())
        .unwrap();
    let response = send(router(dir.path(), Board::new()), request).await;
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), IMMUTABLE);
}

#[tokio::test]
async fn the_video_answers_whole_as_an_immutable_mp4_that_accepts_ranges() {
    let dir = data_dir(true);
    let response = get(
        router(dir.path(), Board::new()),
        &format!("/api/nights/{NIGHT}/video"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header_of(&response, header::CONTENT_TYPE), "video/mp4");
    assert_eq!(header_of(&response, header::ACCEPT_RANGES), "bytes");
    assert_eq!(header_of(&response, header::CACHE_CONTROL), IMMUTABLE);
    assert_eq!(body(response).await, video_bytes());
}

/// `GET` of the fixture's video with the header `Range: <range>`.
async fn video_range(dir: &FsPath, range: &str) -> Response {
    let request = Request::get(format!("/api/nights/{NIGHT}/video"))
        .header(header::RANGE, range)
        .body(Body::empty())
        .unwrap();
    send(router(dir, Board::new()), request).await
}

#[tokio::test]
async fn a_range_of_the_video_answers_206_with_the_bytes_asked_for() {
    let dir = data_dir(true);
    let response = video_range(dir.path(), "bytes=0-99").await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE),
        format!("bytes 0-99/{VIDEO_BYTES}")
    );
    assert_eq!(header_of(&response, header::CONTENT_LENGTH), "100");
    assert_eq!(header_of(&response, header::CACHE_CONTROL), IMMUTABLE);
    assert_eq!(body(response).await, video_bytes()[..100]);
}

#[tokio::test]
async fn an_open_and_a_suffix_range_of_the_video_answer_their_bytes() {
    let dir = data_dir(true);
    let response = video_range(dir.path(), "bytes=990-").await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(body(response).await, video_bytes()[990..]);
    let response = video_range(dir.path(), "bytes=-5").await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE),
        format!("bytes 995-999/{VIDEO_BYTES}")
    );
    assert_eq!(body(response).await, video_bytes()[995..]);
}

#[tokio::test]
async fn a_range_past_the_videos_end_answers_416() {
    let dir = data_dir(true);
    let response = video_range(dir.path(), &format!("bytes={VIDEO_BYTES}-")).await;
    assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        header_of(&response, header::CONTENT_RANGE),
        format!("bytes */{VIDEO_BYTES}")
    );
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
}

#[tokio::test]
async fn a_head_of_the_video_answers_its_length_without_its_bytes() {
    let dir = data_dir(true);
    let request = Request::head(format!("/api/nights/{NIGHT}/video"))
        .body(Body::empty())
        .unwrap();
    let response = send(router(dir.path(), Board::new()), request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, header::CONTENT_LENGTH),
        VIDEO_BYTES.to_string()
    );
    assert_eq!(body(response).await, Vec::<u8>::new());
}

#[tokio::test]
async fn the_video_answers_404_never_cached_before_it_is_made() {
    let dir = data_dir(false);
    let response = get(
        router(dir.path(), Board::new()),
        &format!("/api/nights/{NIGHT}/video"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
}

#[tokio::test]
async fn a_night_that_is_not_kept_answers_404_on_every_route() {
    let dir = data_dir(true);
    // A date's directory with frames but no night.json is not a kept night.
    let unkept = dir.path().join("2026-12-14");
    std::fs::create_dir_all(unkept.join("frames/preview")).unwrap();
    std::fs::write(unkept.join("frames.jsonl"), b"").unwrap();
    std::fs::write(unkept.join("frames").join(FRAME), b"x").unwrap();
    std::fs::write(unkept.join("frames/preview").join(FRAME), b"x").unwrap();
    std::fs::write(unkept.join("2026-12-14.mp4"), b"x").unwrap();
    for night in [
        "2026-12-14",
        "1999-01-01",
        "not-a-night",
        "..",
        ".",
        "..%2F..%2Fetc",
        "..%2F2026-12-15",
        "2026-12-15%2F..%2F2026-12-15",
        "%2E%2E",
        "..%5C2026-12-15",
        "2026-12-15%5C..",
        "%2Fetc",
        "2026-12-15%00",
        "%FF",
        "2026-1-5",
    ] {
        for route in [
            "frames".to_owned(),
            "video".to_owned(),
            format!("frames/{FRAME}"),
            format!("previews/{FRAME}"),
        ] {
            let path = format!("/api/nights/{night}/{route}");
            let response = get(router(dir.path(), Board::new()), &path).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "GET {path}");
            assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
        }
    }
}

#[tokio::test]
async fn a_file_that_is_not_one_of_the_nights_frames_answers_404() {
    let dir = data_dir(true);
    // Another night's frame is not this night's.
    let other = dir.path().join("2026-12-14");
    std::fs::create_dir_all(other.join("frames")).unwrap();
    std::fs::write(other.join("night.json"), b"{}").unwrap();
    std::fs::write(other.join("frames/20261215T030000Z.jpg"), b"x").unwrap();
    for file in [
        "19990101T000000Z.jpg",
        "20261215T030000Z.jpg",
        "night.json",
        "frames.jsonl",
        "preview",
        "2026-12-15.mp4",
        "..",
        "..%2Fnight.json",
        "..%2F..%2Fstate.json",
        "..%2F..%2Flatest.jpg",
        "..%5Cnight.json",
        "%2E%2E%2Fnight.json",
        "preview%2F20261216T030000Z.jpg",
        "%2Fetc%2Fpasswd",
        "20261216T030000Z.jpg%00",
        "20261216T030000Z.JPG",
        "%FF",
    ] {
        for route in ["frames", "previews"] {
            let path = format!("/api/nights/{NIGHT}/{route}/{file}");
            let response = get(router(dir.path(), Board::new()), &path).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "GET {path}");
        }
    }
}

#[tokio::test]
async fn a_file_gone_before_it_opens_answers_404_never_cached() {
    let dir = tempfile::tempdir().unwrap();
    let request = Request::get("/").body(Body::empty()).unwrap();
    let response = serve(&dir.path().join(FRAME), request).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
}

#[tokio::test]
async fn the_page_answers_as_html_never_cached() {
    let dir = data_dir(true);
    let board = Board::new();
    board.update(|status| status.window = Some(window()));
    let response = get(router(dir.path(), board), "/").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, header::CONTENT_TYPE),
        "text/html; charset=utf-8"
    );
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
    let page = String::from_utf8(body(response).await).unwrap();
    assert!(page.contains(r#"data-night="2026-12-15""#), "{page}");
    assert!(
        page.contains(r#"src="api/nights/2026-12-15/video""#),
        "{page}"
    );
    assert!(page.contains(r#"src="api/latest.jpg?v="#), "{page}");
}

#[tokio::test]
async fn the_page_answers_before_the_data_directory_holds_anything() {
    let dir = tempfile::tempdir().unwrap();
    let response = get(router(&dir.path().join("missing"), Board::new()), "/").await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = String::from_utf8(body(response).await).unwrap();
    assert!(page.contains(r#"<div class="videos"></div>"#), "{page}");
    assert!(!page.contains("api/latest.jpg"), "{page}");
}

#[tokio::test]
async fn the_latest_frames_panel_answers_as_an_html_fragment_never_cached() {
    let dir = data_dir(false);
    let board = Board::new();
    board.update(|status| status.state = LoopState::Recording);
    let response = get(router(dir.path(), board), &format!("/{LATEST_PANEL}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_of(&response, header::CONTENT_TYPE),
        "text/html; charset=utf-8"
    );
    assert_eq!(header_of(&response, header::CACHE_CONTROL), NO_CACHE);
    let panel = String::from_utf8(body(response).await).unwrap();
    assert!(!panel.contains("<html"), "{panel}");
    assert!(panel.contains(r#"data-state="recording""#), "{panel}");
    assert!(panel.contains(r#"src="api/latest.jpg?v="#), "{panel}");
}

#[tokio::test]
async fn the_latest_frames_panel_names_the_clocks_night_and_the_newest_video() {
    let dir = data_dir(true);
    let board = Board::new();
    board.update(|status| status.window = Some(window()));
    let response = get(router(dir.path(), board), &format!("/{LATEST_PANEL}")).await;
    let panel = String::from_utf8(body(response).await).unwrap();
    assert!(
        panel.starts_with(
            r#"<div class="panel" data-night="2026-12-15" data-newest-video="2026-12-15">"#
        ),
        "{panel}"
    );
}

#[test]
fn latest_jpgs_version_changes_when_it_is_written_again() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(latest_version(dir.path()), None);
    let path = dir.path().join(LATEST_FILE);
    std::fs::write(&path, b"one").unwrap();
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000))
        .unwrap();
    let first = latest_version(dir.path()).unwrap();
    assert_eq!(first, "1000000000000");
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_060))
        .unwrap();
    assert_ne!(latest_version(dir.path()).unwrap(), first);
}
