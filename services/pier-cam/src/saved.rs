//! `<data_dir>/state.json`: what the loop carries over a restart.
//!
//! The last frame's exposure and gain with its night, the measured gain step with the
//! `gain_step` and the camera's `UniqueID` it was measured under
//! (docs/services/pier-cam.md § Exposure control), and the white balance's
//! moving averages with the night they average (§ Frames). Every field may
//! be missing, and a field this build does not know is kept as it was read,
//! so a file written by a build that keeps more reads here, and is written
//! back with what it held.

use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::warn;

use crate::exposure::Setting;

/// The file's name in `data_dir`.
pub const STATE_FILE: &str = "state.json";

/// A gain step's measured factor, and what it was measured under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredFactor {
    /// What one gain step brightened a frame by.
    pub f: f64,
    /// The `capture.gain_step` it was measured at.
    pub gain_step: i32,
    /// The `UniqueID` of the camera it was measured on.
    pub unique_id: String,
}

/// The white balance's moving averages, and the night whose frames they
/// average: each night's first frame starts them afresh.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhiteBalance {
    pub night: Date,
    /// Red's gain against green.
    pub red: f64,
    /// Blue's gain against green.
    pub blue: f64,
}

/// What `state.json` holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// The night of the last frame, the one night its exposure and gain are
    /// started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night: Option<Date>,
    /// The last frame's exposure.
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub exposure: Option<Duration>,
    /// The last frame's gain; none for a camera with no gain range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<i32>,
    /// The measured gain step, once one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_factor: Option<MeasuredFactor>,
    /// The white balance's moving averages, once a colour frame is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub white_balance: Option<WhiteBalance>,
    /// The fields this build does not know, written back as they were read.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Saved {
    /// `<data_dir>/state.json`.
    #[must_use]
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(STATE_FILE)
    }

    /// Read the file. A missing file is the empty state; one that does not
    /// read is logged and is the empty state too, so the loop starts from
    /// the shortest exposure at the lowest gain.
    pub async fn load(data_dir: &Path) -> Self {
        let path = Self::path(data_dir);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                warn!(path = %path.display(), error = %e, "cannot read state.json; the loop starts afresh");
                return Self::default();
            }
        };
        serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            warn!(path = %path.display(), error = %e, "unreadable state.json; the loop starts afresh");
            Self::default()
        })
    }

    /// The last frame's exposure and gain, when it is one of `night`'s. A
    /// night's first frame starts afresh: the last night's settings are those
    /// of its dawn, which say nothing of the sky at this dusk.
    #[must_use]
    pub fn setting_for(&self, night: Date) -> Option<Setting> {
        self.exposure
            .filter(|_| self.night == Some(night))
            .map(|exposure| Setting {
                exposure,
                gain: self.gain,
            })
    }

    /// The measured `f`, when it was measured at `gain_step` on the camera
    /// whose `UniqueID` is `unique_id`.
    #[must_use]
    pub fn factor_for(&self, gain_step: i32, unique_id: Option<&str>) -> Option<f64> {
        self.gain_factor
            .as_ref()
            .filter(|measured| {
                measured.gain_step == gain_step && Some(measured.unique_id.as_str()) == unique_id
            })
            .map(|measured| measured.f)
    }

    /// Write the file whole, with the workspace atomic-write pattern.
    ///
    /// # Errors
    ///
    /// The serialization or I/O error.
    pub async fn write(&self, data_dir: &Path) -> std::io::Result<()> {
        let path = Self::path(data_dir);
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        tokio::task::spawn_blocking(move || rusty_photon_atomic_file::write(&path, &bytes))
            .await
            .map_err(std::io::Error::other)?
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use serde_json::json;

    use super::*;

    fn measured() -> Saved {
        Saved {
            night: Some("2026-12-15".parse().unwrap()),
            exposure: Some(Duration::from_millis(55_250)),
            gain: Some(300),
            gain_factor: Some(MeasuredFactor {
                f: 1.8,
                gain_step: 30,
                unique_id: "cam-1".to_owned(),
            }),
            white_balance: Some(WhiteBalance {
                night: "2026-12-15".parse().unwrap(),
                red: 1.9,
                blue: 1.4,
            }),
            other: Map::new(),
        }
    }

    #[tokio::test]
    async fn the_file_round_trips_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let saved = measured();
        saved.write(dir.path()).await.unwrap();
        assert_eq!(Saved::load(dir.path()).await, saved);
    }

    #[tokio::test]
    async fn no_file_is_the_empty_state() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Saved::load(dir.path()).await, Saved::default());
    }

    #[tokio::test]
    async fn a_file_that_does_not_read_is_the_empty_state() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(Saved::path(dir.path()), b"{ not json").unwrap();
        assert_eq!(Saved::load(dir.path()).await, Saved::default());
    }

    #[tokio::test]
    async fn a_field_this_build_does_not_know_is_read_and_written_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            Saved::path(dir.path()),
            json!({
                "exposure": "2s",
                "keogram": { "column": 960 },
            })
            .to_string(),
        )
        .unwrap();
        let mut saved = Saved::load(dir.path()).await;
        assert_eq!(saved.exposure, Some(Duration::from_secs(2)));
        assert_eq!(saved.gain, None);
        saved.gain = Some(60);
        saved.write(dir.path()).await.unwrap();

        let written: Value =
            serde_json::from_slice(&std::fs::read(Saved::path(dir.path())).unwrap()).unwrap();
        assert_eq!(written["keogram"], json!({ "column": 960 }));
        assert_eq!(written["gain"], 60);
        assert_eq!(written["exposure"], "2s");
    }

    #[test]
    fn the_last_setting_holds_only_for_its_night() {
        let saved = measured();
        assert_eq!(
            saved.setting_for("2026-12-15".parse().unwrap()),
            Some(Setting {
                exposure: Duration::from_millis(55_250),
                gain: Some(300),
            })
        );
        assert_eq!(saved.setting_for("2026-12-16".parse().unwrap()), None);
        let nightless = Saved {
            night: None,
            ..measured()
        };
        assert_eq!(nightless.setting_for("2026-12-15".parse().unwrap()), None);
    }

    #[test]
    fn the_factor_holds_only_for_its_gain_step_and_its_camera() {
        let saved = measured();
        assert_eq!(saved.factor_for(30, Some("cam-1")), Some(1.8));
        assert_eq!(
            saved.factor_for(60, Some("cam-1")),
            None,
            "another gain_step"
        );
        assert_eq!(saved.factor_for(30, Some("cam-2")), None, "another camera");
        assert_eq!(
            saved.factor_for(30, None),
            None,
            "a camera not yet identified"
        );
    }
}
