//! A capture's work after its download.
//!
//! When the call answers, the order a camera's frames are written in,
//! the failed write a later capture reports, and the lanes that measure
//! and solve written frames (rp.md § Capture Tool Details, Answering at
//! download, Measuring the frame and Solving the frame).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::persistence::{fits_header, ExposureDocument};

/// When `capture` answers (rp.md § Capture Tool Details, Answering at
/// download).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnswerAt {
    /// Once the frame's FITS file and sidecar are written and its cache
    /// entry is made.
    #[default]
    Persisted,
    /// As soon as the frame is downloaded; the frame is written after
    /// the call has answered.
    Downloaded,
}

/// `capture`'s `measure`: the inputs of `measure_basic` other than the
/// frame, with the tool's requirements (rp.md § Capture Tool Details,
/// Measuring the frame). The policy is the caller's.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct MeasurePolicy {
    /// Minimum component pixel area to admit as a star.
    pub min_area: usize,
    /// The largest star to measure, as the area in pixels of its
    /// half-flux disc.
    pub max_area: usize,
    /// Detection threshold above background, in multiples of the
    /// sigma-clipped background stddev. Default `5.0`.
    #[serde(default = "default_threshold_sigma")]
    pub threshold_sigma: f64,
}

const fn default_threshold_sigma() -> f64 {
    5.0
}

/// What a capture does after its download besides writing the frame.
#[derive(Debug, Clone, Default)]
pub(crate) struct AfterDownload {
    pub(crate) answer_at: AnswerAt,
    pub(crate) measure: Option<MeasurePolicy>,
    /// Plate-solve the written frame in the camera's solve lane (rp.md
    /// § Capture Tool Details, Solving the frame).
    pub(crate) solve: bool,
}

/// What a frame was taken as: the target, filter, binning, readout mode
/// (by name) and exposure its document records, and where the train's
/// terminal focuser stood
/// when the frame was ready (rp.md § Capture Tool Details, Measuring the
/// frame). Two frames whose `FrameKey`s are equal were taken with the
/// same setup, the focuser in the same place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct FrameKey {
    pub(crate) target: Option<String>,
    pub(crate) filter: Option<String>,
    pub(crate) binning: Option<rp_vocabulary::Binning>,
    pub(crate) readout_mode: Option<String>,
    #[serde(with = "humantime_serde")]
    pub(crate) duration: Option<Duration>,
    pub(crate) focuser_position: Option<i32>,
}

/// A frame on disk, as its measurement and its solve take it.
#[derive(Clone, Copy)]
pub(crate) struct WrittenFrame<'a> {
    pub document_id: &'a str,
    pub image_path: &'a str,
    pub key: &'a FrameKey,
}

impl FrameKey {
    pub(crate) fn of(document: &ExposureDocument) -> Self {
        Self {
            target: document.target.as_ref().map(|target| target.slug.clone()),
            filter: document.filter.clone(),
            binning: document.binning,
            readout_mode: document.readout_mode_name.clone(),
            duration: document.duration,
            focuser_position: fits_header::terminal_focuser(document)
                .and_then(|focuser| focuser.position),
        }
    }
}

/// The per-camera state of the work after a download, shared by every
/// clone of the handler.
#[derive(Default)]
pub(crate) struct FrameWrites {
    /// One lock per camera, held for each frame's write, so a camera's
    /// frames are written in capture order, one at a time.
    order: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The first unreported failed write of a frame whose capture
    /// answered at download, by camera.
    failed: Mutex<HashMap<String, String>>,
    /// The cameras with a measurement running.
    measuring: Arc<Mutex<HashSet<String>>>,
    /// The cameras with a solve running.
    solving: Arc<Mutex<HashSet<String>>>,
}

impl FrameWrites {
    /// The lock a frame through `camera_id` holds while it is written.
    pub(crate) fn order(&self, camera_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.order
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(camera_id.to_owned())
                .or_default(),
        )
    }

    /// Keep a failed write for the camera's next capture to report. A
    /// failure already kept stays: the first is the one reported.
    pub(crate) fn keep_failure(&self, camera_id: &str, message: String) {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(camera_id.to_owned())
            .or_insert(message);
    }

    /// The camera's kept failure, cleared as it is taken.
    pub(crate) fn take_failure(&self, camera_id: &str) -> Option<String> {
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(camera_id)
    }

    /// The camera's measurement lane, or `None` while a measurement
    /// through it is running.
    pub(crate) fn start_measuring(&self, camera_id: &str) -> Option<Lane> {
        Lane::start(&self.measuring, camera_id)
    }

    /// The camera's solve lane, or `None` while a solve of one of its
    /// frames is running. A solve can run to the solver's timeout, so it
    /// has a lane apart from the measurement's.
    pub(crate) fn start_solving(&self, camera_id: &str) -> Option<Lane> {
        Lane::start(&self.solving, camera_id)
    }
}

/// A camera's lane for one kind of work on its written frames —
/// measuring or solving — held while one of its frames is worked on;
/// dropping it frees the lane.
#[must_use = "dropping it frees the camera's lane"]
pub(crate) struct Lane {
    busy: Arc<Mutex<HashSet<String>>>,
    camera_id: String,
}

impl Lane {
    /// Take `camera_id`'s place in `busy`, or `None` while it is taken.
    fn start(busy: &Arc<Mutex<HashSet<String>>>, camera_id: &str) -> Option<Self> {
        let started = busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(camera_id.to_owned());
        started.then(|| Self {
            busy: Arc::clone(busy),
            camera_id: camera_id.to_owned(),
        })
    }

    /// Free the lane, then run `then`. What `then` announces — a frame's
    /// `frame_measured` or `frame_solved` — finds the camera's lane free,
    /// so the first frame the camera writes once a client has seen it is
    /// worked on.
    pub(crate) fn release_and(self, then: impl FnOnce()) {
        drop(self);
        then();
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        self.busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.camera_id);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_kept_failure_is_taken_once() {
        let writes = FrameWrites::default();
        writes.keep_failure("cam", "frame a was not saved: disk full".to_owned());
        assert_eq!(
            writes.take_failure("cam").unwrap(),
            "frame a was not saved: disk full"
        );
        assert_eq!(writes.take_failure("cam"), None);
    }

    #[test]
    fn the_first_failure_kept_is_the_one_reported() {
        let writes = FrameWrites::default();
        writes.keep_failure("cam", "frame a was not saved: disk full".to_owned());
        writes.keep_failure("cam", "frame b was not saved: disk full".to_owned());
        assert_eq!(
            writes.take_failure("cam").unwrap(),
            "frame a was not saved: disk full"
        );
    }

    #[test]
    fn a_failure_is_kept_for_its_own_camera() {
        let writes = FrameWrites::default();
        writes.keep_failure("cam", "frame a was not saved: disk full".to_owned());
        assert_eq!(writes.take_failure("other"), None);
    }

    #[test]
    fn a_camera_measures_one_frame_at_a_time() {
        let writes = FrameWrites::default();
        let lane = writes.start_measuring("cam").unwrap();
        assert!(writes.start_measuring("cam").is_none());
        assert!(writes.start_measuring("other").is_some());
        drop(lane);
        assert!(writes.start_measuring("cam").is_some());
    }

    #[test]
    fn a_camera_solves_one_frame_at_a_time_apart_from_its_measurements() {
        let writes = FrameWrites::default();
        let _measuring = writes.start_measuring("cam").unwrap();
        let lane = writes.start_solving("cam").unwrap();
        assert!(writes.start_solving("cam").is_none());
        assert!(writes.start_solving("other").is_some());
        drop(lane);
        assert!(writes.start_solving("cam").is_some());
    }

    #[test]
    fn what_a_released_lane_runs_finds_it_free() {
        let writes = FrameWrites::default();
        let lane = writes.start_measuring("cam").unwrap();
        let mut free = false;
        lane.release_and(|| free = writes.start_measuring("cam").is_some());
        assert!(free, "the lane was still taken when its event went out");
    }

    #[tokio::test]
    async fn a_camera_s_writes_take_its_order_lock_one_at_a_time() {
        let writes = FrameWrites::default();
        let first = writes.order("cam").lock_owned().await;
        assert!(writes.order("cam").try_lock_owned().is_err());
        assert!(writes.order("other").try_lock_owned().is_ok());
        drop(first);
        assert!(writes.order("cam").try_lock_owned().is_ok());
    }

    #[test]
    fn answer_at_defaults_to_persisted_and_parses_downloaded() {
        assert_eq!(AnswerAt::default(), AnswerAt::Persisted);
        let parsed: AnswerAt = serde_json::from_value(serde_json::json!("downloaded")).unwrap();
        assert_eq!(parsed, AnswerAt::Downloaded);
    }

    #[test]
    fn a_measure_policy_without_max_area_does_not_parse() {
        let parsed = serde_json::from_value::<MeasurePolicy>(serde_json::json!({ "min_area": 5 }));
        assert!(parsed.is_err());
    }

    #[test]
    fn a_measure_policy_defaults_threshold_sigma_to_5() {
        let parsed: MeasurePolicy =
            serde_json::from_value(serde_json::json!({ "min_area": 5, "max_area": 500 })).unwrap();
        assert!((parsed.threshold_sigma - 5.0).abs() < f64::EPSILON);
    }
}
