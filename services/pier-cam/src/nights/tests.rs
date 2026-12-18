//! The nights kept, read against a data directory of the test's own.

use super::*;

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

/// A line of `frames.jsonl` for the frame taken at `time`.
fn line(time: &str, file: &str) -> String {
    format!(r#"{{"time":"{time}","exposure_s":55.0,"gain":300,"mean":0.5,"file":"{file}"}}"#)
}

/// A kept night under `data_dir`, its `frames.jsonl` listing `files` (each
/// written with its preview), and its directory.
fn kept(data_dir: &Path, night: &str, files: &[&str]) -> PathBuf {
    let dir = data_dir.join(night);
    std::fs::create_dir_all(dir.join("frames/preview")).unwrap();
    std::fs::write(dir.join("night.json"), b"{}").unwrap();
    let mut record = String::new();
    for file in files {
        std::fs::write(dir.join("frames").join(file), b"frame").unwrap();
        std::fs::write(dir.join("frames/preview").join(file), b"preview").unwrap();
        let time = frame_time(file).unwrap();
        record.push_str(&line(&format!("{time:.3}"), file));
        record.push('\n');
    }
    std::fs::write(dir.join("frames.jsonl"), record).unwrap();
    dir
}

#[test]
fn a_kept_night_is_found_by_its_date() {
    let dir = tempfile::tempdir().unwrap();
    kept(dir.path(), "2026-12-15", &[]);
    assert_eq!(
        kept_night(dir.path(), "2026-12-15"),
        Some(date("2026-12-15"))
    );
}

#[test]
fn a_name_that_is_not_a_kept_nights_date_finds_no_night() {
    let dir = tempfile::tempdir().unwrap();
    kept(dir.path(), "2026-12-15", &[]);
    // A date's directory without its night.json is not a night's.
    std::fs::create_dir_all(dir.path().join("2026-12-14")).unwrap();
    // Nor is a file named by a date.
    std::fs::write(dir.path().join("2026-12-13"), b"{}").unwrap();
    for name in [
        "2026-12-14",
        "2026-12-13",
        "1999-01-01",
        "2026-12-15/",
        "2026-12-15/..",
        "2026-12-15/../2026-12-15",
        "../2026-12-15",
        "..",
        ".",
        "",
        "/",
        "\\",
        "..\\2026-12-15",
        "2026-12-15\\..",
        "%2e%2e",
        "..%2F2026-12-15",
        "2026-12-15%00",
        "2026-12-15\0",
        " 2026-12-15",
        "2026-1-5",
        "+2026-12-15",
        "frames",
        "latest.jpg",
    ] {
        assert_eq!(kept_night(dir.path(), name), None, "{name:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_to_a_nights_directory_is_not_a_kept_night() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    kept(elsewhere.path(), "2026-12-15", &[]);
    std::os::unix::fs::symlink(
        elsewhere.path().join("2026-12-15"),
        dir.path().join("2026-12-15"),
    )
    .unwrap();
    assert_eq!(kept_night(dir.path(), "2026-12-15"), None);
}

#[test]
fn a_frame_and_its_preview_are_found_by_the_frames_name() {
    let dir = tempfile::tempdir().unwrap();
    let night_dir = kept(dir.path(), "2026-12-15", &["20261216T030000Z.jpg"]);
    let night = date("2026-12-15");
    assert_eq!(
        frame_file(dir.path(), night, "20261216T030000Z.jpg", FrameFile::Frame),
        Some(night_dir.join("frames/20261216T030000Z.jpg"))
    );
    assert_eq!(
        frame_file(
            dir.path(),
            night,
            "20261216T030000Z.jpg",
            FrameFile::Preview
        ),
        Some(night_dir.join("frames/preview/20261216T030000Z.jpg"))
    );
}

#[test]
fn a_name_that_is_not_one_of_the_nights_frames_finds_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let night_dir = kept(dir.path(), "2026-12-15", &["20261216T030000Z.jpg"]);
    // Files that are there, but are not frames, and a frame's name that is
    // a directory.
    std::fs::write(night_dir.join("frames/notes.jpg"), b"x").unwrap();
    std::fs::create_dir_all(night_dir.join("frames/20261216T040000Z.jpg")).unwrap();
    let night = date("2026-12-15");
    for name in [
        "19990101T000000Z.jpg",
        "20261216T040000Z.jpg",
        "notes.jpg",
        "preview",
        "night.json",
        "frames.jsonl",
        "../night.json",
        "..%2Fnight.json",
        "../../state.json",
        "..\\night.json",
        "preview/20261216T030000Z.jpg",
        "/20261216T030000Z.jpg",
        "20261216T030000Z.jpg/",
        "20261216T030000Z.jpg\0",
        "20261216T030000Z.JPG",
        "20261216t030000z.jpg",
        "20261216T030000Z.jpeg",
        "2026121T030000Z.jpg",
        "20261216T030000.jpg",
        "",
        "..",
    ] {
        for which in [FrameFile::Frame, FrameFile::Preview] {
            assert_eq!(
                frame_file(dir.path(), night, name, which),
                None,
                "{name:?} as {which:?}"
            );
        }
    }
}

#[test]
fn a_frame_of_another_night_is_not_this_nights() {
    let dir = tempfile::tempdir().unwrap();
    kept(dir.path(), "2026-12-14", &["20261215T030000Z.jpg"]);
    kept(dir.path(), "2026-12-15", &[]);
    assert_eq!(
        frame_file(
            dir.path(),
            date("2026-12-15"),
            "20261215T030000Z.jpg",
            FrameFile::Frame
        ),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_named_as_a_frame_is_not_a_frame() {
    let dir = tempfile::tempdir().unwrap();
    let night_dir = kept(dir.path(), "2026-12-15", &[]);
    std::os::unix::fs::symlink(
        night_dir.join("night.json"),
        night_dir.join("frames/20261216T030000Z.jpg"),
    )
    .unwrap();
    assert_eq!(
        frame_file(
            dir.path(),
            date("2026-12-15"),
            "20261216T030000Z.jpg",
            FrameFile::Frame
        ),
        None
    );
}

#[test]
fn the_nights_frames_are_its_frames_jsonl_in_the_order_written() {
    let dir = tempfile::tempdir().unwrap();
    kept(
        dir.path(),
        "2026-12-15",
        &["20261216T030000Z.jpg", "20261216T030100Z.jpg"],
    );
    let listed = frames(dir.path(), date("2026-12-15"));
    let files: Vec<&str> = listed.iter().map(|frame| frame.file.as_str()).collect();
    assert_eq!(files, ["20261216T030000Z.jpg", "20261216T030100Z.jpg"]);
    assert_eq!(listed[0].exposure_s, 55.0);
    assert_eq!(listed[0].gain, Some(300));
}

#[test]
fn a_night_without_frames_jsonl_has_no_frames() {
    let dir = tempfile::tempdir().unwrap();
    let night_dir = kept(dir.path(), "2026-12-15", &[]);
    std::fs::remove_file(night_dir.join("frames.jsonl")).unwrap();
    assert_eq!(frames(dir.path(), date("2026-12-15")), []);
}

#[test]
fn the_video_is_found_once_it_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let night_dir = kept(dir.path(), "2026-12-15", &[]);
    let night = date("2026-12-15");
    assert_eq!(video(dir.path(), night), None);
    // Another night's video, and the mark of a night with none, are not it.
    std::fs::write(night_dir.join("2026-12-14.mp4"), b"mp4").unwrap();
    std::fs::write(night_dir.join("video.json"), b"{}").unwrap();
    assert_eq!(video(dir.path(), night), None);
    std::fs::write(night_dir.join("2026-12-15.mp4"), b"mp4").unwrap();
    assert_eq!(
        video(dir.path(), night),
        Some(night_dir.join("2026-12-15.mp4"))
    );
}

#[test]
fn the_list_holds_every_kept_night_newest_first_with_its_frames_and_video() {
    let dir = tempfile::tempdir().unwrap();
    let older = kept(
        dir.path(),
        "2026-12-14",
        &["20261215T030000Z.jpg", "20261215T030100Z.jpg"],
    );
    std::fs::write(older.join("2026-12-14.mp4"), vec![0_u8; 1234]).unwrap();
    kept(dir.path(), "2026-12-15", &["20261216T030000Z.jpg"]);
    // Neither a date's directory without night.json nor another directory
    // is listed.
    std::fs::create_dir_all(dir.path().join("2026-12-16")).unwrap();
    std::fs::create_dir_all(dir.path().join("notes")).unwrap();
    assert_eq!(
        list(dir.path()).unwrap(),
        [
            NightSummary {
                night: date("2026-12-15"),
                frames: 1,
                video: false,
                video_bytes: None,
            },
            NightSummary {
                night: date("2026-12-14"),
                frames: 2,
                video: true,
                video_bytes: Some(1234),
            },
        ]
    );
}

#[test]
fn a_night_is_listed_as_get_api_nights_answers_it() {
    let summary = NightSummary {
        night: date("2026-12-14"),
        frames: 2,
        video: true,
        video_bytes: Some(1234),
    };
    assert_eq!(
        serde_json::to_value(summary).unwrap(),
        serde_json::json!({
            "night": "2026-12-14",
            "frames": 2,
            "video": true,
            "video_bytes": 1234,
        })
    );
}

#[test]
fn the_latest_frame_kept_is_the_last_line_of_the_newest_night_with_frames() {
    let dir = tempfile::tempdir().unwrap();
    kept(dir.path(), "2026-12-14", &["20261215T030000Z.jpg"]);
    kept(
        dir.path(),
        "2026-12-15",
        &["20261216T030000Z.jpg", "20261216T030100Z.jpg"],
    );
    // The night ahead, its window known and no frame taken yet.
    kept(dir.path(), "2026-12-16", &[]);
    assert_eq!(
        latest_kept(dir.path()).unwrap().file,
        "20261216T030100Z.jpg"
    );
}

#[test]
fn the_newest_video_is_the_newest_kept_nights_with_one() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(newest_video(dir.path()), None);
    let older = kept(dir.path(), "2026-12-13", &[]);
    std::fs::write(older.join("2026-12-13.mp4"), b"mp4").unwrap();
    let newer = kept(dir.path(), "2026-12-14", &[]);
    std::fs::write(newer.join("2026-12-14.mp4"), b"mp4").unwrap();
    // The night in progress has none yet, and a night with no video only
    // its mark.
    let marked = kept(dir.path(), "2026-12-15", &[]);
    std::fs::write(marked.join("video.json"), b"{}").unwrap();
    kept(dir.path(), "2026-12-16", &[]);
    assert_eq!(newest_video(dir.path()), Some(date("2026-12-14")));
    assert_eq!(newest_video(&dir.path().join("missing")), None);
}

#[test]
fn no_frame_kept_is_no_latest_frame() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(latest_kept(dir.path()), None);
    kept(dir.path(), "2026-12-15", &[]);
    assert_eq!(latest_kept(dir.path()), None);
    assert_eq!(latest_kept(&dir.path().join("missing")), None);
}
