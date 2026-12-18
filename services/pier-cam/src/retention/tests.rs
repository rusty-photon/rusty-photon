//! Retention's selection, and its sweep over fixture directories.

use serde_json::json;

use super::*;

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

fn retention(frame_nights: u32, video_nights: u32) -> RetentionConfig {
    serde_json::from_value(json!({
        "frame_nights": frame_nights,
        "video_nights": video_nights,
    }))
    .unwrap()
}

const TODAY: &str = "2026-12-16";

fn night(text: &str, frames: bool, video_done: bool) -> NightDir {
    NightDir {
        night: date(text),
        frames,
        video_done,
    }
}

#[test]
fn a_nights_frames_go_once_it_is_more_than_frame_nights_old_and_its_video_is_done() {
    let nights = [
        night("2026-12-09", true, true),
        night("2026-12-08", true, true),
        night("2026-12-07", false, true),
    ];
    assert_eq!(
        select(date(TODAY), &nights, retention(7, 90)),
        [Removal::Frames(date("2026-12-08"))],
        "seven days old stays; eight goes; a night with no frames left has none to lose"
    );
}

#[test]
fn a_night_more_than_video_nights_old_goes_whole() {
    let nights = [
        night("2026-09-17", true, true),
        night("2026-09-16", true, true),
        night("2026-09-15", false, true),
    ];
    assert_eq!(
        select(date(TODAY), &nights, retention(7, 90)),
        [
            Removal::Frames(date("2026-09-17")),
            Removal::Night(date("2026-09-16")),
            Removal::Night(date("2026-09-15")),
        ]
    );
}

#[test]
fn a_night_whose_video_is_still_to_be_made_keeps_its_frames_whatever_their_age() {
    let nights = [
        night("2026-12-01", true, false),
        night("2025-01-01", true, false),
    ];
    assert_eq!(select(date(TODAY), &nights, retention(7, 90)), []);
}

#[test]
fn a_night_with_neither_frames_nor_video_goes_whole_once_old() {
    let nights = [
        night("2026-12-01", false, false),
        night("2026-09-01", false, false),
    ];
    assert_eq!(
        select(date(TODAY), &nights, retention(7, 90)),
        [Removal::Night(date("2026-09-01"))]
    );
}

#[test]
fn a_night_up_to_a_day_old_is_never_touched_even_keeping_a_single_night() {
    let nights = [
        night("2026-12-17", false, false),
        night("2026-12-16", true, true),
        night("2026-12-15", false, false),
        night("2026-12-14", false, false),
    ];
    assert_eq!(
        select(date(TODAY), &nights, retention(1, 1)),
        [Removal::Night(date("2026-12-14"))],
        "the night ahead, tonight and the night in progress at a western site stay"
    );
}

#[test]
fn only_a_name_the_night_clock_writes_is_a_night() {
    assert_eq!(night_of("2026-12-15"), Some(date("2026-12-15")));
    for name in [
        "2026-1-5",
        "2026-02-30",
        "2026-12-15.bak",
        "latest.jpg",
        "notes",
        "20261215",
    ] {
        assert_eq!(night_of(name), None, "{name}");
    }
}

/// A fixture night under `data_dir`: its directory, holding `files` (a
/// trailing `/` makes a directory).
fn fixture(data_dir: &Path, name: &str, files: &[&str]) -> PathBuf {
    let dir = data_dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for file in files {
        if let Some(sub) = file.strip_suffix('/') {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            std::fs::write(dir.join(sub).join("20261201T020000Z.jpg"), b"jpeg").unwrap();
        } else {
            std::fs::write(dir.join(file), b"{}").unwrap();
        }
    }
    dir
}

#[test]
fn the_survey_finds_each_nights_frames_and_video() {
    let dir = tempfile::tempdir().unwrap();
    fixture(
        dir.path(),
        "2026-12-01",
        &["night.json", "frames/", "2026-12-01.mp4"],
    );
    fixture(
        dir.path(),
        "2026-12-02",
        &["night.json", "frames.jsonl", "video.json"],
    );
    fixture(dir.path(), "2026-12-03", &["night.json", "frames/"]);
    fixture(dir.path(), "2026-12-04", &["night.json", "2026-12-03.mp4"]);
    fixture(dir.path(), "2026-12-06", &["frames/", "2026-12-06.mp4"]);
    fixture(dir.path(), "notes", &["night.json", "frames/"]);
    std::fs::write(dir.path().join("2026-12-05"), b"a file").unwrap();
    std::fs::write(dir.path().join("latest.jpg"), b"jpeg").unwrap();
    assert_eq!(
        survey(dir.path()).unwrap(),
        [
            night("2026-12-01", true, true),
            night("2026-12-02", true, true),
            night("2026-12-03", true, false),
            night("2026-12-04", false, false),
        ],
        "another night's video is not this night's, and a date's directory \
         without its night.json is not a night's"
    );
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_to_a_nights_directory_is_not_surveyed() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = fixture(elsewhere.path(), "2026-12-01", &["night.json", "frames/"]);
    std::os::unix::fs::symlink(target, dir.path().join("2026-12-01")).unwrap();
    assert_eq!(survey(dir.path()).unwrap(), []);
    assert_eq!(kept_night(dir.path(), "2026-12-01"), None);
}

#[tokio::test]
async fn the_sweep_removes_what_retention_selects_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let old = fixture(data, "2026-08-01", &["night.json", "2026-08-01.mp4"]);
    let unmade = fixture(
        data,
        "2026-08-02",
        &["night.json", "frames/", "frames.jsonl"],
    );
    let foreign = fixture(data, "2026-08-03", &["frames/", "2026-08-03.mp4"]);
    let made = fixture(
        data,
        "2026-12-01",
        &["frames/", "frames.jsonl", "night.json", "2026-12-01.mp4"],
    );
    let marked = fixture(
        data,
        "2026-12-02",
        &["night.json", "frames/", "frames.jsonl", "video.json"],
    );
    let recent = fixture(
        data,
        "2026-12-10",
        &["night.json", "frames/", "frames.jsonl", "2026-12-10.mp4"],
    );
    let other = fixture(data, "archive", &["frames/", "frames.jsonl"]);
    std::fs::write(data.join("latest.jpg"), b"jpeg").unwrap();
    std::fs::write(data.join("state.json"), b"{}").unwrap();

    Retention::new(data.to_path_buf(), retention(7, 90))
        .sweep("2026-12-16T03:00:00Z".parse().unwrap())
        .await;

    assert!(!old.exists(), "more than 90 nights old, its video done");
    assert!(
        unmade.join("frames").is_dir(),
        "its video is still to be made"
    );
    assert!(unmade.join("frames.jsonl").is_file());
    for night in [&made, &marked] {
        assert!(!night.join("frames").exists(), "{}", night.display());
        assert!(!night.join("frames.jsonl").exists(), "{}", night.display());
    }
    assert!(made.join("night.json").is_file());
    assert!(made.join("2026-12-01.mp4").is_file(), "the video stays");
    assert!(marked.join("video.json").is_file(), "the mark stays");
    assert!(recent.join("frames").is_dir(), "six nights old");
    assert!(recent.join("frames.jsonl").is_file());
    assert!(other.join("frames").is_dir(), "not a night");
    assert!(
        foreign.join("frames").is_dir() && foreign.join("2026-08-03.mp4").is_file(),
        "a date's directory without its night.json is not a night's"
    );
    assert!(data.join("latest.jpg").is_file());
    assert!(data.join("state.json").is_file());
}

#[test]
fn removing_what_is_already_gone_is_no_error() {
    let dir = tempfile::tempdir().unwrap();
    remove(dir.path(), Removal::Frames(date("2026-12-01"))).unwrap();
    remove(dir.path(), Removal::Night(date("2026-12-01"))).unwrap();
}
