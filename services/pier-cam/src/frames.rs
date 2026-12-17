//! Writing a frame (docs/services/pier-cam.md § Frames and § Retention).
//!
//! Each frame the capture loop measures is rendered by the frame pipeline
//! and written with the workspace atomic-write pattern to
//! `<data_dir>/<night>/frames/<YYYYMMDD>T<HHMMSS>Z.jpg`, named by the UTC
//! start of its exposure, and its preview under the same name to
//! `frames/preview/`. A line of the night's `frames.jsonl` records it, and
//! `<data_dir>/latest.jpg` follows it. The raw frame is not kept.
//!
//! While the volume holding `data_dir` has less than `min_free_disk` free,
//! no frame is written: the loop goes on measuring, so exposure control
//! keeps up, and the floor is logged at `warn!` once a night. The pipeline
//! and the writes run on tokio's blocking pool, so a frame's processing
//! holds no runtime thread.

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::civil::Date;
use jiff::Timestamp;
use rusty_photon_atomic_file::AtomicWrite;
use serde::{Deserialize, Serialize, Serializer};
use tracing::{debug, warn};

use crate::capture::{Frame, FrameSink, Kept};
use crate::config::{ImageConfig, MinFreeDisk};
use crate::night::night_dir;
use crate::pipeline::{render, Gains, Rendered};
use crate::saved::WhiteBalance;

/// A night's frames, in its directory.
pub const FRAMES_DIR: &str = "frames";
/// The frames' previews, in `frames/`.
pub const PREVIEW_DIR: &str = "preview";
/// The record of a night's frames, a line each, in its directory.
pub const FRAMES_FILE: &str = "frames.jsonl";
/// The latest frame's copy, in `data_dir`.
pub const LATEST_FILE: &str = "latest.jpg";

/// The file of the frame whose exposure started at `time`:
/// `<YYYYMMDD>T<HHMMSS>Z.jpg` in UTC, so the names sort in time order across
/// midnight UTC.
#[must_use]
pub fn file_name(time: Timestamp) -> String {
    format!("{}.jpg", time.strftime("%Y%m%dT%H%M%SZ"))
}

/// The start, to the second, of the frame `name` names: `None` for a name
/// that is not a frame's as [`file_name`] writes it.
#[must_use]
pub fn frame_time(name: &str) -> Option<Timestamp> {
    let time = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%SZ.jpg", name)
        .ok()
        .and_then(|time| jiff::tz::Offset::UTC.to_timestamp(time).ok())?;
    (file_name(time) == name).then_some(time)
}

/// A line of `frames.jsonl`: one frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameRecord {
    /// When its exposure started, to the millisecond.
    #[serde(serialize_with = "to_the_millisecond")]
    pub time: Timestamp,
    pub exposure_s: f64,
    /// `None` for a camera with no gain range.
    pub gain: Option<i32>,
    /// The mean raw pixel, as a fraction of `MaxADU`.
    pub mean: f64,
    /// Its file in `frames/` and `frames/preview/`.
    pub file: String,
}

/// `time` as the status reports it, to the millisecond.
fn to_the_millisecond<S: Serializer>(time: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{time:.3}"))
}

/// The records of a `frames.jsonl` that holds `text`, in the order they were
/// written; a line that does not read, such as one a power cut cut short, is
/// passed over.
#[must_use]
pub fn records(text: &[u8]) -> Vec<FrameRecord> {
    text.split(|byte| *byte == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .filter_map(|line| match serde_json::from_slice(line) {
            Ok(record) => Some(record),
            Err(error) => {
                debug!(%error, "a line of frames.jsonl does not read; it is passed over");
                None
            }
        })
        .collect()
}

/// The frames kept of `night`: the records of its `frames.jsonl`.
pub async fn kept(data_dir: &Path, night: Date) -> u64 {
    let path = night_dir(data_dir, night).join(FRAMES_FILE);
    match tokio::fs::read(&path).await {
        Ok(text) => u64::try_from(records(&text).len()).unwrap_or(u64::MAX),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => {
            debug!(path = %path.display(), %error, "frames.jsonl does not read");
            0
        }
    }
}

/// Append `record` to the `frames.jsonl` at `path`, a line of its own even
/// after a line a power cut left without its end, and sync it.
fn append(path: &Path, record: &FrameRecord) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(path)?;
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0_u8];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            line.insert(0, b'\n');
        }
    }
    file.write_all(&line)?;
    file.sync_data()
}

/// The free space of a volume.
pub trait FreeSpace: Send + Sync + 'static {
    /// The bytes free to this process on the volume holding `dir`.
    ///
    /// # Errors
    ///
    /// The I/O error of the read.
    fn available(&self, dir: &Path) -> std::io::Result<u64>;
}

/// The free space the operating system reports.
#[derive(Debug, Clone, Copy, Default)]
pub struct VolumeSpace;

impl FreeSpace for VolumeSpace {
    fn available(&self, dir: &Path) -> std::io::Result<u64> {
        fs4::available_space(dir)
    }
}

/// What became of a frame.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    /// Written as `file`, balanced with `gains`.
    Written { file: String, gains: Option<Gains> },
    /// Not written: the volume has `free` bytes free, below the floor.
    BelowFloor { free: u64 },
    /// Not written, for this reason.
    Failed(String),
}

/// The frame pipeline and the frames' writer: the service's [`FrameSink`].
#[derive(Debug)]
pub struct FrameWriter<F> {
    data_dir: PathBuf,
    image: ImageConfig,
    min_free_disk: MinFreeDisk,
    space: Arc<F>,
    /// The night the free-disk floor was last logged at `warn!` in.
    floor_logged: Option<Date>,
    /// Whether the last frame failed to be written, so a run of failures is
    /// logged once.
    unwritten: bool,
}

impl<F: FreeSpace> FrameWriter<F> {
    /// A writer of frames under `data_dir`, rendered as `image` says, that
    /// writes none while `space` reports less than `min_free_disk` free.
    #[must_use]
    pub fn new(
        data_dir: PathBuf,
        image: ImageConfig,
        min_free_disk: MinFreeDisk,
        space: F,
    ) -> Self {
        Self {
            data_dir,
            image,
            min_free_disk,
            space: Arc::new(space),
            floor_logged: None,
            unwritten: false,
        }
    }
}

/// Whether the free-disk floor, met in `night`, is met for the first time
/// that night: `logged`, the night it was last logged in, becomes `night`.
/// The floor is logged at `warn!` once a night.
fn first_in_night(logged: &mut Option<Date>, night: Date) -> bool {
    if *logged == Some(night) {
        false
    } else {
        *logged = Some(night);
        true
    }
}

impl<F: FreeSpace> FrameSink for FrameWriter<F> {
    async fn frame(&mut self, frame: Frame, balance: Option<WhiteBalance>) -> Kept {
        let night = frame.night;
        // Each night's first frame starts the averages afresh.
        let previous = balance
            .filter(|balance| balance.night == night)
            .map(|balance| Gains {
                red: balance.red,
                blue: balance.blue,
            });
        let data_dir = self.data_dir.clone();
        let space = Arc::clone(&self.space);
        let image = self.image;
        let floor = self.min_free_disk.bytes();
        let time = frame.time;
        let outcome = tokio::task::spawn_blocking(move || {
            keep(&data_dir, space.as_ref(), floor, &frame, previous, image)
        })
        .await
        .unwrap_or_else(|error| Outcome::Failed(format!("the frame's task ended: {error}")));
        match outcome {
            Outcome::Written { file, gains } => {
                self.unwritten = false;
                debug!(%time, file, ?gains, "frame written");
                let balance = gains
                    .map(|gains| WhiteBalance {
                        night,
                        red: gains.red,
                        blue: gains.blue,
                    })
                    .or(balance);
                Kept {
                    file: Some(file),
                    balance,
                }
            }
            Outcome::BelowFloor { free } => {
                if first_in_night(&mut self.floor_logged, night) {
                    warn!(
                        free,
                        min_free_disk = self.min_free_disk.bytes(),
                        path = %self.data_dir.display(),
                        "data_dir's volume is below min_free_disk: no frame is written until it has room, and exposure control carries on"
                    );
                } else {
                    debug!(free, "below the free-disk floor; the frame is not written");
                }
                Kept {
                    file: None,
                    balance,
                }
            }
            Outcome::Failed(reason) => {
                if self.unwritten {
                    debug!(reason, "a frame was not written");
                } else {
                    warn!(
                        reason,
                        "a frame was not written; the next is written as usual"
                    );
                    self.unwritten = true;
                }
                Kept {
                    file: None,
                    balance,
                }
            }
        }
    }
}

/// Keep `frame` under `data_dir`, balanced from `previous`, unless `space`
/// reports less than `floor` bytes free. A volume whose free space does not
/// read is written to.
fn keep<F: FreeSpace>(
    data_dir: &Path,
    space: &F,
    floor: u64,
    frame: &Frame,
    previous: Option<Gains>,
    image: ImageConfig,
) -> Outcome {
    match space.available(data_dir) {
        Ok(free) if free < floor => return Outcome::BelowFloor { free },
        Ok(_) => {}
        Err(error) => debug!(%error, "data_dir's free space does not read; the frame is written"),
    }
    let rendered = frame.sensor.rendering().and_then(|rendering| {
        render(
            &frame.image,
            rendering,
            previous,
            image.smoothing.get(),
            image.jpeg_quality.get(),
        )
    });
    let rendered = match rendered {
        Ok(rendered) => rendered,
        Err(reason) => return Outcome::Failed(reason),
    };
    let file = file_name(frame.time);
    let record = FrameRecord {
        time: frame.time,
        exposure_s: frame.setting.exposure.as_secs_f64(),
        gain: frame.setting.gain,
        mean: frame.mean,
        file: file.clone(),
    };
    match write(data_dir, frame.night, &rendered, &record) {
        Ok(()) => Outcome::Written {
            file,
            gains: rendered.gains,
        },
        Err(error) => Outcome::Failed(format!("writing {file} failed: {error}")),
    }
}

/// Write `rendered`'s frame and preview, list `record` in the night's
/// `frames.jsonl`, and copy the frame to `latest.jpg`. A frame that cannot be
/// listed is removed with its preview, so `frames/` holds the frames the
/// record lists.
fn write(
    data_dir: &Path,
    night: Date,
    rendered: &Rendered,
    record: &FrameRecord,
) -> std::io::Result<()> {
    let night_dir = night_dir(data_dir, night);
    let frame = night_dir.join(FRAMES_DIR).join(&record.file);
    let preview = night_dir
        .join(FRAMES_DIR)
        .join(PREVIEW_DIR)
        .join(&record.file);
    rusty_photon_atomic_file::write(&frame, &rendered.jpeg)?;
    let listed = rusty_photon_atomic_file::write(&preview, &rendered.preview)
        .and_then(|()| append(&night_dir.join(FRAMES_FILE), record));
    if let Err(error) = listed {
        for path in [&frame, &preview] {
            if let Err(error) = std::fs::remove_file(path) {
                debug!(path = %path.display(), %error, "an unlisted frame's file was not removed");
            }
        }
        return Err(error);
    }
    // A copy for GET /api/latest.jpg, which the next frame replaces: a power
    // cut that loses it loses nothing the night keeps.
    if let Err(error) = AtomicWrite::new()
        .unsynced()
        .write(&data_dir.join(LATEST_FILE), &rendered.jpeg)
    {
        debug!(%error, "latest.jpg was not written");
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
