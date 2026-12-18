//! Retention (docs/services/pier-cam.md § Retention).
//!
//! The frames of a night more than `retention.frame_nights` nights old, and
//! the whole directory of a night more than `retention.video_nights` nights
//! old, are removed, a night's age counted in days from its date to the
//! present UTC date. A night's frames are its `frames/` and its
//! `frames.jsonl`. A night whose video is still to be made, one with frames
//! and neither its `<night>.mp4` nor a `video.json` that marks it done,
//! keeps everything whatever its age, and so does every night not yet past
//! its dawn, which is at most a day old. A directory under `data_dir` is a
//! night's only when its name is a night's date and it holds the night's
//! `night.json`, which the night clock writes before the night's first
//! frame: any other directory is never touched, so a `data_dir` shared with
//! something else loses nothing of it.
//!
//! The selection is a pure function of what the directories hold; the
//! sweep surveys them, selects, and removes. The videos' maker sweeps at
//! start and after each video ([`crate::video::Videos`]).

use std::path::{Path, PathBuf};

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::Timestamp;
use tracing::{debug, info, warn};

use crate::config::RetentionConfig;
use crate::frames::{FRAMES_DIR, FRAMES_FILE};
use crate::night::{night_dir, NIGHT_FILE};

/// The mark in a night's directory that its video is done: made, or never
/// to be made, with the reason.
pub const VIDEO_MARK: &str = "video.json";

/// A night's video, in its directory.
#[must_use]
pub fn video_file(night: Date) -> String {
    format!("{night}.mp4")
}

/// What a night's directory holds that retention weighs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NightDir {
    pub night: Date,
    /// It holds `frames/` or `frames.jsonl`.
    pub frames: bool,
    /// It holds its video, or the mark that its video is done.
    pub video_done: bool,
}

impl NightDir {
    /// Whether its video is still to be made: it has frames, and its video
    /// is not done.
    #[must_use]
    pub const fn video_to_make(&self) -> bool {
        self.frames && !self.video_done
    }
}

/// What retention removes of a night.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// Its `frames/` and its `frames.jsonl`.
    Frames(Date),
    /// Its whole directory.
    Night(Date),
}

/// How many days `night` lies before `today`; negative for a night after it.
fn age(night: Date, today: Date) -> Option<i64> {
    night
        .until(today)
        .ok()
        .map(|span| i64::from(span.get_days()))
}

/// What to remove of `nights` on `today`, the present UTC date, under
/// `retention`.
#[must_use]
pub fn select(today: Date, nights: &[NightDir], retention: RetentionConfig) -> Vec<Removal> {
    let frame_nights = i64::from(retention.frame_nights.get());
    let video_nights = i64::from(retention.video_nights.get());
    nights
        .iter()
        .filter(|dir| !dir.video_to_make())
        .filter_map(|dir| {
            let age = age(dir.night, today)?;
            if age > video_nights {
                Some(Removal::Night(dir.night))
            } else if age > frame_nights && dir.frames {
                Some(Removal::Frames(dir.night))
            } else {
                None
            }
        })
        .collect()
}

/// The night a directory named `name` is of: `None` for a name that is not a
/// night's date as the night clock writes it.
#[must_use]
pub fn night_of(name: &str) -> Option<Date> {
    name.parse::<Date>()
        .ok()
        .filter(|night| night.to_string() == name)
}

/// Whether `night`'s directory under `data_dir` is the night's: a
/// directory, not a symbolic link to one, that holds its `night.json`.
fn is_kept(data_dir: &Path, night: Date) -> bool {
    let dir = night_dir(data_dir, night);
    std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir())
        && dir.join(NIGHT_FILE).is_file()
}

/// The kept night `name` names.
///
/// `None` unless `name` is a night's date as the night clock writes it and
/// `data_dir` holds that night's directory with its `night.json`. The
/// directory is the date's, so `name` itself is never joined to a path.
#[must_use]
pub fn kept_night(data_dir: &Path, name: &str) -> Option<Date> {
    night_of(name).filter(|night| is_kept(data_dir, *night))
}

/// The nights `data_dir` holds, each a directory named by its date that
/// holds its `night.json`.
///
/// # Errors
///
/// The I/O error of reading `data_dir`.
pub fn survey(data_dir: &Path) -> std::io::Result<Vec<NightDir>> {
    let mut nights = Vec::new();
    for entry in std::fs::read_dir(data_dir)? {
        let entry = entry?;
        let Some(night) = entry.file_name().to_str().and_then(night_of) else {
            continue;
        };
        let dir = entry.path();
        if !is_kept(data_dir, night) {
            debug!(dir = %dir.display(), "a link, a file, or no night.json: not a night's directory");
            continue;
        }
        nights.push(NightDir {
            night,
            frames: dir.join(FRAMES_DIR).exists() || dir.join(FRAMES_FILE).exists(),
            video_done: dir.join(video_file(night)).exists() || dir.join(VIDEO_MARK).exists(),
        });
    }
    nights.sort_by_key(|dir| dir.night);
    Ok(nights)
}

/// Remove what `removal` names under `data_dir`.
///
/// # Errors
///
/// The I/O error of a removal; what is already gone is no error.
pub fn remove(data_dir: &Path, removal: Removal) -> std::io::Result<()> {
    let gone = |result: std::io::Result<()>| match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    match removal {
        Removal::Frames(night) => {
            let dir = night_dir(data_dir, night);
            gone(std::fs::remove_dir_all(dir.join(FRAMES_DIR)))?;
            gone(std::fs::remove_file(dir.join(FRAMES_FILE)))
        }
        Removal::Night(night) => gone(std::fs::remove_dir_all(night_dir(data_dir, night))),
    }
}

/// The nights kept under `data_dir`, and how long.
#[derive(Debug, Clone)]
pub struct Retention {
    data_dir: PathBuf,
    config: RetentionConfig,
}

impl Retention {
    #[must_use]
    pub const fn new(data_dir: PathBuf, config: RetentionConfig) -> Self {
        Self { data_dir, config }
    }

    /// Remove what retention selects at `now`, on tokio's blocking pool.
    /// What does not read or remove is logged and left; the next sweep
    /// tries it again.
    pub async fn sweep(&self, now: Timestamp) {
        let data_dir = self.data_dir.clone();
        let config = self.config;
        let today = Offset::UTC.to_datetime(now).date();
        let swept = tokio::task::spawn_blocking(move || sweep(&data_dir, config, today)).await;
        match swept {
            Ok(Ok(removed)) if removed.is_empty() => debug!("retention removed nothing"),
            Ok(Ok(removed)) => {
                let frames = removed
                    .iter()
                    .filter(|removal| matches!(removal, Removal::Frames(_)))
                    .count();
                let nights = removed.len().saturating_sub(frames);
                info!(
                    frames_of_nights = frames,
                    whole_nights = nights,
                    "retention removed the frames of {frames} nights and {nights} whole nights"
                );
            }
            Ok(Err(error)) => {
                warn!(path = %self.data_dir.display(), %error, "retention could not read data_dir");
            }
            Err(error) => warn!(%error, "retention's task ended"),
        }
    }
}

/// Survey `data_dir`, and remove what retention selects on `today`: what
/// was removed.
fn sweep(data_dir: &Path, config: RetentionConfig, today: Date) -> std::io::Result<Vec<Removal>> {
    let nights = survey(data_dir)?;
    let mut removed = Vec::new();
    for removal in select(today, &nights, config) {
        match remove(data_dir, removal) {
            Ok(()) => {
                debug!(?removal, "retention removed");
                removed.push(removal);
            }
            Err(error) => warn!(?removal, %error, "retention could not remove"),
        }
    }
    Ok(removed)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
