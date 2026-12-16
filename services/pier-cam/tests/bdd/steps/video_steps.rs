//! Step definitions for `video.feature`: the night's MP4 read box by box,
//! and the mark of a night that has no video.

use std::time::Instant;

use cucumber::then;
use serde_json::Value;

use crate::steps::night_steps::files_ending;
use crate::world::{PierCamWorld, WAIT_BUDGET};

/// The boxes directly in `data`: each box's type and its payload.
fn boxes(data: &[u8]) -> Vec<(String, &[u8])> {
    let mut found = Vec::new();
    let mut rest = data;
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[0..4].try_into().unwrap());
        let kind = String::from_utf8_lossy(&rest[4..8]).into_owned();
        let (header, size) = match size {
            0 => (8, rest.len()),
            1 => (
                16,
                usize::try_from(u64::from_be_bytes(rest[8..16].try_into().unwrap())).unwrap(),
            ),
            size => (8, usize::try_from(size).unwrap()),
        };
        assert!(
            size >= header && size <= rest.len(),
            "box {kind:?} of {size} bytes overruns its parent"
        );
        found.push((kind, &rest[header..size]));
        rest = &rest[size..];
    }
    found
}

/// The payload of the box at `path` under `data`, each step the first box
/// of its type.
fn find<'a>(data: &'a [u8], path: &[&str]) -> &'a [u8] {
    path.iter().fold(data, |parent, kind| {
        boxes(parent)
            .into_iter()
            .find(|(found, _)| found == kind)
            .map_or_else(
                || panic!("no {kind:?} box on the path {path:?}"),
                |(_, payload)| payload,
            )
    })
}

/// The big-endian `u32` at `offset` of `data`.
fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap())
}

const STBL: [&str; 5] = ["moov", "trak", "mdia", "minf", "stbl"];

/// The night's video, once pier-cam has made it.
async fn video(world: &mut PierCamWorld) -> Vec<u8> {
    let path = world.video_path().await;
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[then("the night's video is made")]
async fn video_is_made(world: &mut PierCamWorld) {
    let path = world.video_path().await;
    // The video is renamed into place whole, and no earlier record holds
    // it: the file is read once it exists (docs/skills/testing.md §5.16,
    // case 2).
    let start = Instant::now();
    while !path.is_file() {
        assert!(
            start.elapsed() < WAIT_BUDGET,
            "{} was not made within {WAIT_BUDGET:?}",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

#[then(
    expr = "the night's video holds one sample for each JPEG under {string} in the night's directory"
)]
async fn one_sample_per_frame(world: &mut PierCamWorld, frames: String) {
    let jpegs = files_ending(&world.night_dir().await.join(&frames), ".jpg");
    let video = video(world).await;
    // stsz: version and flags, the sample size, then the sample count.
    let stsz = find(&video, &[&STBL[..], &["stsz"]].concat());
    let samples = u32_at(stsz, 8);
    assert_eq!(
        usize::try_from(samples).unwrap(),
        jpegs.len(),
        "{samples} samples for {} frames",
        jpegs.len()
    );
}

#[then(expr = "the night's video has its {string} box ahead of its {string} box")]
async fn box_ahead(world: &mut PierCamWorld, first: String, second: String) {
    let video = video(world).await;
    let order: Vec<String> = boxes(&video).into_iter().map(|(kind, _)| kind).collect();
    let at = |kind: &str| {
        order
            .iter()
            .position(|found| found == kind)
            .unwrap_or_else(|| panic!("no top-level {kind:?} box in {order:?}"))
    };
    assert!(at(&first) < at(&second), "{order:?}");
}

#[then(expr = "the night's video plays at {int} frames a second")]
async fn plays_at(world: &mut PierCamWorld, fps: u32) {
    let video = video(world).await;
    // mdhd, version 0: version and flags, two times, then the timescale;
    // version 1 has 64-bit times.
    let mdhd = find(&video, &["moov", "trak", "mdia", "mdhd"]);
    let timescale = if mdhd[0] == 1 {
        u32_at(mdhd, 20)
    } else {
        u32_at(mdhd, 12)
    };
    // stts: version and flags, the entry count, then (count, delta) pairs.
    let stts = find(&video, &[&STBL[..], &["stts"]].concat());
    let entries = u32_at(stts, 4);
    assert_eq!(entries, 1, "one sample duration for every frame");
    let delta = u32_at(stts, 12);
    assert_eq!(
        timescale / delta,
        fps,
        "timescale {timescale}, delta {delta}"
    );
}

#[then(
    "every sample of the night's video decodes to a frame of the camera's full frame, its odd last column or row dropped"
)]
async fn decodes_frame_for_frame(_world: &mut PierCamWorld) {
    panic!(
        "the suite has no H.264 decoder: the step that decodes the night's video comes with \
         the video's implementation (video.feature)"
    );
}

#[then(expr = "the night's directory holds video.json with a {string}")]
async fn video_json_holds(world: &mut PierCamWorld, key: String) {
    let path = world.night_dir().await.join("video.json");
    let start = Instant::now();
    while !path.is_file() {
        assert!(
            start.elapsed() < WAIT_BUDGET,
            "{} was not written",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let mark: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(mark.get(&key).is_some(), "no {key:?} in {mark}");
}

#[then("the night's directory holds no video")]
async fn no_video(world: &mut PierCamWorld) {
    let path = world.video_path().await;
    assert!(!path.exists(), "{} exists", path.display());
}
