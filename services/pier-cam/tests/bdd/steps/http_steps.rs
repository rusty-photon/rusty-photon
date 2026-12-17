//! Step definitions for `http.feature`: the API's answers, the nights'
//! listings, the frames and previews, and the video's ranges.

use cucumber::gherkin::Step;
use cucumber::then;
use jiff::Timestamp;

use crate::world::{get, Answer, PierCamWorld};

#[then("GET /api/status answers these fields:")]
async fn status_answers_fields(world: &mut PierCamWorld, step: &Step) {
    let status = world.status().await.unwrap_or_else(|e| panic!("{e}"));
    let table = step.table.as_ref().expect("a table of fields");
    for row in table.rows.iter().skip(1) {
        let field = &row[0];
        let pointer = format!("/{}", field.replace('.', "/"));
        assert!(
            status.pointer(&pointer).is_some(),
            "GET /api/status lacks {field}: {status}"
        );
    }
}

#[then(
    expr = "GET \\/api\\/nights lists tonight first, with its frames counted and {string} false"
)]
async fn nights_list_tonight_first(world: &mut PierCamWorld, video: String) {
    let taken = world.frames_tonight().await;
    let night = world.night().await;
    let answer = world
        .get("/api/nights")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(answer.status, 200);
    let nights = answer.json();
    let first = nights
        .as_array()
        .and_then(|nights| nights.first())
        .unwrap_or_else(|| panic!("no night listed: {nights}"));
    assert_eq!(first["night"], night.as_str(), "{nights}");
    assert!(
        first["frames"]
            .as_u64()
            .is_some_and(|frames| frames >= taken),
        "{taken} frames taken: {nights}"
    );
    assert_eq!(first[&video], false, "{nights}");
}

#[then(
    expr = "tonight's frames list holds at least {int} frames in time order, each with {string}, {string}, {string}, {string} and {string}"
)]
async fn frames_list(
    world: &mut PierCamWorld,
    least: usize,
    first: String,
    second: String,
    third: String,
    fourth: String,
    fifth: String,
) {
    let night = world.night().await;
    let answer = world
        .get(&format!("/api/nights/{night}/frames"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(answer.status, 200);
    let frames = answer.json().as_array().cloned().expect("a list of frames");
    assert!(frames.len() >= least, "{} frames", frames.len());
    for frame in &frames {
        for key in [&first, &second, &third, &fourth, &fifth] {
            assert!(frame.get(key).is_some(), "no {key:?} in {frame}");
        }
    }
    let times: Vec<Timestamp> = frames
        .iter()
        .map(|frame| {
            frame["time"]
                .as_str()
                .and_then(|time| time.parse().ok())
                .unwrap_or_else(|| panic!("no time in {frame}"))
        })
        .collect();
    assert!(
        times.windows(2).all(|pair| pair[0] < pair[1]),
        "not in time order: {times:?}"
    );
    world.frames_list = frames;
}

/// `GET` of each listed frame under the night's `route`.
async fn each_listed_frame(world: &mut PierCamWorld, route: &str) -> Vec<Answer> {
    let night = world.night().await;
    let mut answers = Vec::new();
    for frame in &world.frames_list {
        let file = frame["file"].as_str().expect("a file name");
        let path = format!("/api/nights/{night}/{route}/{file}");
        answers.push(world.get(&path).await.unwrap_or_else(|e| panic!("{e}")));
    }
    assert!(!answers.is_empty(), "no frame was listed");
    answers
}

#[then(
    expr = "each listed frame answers {int} under {string} with the header {string} of {string}"
)]
async fn each_frame_answers_with_header(
    world: &mut PierCamWorld,
    status: u16,
    route: String,
    name: String,
    value: String,
) {
    for answer in each_listed_frame(world, &route).await {
        assert_eq!(answer.status, status);
        assert_eq!(answer.header(&name).as_deref(), Some(value.as_str()));
    }
}

#[then(expr = "each listed frame answers {int} under {string} with a JPEG {int} pixels wide")]
async fn each_frame_answers_a_jpeg_wide(
    world: &mut PierCamWorld,
    status: u16,
    route: String,
    width: u16,
) {
    for answer in each_listed_frame(world, &route).await {
        assert_eq!(answer.status, status);
        assert_eq!(jpeg_width(&answer.body), width);
    }
}

/// The width a JPEG's start-of-frame segment gives.
fn jpeg_width(jpeg: &[u8]) -> u16 {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "not a JPEG");
    let mut at = 2;
    while at + 4 <= jpeg.len() {
        assert_eq!(jpeg[at], 0xFF, "a JPEG segment starts with 0xFF");
        let marker = jpeg[at + 1];
        let length = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
        // SOF0 to SOF15, less DHT (C4), JPG (C8) and DAC (CC): length,
        // precision, height, then width.
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            return u16::from_be_bytes([jpeg[at + 7], jpeg[at + 8]]);
        }
        at += 2 + length;
    }
    panic!("the JPEG has no start-of-frame segment");
}

/// `GET` of the night's video with `headers`.
async fn get_video(world: &mut PierCamWorld, headers: &[(&str, &str)]) -> Answer {
    let night = world.night().await;
    get(
        &format!("{}/api/nights/{night}/video", world.pier_cam_url()),
        headers,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

#[then(expr = "a GET of the night's video answers {int}")]
async fn video_answers(world: &mut PierCamWorld, status: u16) {
    let answer = get_video(world, &[]).await;
    assert_eq!(answer.status, status);
}

#[then(expr = "a GET of the night's video answers {int} with the header {string} of {string}")]
async fn video_answers_with_header(
    world: &mut PierCamWorld,
    status: u16,
    name: String,
    value: String,
) {
    let answer = get_video(world, &[]).await;
    assert_eq!(answer.status, status);
    assert_eq!(answer.header(&name).as_deref(), Some(value.as_str()));
}

#[then(
    expr = "a GET of the night's video with the header {string} of {string} answers {int} with the first {int} bytes of the file"
)]
async fn video_range(
    world: &mut PierCamWorld,
    name: String,
    value: String,
    status: u16,
    bytes: usize,
) {
    let answer = get_video(world, &[(name.as_str(), value.as_str())]).await;
    assert_eq!(answer.status, status);
    let file = std::fs::read(world.video_path().await).unwrap();
    assert_eq!(answer.body, file[..bytes]);
    world.last_answer = Some(answer);
}

#[then(expr = "that answer's {string} is {string} and the file's length")]
async fn answer_header_with_length(world: &mut PierCamWorld, name: String, prefix: String) {
    let length = std::fs::metadata(world.video_path().await).unwrap().len();
    let answer = world.last_answer.as_ref().expect("an answer");
    assert_eq!(answer.header(&name), Some(format!("{prefix}{length}")));
}

#[then(expr = "GET {string} of tonight answers {int}")]
async fn get_of_tonight_answers(world: &mut PierCamWorld, route: String, status: u16) {
    let night = world.night().await;
    let path = format!("/api/nights/{night}/{route}");
    let answer = world.get(&path).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(answer.status, status, "GET {path}");
}
