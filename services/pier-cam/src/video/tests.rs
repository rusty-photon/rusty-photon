//! The night's video: the conversion of a frame, the reading back of its
//! JPEG, the MP4, and the maker of the nights' videos over fixture
//! directories.

use std::sync::Mutex;
use std::time::Duration;

use jpeg_encoder::ColorType;
use serde_json::{json, Value};

use super::h264::H264;
use super::*;
use crate::config::RetentionConfig;
use crate::frames::file_name;
use crate::night::{NightWindow, NIGHT_FILE};
use crate::time::test_clock::TokioClock;

/// The present instant of the makers' tests: in the night of 2026-12-15.
const NOW: &str = "2026-12-16T02:00:00Z";

fn utc(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

fn video(fps: u32, qp: u8) -> VideoConfig {
    serde_json::from_value(json!({ "fps": fps, "qp": qp })).unwrap()
}

/// A `width` × `height` JPEG of `colour`'s pixels, at quality 100.
fn jpeg(width: u16, height: u16, colour: ColorType, pixel: &[u8]) -> Vec<u8> {
    let pixels: Vec<u8> = (0..usize::from(width) * usize::from(height))
        .flat_map(|_| pixel.iter().copied())
        .collect();
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 100)
        .encode(&pixels, width, height, colour)
        .unwrap();
    out
}

fn rgb_jpeg(width: u16, height: u16, rgb: [u8; 3]) -> Vec<u8> {
    jpeg(width, height, ColorType::Rgb, &rgb)
}

fn grey_jpeg(width: u16, height: u16, grey: u8) -> Vec<u8> {
    jpeg(width, height, ColorType::Luma, &[grey])
}

/// The night `night`'s directory under `data_dir`, holding its
/// `night.json` with `dawn` and `frames` under `frames/`, a frame a second
/// from `2026-12-16T00:00:00Z`.
fn night_with(data_dir: &Path, night: &str, dawn: &str, frames: &[Vec<u8>]) -> PathBuf {
    let dir = data_dir.join(night);
    std::fs::create_dir_all(dir.join(FRAMES_DIR)).unwrap();
    let window = NightWindow {
        night: date(night),
        dusk: utc(dawn) - jiff::SignedDuration::from_hours(12),
        dawn: utc(dawn),
    };
    std::fs::write(dir.join(NIGHT_FILE), serde_json::to_vec(&window).unwrap()).unwrap();
    for (second, frame) in frames.iter().enumerate() {
        let time = utc("2026-12-16T00:00:00Z") + jiff::SignedDuration::from_secs(second as i64);
        std::fs::write(dir.join(FRAMES_DIR).join(file_name(time)), frame).unwrap();
    }
    dir
}

/// The names in `dir`.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// --- An MP4, read box by box ---

/// The boxes directly in `data`: each box's type and its payload.
fn boxes(data: &[u8]) -> Vec<(String, &[u8])> {
    let mut found = Vec::new();
    let mut rest = data;
    while rest.len() >= 8 {
        let size = u32::from_be_bytes(rest[0..4].try_into().unwrap()) as usize;
        let kind = String::from_utf8_lossy(&rest[4..8]).into_owned();
        found.push((kind, &rest[8..size]));
        rest = &rest[size..];
    }
    found
}

/// The payload of the box at `path` under `data`.
fn find<'a>(data: &'a [u8], path: &[&str]) -> &'a [u8] {
    path.iter().fold(data, |parent, kind| {
        boxes(parent)
            .into_iter()
            .find(|(found, _)| found == kind)
            .unwrap_or_else(|| panic!("no {kind:?} box on {path:?}"))
            .1
    })
}

fn u32_at(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap())
}

fn u16_at(data: &[u8], offset: usize) -> usize {
    usize::from(u16::from_be_bytes(
        data[offset..offset + 2].try_into().unwrap(),
    ))
}

const STBL: [&str; 5] = ["moov", "trak", "mdia", "minf", "stbl"];

/// The top-level boxes' types, in order.
fn top_level(mp4: &[u8]) -> Vec<String> {
    boxes(mp4).into_iter().map(|(kind, _)| kind).collect()
}

/// The frame rate the track plays at: its timescale over its one sample
/// duration.
fn fps_of(mp4: &[u8]) -> u32 {
    let mdhd = find(mp4, &["moov", "trak", "mdia", "mdhd"]);
    let timescale = u32_at(mdhd, 12);
    let stts = find(mp4, &[&STBL[..], &["stts"]].concat());
    assert_eq!(u32_at(stts, 4), 1, "one sample duration");
    timescale / u32_at(stts, 12)
}

/// Every sample of the MP4's one track, decoded by `rusty_h264`'s decoder,
/// its parameter sets from the `avcC` box first: one picture each.
fn decoded(mp4: &[u8]) -> Vec<rusty_h264::YuvFrame> {
    let stbl = find(mp4, &STBL);
    let stsz = find(stbl, &["stsz"]);
    let sizes: Vec<usize> = (0..u32_at(stsz, 8) as usize)
        .map(|at| u32_at(stsz, 12 + 4 * at) as usize)
        .collect();
    let stco = find(stbl, &["stco"]);
    let offsets: Vec<usize> = (0..u32_at(stco, 4) as usize)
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
    let stsd = find(stbl, &["stsd"]);
    let avc1 = find(&stsd[8..], &["avc1"]);
    let avcc = find(&avc1[78..], &["avcC"]);
    // The sequence parameter sets, counted in the low five bits of byte 5,
    // then the picture parameter sets, counted in the byte after them.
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
    let mut decoder = rusty_h264::Decoder::new();
    decoder.decode(&sets).unwrap();
    let mut pictures = Vec::new();
    let mut sample = 0;
    for (chunk, offset) in offsets.iter().enumerate() {
        let per_chunk = runs
            .iter()
            .rev()
            .find(|(first, _)| *first <= chunk + 1)
            .unwrap()
            .1;
        let mut at = *offset;
        for _ in 0..per_chunk {
            let end = at + sizes[sample];
            let mut annex_b = Vec::new();
            while at < end {
                let size = u32_at(mp4, at) as usize;
                annex_b.extend_from_slice(&[0, 0, 0, 1]);
                annex_b.extend_from_slice(&mp4[at + 4..at + 4 + size]);
                at += 4 + size;
            }
            pictures.push(
                decoder
                    .decode(&annex_b)
                    .unwrap()
                    .unwrap_or_else(|| panic!("sample {sample} holds no picture")),
            );
            sample += 1;
        }
    }
    assert_eq!(sample, sizes.len(), "every sample is in a chunk");
    pictures
}

// --- The conversion of a frame ---

/// The picture of one 2 × 2 block of `rgb`.
fn block(rgb: [[u8; 3]; 4]) -> Picture {
    from_rgb(&rgb.concat(), 2, 2).unwrap()
}

#[test]
fn the_primaries_white_and_black_are_their_bt709_video_range_values() {
    for (rgb, (y, cb, cr)) in [
        ([255, 255, 255], (235, 128, 128)),
        ([0, 0, 0], (16, 128, 128)),
        ([255, 0, 0], (63, 102, 240)),
        ([0, 255, 0], (173, 42, 26)),
        ([0, 0, 255], (32, 240, 118)),
    ] {
        let picture = block([rgb; 4]);
        assert_eq!(
            (picture.y, picture.cb, picture.cr),
            (vec![y; 4], vec![cb], vec![cr]),
            "{rgb:?}"
        );
    }
}

#[test]
fn chroma_is_the_mean_of_each_two_by_two_block_and_luma_runs_row_by_row() {
    let (red, black) = ([255, 0, 0], [0, 0, 0]);
    let picture = block([red, black, black, black]);
    assert_eq!(picture.y, [63, 16, 16, 16]);
    // Red's colour differences, a quarter of them: Cb −0.1146 and Cr 0.5.
    assert_eq!((picture.cb, picture.cr), (vec![122], vec![156]));
    let picture = from_rgb(
        &[[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 0, 255]].concat(),
        4,
        1,
    );
    assert_eq!(picture, None, "a single row has no 2 × 2 block");
}

#[test]
fn the_rows_of_a_wider_frame_run_row_by_row_and_its_blocks_across() {
    let (white, black, red) = ([255, 255, 255], [0, 0, 0], [255, 0, 0]);
    let rows = [[white, black, red, red], [black, white, red, red]];
    let picture = from_rgb(&rows.concat().concat(), 4, 2).unwrap();
    assert_eq!((picture.width, picture.height), (4, 2));
    assert_eq!(picture.y, [235, 16, 63, 63, 16, 235, 63, 63]);
    assert_eq!((picture.cb, picture.cr), (vec![128, 102], vec![128, 240]));
}

#[test]
fn an_odd_last_column_and_row_are_dropped() {
    let (white, black) = ([255, 255, 255], [0, 0, 0]);
    let rows = [
        [black, black, white],
        [black, black, white],
        [white, white, white],
    ];
    let picture = from_rgb(&rows.concat().concat(), 3, 3).unwrap();
    assert_eq!((picture.width, picture.height), (2, 2));
    assert_eq!(
        (picture.y, picture.cb, picture.cr),
        (vec![16; 4], vec![128], vec![128])
    );
}

#[test]
fn a_grey_frame_gives_its_luma_and_neutral_chroma() {
    let picture = from_grey(&[0, 255, 128, 64, 9, 9], 3, 2).unwrap();
    assert_eq!((picture.width, picture.height), (2, 2));
    assert_eq!(picture.y, [16, 235, 71, 24]);
    assert_eq!((picture.cb, picture.cr), (vec![128], vec![128]));
}

#[test]
fn pixels_that_do_not_fill_the_frame_or_leave_none_make_no_picture() {
    assert_eq!(from_rgb(&[0; 9], 2, 2), None);
    assert_eq!(from_rgb(&[0; 3], 1, 1), None);
    assert_eq!(from_grey(&[0; 3], 2, 2), None);
    assert_eq!(from_grey(&[0; 2], 2, 1), None);
}

// --- A frame read back ---

#[test]
fn a_colour_jpeg_reads_back_as_its_picture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("frame.jpg");
    std::fs::write(&path, rgb_jpeg(17, 9, [255, 0, 0])).unwrap();
    let picture = read_frame(&path).unwrap();
    assert_eq!((picture.width, picture.height), (16, 8));
    let near = |values: &[u8], value: u8| values.iter().all(|v| v.abs_diff(value) <= 3);
    assert!(near(&picture.y, 63), "{:?}", picture.y);
    assert!(near(&picture.cb, 102), "{:?}", picture.cb);
    assert!(near(&picture.cr, 240), "{:?}", picture.cr);
}

#[test]
fn a_grey_jpeg_reads_back_as_its_luma_with_neutral_chroma() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("frame.jpg");
    std::fs::write(&path, grey_jpeg(16, 8, 128)).unwrap();
    let picture = read_frame(&path).unwrap();
    assert_eq!((picture.width, picture.height), (16, 8));
    assert!(
        picture.y.iter().all(|y| y.abs_diff(126) <= 1),
        "{:?}",
        picture.y
    );
    assert!(picture.cb.iter().chain(&picture.cr).all(|c| *c == 128));
}

#[test]
fn a_file_that_is_not_a_jpeg_does_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("frame.jpg");
    std::fs::write(&path, b"no jpeg").unwrap();
    let reason = read_frame(&path).unwrap_err();
    assert!(reason.starts_with("it is not a JPEG"), "{reason}");
    let reason = read_frame(&dir.path().join("gone.jpg")).unwrap_err();
    assert!(reason.starts_with("it does not read"), "{reason}");
}

// --- The night's frames ---

#[test]
fn the_frames_are_the_files_of_frames_named_as_a_frame_is_in_time_order() {
    let dir = tempfile::tempdir().unwrap();
    let frames_dir = dir.path().join(FRAMES_DIR);
    std::fs::create_dir_all(frames_dir.join("preview")).unwrap();
    for name in [
        "20261216T030000Z.jpg",
        "20261215T235959Z.jpg",
        "20261216T000000Z.jpg",
        ".tmpAbC123",
        "20261216T030000Z.jpg.tmp",
        "notes.txt",
        "preview/20261216T040000Z.jpg",
    ] {
        std::fs::write(frames_dir.join(name), b"").unwrap();
    }
    std::fs::create_dir(frames_dir.join("20261216T050000Z.jpg")).unwrap();
    let found: Vec<String> = frames(dir.path())
        .unwrap()
        .into_iter()
        .map(|path| {
            path.strip_prefix(&frames_dir)
                .unwrap()
                .display()
                .to_string()
        })
        .collect();
    assert_eq!(
        found,
        [
            "20261215T235959Z.jpg",
            "20261216T000000Z.jpg",
            "20261216T030000Z.jpg"
        ]
    );
}

#[test]
fn a_night_with_no_frames_directory_has_no_frames() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(frames(dir.path()).unwrap(), Vec::<PathBuf>::new());
}

// --- The video ---

/// The night's frames under a fresh directory, and where its video goes.
fn written(frames: &[Vec<u8>]) -> (tempfile::TempDir, Vec<PathBuf>, PathBuf) {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-15", "2026-12-16T06:00:00Z", frames);
    let files = super::frames(&dir).unwrap();
    let path = dir.join(video_file(date("2026-12-15")));
    (data, files, path)
}

/// Three frames of 64 × 48, each another colour.
fn three_frames() -> Vec<Vec<u8>> {
    [[200, 30, 30], [30, 200, 30], [30, 30, 200]]
        .map(|rgb| rgb_jpeg(64, 48, rgb))
        .to_vec()
}

#[test]
fn the_video_is_a_fast_start_mp4_with_one_sample_for_each_frame() {
    let (_data, files, path) = written(&three_frames());
    let made = write(
        &H264,
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap();
    let mp4 = std::fs::read(&path).unwrap();
    assert_eq!(
        made,
        Made {
            frames: 3,
            left_out: 0,
            bytes: mp4.len() as u64,
        }
    );
    assert_eq!(top_level(&mp4), ["ftyp", "moov", "mdat"]);
    assert_eq!(fps_of(&mp4), 30);
    let pictures = decoded(&mp4);
    assert_eq!(pictures.len(), 3);
    for (picture, (red, green)) in
        pictures
            .iter()
            .zip([(true, false), (false, true), (false, false)])
    {
        assert_eq!((picture.width, picture.height), (64, 48));
        // The first frame's red shows in its Cr, the second's green in a
        // low Cr and Cb, the third's blue in its Cb.
        let (cb, cr) = (i32::from(picture.u[0]), i32::from(picture.v[0]));
        assert_eq!(cr > 160, red, "Cr {cr}");
        assert_eq!(cb < 100 && cr < 100, green, "Cb {cb}, Cr {cr}");
    }
}

#[test]
fn the_video_plays_at_video_fps() {
    let (_data, files, path) = written(&three_frames());
    write(
        &H264,
        &path,
        &files,
        video(12, 28),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(fps_of(&std::fs::read(&path).unwrap()), 12);
}

#[test]
fn a_frame_that_does_not_read_is_left_out() {
    let mut frames = three_frames();
    frames[1] = b"no jpeg".to_vec();
    let (_data, files, path) = written(&frames);
    let made = write(
        &H264,
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!((made.frames, made.left_out), (2, 1));
    assert_eq!(decoded(&std::fs::read(&path).unwrap()).len(), 2);
}

#[test]
fn a_frame_whose_size_is_not_the_first_frames_is_left_out() {
    let mut frames = three_frames();
    frames.insert(0, b"no jpeg".to_vec());
    frames[2] = rgb_jpeg(32, 48, [30, 200, 30]);
    let (_data, files, path) = written(&frames);
    let made = write(
        &H264,
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        (made.frames, made.left_out),
        (2, 2),
        "the size is the first readable frame's"
    );
    let pictures = decoded(&std::fs::read(&path).unwrap());
    assert!(pictures.iter().all(|picture| picture.width == 64));
}

#[test]
fn fewer_than_two_frames_that_read_fail_the_video_and_leave_nothing() {
    let (_data, files, path) = written(&[rgb_jpeg(64, 48, [1, 2, 3]), b"x".to_vec()]);
    let unmade = write(
        &H264,
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(
        unmade,
        Unmade::Failed("1 of the night's 2 frames read, and a video needs at least two".to_owned())
    );
    let dir = path.parent().unwrap();
    assert_eq!(names(dir), [FRAMES_DIR, NIGHT_FILE]);
}

#[test]
fn a_night_none_of_whose_frames_reads_has_no_video() {
    let (_data, files, path) = written(&[b"x".to_vec(), b"y".to_vec()]);
    let unmade = write(
        &H264,
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(
        unmade,
        Unmade::Failed("none of the night's 2 frames reads".to_owned())
    );
    assert!(!path.exists());
}

#[test]
fn a_failing_encoder_fails_the_video_and_leaves_nothing() {
    let (_data, files, path) = written(&three_frames());
    let encoder = Fake {
        fail: Some("the encoder broke".to_owned()),
        ..Fake::default()
    };
    let unmade = write(
        &encoder,
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(unmade, Unmade::Failed("the encoder broke".to_owned()));
    assert_eq!(names(path.parent().unwrap()), [FRAMES_DIR, NIGHT_FILE]);
}

#[test]
fn a_stop_leaves_no_video() {
    let (_data, files, path) = written(&three_frames());
    let stop = CancellationToken::new();
    stop.cancel();
    let unmade = write(&H264, &path, &files, video(30, 28), &stop).unwrap_err();
    assert_eq!(unmade, Unmade::Stopped);
    assert_eq!(names(path.parent().unwrap()), [FRAMES_DIR, NIGHT_FILE]);
}

// --- The nights' videos ---

/// The service's encoder, failing as a test says, held at the start of each
/// video until a test lets it go, and keeping the first luma sample of each
/// video's first picture.
#[derive(Default)]
struct Fake {
    fail: Option<String>,
    gate: Option<Mutex<std::sync::mpsc::Receiver<()>>>,
    firsts: Arc<Mutex<Vec<u8>>>,
}

struct FakeStream {
    inner: h264::H264Stream,
    fail: Option<String>,
    firsts: Option<Arc<Mutex<Vec<u8>>>>,
}

impl Encoder for Fake {
    type Stream = FakeStream;

    const CODEC: VideoCodec = VideoCodec::H264;

    fn start(&self, width: usize, height: usize, video: VideoConfig) -> Result<FakeStream, String> {
        if let Some(gate) = &self.gate {
            gate.lock().unwrap().recv().unwrap();
        }
        Ok(FakeStream {
            inner: H264.start(width, height, video)?,
            fail: self.fail.clone(),
            firsts: Some(Arc::clone(&self.firsts)),
        })
    }
}

impl EncodeStream for FakeStream {
    fn encode(&mut self, picture: Picture) -> Result<Vec<Sample>, String> {
        if let Some(firsts) = self.firsts.take() {
            firsts.lock().unwrap().push(picture.y[0]);
        }
        match &self.fail {
            Some(reason) => Err(reason.clone()),
            None => self.inner.encode(picture),
        }
    }

    fn finish(self) -> Result<Vec<Sample>, String> {
        self.inner.finish()
    }
}

/// A maker of the videos under `data_dir` with `encoder`, at [`NOW`].
fn maker(
    data_dir: &Path,
    encoder: Fake,
) -> (Videos<Fake, TokioClock>, mpsc::UnboundedSender<Date>, Board) {
    let board = Board::new();
    let retention: RetentionConfig = serde_json::from_value(json!({})).unwrap();
    let (videos, ended) = Videos::new(VideosParts {
        encoder,
        data_dir: data_dir.to_path_buf(),
        video: video(30, 28),
        retention: Retention::new(data_dir.to_path_buf(), retention),
        board: board.clone(),
        clock: TokioClock::at(utc(NOW)),
    });
    (videos, ended, board)
}

/// The mark in `dir`, when there is one.
fn mark(dir: &Path) -> Option<Value> {
    std::fs::read(dir.join(VIDEO_MARK))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

/// Two frames of 32 × 16 of `grey`.
fn greys(grey: u8) -> Vec<Vec<u8>> {
    vec![grey_jpeg(32, 16, grey); 2]
}

#[tokio::test]
async fn the_past_nights_without_a_video_are_made_oldest_first_and_the_night_in_progress_is_not() {
    let data = tempfile::tempdir().unwrap();
    let older = night_with(data.path(), "2026-12-13", "2026-12-14T06:00:00Z", &greys(0));
    let old = night_with(
        data.path(),
        "2026-12-14",
        "2026-12-15T06:00:00Z",
        &greys(255),
    );
    let tonight = night_with(
        data.path(),
        "2026-12-15",
        "2026-12-16T06:00:00Z",
        &greys(128),
    );
    let fake = Fake::default();
    let firsts = Arc::clone(&fake.firsts);
    let (videos, _ended, _board) = maker(data.path(), fake);
    videos.pass(None, &CancellationToken::new()).await;
    let firsts = firsts.lock().unwrap().clone();
    assert!(
        firsts.len() == 2 && firsts[0] < 30 && firsts[1] > 220,
        "the older night's black first, then the white: {firsts:?}"
    );
    assert!(older.join("2026-12-13.mp4").is_file());
    assert!(old.join("2026-12-14.mp4").is_file());
    assert_eq!(
        names(&tonight),
        [FRAMES_DIR, NIGHT_FILE],
        "its dawn is ahead"
    );
}

#[tokio::test]
async fn a_night_handed_over_is_made_whatever_the_wall_clock_says_of_its_dawn() {
    let data = tempfile::tempdir().unwrap();
    let tonight = night_with(
        data.path(),
        "2026-12-15",
        "2026-12-16T06:00:00Z",
        &greys(128),
    );
    let (videos, _ended, _board) = maker(data.path(), Fake::default());
    videos
        .pass(Some(date("2026-12-15")), &CancellationToken::new())
        .await;
    assert!(tonight.join("2026-12-15.mp4").is_file());
    assert_eq!(mark(&tonight), None);
}

#[tokio::test]
async fn a_night_with_its_video_or_its_mark_is_not_made_again() {
    let data = tempfile::tempdir().unwrap();
    let made = night_with(data.path(), "2026-12-13", "2026-12-14T06:00:00Z", &greys(0));
    std::fs::write(made.join("2026-12-13.mp4"), b"a video").unwrap();
    let marked = night_with(data.path(), "2026-12-14", "2026-12-15T06:00:00Z", &greys(0));
    write_mark(&marked, "a reason").unwrap();
    let fake = Fake::default();
    let firsts = Arc::clone(&fake.firsts);
    let (videos, _ended, _board) = maker(data.path(), fake);
    videos
        .pass(Some(date("2026-12-14")), &CancellationToken::new())
        .await;
    assert_eq!(*firsts.lock().unwrap(), Vec::<u8>::new());
    assert_eq!(
        std::fs::read(made.join("2026-12-13.mp4")).unwrap(),
        b"a video"
    );
}

#[tokio::test]
async fn a_night_with_fewer_than_two_frames_is_marked_done_with_the_reason() {
    let data = tempfile::tempdir().unwrap();
    let one = night_with(
        data.path(),
        "2026-12-14",
        "2026-12-15T06:00:00Z",
        &[grey_jpeg(8, 8, 0)],
    );
    let none = night_with(data.path(), "2026-12-15", "2026-12-16T06:00:00Z", &[]);
    let (videos, _ended, _board) = maker(data.path(), Fake::default());
    videos
        .pass(Some(date("2026-12-15")), &CancellationToken::new())
        .await;
    assert_eq!(
        mark(&one),
        Some(json!({ "reason": "the night has 1 frame(s), and a video needs at least two" }))
    );
    assert_eq!(
        mark(&none),
        Some(json!({ "reason": "the night has 0 frame(s), and a video needs at least two" })),
        "a night handed over with no frames is marked too"
    );
    assert!(!one.join("2026-12-14.mp4").exists());
}

#[tokio::test]
async fn a_past_night_with_no_frames_is_left_alone() {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-14", "2026-12-15T06:00:00Z", &[]);
    std::fs::remove_dir(dir.join(FRAMES_DIR)).unwrap();
    let (videos, _ended, _board) = maker(data.path(), Fake::default());
    videos.pass(None, &CancellationToken::new()).await;
    assert_eq!(names(&dir), [NIGHT_FILE]);
}

#[tokio::test]
async fn a_failed_video_marks_the_night_done_with_its_reason() {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-14", "2026-12-15T06:00:00Z", &greys(0));
    let fake = Fake {
        fail: Some("the encoder broke".to_owned()),
        ..Fake::default()
    };
    let (videos, _ended, _board) = maker(data.path(), fake);
    videos.pass(None, &CancellationToken::new()).await;
    assert_eq!(mark(&dir), Some(json!({ "reason": "the encoder broke" })));
    assert!(!dir.join("2026-12-14.mp4").exists());
}

#[tokio::test]
async fn a_night_whose_night_json_does_not_read_is_made_once_its_date_is_three_days_past() {
    let data = tempfile::tempdir().unwrap();
    let past = night_with(data.path(), "2026-12-13", "2026-12-14T06:00:00Z", &greys(0));
    let recent = night_with(data.path(), "2026-12-14", "2026-12-15T06:00:00Z", &greys(0));
    for dir in [&past, &recent] {
        std::fs::write(dir.join(NIGHT_FILE), b"{").unwrap();
    }
    let (videos, _ended, _board) = maker(data.path(), Fake::default());
    videos.pass(None, &CancellationToken::new()).await;
    assert!(past.join("2026-12-13.mp4").is_file());
    assert!(!recent.join("2026-12-14.mp4").exists());
}

#[tokio::test]
async fn retention_sweeps_after_each_video() {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-06", "2026-12-07T06:00:00Z", &greys(0));
    let (videos, _ended, _board) = maker(data.path(), Fake::default());
    videos.pass(None, &CancellationToken::new()).await;
    assert_eq!(
        names(&dir),
        ["2026-12-06.mp4", NIGHT_FILE],
        "ten nights old: its frames go once its video is made"
    );
}

/// Wait until `board` shows the night `encoding`.
async fn encoding(board: &Board, night: Option<Date>) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while board.snapshot().encoding != night {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the status never showed encoding {night:?}"));
}

#[tokio::test]
async fn the_status_names_the_night_whose_video_is_being_made() {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-15", "2026-12-16T06:00:00Z", &greys(0));
    let (open, gate) = std::sync::mpsc::channel();
    let fake = Fake {
        gate: Some(Mutex::new(gate)),
        ..Fake::default()
    };
    let (videos, ended, board) = maker(data.path(), fake);
    let stop = CancellationToken::new();
    let run = tokio::spawn(videos.run(stop.clone()));
    assert_eq!(board.snapshot().to_json(0)["encoding"], Value::Null);
    ended.send(date("2026-12-15")).unwrap();
    encoding(&board, Some(date("2026-12-15"))).await;
    assert_eq!(board.snapshot().to_json(0)["encoding"], "2026-12-15");
    open.send(()).unwrap();
    encoding(&board, None).await;
    stop.cancel();
    run.await.unwrap();
    assert!(dir.join("2026-12-15.mp4").is_file());
}

#[tokio::test]
async fn a_stop_while_a_video_is_made_leaves_the_night_for_the_next_start() {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-14", "2026-12-15T06:00:00Z", &greys(0));
    let (open, gate) = std::sync::mpsc::channel();
    let fake = Fake {
        gate: Some(Mutex::new(gate)),
        ..Fake::default()
    };
    let (videos, _ended, board) = maker(data.path(), fake);
    let stop = CancellationToken::new();
    let run = tokio::spawn(videos.run(stop.clone()));
    encoding(&board, Some(date("2026-12-14"))).await;
    stop.cancel();
    open.send(()).unwrap();
    run.await.unwrap();
    assert_eq!(board.snapshot().encoding, None);
    assert_eq!(
        names(&dir),
        [FRAMES_DIR, NIGHT_FILE],
        "no video and no mark"
    );
}

#[test]
fn a_video_that_cannot_be_written_is_unwritten_and_leaves_nothing() {
    let (dir, files, _) = written(&three_frames());
    let blocker = dir.path().join("a-file");
    std::fs::write(&blocker, b"not a directory").unwrap();
    let path = blocker.join("2026-12-14.mp4");
    let unmade = write(
        &Fake::default(),
        &path,
        &files,
        video(30, 28),
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert!(matches!(unmade, Unmade::Unwritten(_)), "{unmade:?}");
    assert!(!path.exists());
}

#[tokio::test]
async fn a_night_whose_video_is_not_written_is_left_unmarked_and_made_by_the_next_pass() {
    let data = tempfile::tempdir().unwrap();
    let dir = night_with(data.path(), "2026-12-14", "2026-12-15T06:00:00Z", &greys(0));
    // Its frames do not list: a file where its frames' directory is.
    let frames = dir.join(FRAMES_DIR);
    let aside = dir.join("frames-aside");
    std::fs::rename(&frames, &aside).unwrap();
    std::fs::write(&frames, b"not a directory").unwrap();
    let (videos, _ended, _board) = maker(data.path(), Fake::default());
    videos.pass(None, &CancellationToken::new()).await;
    assert_eq!(mark(&dir), None, "not marked done");
    assert!(!dir.join("2026-12-14.mp4").exists());
    std::fs::remove_file(&frames).unwrap();
    std::fs::rename(&aside, &frames).unwrap();
    videos.pass(None, &CancellationToken::new()).await;
    assert!(
        dir.join("2026-12-14.mp4").is_file(),
        "made once the frames list"
    );
}
