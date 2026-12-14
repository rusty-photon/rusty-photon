//! The build against a fake rig and a fake guider: every refusal before
//! anything moves, the exposures a build takes, the exposures it fails,
//! and the cover put back on every exit.

use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::config::parse_config;
use crate::master::Recorded;

const CAMERA: &str = "cam-0001";
const SIZE: usize = 16;

/// What the fake rig answers, and every call it took, in order.
struct FakeRig {
    train: TrainInfo,
    unique_id: Option<String>,
    exposure_min: Duration,
    exposure_max: Duration,
    cover_state: String,
    close_fails: bool,
    open: OpenAnswer,
    /// The capture, counting from 1, that fails.
    fail_capture: Option<usize>,
    /// The capture, counting from 1, the caller cancels.
    cancel_capture: Option<usize>,
    /// The document whose dark records another binning.
    misbinned: Option<String>,
    /// The document rp does not serve back.
    unread: Option<String>,
    calls: Mutex<Vec<String>>,
}

#[derive(Clone, Copy)]
enum OpenAnswer {
    Opens,
    RefusedForSafety,
    Fails,
}

impl Default for FakeRig {
    fn default() -> Self {
        Self {
            train: TrainInfo {
                purpose: Some("guiding".to_owned()),
                camera_id: Some("guide-cam".to_owned()),
                calibrator_id: Some("flat-panel".to_owned()),
            },
            unique_id: Some(CAMERA.to_owned()),
            exposure_min: Duration::from_millis(1),
            exposure_max: Duration::from_secs(60),
            cover_state: "Open".to_owned(),
            close_fails: false,
            open: OpenAnswer::Opens,
            fail_capture: None,
            cancel_capture: None,
            misbinned: None,
            unread: None,
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl FakeRig {
    fn log(&self, call: impl Into<String>) {
        self.calls.lock().unwrap().push(call.into());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn captures(&self) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.starts_with("capture"))
            .count()
    }

    /// Whether any call moved or exposed anything.
    fn moved(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| {
                ["close_cover", "calibrator_off", "open_cover", "capture"]
                    .iter()
                    .any(|m| c.starts_with(m))
            })
            .collect()
    }
}

#[async_trait]
impl DarksRig for FakeRig {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        self.log(format!("get_train_info {train_id}"));
        Ok(self.train.clone())
    }

    async fn get_camera_info(&self, camera_id: &str) -> Result<CameraInfo> {
        self.log(format!("get_camera_info {camera_id}"));
        Ok(CameraInfo {
            exposure_min: self.exposure_min,
            exposure_max: self.exposure_max,
        })
    }

    async fn camera_unique_id(&self, camera_id: &str) -> Result<Option<String>> {
        self.log(format!("camera_unique_id {camera_id}"));
        Ok(self.unique_id.clone())
    }

    async fn get_cover_state(&self, _train_id: &str) -> Result<String> {
        self.log("get_cover_state");
        Ok(self.cover_state.clone())
    }

    async fn close_cover(&self, _train_id: &str) -> Result<()> {
        self.log("close_cover");
        if self.close_fails {
            return Err(GuideDarksError::Rp(
                "close_cover: the cover did not close within 60s".to_owned(),
            ));
        }
        Ok(())
    }

    async fn calibrator_off(&self, _train_id: &str) -> Result<()> {
        self.log("calibrator_off");
        Ok(())
    }

    async fn open_cover(&self, _train_id: &str) -> Result<()> {
        self.log("open_cover");
        match self.open {
            OpenAnswer::Opens => Ok(()),
            OpenAnswer::RefusedForSafety => Err(GuideDarksError::SafetyRefused(
                "open_cover: conditions are unsafe".to_owned(),
            )),
            OpenAnswer::Fails => Err(GuideDarksError::Rp(
                "open_cover: the cover is stuck".to_owned(),
            )),
        }
    }

    async fn capture_dark(
        &self,
        _train_id: &str,
        exposure: Duration,
        settings: CaptureSettings,
    ) -> Result<String> {
        self.log(format!(
            "capture {} at {}x{}",
            exposure_text(exposure),
            settings.binning,
            settings.binning
        ));
        let n = self.captures();
        if self.cancel_capture == Some(n) {
            return Err(GuideDarksError::Cancelled(
                "the caller cancelled".to_owned(),
            ));
        }
        if self.fail_capture == Some(n) {
            return Err(GuideDarksError::Rp(
                "capture: the guider is looping".to_owned(),
            ));
        }
        Ok(format!("d{n}"))
    }

    async fn read_dark(&self, document_id: &str) -> Result<DarkFrame> {
        self.log(format!("read {document_id}"));
        if self.unread.as_deref() == Some(document_id) {
            return Err(GuideDarksError::Rp(format!(
                "rp answered GET /api/images/{document_id}/pixels with 404 Not Found"
            )));
        }
        let seed: usize = document_id.trim_start_matches('d').parse().unwrap();
        let pixels = Array2::from_shape_fn((SIZE, SIZE), |(y, x)| {
            if y.wrapping_add(x).wrapping_add(seed).is_multiple_of(2) {
                104
            } else {
                96
            }
        });
        let binning = if self.misbinned.as_deref() == Some(document_id) {
            "2x2"
        } else {
            "1x1"
        };
        Ok(DarkFrame {
            document_id: document_id.to_owned(),
            pixels,
            recorded: Recorded {
                binning: Some(binning.to_owned()),
                gain: Some(30),
                offset: None,
                readout_mode: None,
            },
        })
    }
}

/// What the fake guider answers, and each master it stored.
struct FakeGuider {
    library: Value,
    state: String,
    camera: GuiderCamera,
    /// The exposure whose master the guider refuses.
    refuse: Option<Duration>,
    stored: Mutex<Vec<(Duration, MasterRecord)>>,
}

impl Default for FakeGuider {
    fn default() -> Self {
        Self {
            library: json!({
                "frame_settings": { "exposure": "500ms", "binning": 1, "gain": 30, "offset": null },
                "in_use": null,
                "darks": []
            }),
            state: "idle".to_owned(),
            camera: GuiderCamera {
                unique_id: Some(CAMERA.to_owned()),
                sensor_type: Some("monochrome".to_owned()),
                width: Some(16),
                height: Some(16),
            },
            refuse: None,
            stored: Mutex::new(Vec::new()),
        }
    }
}

impl FakeGuider {
    fn stored(&self) -> Vec<(Duration, MasterRecord)> {
        self.stored.lock().unwrap().clone()
    }
}

#[async_trait]
impl Guider for FakeGuider {
    async fn library(&self) -> Result<Value> {
        Ok(self.library.clone())
    }

    async fn state(&self) -> Result<String> {
        Ok(self.state.clone())
    }

    async fn camera(&self) -> Result<GuiderCamera> {
        Ok(self.camera.clone())
    }

    async fn store(
        &self,
        exposure: Duration,
        record: &MasterRecord,
        pixels: &Array2<i32>,
    ) -> Result<usize> {
        assert_eq!(pixels.dim(), (SIZE, SIZE), "the master's size");
        if self.refuse == Some(exposure) {
            return Err(GuideDarksError::Guider(
                "the guider refused the master: its map holds 3 % of the frame's pixels".to_owned(),
            ));
        }
        self.stored.lock().unwrap().push((exposure, record.clone()));
        Ok(7)
    }
}

fn config() -> Config {
    parse_config(
        r#"{
            "mcp_server_url": "http://127.0.0.1:1/mcp",
            "guider": { "url": "http://127.0.0.1:1" },
            "exposures": ["2s", "1s"],
            "frames": 3
        }"#,
        "test",
    )
    .unwrap()
}

fn params() -> BuildParams {
    BuildParams {
        train_id: "guide".to_owned(),
        exposures: None,
        frames: None,
    }
}

async fn build(rig: &FakeRig, guider: &FakeGuider, params: &BuildParams) -> Result<BuildOutcome> {
    build_guide_darks(
        Rig {
            active: rig,
            cleanup: rig,
        },
        guider,
        &config(),
        params,
        &NoProgress,
    )
    .await
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

/// The refusal a build answers, after asserting it moved nothing and
/// stored nothing.
async fn refusal(rig: &FakeRig, guider: &FakeGuider, params: &BuildParams) -> String {
    let err = build(rig, guider, params).await.unwrap_err();
    assert!(
        rig.moved().is_empty(),
        "a refused build moved: {:?}",
        rig.moved()
    );
    assert!(
        guider.stored().is_empty(),
        "a refused build stored a master"
    );
    err.to_string()
}

// --- A build -----------------------------------------------------------

#[tokio::test]
async fn a_build_closes_the_cover_takes_each_exposure_shortest_first_and_reopens_it() {
    let rig = FakeRig::default();
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();

    let calls = rig.calls();
    let close = calls.iter().position(|c| c == "close_cover").unwrap();
    let off = calls.iter().position(|c| c == "calibrator_off").unwrap();
    let first_capture = calls.iter().position(|c| c.starts_with("capture")).unwrap();
    let open = calls.iter().position(|c| c == "open_cover").unwrap();
    assert!(close < off && off < first_capture, "{calls:?}");
    assert_eq!(
        open,
        calls.len() - 1,
        "the cover is reopened last: {calls:?}"
    );

    let captures: Vec<&String> = calls.iter().filter(|c| c.starts_with("capture")).collect();
    assert_eq!(
        captures,
        [
            "capture 500ms at 1x1",
            "capture 500ms at 1x1",
            "capture 500ms at 1x1",
            "capture 1s at 1x1",
            "capture 1s at 1x1",
            "capture 1s at 1x1",
            "capture 2s at 1x1",
            "capture 2s at 1x1",
            "capture 2s at 1x1",
        ]
    );
    let exposures: Vec<&str> = outcome.built.iter().map(|b| b.exposure.as_str()).collect();
    assert_eq!(
        exposures,
        ["500ms", "1s", "2s"],
        "the guider's exposure is added"
    );
    assert_eq!(
        guider.stored().iter().map(|(e, _)| *e).collect::<Vec<_>>(),
        [ms(500), ms(1000), ms(2000)]
    );
    assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
    assert_eq!(outcome.cover, CoverOutcome::Reopened);
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(outcome.camera_id, "guide-cam");
    assert_eq!(
        outcome.settings,
        Settings {
            binning: 1,
            gain: Some(30),
            offset: None,
            readout_mode: None
        }
    );
}

#[tokio::test]
async fn each_master_is_recorded_with_the_guider_s_camera_and_the_darks_it_was_made_of() {
    let rig = FakeRig::default();
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();

    let (_, record) = guider.stored().into_iter().next().unwrap();
    assert_eq!(record.exposure, "500ms");
    // RFC 3339, UTC, whole seconds.
    assert_eq!(
        record.made_at.len(),
        "2026-12-14T04:01:51Z".len(),
        "{}",
        record.made_at
    );
    assert!(record.made_at.ends_with('Z'), "{}", record.made_at);
    record.made_at.parse::<jiff::Timestamp>().unwrap();
    assert_eq!(record.frames, 3);
    assert_eq!(record.documents, ["d1", "d2", "d3"]);
    assert_eq!(
        record.camera,
        TakenWith {
            unique_id: CAMERA.to_owned(),
            width: 16,
            height: 16,
            sensor_type: "monochrome".to_owned(),
            binning: 1,
            gain: Some(30),
            offset: None,
            readout_mode: None,
        }
    );
    // Consecutive darks differ by 8 ADU everywhere: a dark's noise of 8/√2.
    assert!(
        (record.noise_adu - 8.0 / std::f64::consts::SQRT_2).abs() < 0.05,
        "{}",
        record.noise_adu
    );
    assert_eq!(outcome.built[0].defects, 7, "the guider's count of defects");
    assert_eq!(outcome.built[0].documents, ["d1", "d2", "d3"]);
}

#[tokio::test]
async fn a_build_takes_the_exposures_and_the_frames_its_call_names() {
    let rig = FakeRig::default();
    let guider = FakeGuider::default();
    let params = BuildParams {
        exposures: Some(vec!["3s".to_owned()]),
        frames: Some(4),
        ..params()
    };
    let outcome = build(&rig, &guider, &params).await.unwrap();
    let exposures: Vec<&str> = outcome.built.iter().map(|b| b.exposure.as_str()).collect();
    assert_eq!(exposures, ["500ms", "3s"]);
    assert_eq!(rig.captures(), 8);
}

#[tokio::test]
async fn a_cover_that_started_closed_is_left_closed() {
    let rig = FakeRig {
        cover_state: "Closed".to_owned(),
        ..FakeRig::default()
    };
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();
    assert_eq!(outcome.cover, CoverOutcome::Closed);
    assert!(
        !rig.calls().contains(&"open_cover".to_owned()),
        "{:?}",
        rig.calls()
    );
}

#[tokio::test]
async fn a_cover_read_moving_is_left_closed() {
    let rig = FakeRig {
        cover_state: "Moving".to_owned(),
        ..FakeRig::default()
    };
    let outcome = build(&rig, &FakeGuider::default(), &params())
        .await
        .unwrap();
    assert_eq!(outcome.cover, CoverOutcome::Closed);
}

#[tokio::test]
async fn a_train_without_a_cover_calibrator_moves_no_cover() {
    let rig = FakeRig {
        train: TrainInfo {
            calibrator_id: None,
            ..FakeRig::default().train
        },
        ..FakeRig::default()
    };
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();
    assert_eq!(outcome.cover, CoverOutcome::None);
    let calls = rig.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.contains("cover") || c == "calibrator_off"),
        "{calls:?}"
    );
    assert_eq!(outcome.built.len(), 3);
}

// --- Refusals before anything moves ---------------------------------------

#[tokio::test]
async fn a_train_that_is_not_the_guiding_train_is_refused() {
    let rig = FakeRig {
        train: TrainInfo {
            purpose: Some("imaging".to_owned()),
            ..FakeRig::default().train
        },
        ..FakeRig::default()
    };
    let message = refusal(&rig, &FakeGuider::default(), &params()).await;
    assert_eq!(message, "train 'guide' is not a guiding train");
}

#[tokio::test]
async fn a_guider_that_is_not_idle_is_refused() {
    let guider = FakeGuider {
        state: "looping".to_owned(),
        ..FakeGuider::default()
    };
    let message = refusal(&FakeRig::default(), &guider, &params()).await;
    assert_eq!(
        message,
        "the guider is looping; darks are taken while it is idle"
    );
}

#[tokio::test]
async fn a_guider_that_has_not_read_its_camera_is_refused() {
    let guider = FakeGuider {
        library: json!({
            "frame_settings": { "exposure": "500ms", "binning": null, "gain": null, "offset": null }
        }),
        ..FakeGuider::default()
    };
    let message = refusal(&FakeRig::default(), &guider, &params()).await;
    assert_eq!(
        message,
        "the guider has not read its camera's sensor type yet"
    );
}

#[tokio::test]
async fn a_guider_on_another_camera_is_refused_naming_both() {
    let rig = FakeRig {
        unique_id: Some("cam-0002".to_owned()),
        ..FakeRig::default()
    };
    let message = refusal(&rig, &FakeGuider::default(), &params()).await;
    assert_eq!(
        message,
        "the guider's camera is 'cam-0001', and train 'guide''s camera 'guide-cam' is 'cam-0002'"
    );
}

#[tokio::test]
async fn a_camera_identity_that_is_missing_or_blank_is_refused() {
    let guider = FakeGuider {
        camera: GuiderCamera {
            unique_id: Some("  ".to_owned()),
            ..FakeGuider::default().camera
        },
        ..FakeGuider::default()
    };
    let message = refusal(&FakeRig::default(), &guider, &params()).await;
    assert_eq!(message, "the guider's camera reports no unique_id");

    let rig = FakeRig {
        unique_id: None,
        ..FakeRig::default()
    };
    let message = refusal(&rig, &FakeGuider::default(), &params()).await;
    assert_eq!(
        message,
        "train 'guide''s camera 'guide-cam' reports no unique_id"
    );
}

#[tokio::test]
async fn an_exposure_outside_the_camera_s_range_is_refused() {
    let rig = FakeRig {
        exposure_min: ms(1000),
        ..FakeRig::default()
    };
    let message = refusal(&rig, &FakeGuider::default(), &params()).await;
    assert_eq!(message, "exposure 500ms is below the camera's minimum 1s");

    let rig = FakeRig {
        exposure_max: ms(1500),
        ..FakeRig::default()
    };
    let message = refusal(&rig, &FakeGuider::default(), &params()).await;
    assert_eq!(
        message,
        "exposure 2s is above the camera's maximum 1s 500ms"
    );
}

#[tokio::test]
async fn the_arguments_a_build_takes_are_checked_first() {
    let rig = FakeRig::default();
    let guider = FakeGuider::default();
    for (params, expected) in [
        (
            BuildParams {
                frames: Some(2),
                ..params()
            },
            "frames must be at least 3",
        ),
        (
            BuildParams {
                exposures: Some(Vec::new()),
                ..params()
            },
            "exposures must name at least one exposure",
        ),
        (
            BuildParams {
                exposures: Some(vec!["2s".to_owned(), "2s".to_owned()]),
                ..params()
            },
            "exposure 2s is listed twice",
        ),
    ] {
        assert_eq!(refusal(&rig, &guider, &params).await, expected);
    }
    assert!(rig.calls().is_empty(), "{:?}", rig.calls());
}

// --- Exposures that fail ---------------------------------------------------

#[tokio::test]
async fn a_master_the_guider_refuses_fails_its_exposure_and_the_build_goes_on() {
    let rig = FakeRig::default();
    let guider = FakeGuider {
        refuse: Some(ms(1000)),
        ..FakeGuider::default()
    };
    let outcome = build(&rig, &guider, &params()).await.unwrap();
    let built: Vec<&str> = outcome.built.iter().map(|b| b.exposure.as_str()).collect();
    assert_eq!(built, ["500ms", "2s"]);
    assert_eq!(
        outcome.failed,
        [Failed {
            exposure: "1s".to_owned(),
            error: "the guider refused the master: its map holds 3 % of the frame's pixels"
                .to_owned()
        }]
    );
    assert_eq!(outcome.cover, CoverOutcome::Reopened);
}

#[tokio::test]
async fn darks_that_do_not_agree_fail_their_exposure_and_the_build_goes_on() {
    let rig = FakeRig {
        misbinned: Some("d5".to_owned()),
        ..FakeRig::default()
    };
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();
    let built: Vec<&str> = outcome.built.iter().map(|b| b.exposure.as_str()).collect();
    assert_eq!(built, ["500ms", "2s"]);
    assert_eq!(outcome.failed.len(), 1, "{:?}", outcome.failed);
    assert_eq!(outcome.failed[0].exposure, "1s");
    assert!(
        outcome.failed[0]
            .error
            .contains("the dark d5 records binning 2x2"),
        "{}",
        outcome.failed[0].error
    );
}

#[tokio::test]
async fn a_dark_rp_does_not_serve_back_fails_its_exposure_and_the_build_goes_on() {
    let rig = FakeRig {
        unread: Some("d4".to_owned()),
        ..FakeRig::default()
    };
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();
    let built: Vec<&str> = outcome.built.iter().map(|b| b.exposure.as_str()).collect();
    assert_eq!(built, ["500ms", "2s"]);
    assert_eq!(
        outcome.failed,
        [Failed {
            exposure: "1s".to_owned(),
            error: "rp answered GET /api/images/d4/pixels with 404 Not Found".to_owned()
        }]
    );
    // The 1 s exposure stops at the dark it could not read; the 2 s
    // exposure is taken whole.
    assert_eq!(rig.captures(), 7);
    assert_eq!(outcome.cover, CoverOutcome::Reopened);
}

#[tokio::test]
async fn the_settings_are_the_documents_even_when_no_master_is_built() {
    let rig = FakeRig::default();
    let guider = FakeGuider {
        library: json!({
            "frame_settings": { "exposure": "500ms", "binning": 1, "gain": null, "offset": null }
        }),
        refuse: Some(ms(500)),
        ..FakeGuider::default()
    };
    let params = BuildParams {
        exposures: Some(vec!["500ms".to_owned()]),
        ..params()
    };
    let outcome = build(&rig, &guider, &params).await.unwrap();
    assert!(outcome.built.is_empty(), "{:?}", outcome.built);
    assert_eq!(
        outcome.settings,
        Settings {
            binning: 1,
            gain: Some(30),
            offset: None,
            readout_mode: None
        },
        "the gain the darks' documents record, where the guider sets none"
    );
}

#[tokio::test]
async fn a_failed_capture_ends_the_build_and_names_the_exposures_after_it_as_not_taken() {
    let rig = FakeRig {
        fail_capture: Some(5),
        ..FakeRig::default()
    };
    let guider = FakeGuider::default();
    let outcome = build(&rig, &guider, &params()).await.unwrap();
    let built: Vec<&str> = outcome.built.iter().map(|b| b.exposure.as_str()).collect();
    assert_eq!(built, ["500ms"], "the master already sent is kept");
    assert_eq!(
        outcome.failed,
        [
            Failed {
                exposure: "1s".to_owned(),
                error: "capture: the guider is looping".to_owned()
            },
            Failed {
                exposure: "2s".to_owned(),
                error: "not taken: the build ended when a dark of 1s failed".to_owned()
            },
        ]
    );
    assert_eq!(rig.captures(), 5, "nothing is captured after the failure");
    assert_eq!(outcome.cover, CoverOutcome::Reopened);
}

// --- Cleanup -----------------------------------------------------------------

#[tokio::test]
async fn a_cancelled_build_reopens_the_cover_and_keeps_the_masters_already_sent() {
    let rig = FakeRig {
        cancel_capture: Some(4),
        ..FakeRig::default()
    };
    let guider = FakeGuider::default();
    let err = build(&rig, &guider, &params()).await.unwrap_err();
    assert_eq!(err.to_string(), "cancelled: the caller cancelled");
    assert_eq!(rig.calls().last().map(String::as_str), Some("open_cover"));
    assert_eq!(guider.stored().len(), 1, "the 500ms master stays sent");
}

#[tokio::test]
async fn a_cover_that_will_not_close_fails_the_build_after_cleanup() {
    let rig = FakeRig {
        close_fails: true,
        ..FakeRig::default()
    };
    let err = build(&rig, &FakeGuider::default(), &params())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "close_cover: the cover did not close within 60s"
    );
    assert_eq!(rig.calls().last().map(String::as_str), Some("open_cover"));
    assert_eq!(rig.captures(), 0);
}

#[tokio::test]
async fn a_reopen_refused_for_safety_is_a_warning_and_the_cover_stays_closed() {
    let rig = FakeRig {
        open: OpenAnswer::RefusedForSafety,
        ..FakeRig::default()
    };
    let outcome = build(&rig, &FakeGuider::default(), &params())
        .await
        .unwrap();
    assert_eq!(outcome.cover, CoverOutcome::Closed);
    assert_eq!(outcome.built.len(), 3);
    assert_eq!(
        outcome.warnings,
        ["open_cover was refused, conditions are unsafe: the cover stays closed: open_cover: conditions are unsafe"]
    );
}

#[tokio::test]
async fn a_failed_reopen_is_a_warning_and_the_cover_stays_closed() {
    let rig = FakeRig {
        open: OpenAnswer::Fails,
        ..FakeRig::default()
    };
    let outcome = build(&rig, &FakeGuider::default(), &params())
        .await
        .unwrap();
    assert_eq!(outcome.cover, CoverOutcome::Closed);
    assert_eq!(
        outcome.warnings,
        ["open_cover failed during cleanup: the cover stays closed: open_cover: the cover is stuck"]
    );
}

// --- The result ----------------------------------------------------------

#[test]
fn the_result_names_the_cover_in_lowercase() {
    for (cover, text) in [
        (CoverOutcome::Reopened, "reopened"),
        (CoverOutcome::Closed, "closed"),
        (CoverOutcome::None, "none"),
    ] {
        assert_eq!(serde_json::to_value(cover).unwrap(), json!(text));
    }
}

#[tokio::test]
async fn get_guide_darks_answers_the_guider_s_library_as_it_is() {
    let guider = FakeGuider::default();
    assert_eq!(get_guide_darks(&guider).await.unwrap(), guider.library);
}
