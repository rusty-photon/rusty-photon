//! Step definitions for `video.feature`: the night's MP4 read box by box,
//! its samples decoded, and the mark of a night that has no video.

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

/// The big-endian `u16` at `offset` of `data`.
fn u16_at(data: &[u8], offset: usize) -> usize {
    usize::from(u16::from_be_bytes(
        data[offset..offset + 2].try_into().unwrap(),
    ))
}

/// The video's parameter sets, from its `avcC` box, each after a start
/// code: the sequence parameter sets, counted in the low five bits of the
/// box's sixth byte, then the picture parameter sets, counted in the byte
/// after them.
fn parameter_sets(video: &[u8]) -> Vec<u8> {
    let stsd = find(video, &[&STBL[..], &["stsd"]].concat());
    // stsd: version and flags, the entry count, then the entries; avc1: its
    // 78 bytes of visual sample entry, then its boxes.
    let avc1 = find(&stsd[8..], &["avc1"]);
    let avcc = find(&avc1[78..], &["avcC"]);
    assert_eq!(avcc[4] & 0b11, 3, "four-byte NAL unit lengths");
    let mut sets = Vec::new();
    let mut at = 5;
    for mask in [0x1f, 0xff] {
        let count = avcc[at] & mask;
        at += 1;
        for _ in 0..count {
            let size = u16_at(avcc, at);
            sets.extend_from_slice(&[0, 0, 0, 1]);
            sets.extend_from_slice(&avcc[at + 2..at + 2 + size]);
            at += 2 + size;
        }
    }
    sets
}

/// The video's samples in decode order, each as an Annex B access unit: the
/// sample table's sizes (`stsz`), laid out in its chunks (`stco`), so many
/// to a chunk (`stsc`), each NAL unit's four-byte length become a start
/// code.
fn samples(video: &[u8]) -> Vec<Vec<u8>> {
    let stbl = find(video, &STBL);
    let stsz = find(stbl, &["stsz"]);
    let count = u32_at(stsz, 8) as usize;
    let sizes: Vec<usize> = match u32_at(stsz, 4) {
        0 => (0..count)
            .map(|at| u32_at(stsz, 12 + 4 * at) as usize)
            .collect(),
        size => vec![size as usize; count],
    };
    let stco = find(stbl, &["stco"]);
    let chunks: Vec<usize> = (0..u32_at(stco, 4) as usize)
        .map(|at| u32_at(stco, 8 + 4 * at) as usize)
        .collect();
    let stsc = find(stbl, &["stsc"]);
    let runs: Vec<(usize, usize)> = (0..u32_at(stsc, 4) as usize)
        .map(|at| {
            (
                u32_at(stsc, 8 + 12 * at) as usize,
                u32_at(stsc, 12 + 12 * at) as usize,
            )
        })
        .collect();
    let mut samples = Vec::new();
    for (index, offset) in chunks.iter().enumerate() {
        // The last run that starts at or before this chunk, numbered from 1.
        let (_, per_chunk) = *runs
            .iter()
            .rev()
            .find(|(first, _)| *first <= index + 1)
            .expect("a run for every chunk");
        let mut at = *offset;
        for _ in 0..per_chunk {
            let end = at + sizes[samples.len()];
            let mut unit = Vec::new();
            while at < end {
                let size = u32_at(video, at) as usize;
                unit.extend_from_slice(&[0, 0, 0, 1]);
                unit.extend_from_slice(&video[at + 4..at + 4 + size]);
                at += 4 + size;
            }
            samples.push(unit);
        }
    }
    assert_eq!(samples.len(), count, "every sample lies in a chunk");
    samples
}

/// The count `OmniSim`'s camera reads for `member`.
async fn camera_count(world: &PierCamWorld, member: &str) -> u64 {
    world
        .omnisim_camera_read(member)
        .await
        .unwrap_or_else(|e| panic!("{member}: {e}"))
        .as_u64()
        .unwrap_or_else(|| panic!("{member} is not a count"))
}

/// `n` less one when it is odd.
const fn even(n: u64) -> u64 {
    n & !1
}

// The video is decoded by `rusty_h264`'s own decoder, which its crate holds
// bit-exact against Cisco's openh264 and which is pure Rust, so the step
// runs under Bazel on every CI host. The same crate family encodes the
// video, so a fault the encoder and the decoder share would pass here
// unseen: the decoder says the stream decodes, frame for frame and at its
// size, not that another decoder agrees.
#[then(
    "every sample of the night's video decodes to a frame of the camera's full frame, its odd last column or row dropped"
)]
async fn decodes_frame_for_frame(world: &mut PierCamWorld) {
    let video = video(world).await;
    // The camera's full frame at its binning, as pier-cam takes it. pier-cam
    // disconnects it at dawn, once, and it answers its size only connected.
    crate::steps::camera_steps::camera_reads_connected(world, false).await;
    world.set_omnisim_camera_connected(true).await;
    let mut sides = Vec::new();
    for (size, bin) in [("cameraxsize", "binx"), ("cameraysize", "biny")] {
        let side = camera_count(world, size).await / camera_count(world, bin).await;
        sides.push(usize::try_from(even(side)).unwrap());
    }
    let (width, height) = (sides[0], sides[1]);
    let frames = bdd_infra::off_loop(move || {
        let mut decoder = rusty_h264::Decoder::new();
        decoder
            .decode(&parameter_sets(&video))
            .expect("the parameter sets decode");
        samples(&video)
            .iter()
            .enumerate()
            .map(|(at, sample)| {
                let frame = decoder
                    .decode(sample)
                    .unwrap_or_else(|e| panic!("sample {at} does not decode: {e:?}"))
                    .unwrap_or_else(|| panic!("sample {at} decodes to no frame"));
                (frame.width, frame.height)
            })
            .collect::<Vec<_>>()
    })
    .await;
    assert!(frames.len() >= 2, "{} frames", frames.len());
    for (at, size) in frames.iter().enumerate() {
        assert_eq!(*size, (width, height), "frame {at}");
    }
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
