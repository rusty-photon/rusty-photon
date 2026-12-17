//! Step definitions for `night.feature`: rp at a site the harness computes
//! to be in the night or the day, pier-cam's start, its state and frames on
//! `GET /api/status`, and the night's directory. The rp, start and status
//! steps serve every feature.

use std::path::Path;
use std::time::{Duration, Instant};

use bdd_infra::restart_relay::RestartRelay;
use bdd_infra::rp_harness::{ComputedSky, McpTestClient};
use cucumber::{given, then, when};
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Value};

use crate::world::{civil_twilight, PierCamWorld};

/// How often a step that watches a window samples what it watches.
const SAMPLE: Duration = Duration::from_millis(250);

#[given("rp is running at a site whose dusk has passed")]
async fn rp_at_night_site(world: &mut PierCamWorld) {
    let sky = ComputedSky::night_at(Timestamp::now());
    world
        .start_rp(Some((sky.latitude_degrees(), sky.longitude_degrees())))
        .await;
}

#[given("rp is running at a site whose dawn has passed")]
async fn rp_at_morning_site(world: &mut PierCamWorld) {
    let sky = ComputedSky::morning_at(Timestamp::now());
    world
        .start_rp(Some((sky.latitude_degrees(), sky.longitude_degrees())))
        .await;
}

#[given("rp is running with no site")]
async fn rp_without_site(world: &mut PierCamWorld) {
    world.start_rp(None).await;
}

#[given("rp does not answer")]
async fn rp_does_not_answer(world: &mut PierCamWorld) {
    world.rp_relay = Some(RestartRelay::start().await);
}

#[when("rp stops")]
async fn rp_stops(world: &mut PierCamWorld) {
    world.stop_rp().await;
}

#[given(
    expr = "pier-cam is started with a capture interval of {string} and an exposure_max of {string}"
)]
#[when(
    expr = "pier-cam is started with a capture interval of {string} and an exposure_max of {string}"
)]
async fn started_with_interval(world: &mut PierCamWorld, interval: String, exposure_max: String) {
    world
        .start_pier_cam(&[
            ("/capture/interval", json!(interval)),
            ("/capture/exposure_max", json!(exposure_max)),
        ])
        .await;
}

#[when(expr = "pier-cam is started with a dusk_offset of {string} and a dawn_offset of {string}")]
async fn started_with_offsets(world: &mut PierCamWorld, dusk: String, dawn: String) {
    world
        .start_pier_cam(&[
            ("/night/dusk_offset", json!(dusk)),
            ("/night/dawn_offset", json!(dawn)),
        ])
        .await;
}

/// pier-cam with its night's dawn moved, by `night.dawn_offset`, to
/// `seconds` from now: the offset is read from rp's civil twilight for the
/// night that holds the present moment.
#[given(
    expr = "pier-cam is started with a capture interval of {string}, an exposure_max of {string} and its dawn {int} seconds away"
)]
#[when(
    expr = "pier-cam is started with a capture interval of {string}, an exposure_max of {string} and its dawn {int} seconds away"
)]
async fn started_with_dawn_away(
    world: &mut PierCamWorld,
    interval: String,
    exposure_max: String,
    seconds: i64,
) {
    let (night, _, end) = world.civil_night_now().await;
    let dawn = Timestamp::now() + SignedDuration::from_secs(seconds);
    let offset = dawn.duration_since(end);
    world.tonight = Some(night);
    world.dawn = Some(dawn);
    world
        .start_pier_cam(&[
            ("/capture/interval", json!(interval)),
            ("/capture/exposure_max", json!(exposure_max)),
            (
                "/night/dawn_offset",
                json!(format!("{}s", offset.as_secs())),
            ),
        ])
        .await;
}

#[when("pier-cam restarts")]
#[when("pier-cam is started again")]
async fn pier_cam_restarts(world: &mut PierCamWorld) {
    world.restart_pier_cam().await;
}

#[when("pier-cam is stopped until its dawn has passed")]
async fn stopped_until_dawn(world: &mut PierCamWorld) {
    world.stop_pier_cam().await;
    let dawn = world.dawn.expect("the scenario moved no dawn");
    let wait = Timestamp::now().duration_until(dawn) + SignedDuration::from_secs(2);
    if let Ok(wait) = Duration::try_from(wait) {
        tokio::time::sleep(wait).await;
    }
}

#[given(expr = "pier-cam's state becomes {string}")]
#[then(expr = "pier-cam's state becomes {string}")]
async fn state_becomes(world: &mut PierCamWorld, state: String) {
    world
        .wait_for_status(&format!("the state {state:?}"), |body| {
            body["state"] == state.as_str()
        })
        .await;
}

#[given(expr = "pier-cam has taken at least {int} frame(s) tonight")]
#[then(expr = "pier-cam has taken at least {int} frame(s) tonight")]
async fn taken_at_least(world: &mut PierCamWorld, frames: u64) {
    world
        .wait_for_status(&format!("at least {frames} frames tonight"), |body| {
            body["frames_tonight"].as_u64().is_some_and(|n| n >= frames)
        })
        .await;
}

#[then(expr = "pier-cam takes at least {int} more frames tonight")]
async fn takes_more(world: &mut PierCamWorld, more: u64) {
    let from = world.frames_tonight().await;
    world
        .wait_for_status(&format!("{more} frames after the {from} taken"), |body| {
            body["frames_tonight"]
                .as_u64()
                .is_some_and(|n| n >= from + more)
        })
        .await;
}

#[then(expr = "pier-cam takes no frame for {int} seconds")]
async fn takes_no_frame(world: &mut PierCamWorld, seconds: u64) {
    let from = world.frames_tonight().await;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        let status = world.status().await;
        if let Ok(status) = status {
            assert_eq!(
                status["frames_tonight"].as_u64(),
                Some(from),
                "pier-cam took a frame: {status}"
            );
        }
        tokio::time::sleep(SAMPLE).await;
    }
}

#[then(expr = "OmniSim's camera starts no exposure for {int} seconds")]
async fn no_exposure(world: &mut PierCamWorld, seconds: u64) {
    let started = world.omnisim_camera_read("lastexposurestarttime").await;
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        // CameraState 2 is cameraExposing.
        let state = world.omnisim_camera_read("camerastate").await;
        assert_ne!(state, Ok(json!(2)), "OmniSim's camera is exposing");
        tokio::time::sleep(SAMPLE).await;
    }
    assert_eq!(
        world.omnisim_camera_read("lastexposurestarttime").await,
        started,
        "OmniSim's camera started an exposure"
    );
}

#[then(expr = "GET {string} answers {int}")]
async fn get_answers(world: &mut PierCamWorld, path: String, status: u16) {
    let answer = world.get(&path).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        answer.status,
        status,
        "GET {path}: {}",
        String::from_utf8_lossy(&answer.body)
    );
    world.last_answer = Some(answer);
}

#[then(expr = "GET {string} answers {int} with the header {string} of {string}")]
async fn get_answers_with_header(
    world: &mut PierCamWorld,
    path: String,
    status: u16,
    name: String,
    value: String,
) {
    get_answers(world, path.clone(), status).await;
    let answer = world.last_answer.as_ref().expect("an answer");
    assert_eq!(
        answer.header(&name).as_deref(),
        Some(value.as_str()),
        "GET {path}: {name}"
    );
}

/// The regular files directly in `dir` whose names end with `suffix`.
pub fn files_ending(dir: &Path, suffix: &str) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(suffix))
        })
        .collect();
    files.sort();
    files
}

#[then(
    expr = "the night's directory holds a JPEG under {string} and a line of {string} for each frame taken"
)]
async fn frames_on_disk(world: &mut PierCamWorld, frames: String, jsonl: String) {
    // `frames_tonight` is the count of the record's lines, so the record is
    // held to the files rather than to that count: every line names a JPEG
    // and its preview, and every JPEG is listed. A frame's files are written
    // before its line, so the JPEGs are listed before the record is read,
    // and the one frame being written may be there without its line yet.
    let taken = world.frames_tonight().await;
    let dir = world.night_dir().await;
    let frames_dir = dir.join(&frames);
    let jpegs: Vec<String> = files_ending(&frames_dir, ".jpg")
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    let record = std::fs::read_to_string(dir.join(&jsonl)).unwrap();
    let listed: Vec<String> = record
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let line: Value = serde_json::from_str(line).unwrap();
            line["file"]
                .as_str()
                .unwrap_or_else(|| panic!("a line of {jsonl} names no file: {line}"))
                .to_owned()
        })
        .collect();
    assert!(
        listed.len() >= usize::try_from(taken).unwrap(),
        "{} lines of {jsonl} for {taken} frames taken",
        listed.len()
    );
    for file in &listed {
        for path in [frames_dir.join(file), frames_dir.join("preview").join(file)] {
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{jsonl} lists {}: {e}", path.display()));
            assert!(
                bytes.starts_with(&[0xFF, 0xD8]),
                "{} is not a JPEG",
                path.display()
            );
        }
    }
    let unlisted: Vec<&String> = jpegs.iter().filter(|jpeg| !listed.contains(jpeg)).collect();
    assert!(
        unlisted.len() <= 1,
        "JPEGs under {frames} that {jsonl} does not list: {unlisted:?}"
    );
}

#[then(
    "night.json in the night's directory holds the night, dusk and dawn GET /api/status reports"
)]
async fn night_json_matches(world: &mut PierCamWorld) {
    let status = world
        .wait_for_status("a night", |body| body["night"].is_string())
        .await;
    let dir = world.night_dir().await;
    let path = dir.join("night.json");
    // No earlier record holds the night's window: the file is read once it
    // exists (docs/skills/testing.md §5.16, case 2).
    let start = Instant::now();
    while !path.is_file() {
        assert!(
            start.elapsed() < crate::world::WAIT_BUDGET,
            "{} was not written",
            path.display()
        );
        tokio::time::sleep(SAMPLE).await;
    }
    let file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["night"], status["night"], "{file} against {status}");
    for key in ["dusk", "dawn"] {
        assert_eq!(
            time(&file, key),
            time(&status, key),
            "{key}: {file} against {status}"
        );
    }
}

/// The time at `key` of `body`.
fn time(body: &Value, key: &str) -> Timestamp {
    body[key]
        .as_str()
        .unwrap_or_else(|| panic!("no {key} in {body}"))
        .parse()
        .unwrap_or_else(|e| panic!("{key} in {body} is not a time: {e}"))
}

#[then(expr = "the night's dusk is its civil twilight's begin_utc moved by {int} minutes")]
async fn dusk_moved(world: &mut PierCamWorld, minutes: i64) {
    let (begin, _) = reported_night_twilight(world).await;
    let status = world.status().await.unwrap();
    assert_eq!(
        time(&status, "dusk"),
        begin + SignedDuration::from_mins(minutes)
    );
}

#[then(expr = "the night's dawn is its civil twilight's end_utc moved by {int} minutes")]
async fn dawn_moved(world: &mut PierCamWorld, minutes: i64) {
    let (_, end) = reported_night_twilight(world).await;
    let status = world.status().await.unwrap();
    assert_eq!(
        time(&status, "dawn"),
        end + SignedDuration::from_mins(minutes)
    );
}

/// rp's civil twilight for the night the scenario records.
async fn reported_night_twilight(world: &mut PierCamWorld) -> (Timestamp, Timestamp) {
    let night = world.night().await;
    let mcp = McpTestClient::connect(&world.rp_mcp_url())
        .await
        .expect("connect to rp's MCP server");
    civil_twilight(&mcp, &night).await
}

#[then(expr = "pier-cam logs {int} WARN line(s) naming {string} in {int} seconds")]
async fn logs_warn_lines(world: &mut PierCamWorld, count: usize, text: String, seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let lines: Vec<String> = world
        .pier_cam_log()
        .into_iter()
        .filter(|line| line.contains("WARN") && line.contains(&text))
        .collect();
    assert_eq!(lines.len(), count, "{lines:#?}");
}
