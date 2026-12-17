//! What `GET /api/status` reports (docs/services/pier-cam.md § States and
//! § HTTP API): the board the night clock, the camera poll and the capture
//! loop each write their part of, and the answer it makes.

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
    /// No window is known for the night ahead: `rp` has not given it yet,
    /// or the nights in reach have no civil darkness. No exposure is taken.
    #[default]
    NoWindow,
    /// It is night, and the camera is unreachable, reads not connected, or
    /// has a sensor pier-cam does not render.
    WaitingForCamera,
    /// It is night and the camera reads connected: a frame every interval.
    Recording,
}

/// The latest frame taken.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastFrame {
    /// When its exposure started.
    pub time: Timestamp,
    /// Its mean raw pixel, as a fraction of `MaxADU`.
    pub mean: f64,
}

/// The frames this process has taken in one night.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameCount {
    pub night: Option<Date>,
    pub count: u64,
}

/// Everything `GET /api/status` reports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub state: State,
    /// The night the clock holds: the night ahead, or the one in progress.
    pub window: Option<NightWindow>,
    pub camera_connected: bool,
    /// The `UniqueID` the camera's server lists for it, once read.
    pub unique_id: Option<String>,
    /// The exposure and gain the loop takes its next frame at, once known.
    pub setting: Option<Setting>,
    pub last_frame: Option<LastFrame>,
    pub frames: FrameCount,
}

impl Status {
    /// The frames taken in the night the clock holds.
    #[must_use]
    pub fn frames_tonight(&self) -> u64 {
        match (self.window, self.frames.night) {
            (Some(window), Some(night)) if window.night == night => self.frames.count,
            _ => 0,
        }
    }

    /// The answer of `GET /api/status`. Dusk and dawn keep the precision
    /// `rp` gave them, as `night.json` does. `last_frame.file` is null, as
    /// no frame is written to a file, and `encoding` is null, as no video
    /// is made.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "state": self.state,
            "night": self.window.map(|window| window.night.to_string()),
            "dusk": self.window.map(|window| window.dusk.to_string()),
            "dawn": self.window.map(|window| window.dawn.to_string()),
            "camera": {
                "connected": self.camera_connected,
                "unique_id": self.unique_id,
            },
            "exposure_s": self.setting.map(|setting| setting.exposure.as_secs_f64()),
            "gain": self.setting.and_then(|setting| setting.gain),
            "last_frame": self.last_frame.map(|frame| json!({
                "time": format!("{:.3}", frame.time),
                "mean": frame.mean,
                "file": Value::Null,
            })),
            "frames_tonight": self.frames_tonight(),
            "encoding": Value::Null,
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

    /// A frame taken at `time` with `mean` in `night`: the latest frame,
    /// counted in its night.
    pub fn frame_taken(&self, night: Date, time: Timestamp, mean: f64) {
        self.update(|status| {
            if status.frames.night != Some(night) {
                status.frames = FrameCount {
                    night: Some(night),
                    count: 0,
                };
            }
            status.frames.count = status.frames.count.saturating_add(1);
            status.last_frame = Some(LastFrame { time, mean });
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
        let answer = Status::default().to_json();
        assert_eq!(
            answer,
            json!({
                "state": "no_window",
                "night": null,
                "dusk": null,
                "dawn": null,
                "camera": { "connected": false, "unique_id": null },
                "exposure_s": null,
                "gain": null,
                "last_frame": null,
                "frames_tonight": 0,
                "encoding": null,
            })
        );
    }

    #[test]
    fn the_answer_reports_the_night_the_camera_and_the_last_frame() {
        let board = Board::new();
        board.update(|status| {
            status.state = State::Recording;
            status.window = Some(window("2026-12-15"));
            status.camera_connected = true;
            status.unique_id = Some("cam-1".to_owned());
            status.setting = Some(Setting {
                exposure: Duration::from_millis(1500),
                gain: Some(120),
            });
        });
        board.frame_taken(
            "2026-12-15".parse().unwrap(),
            "2026-12-16T03:00:00.25Z".parse().unwrap(),
            0.5,
        );
        let answer = board.snapshot().to_json();
        assert_eq!(answer["state"], "recording");
        assert_eq!(answer["night"], "2026-12-15");
        assert_eq!(answer["dusk"], "2026-12-16T00:30:00Z");
        assert_eq!(answer["dawn"], "2026-12-16T12:45:00Z");
        assert_eq!(
            answer["camera"],
            json!({ "connected": true, "unique_id": "cam-1" })
        );
        assert_eq!(answer["exposure_s"], 1.5);
        assert_eq!(answer["gain"], 120);
        assert_eq!(
            answer["last_frame"],
            json!({ "time": "2026-12-16T03:00:00.250Z", "mean": 0.5, "file": null })
        );
        assert_eq!(answer["frames_tonight"], 1);
    }

    #[test]
    fn the_frames_of_another_night_are_not_tonights() {
        let board = Board::new();
        board.frame_taken(
            "2026-12-14".parse().unwrap(),
            "2026-12-15T03:00:00Z".parse().unwrap(),
            0.5,
        );
        board.update(|status| status.window = Some(window("2026-12-15")));
        assert_eq!(board.snapshot().frames_tonight(), 0);

        board.frame_taken(
            "2026-12-15".parse().unwrap(),
            "2026-12-16T03:00:00Z".parse().unwrap(),
            0.5,
        );
        assert_eq!(board.snapshot().frames_tonight(), 1, "the count restarts");
    }
}
