//! What `GET /api/status` reports (docs/services/pier-cam.md § States and
//! § HTTP API).
//!
//! The board the night clock, the camera poll, the capture loop and the
//! videos' maker each write their part of, and the answer it makes.

use std::sync::Arc;

use jiff::civil::Date;
use jiff::Timestamp;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::exposure::Setting;
use crate::night::NightWindow;

/// The loop's state (docs/services/pier-cam.md § States).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It is not night. No exposure is taken.
    Day,
    /// No night in reach has both a sunset and a sunrise. No exposure is
    /// taken.
    #[default]
    NoWindow,
    /// It is night, and the camera is being powered up, is unreachable, reads not connected, or
    /// has a sensor pier-cam does not render.
    WaitingForCamera,
    /// It is night and the camera reads connected: a frame every interval.
    Recording,
}

/// The latest frame taken.
#[derive(Debug, Clone, PartialEq)]
pub struct LastFrame {
    /// When its exposure started.
    pub time: Timestamp,
    /// The exposure and gain it was taken at, which the page shows.
    pub setting: Setting,
    /// Its mean raw pixel, as a fraction of `MaxADU`.
    pub mean: f64,
    /// Its file in its night's `frames/`; `None` for a frame measured and
    /// not written, below the free-disk floor or when its write failed.
    pub file: Option<String>,
}

/// Everything `GET /api/status` reports but the frames tonight, which are
/// counted from the night's `frames.jsonl`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub state: State,
    /// The night the clock holds: the night ahead, or the one in progress.
    pub window: Option<NightWindow>,
    pub camera_connected: bool,
    /// The `UniqueID` the camera's server lists for it, once read.
    pub unique_id: Option<String>,
    /// Whether the camera's output is on, as it last read; `None` without a
    /// `power` block, and while it does not read.
    pub power: Option<bool>,
    /// The exposure and gain the loop takes its next frame at; `None` by
    /// day, and until the night's first frame is due.
    pub setting: Option<Setting>,
    pub last_frame: Option<LastFrame>,
    /// The night whose video is being made. The `encoding` state overlaps
    /// the loop's: `state` stays the loop's, and this names the night.
    pub encoding: Option<Date>,
}

impl Status {
    /// The answer of `GET /api/status`, with `frames_tonight` the frames
    /// kept of the night the clock holds. Dusk and dawn read as
    /// `night.json` holds them.
    #[must_use]
    pub fn to_json(&self, frames_tonight: u64) -> Value {
        json!({
            "state": self.state,
            "night": self.window.map(|window| window.night.to_string()),
            "dusk": self.window.map(|window| window.dusk.to_string()),
            "dawn": self.window.map(|window| window.dawn.to_string()),
            "camera": {
                "connected": self.camera_connected,
                "unique_id": self.unique_id,
            },
            "power": self.power.map(|on| if on { "on" } else { "off" }),
            "exposure_s": self.setting.map(|setting| setting.exposure.as_secs_f64()),
            "gain": self.setting.and_then(|setting| setting.gain),
            "last_frame": self.last_frame.as_ref().map(|frame| json!({
                "time": format!("{:.3}", frame.time),
                "mean": frame.mean,
                "file": frame.file,
            })),
            "frames_tonight": frames_tonight,
            "encoding": self.encoding.map(|night| night.to_string()),
        })
    }
}

/// The board the service's parts write their part of the status on.
#[derive(Debug, Clone)]
pub struct Board(Arc<watch::Sender<Status>>);

impl Default for Board {
    fn default() -> Self {
        Self::new()
    }
}

impl Board {
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(Status::default())))
    }

    /// The status now.
    #[must_use]
    pub fn snapshot(&self) -> Status {
        self.0.borrow().clone()
    }

    /// Change the status with `change`.
    pub fn update(&self, change: impl FnOnce(&mut Status)) {
        self.0.send_modify(change);
    }

    /// A frame taken at `time` at `setting` with `mean`, kept as `file` when
    /// it was written: the latest frame.
    pub fn frame_taken(&self, time: Timestamp, setting: Setting, mean: f64, file: Option<String>) {
        self.update(|status| {
            status.last_frame = Some(LastFrame {
                time,
                setting,
                mean,
                file,
            });
        });
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::time::Duration;

    use super::*;

    fn window(night: &str) -> NightWindow {
        NightWindow {
            night: night.parse().unwrap(),
            dusk: "2026-12-16T00:30:00Z".parse().unwrap(),
            dawn: "2026-12-16T12:45:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn the_answer_keeps_every_field_of_its_shape_before_anything_is_known() {
        let answer = Status::default().to_json(0);
        assert_eq!(
            answer,
            json!({
                "state": "no_window",
                "night": null,
                "dusk": null,
                "dawn": null,
                "camera": { "connected": false, "unique_id": null },
                "power": null,
                "exposure_s": null,
                "gain": null,
                "last_frame": null,
                "frames_tonight": 0,
                "encoding": null,
            })
        );
    }

    #[test]
    fn the_answer_reports_the_night_the_camera_the_last_frame_and_the_frames_tonight() {
        let board = Board::new();
        board.update(|status| {
            status.state = State::Recording;
            status.window = Some(window("2026-12-15"));
            status.camera_connected = true;
            status.unique_id = Some("cam-1".to_owned());
            status.power = Some(true);
            status.setting = Some(Setting {
                exposure: Duration::from_millis(1500),
                gain: Some(120),
            });
        });
        board.frame_taken(
            "2026-12-16T03:00:00.25Z".parse().unwrap(),
            Setting {
                exposure: Duration::from_secs(55),
                gain: Some(90),
            },
            0.5,
            Some("20261216T030000Z.jpg".to_owned()),
        );
        let answer = board.snapshot().to_json(7);
        assert_eq!(answer["state"], "recording");
        assert_eq!(answer["night"], "2026-12-15");
        assert_eq!(answer["dusk"], "2026-12-16T00:30:00Z");
        assert_eq!(answer["dawn"], "2026-12-16T12:45:00Z");
        assert_eq!(
            answer["camera"],
            json!({ "connected": true, "unique_id": "cam-1" })
        );
        assert_eq!(answer["power"], "on");
        assert_eq!(answer["exposure_s"], 1.5);
        assert_eq!(answer["gain"], 120);
        assert_eq!(
            answer["last_frame"],
            json!({
                "time": "2026-12-16T03:00:00.250Z",
                "mean": 0.5,
                "file": "20261216T030000Z.jpg",
            })
        );
        assert_eq!(answer["frames_tonight"], 7);
    }

    #[test]
    fn the_answer_names_the_night_whose_video_is_being_made_beside_the_state() {
        let board = Board::new();
        board.update(|status| {
            status.state = State::Day;
            status.encoding = Some("2026-12-15".parse().unwrap());
        });
        let answer = board.snapshot().to_json(0);
        assert_eq!(answer["state"], "day");
        assert_eq!(answer["encoding"], "2026-12-15");
    }

    #[test]
    fn a_frame_measured_and_not_written_is_the_last_frame_with_no_file() {
        let board = Board::new();
        board.frame_taken(
            "2026-12-16T03:00:00Z".parse().unwrap(),
            Setting {
                exposure: Duration::from_secs(55),
                gain: None,
            },
            0.5,
            None,
        );
        assert_eq!(
            board.snapshot().to_json(0)["last_frame"],
            json!({ "time": "2026-12-16T03:00:00.000Z", "mean": 0.5, "file": null })
        );
    }
}
