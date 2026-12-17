//! Writing a frame, against a data directory of the test's own and a
//! volume whose free space the test sets.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ascom_alpaca::api::camera::{ImageArray, SensorType};
use serde_json::{json, Value};

use super::*;
use crate::exposure::Setting;
use crate::test_camera::sensor;

/// A volume whose free space the test sets.
#[derive(Debug, Clone)]
struct Space(Arc<AtomicU64>);

impl Space {
    fn of(bytes: u64) -> Self {
        Self(Arc::new(AtomicU64::new(bytes)))
    }

    fn set(&self, bytes: u64) {
        self.0.store(bytes, Ordering::SeqCst);
    }
}

impl FreeSpace for Space {
    fn available(&self, _dir: &Path) -> std::io::Result<u64> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

/// A volume whose free space does not read.
#[derive(Debug)]
struct Unreadable;

impl FreeSpace for Unreadable {
    fn available(&self, _dir: &Path) -> std::io::Result<u64> {
        Err(std::io::Error::other("statvfs failed"))
    }
}

const PLENTY: u64 = 100_000_000_000;

fn tonight() -> Date {
    "2026-12-15".parse().unwrap()
}

fn writer<F: FreeSpace>(dir: &Path, space: F) -> FrameWriter<F> {
    FrameWriter::new(
        dir.to_path_buf(),
        ImageConfig::default(),
        MinFreeDisk::default(),
        space,
    )
}

/// A raw RGGB frame of a sky whose red is half of green and blue three
/// quarters, above an offset of 256.
fn rggb_image() -> ImageArray {
    ImageArray::from(ndarray::Array3::<u16>::from_shape_fn(
        (32, 24, 1),
        |(x, y, _)| {
            let base = 400 + 2 * x + y + (x * 7 + y * 13) % 17;
            let value = match (x % 2, y % 2) {
                (0, 0) => base / 2,
                (1, 1) => base * 3 / 4,
                _ => base,
            };
            (256 + value) as u16
        },
    ))
}

/// A frame of `tonight()` whose exposure started at `time`.
fn frame(time: &str) -> Frame {
    let mut sensor = sensor();
    sensor.width = 32;
    sensor.height = 24;
    sensor.sensor_type = SensorType::RGGB;
    sensor.bayer_offset = Some((0, 0));
    Frame {
        night: tonight(),
        time: time.parse().unwrap(),
        setting: Setting {
            exposure: Duration::from_millis(1500),
            gain: Some(120),
        },
        mean: 0.5,
        sensor,
        image: rggb_image(),
    }
}

fn night_dir_of(dir: &Path) -> PathBuf {
    night_dir(dir, tonight())
}

/// The lines of tonight's `frames.jsonl`, as JSON.
fn lines(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(night_dir_of(dir).join(FRAMES_FILE))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn a_frames_file_is_named_by_the_utc_start_of_its_exposure() {
    assert_eq!(
        file_name("2026-12-16T02:03:04.567Z".parse().unwrap()),
        "20261216T020304Z.jpg"
    );
    let before = file_name("2026-12-15T23:59:59Z".parse().unwrap());
    let after = file_name("2026-12-16T00:00:00Z".parse().unwrap());
    assert!(
        before < after,
        "the names sort in time order across midnight UTC"
    );
}

#[test]
fn a_frames_name_gives_back_its_start_to_the_second() {
    assert_eq!(
        frame_time("20261216T020304Z.jpg"),
        Some("2026-12-16T02:03:04Z".parse().unwrap())
    );
    for name in [
        "20261216T020304Z.jpeg",
        "20261216T020304.jpg",
        "20261216T250304Z.jpg",
        "2026121T020304Z.jpg",
        "x20261216T020304Z.jpg",
        "20261216T020304Z.jpg.tmp",
        "../20261216T020304Z.jpg",
    ] {
        assert_eq!(frame_time(name), None, "{name}");
    }
}

#[tokio::test]
async fn a_frame_is_written_with_its_preview_its_line_and_latest_jpg() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = writer(dir.path(), Space::of(PLENTY));
    let left = writer.frame(frame("2026-12-16T02:00:00.25Z"), None).await;
    let file = "20261216T020000Z.jpg";
    assert_eq!(left.file.as_deref(), Some(file));
    let night = night_dir_of(dir.path());
    let jpeg = std::fs::read(night.join(FRAMES_DIR).join(file)).unwrap();
    assert!(jpeg.starts_with(&[0xFF, 0xD8]), "the frame is a JPEG");
    let preview = std::fs::read(night.join(FRAMES_DIR).join(PREVIEW_DIR).join(file)).unwrap();
    assert!(preview.starts_with(&[0xFF, 0xD8]), "the preview is a JPEG");
    assert_eq!(std::fs::read(dir.path().join(LATEST_FILE)).unwrap(), jpeg);
    assert_eq!(
        lines(dir.path()),
        [json!({
            "time": "2026-12-16T02:00:00.250Z",
            "exposure_s": 1.5,
            "gain": 120,
            "mean": 0.5,
            "file": file,
        })]
    );
    assert_eq!(kept(dir.path(), tonight()).await, 1);
    let balance = left.balance.unwrap();
    assert_eq!(balance.night, tonight());
    assert!(balance.red > 1.5 && balance.blue > 1.0, "{balance:?}");
}

#[tokio::test]
async fn each_frame_adds_a_line_and_latest_jpg_follows_the_newest() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = writer(dir.path(), Space::of(PLENTY));
    let first = writer.frame(frame("2026-12-16T02:00:00Z"), None).await;
    let mut second = frame("2026-12-16T02:01:00Z");
    second.image = ImageArray::from(ndarray::Array3::<u16>::from_shape_fn(
        (32, 24, 1),
        |(x, y, _)| (300 + x * y) as u16,
    ));
    let second = writer.frame(second, first.balance).await;
    assert_eq!(kept(dir.path(), tonight()).await, 2);
    let files: Vec<Value> = lines(dir.path())
        .into_iter()
        .map(|line| line["file"].clone())
        .collect();
    assert_eq!(
        files,
        [json!("20261216T020000Z.jpg"), json!("20261216T020100Z.jpg")]
    );
    let newest = std::fs::read(
        night_dir_of(dir.path())
            .join(FRAMES_DIR)
            .join(second.file.unwrap()),
    )
    .unwrap();
    assert_eq!(std::fs::read(dir.path().join(LATEST_FILE)).unwrap(), newest);
}

#[tokio::test]
async fn the_nights_averages_are_carried_on_and_another_nights_are_not() {
    let fresh = {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = writer(dir.path(), Space::of(PLENTY));
        writer
            .frame(frame("2026-12-16T02:00:00Z"), None)
            .await
            .balance
            .unwrap()
    };

    let dir = tempfile::tempdir().unwrap();
    let mut writer = writer(dir.path(), Space::of(PLENTY));
    let yesterday = WhiteBalance {
        night: "2026-12-14".parse().unwrap(),
        red: 9.0,
        blue: 9.0,
    };
    let left = writer
        .frame(frame("2026-12-16T02:00:00Z"), Some(yesterday))
        .await;
    assert_eq!(
        left.balance,
        Some(fresh),
        "the night's first frame starts afresh"
    );

    let tonights = WhiteBalance {
        night: tonight(),
        red: 1.0,
        blue: 1.0,
    };
    let left = writer
        .frame(frame("2026-12-16T02:01:00Z"), Some(tonights))
        .await
        .balance
        .unwrap();
    // The default smoothing weighs the newest frame 0.2.
    assert!(
        (left.red - 0.2_f64.mul_add(fresh.red - 1.0, 1.0)).abs() < 1e-9,
        "{left:?}"
    );
    assert!(
        (left.blue - 0.2_f64.mul_add(fresh.blue - 1.0, 1.0)).abs() < 1e-9,
        "{left:?}"
    );
}

#[tokio::test]
async fn below_the_free_disk_floor_no_frame_is_written_and_the_loop_carries_on() {
    let dir = tempfile::tempdir().unwrap();
    let space = Space::of(1_999_999_999);
    let mut writer = writer(dir.path(), space.clone());
    let balance = Some(WhiteBalance {
        night: tonight(),
        red: 1.7,
        blue: 1.3,
    });
    let left = writer.frame(frame("2026-12-16T02:00:00Z"), balance).await;
    assert_eq!(
        left,
        Kept {
            file: None,
            balance
        },
        "nothing written, the averages as they were"
    );
    assert!(
        !night_dir_of(dir.path()).exists(),
        "nothing under the night"
    );
    assert!(!dir.path().join(LATEST_FILE).exists());
    assert_eq!(writer.floor_logged, Some(tonight()), "logged for the night");

    space.set(2_000_000_000);
    let left = writer.frame(frame("2026-12-16T02:01:00Z"), balance).await;
    assert_eq!(
        left.file.as_deref(),
        Some("20261216T020100Z.jpg"),
        "at the floor, written"
    );
    assert_eq!(kept(dir.path(), tonight()).await, 1);
}

#[test]
fn the_floor_is_logged_once_a_night() {
    let mut logged = None;
    assert!(first_in_night(&mut logged, tonight()), "the night's first");
    assert!(
        !first_in_night(&mut logged, tonight()),
        "the night's second"
    );
    let tomorrow = "2026-12-16".parse().unwrap();
    assert!(first_in_night(&mut logged, tomorrow), "a new night's first");
    assert_eq!(logged, Some(tomorrow));
}

#[tokio::test]
async fn the_writer_remembers_the_night_it_logged_the_floor_in() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = writer(dir.path(), Space::of(0));
    assert_eq!(writer.floor_logged, None);
    writer.frame(frame("2026-12-16T02:00:00Z"), None).await;
    writer.frame(frame("2026-12-16T02:01:00Z"), None).await;
    assert_eq!(writer.floor_logged, Some(tonight()));
    let mut tomorrow = frame("2026-12-17T02:00:00Z");
    tomorrow.night = "2026-12-16".parse().unwrap();
    writer.frame(tomorrow, None).await;
    assert_eq!(writer.floor_logged, Some("2026-12-16".parse().unwrap()));
}

#[tokio::test]
async fn a_volume_whose_free_space_does_not_read_is_written_to() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = writer(dir.path(), Unreadable);
    let left = writer.frame(frame("2026-12-16T02:00:00Z"), None).await;
    assert_eq!(left.file.as_deref(), Some("20261216T020000Z.jpg"));
}

#[tokio::test]
async fn a_line_a_power_cut_left_unended_is_ended_before_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let night = night_dir_of(dir.path());
    std::fs::create_dir_all(&night).unwrap();
    std::fs::write(night.join(FRAMES_FILE), br#"{"time":"2026-12-16T01:59"#).unwrap();
    let mut writer = writer(dir.path(), Space::of(PLENTY));
    writer.frame(frame("2026-12-16T02:00:00Z"), None).await;
    let text = std::fs::read_to_string(night.join(FRAMES_FILE)).unwrap();
    let mut text_lines = text.lines();
    assert_eq!(text_lines.next(), Some(r#"{"time":"2026-12-16T01:59"#));
    assert!(
        text_lines.next().unwrap().contains("20261216T020000Z.jpg"),
        "{text}"
    );
    assert_eq!(
        kept(dir.path(), tonight()).await,
        1,
        "the cut line is passed over"
    );
}

#[tokio::test]
async fn a_frame_that_cannot_be_listed_leaves_no_file_behind() {
    let dir = tempfile::tempdir().unwrap();
    let night = night_dir_of(dir.path());
    // A directory where frames.jsonl belongs: no line can be appended.
    std::fs::create_dir_all(night.join(FRAMES_FILE)).unwrap();
    let mut writer = writer(dir.path(), Space::of(PLENTY));
    let left = writer.frame(frame("2026-12-16T02:00:00Z"), None).await;
    assert_eq!(left.file, None);
    assert_eq!(left.balance, None, "the averages of no frame kept");
    let file = "20261216T020000Z.jpg";
    assert!(!night.join(FRAMES_DIR).join(file).exists());
    assert!(!night.join(FRAMES_DIR).join(PREVIEW_DIR).join(file).exists());
    assert!(!dir.path().join(LATEST_FILE).exists());
}

#[tokio::test]
async fn a_monochrome_frame_is_written_and_leaves_the_averages() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = writer(dir.path(), Space::of(PLENTY));
    let mut mono = frame("2026-12-16T02:00:00Z");
    mono.sensor.sensor_type = SensorType::Monochrome;
    mono.sensor.bayer_offset = None;
    let balance = Some(WhiteBalance {
        night: tonight(),
        red: 1.7,
        blue: 1.3,
    });
    let left = writer.frame(mono, balance).await;
    assert!(left.file.is_some());
    assert_eq!(left.balance, balance);
}

#[test]
fn the_records_pass_over_a_line_that_does_not_read() {
    let line = r#"{"time":"2026-12-16T02:00:00.000Z","exposure_s":1.5,"gain":null,"mean":0.25,"file":"20261216T020000Z.jpg"}"#;
    let text = format!("{line}\nnot json\n\n{line}\n");
    let records = records(text.as_bytes());
    assert_eq!(records.len(), 2);
    assert_eq!(
        records[0],
        FrameRecord {
            time: "2026-12-16T02:00:00Z".parse().unwrap(),
            exposure_s: 1.5,
            gain: None,
            mean: 0.25,
            file: "20261216T020000Z.jpg".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_night_with_no_frames_jsonl_has_kept_none() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(kept(dir.path(), tonight()).await, 0);
}
