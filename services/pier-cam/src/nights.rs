//! The nights kept, as the HTTP API reads them (docs/services/pier-cam.md
//! § HTTP API): their list, a night's frames, the file of one frame or of
//! its preview, a night's video, and the latest frame kept.
//!
//! A night is found by its name only when retention would find it
//! ([`kept_night`]), and a frame by its name only when the name is a
//! frame's as the frames' writer writes it ([`frame_time`]) and the night
//! holds the file, a regular file rather than a symbolic link. Each path is
//! joined from the date and the time the names parse to, never from the
//! names themselves, so a name that climbs out of a directory, or names a
//! file that is not a frame, finds nothing. Everything here reads the disk,
//! and runs on tokio's blocking pool.

use std::path::{Path, PathBuf};

use jiff::civil::Date;
use serde::Serialize;
use tracing::debug;

use crate::frames::{
    file_name, frame_time, records, FrameRecord, FRAMES_DIR, FRAMES_FILE, PREVIEW_DIR,
};
use crate::night::night_dir;
use crate::retention::{survey, video_file};

pub use crate::retention::kept_night;

/// A night kept, as `GET /api/nights` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NightSummary {
    pub night: Date,
    /// The frames its `frames.jsonl` lists: none once retention has removed
    /// them.
    pub frames: usize,
    /// Whether its video is made.
    pub video: bool,
    /// The video's size; null without one.
    pub video_bytes: Option<u64>,
}

/// The nights `data_dir` keeps, newest first.
///
/// # Errors
///
/// The I/O error of reading `data_dir`.
pub fn list(data_dir: &Path) -> std::io::Result<Vec<NightSummary>> {
    let mut nights: Vec<NightSummary> = survey(data_dir)?
        .into_iter()
        .map(|dir| summary(data_dir, dir.night))
        .collect();
    nights.reverse();
    Ok(nights)
}

/// What `GET /api/nights` reports of `night`.
fn summary(data_dir: &Path, night: Date) -> NightSummary {
    let video_bytes = video(data_dir, night)
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len());
    NightSummary {
        night,
        frames: frames(data_dir, night).len(),
        video: video_bytes.is_some(),
        video_bytes,
    }
}

/// The frames `night`'s `frames.jsonl` lists, in the order they were
/// taken; none when it has none, or it does not read.
#[must_use]
pub fn frames(data_dir: &Path, night: Date) -> Vec<FrameRecord> {
    let path = night_dir(data_dir, night).join(FRAMES_FILE);
    match std::fs::read(&path) {
        Ok(text) => records(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            debug!(path = %path.display(), %error, "frames.jsonl does not read");
            Vec::new()
        }
    }
}

/// Which of a frame's two files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameFile {
    /// The frame, under `frames/`.
    Frame,
    /// Its preview, under `frames/preview/`.
    Preview,
}

/// The file of the frame `name` names in `night`: `None` unless `name` is a
/// frame's name as the frames' writer writes it and the night holds that
/// file.
#[must_use]
pub fn frame_file(data_dir: &Path, night: Date, name: &str, which: FrameFile) -> Option<PathBuf> {
    let time = frame_time(name)?;
    let frames = night_dir(data_dir, night).join(FRAMES_DIR);
    let dir = match which {
        FrameFile::Frame => frames,
        FrameFile::Preview => frames.join(PREVIEW_DIR),
    };
    regular_file(dir.join(file_name(time)))
}

/// `night`'s video, once it is made: the video is renamed into place
/// whole, so the file is never a part of one.
#[must_use]
pub fn video(data_dir: &Path, night: Date) -> Option<PathBuf> {
    regular_file(night_dir(data_dir, night).join(video_file(night)))
}

/// The newest night kept whose video is made.
#[must_use]
pub fn newest_video(data_dir: &Path) -> Option<Date> {
    let nights = match survey(data_dir) {
        Ok(nights) => nights,
        Err(error) => {
            debug!(path = %data_dir.display(), %error, "data_dir does not read");
            return None;
        }
    };
    nights
        .iter()
        .rev()
        .map(|dir| dir.night)
        .find(|night| video(data_dir, *night).is_some())
}

/// `path`, when it is a regular file and not a symbolic link.
fn regular_file(path: PathBuf) -> Option<PathBuf> {
    std::fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.is_file())
        .then_some(path)
}

/// The latest frame kept: the last the newest night that lists any lists,
/// the frame `latest.jpg` holds.
#[must_use]
pub fn latest_kept(data_dir: &Path) -> Option<FrameRecord> {
    let nights = match survey(data_dir) {
        Ok(nights) => nights,
        Err(error) => {
            debug!(path = %data_dir.display(), %error, "data_dir does not read");
            return None;
        }
    };
    nights
        .iter()
        .rev()
        .find_map(|dir| frames(data_dir, dir.night).pop())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
