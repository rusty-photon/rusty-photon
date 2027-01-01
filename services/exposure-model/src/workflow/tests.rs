//! The run against a fake rig: a camera of known figures behind a panel.

use std::sync::{Arc, Mutex};

use ndarray::s;
use num_traits::ToPrimitive as _;
use rand::rngs::SmallRng;
use rand::{RngExt as _, SeedableRng as _};

use super::*;

const MODE: &str = "High Gain";
const BIAS: f64 = 500.0;
const GAIN: f64 = 0.5;
const READ_NOISE: f64 = 2.0;
const MAX_ADU: u32 = 65_535;

fn settings(mode: &str, gain: i32, offset: i32) -> CameraSettings {
    CameraSettings {
        readout_mode: Some(mode.to_owned()),
        gain: Some(gain),
        offset: Some(offset),
    }
}

/// A call that fails: how its text starts, and what it answers.
type Failure = (&'static str, fn() -> ExposureModelError);

/// A rig whose camera fills its range in `saturates_in` seconds at panel
/// level 100, and which notes every call that acts.
struct FakeRig {
    info: CameraInfo,
    train: TrainInfo,
    cover: Mutex<String>,
    brightness: Mutex<u32>,
    saturates_in: f64,
    /// The largest binning once a frame was asked for, which puts the
    /// camera into the mode, when it is another.
    max_bin_in_mode: Option<u8>,
    /// The calls made, in order.
    calls: Mutex<Vec<String>>,
    frames: Mutex<Vec<Frame>>,
    published: Mutex<Vec<ExposureModel>>,
    rng: Mutex<SmallRng>,
    failures: Vec<Failure>,
    /// The share of its light the panel gives for the flat of that number.
    panel_share: fn(usize) -> f64,
    /// The share of the camera's range the mode's response ends at.
    ends_at: f64,
    /// Whether every frame without light is the bias level alone.
    silent: bool,
    /// The level of a frame without light, before the camera cuts it off
    /// at 0 ADU.
    bias: f64,
    /// The rows of the frame whose pixels are dead: 0 ADU in every frame.
    dead_rows: usize,
    /// The acting calls that find the lease ended and take it again, by
    /// their place in the order.
    takes_at: Vec<usize>,
}

impl FakeRig {
    fn new() -> Self {
        Self {
            info: CameraInfo {
                unique_id: Some("cam-1".to_owned()),
                driver_version: Some("0.1.0".to_owned()),
                sensor_type: Some("Monochrome".to_owned()),
                max_adu: MAX_ADU,
                max_bin_x: Some(1),
                max_bin_y: Some(1),
                gain: Some(0),
                offset: Some(12),
                readout_mode_name: Some("Low Gain".to_owned()),
                readout_modes: Some(vec!["Low Gain".to_owned(), MODE.to_owned()]),
                exposure_min: Duration::from_micros(40),
                exposure_max: Duration::from_hours(1),
            },
            train: TrainInfo {
                camera_id: Some("main-cam".to_owned()),
                calibrator_id: Some("panel".to_owned()),
            },
            cover: Mutex::new("Open".to_owned()),
            brightness: Mutex::new(0),
            saturates_in: 5.0,
            max_bin_in_mode: None,
            calls: Mutex::default(),
            frames: Mutex::default(),
            published: Mutex::default(),
            rng: Mutex::new(SmallRng::seed_from_u64(7)),
            failures: Vec::new(),
            panel_share: |_| 1.0,
            ends_at: 1.0,
            silent: false,
            bias: BIAS,
            dead_rows: 0,
            takes_at: Vec::new(),
        }
    }

    fn failing(mut self, call: &'static str, error: fn() -> ExposureModelError) -> Self {
        self.failures.push((call, error));
        self
    }

    fn act(&self, call: String) -> Result<()> {
        let failure = self
            .failures
            .iter()
            .find(|(matching, _)| call.starts_with(matching));
        self.calls.lock().unwrap().push(call);
        failure.map_or(Ok(()), |(_, error)| Err(error()))
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// The frames taken of `kind`.
    fn taken(&self, kind: FrameKind) -> Vec<Frame> {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .filter(|frame| frame.kind == kind)
            .cloned()
            .collect()
    }
}

#[async_trait]
impl CameraRig for FakeRig {
    async fn get_train_info(&self, train_id: &str) -> Result<TrainInfo> {
        if train_id == "main" {
            Ok(self.train.clone())
        } else {
            Err(ExposureModelError::Rp(format!(
                "get_train_info: train not found: {train_id}"
            )))
        }
    }

    async fn get_camera_info(&self, _camera_id: &str) -> Result<CameraInfo> {
        let mut info = self.info.clone();
        if let Some(max_bin) = self
            .max_bin_in_mode
            .filter(|_| self.calls().iter().any(|call| call.starts_with("capture")))
        {
            info.max_bin_x = Some(max_bin);
            info.max_bin_y = Some(max_bin);
        }
        Ok(info)
    }

    async fn get_cover_state(&self, _train_id: &str) -> Result<String> {
        self.failures
            .iter()
            .find(|(matching, _)| *matching == "get_cover_state")
            .map_or_else(
                || Ok(self.cover.lock().unwrap().clone()),
                |(_, error)| Err(error()),
            )
    }

    async fn close_cover(&self, _train_id: &str) -> Result<()> {
        self.act("close_cover".to_owned())?;
        "Closed".clone_into(&mut self.cover.lock().unwrap());
        Ok(())
    }

    async fn open_cover(&self, _train_id: &str) -> Result<()> {
        self.act("open_cover".to_owned())?;
        "Open".clone_into(&mut self.cover.lock().unwrap());
        Ok(())
    }

    async fn calibrator_on(&self, _train_id: &str, brightness: Option<u32>) -> Result<u32> {
        let level = brightness.unwrap_or(100);
        self.act(format!("calibrator_on {level}"))?;
        *self.brightness.lock().unwrap() = level;
        Ok(level)
    }

    async fn calibrator_off(&self, _train_id: &str) -> Result<()> {
        self.act("calibrator_off".to_owned())?;
        *self.brightness.lock().unwrap() = 0;
        Ok(())
    }

    async fn capture(&self, _train_id: &str, frame: &Frame) -> Result<String> {
        self.act(format!("capture {:?} {}", frame.kind, frame.binning))?;
        let mut frames = self.frames.lock().unwrap();
        let index = frames.len();
        frames.push(frame.clone());
        Ok(index.to_string())
    }

    async fn read_centre(&self, document_id: &str) -> Result<Array2<i32>> {
        let index = document_id.parse::<usize>().unwrap();
        let frames = self.frames.lock().unwrap().clone();
        let frame = frames[index].clone();
        let flat = frames[..index]
            .iter()
            .filter(|earlier| earlier.kind == FrameKind::Flat)
            .count();
        let brightness = f64::from(*self.brightness.lock().unwrap()) * (self.panel_share)(flat);
        let mut rng = self.rng.lock().unwrap();
        let mut normal = || {
            let radius = 1.0 - rng.random::<f64>();
            (-2.0 * radius.ln()).sqrt() * (rng.random::<f64>() * std::f64::consts::TAU).cos()
        };
        let added = f64::from(frame.binning.x) * f64::from(frame.binning.y);
        let full = (f64::from(MAX_ADU) - BIAS) * GAIN;
        let light =
            full * added * frame.exposure.as_secs_f64() / self.saturates_in * brightness / 100.0;
        let end = full * self.ends_at;
        let mut pixels = Array2::from_shape_simple_fn((128, 128), || {
            if self.silent && frame.kind == FrameKind::Bias {
                return BIAS.to_i32().unwrap();
            }
            let electrons = (light + light.sqrt() * normal()).min(end) + READ_NOISE * normal();
            (self.bias + electrons / GAIN)
                .round()
                .clamp(0.0, f64::from(MAX_ADU))
                .to_i32()
                .unwrap()
        });
        pixels.slice_mut(s![..self.dead_rows, ..]).fill(0);
        Ok(pixels)
    }

    async fn publish(&self, model: &ExposureModel) -> Result<()> {
        self.act("publish".to_owned())?;
        self.published.lock().unwrap().push(model.clone());
        Ok(())
    }

    fn lease_takes(&self) -> usize {
        let made = self.calls.lock().unwrap().len();
        self.takes_at.iter().filter(|&&at| at < made).count()
    }
}

fn params() -> CharacterizeParams {
    CharacterizeParams {
        train_id: "main".to_owned(),
        settings: settings(MODE, 56, 30),
        binnings: None,
        brightness: None,
    }
}

/// A binning with both factors at `side`.
const fn square(side: u8) -> Binning {
    Binning { x: side, y: side }
}

/// A call that names the symmetric binnings of `sides`.
fn params_naming(sides: &[u8]) -> CharacterizeParams {
    CharacterizeParams {
        binnings: Some(sides.iter().copied().map(square).collect()),
        ..params()
    }
}

fn measured_binnings(outcome: &Outcome) -> Vec<Binning> {
    outcome
        .measured
        .iter()
        .map(|record| record.binning)
        .collect()
}

async fn run(rig: &FakeRig, params: &CharacterizeParams) -> (Result<Outcome>, ExposureModelStore) {
    let store = ExposureModelStore::in_memory();
    let outcome = characterize_mode(
        Rig {
            active: rig,
            cleanup: rig,
        },
        &store,
        &Characterize::default(),
        params,
        &NoProgress,
    )
    .await;
    (outcome, store)
}

fn assert_within(found: f64, expected: f64, fraction: f64) {
    assert!(
        (found - expected).abs() <= expected * fraction,
        "{found} is not within {fraction} of {expected}"
    );
}

#[tokio::test]
async fn a_mode_is_measured_stored_and_published() {
    let rig = FakeRig::new();
    let (outcome, store) = run(&rig, &params()).await;
    let outcome = outcome.unwrap();

    assert_eq!(outcome.failed, []);
    assert_eq!(outcome.warnings, Vec::<String>::new());
    let record = &outcome.measured[0];
    assert_within(record.bias_adu.get(), BIAS, 0.001);
    assert_within(record.conversion_gain_e_per_adu.get(), GAIN, 0.02);
    assert_within(record.read_noise_e.get(), READ_NOISE, 0.03);
    assert_within(record.temporal_noise_e.get(), READ_NOISE, 0.03);
    assert_within(record.saturation_adu.get(), f64::from(MAX_ADU), 0.001);
    assert_within(record.usable_well_e.get(), 32_517.5, 0.02);
    assert_eq!(record.unique_id, "cam-1");
    assert_eq!(record.driver_version, "0.1.0");
    assert_eq!(record.gain, Some(56));
    assert_eq!(record.brightness, 100);
    assert_eq!(record.levels.len(), 12);

    let stored = store.history().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].measured_at, record.measured_at);
    assert!(outcome.published);
    let published = rig.published.lock().unwrap().clone();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].camera_modes.len(), 1);
}

#[tokio::test]
async fn bias_frames_are_taken_with_the_panel_off_at_the_shortest_exposure() {
    let rig = FakeRig::new();
    run(&rig, &params()).await.0.unwrap();
    let bias = rig.taken(FrameKind::Bias);
    assert_eq!(bias.len(), 6);
    assert!(bias
        .iter()
        .all(|frame| frame.exposure == Duration::from_micros(40)
            && frame.settings == params().settings));
    let calls = rig.calls();
    let first_light = calls
        .iter()
        .position(|call| call.starts_with("calibrator_on"))
        .unwrap();
    let last_bias = calls
        .iter()
        .rposition(|call| call.starts_with("capture Bias"))
        .unwrap();
    assert!(last_bias < first_light, "{calls:?}");
    assert_eq!(calls[..2], ["close_cover", "calibrator_off"]);
}

#[tokio::test]
async fn the_levels_are_pairs_up_to_a_fifth_past_saturation() {
    let rig = FakeRig::new();
    let (outcome, _) = run(&rig, &params()).await;
    let levels = &outcome.unwrap().measured[0].levels;
    assert_within(levels[11].exposure.as_secs_f64(), 6.0, 0.02);
    assert_within(levels[0].exposure.as_secs_f64(), 0.5, 0.02);
    let flats = rig.taken(FrameKind::Flat);
    let longest = flats
        .iter()
        .filter(|frame| frame.exposure == levels[11].exposure)
        .count();
    assert_eq!(longest, 2);
}

#[tokio::test]
async fn everything_is_put_back_after_a_run() {
    let rig = FakeRig::new();
    let (outcome, _) = run(&rig, &params()).await;
    assert!(outcome.unwrap().cover_restored);
    assert_eq!(*rig.cover.lock().unwrap(), "Open");
    assert_eq!(*rig.brightness.lock().unwrap(), 0);
    let put_back = rig.taken(FrameKind::PutBack);
    assert_eq!(put_back.len(), 1);
    assert_eq!(put_back[0].settings, settings("Low Gain", 0, 12));
    let calls = rig.calls();
    assert_eq!(
        calls[calls.len() - 4..],
        [
            "calibrator_off",
            "capture PutBack 1x1",
            "open_cover",
            "publish"
        ]
    );
}

#[tokio::test]
async fn a_camera_at_the_settings_and_a_closed_cover_stay_as_they_are() {
    let mut rig = FakeRig::new();
    rig.info.readout_mode_name = Some(MODE.to_owned());
    rig.info.gain = Some(56);
    rig.info.offset = Some(30);
    "Closed".clone_into(&mut rig.cover.lock().unwrap());
    let (outcome, _) = run(&rig, &params()).await;
    assert!(!outcome.unwrap().cover_restored);
    assert_eq!(rig.taken(FrameKind::PutBack), []);
    assert!(!rig.calls().contains(&"open_cover".to_owned()));
}

#[tokio::test]
async fn every_refusal_comes_before_anything_moves() {
    type Change = fn(&mut FakeRig, &mut CharacterizeParams);
    let cases: [(Change, &str); 20] = [
        (
            |_, params| "attic".clone_into(&mut params.train_id),
            "get_train_info: train not found: attic",
        ),
        (
            |rig, _| rig.train.camera_id = None,
            "train 'main' has no camera",
        ),
        (
            |rig, _| rig.train.calibrator_id = None,
            "train 'main' has no cover calibrator",
        ),
        (
            |_, params| params.brightness = Some(0),
            "brightness must be at least 1",
        ),
        (
            |_, params| params.binnings = Some(Vec::new()),
            "binnings names none; leave it out to measure every symmetric binning",
        ),
        (
            |_, params| params.binnings = Some(vec![square(1), square(1)]),
            "binnings: 1x1 is named twice",
        ),
        (
            |_, params| params.binnings = Some(vec![Binning { x: 2, y: 1 }]),
            "binnings: 2x1 is not symmetric; only symmetric binnings are characterized",
        ),
        (
            |_, params| params.binnings = Some(vec![square(0)]),
            "binnings: 0x0 is no binning; the smallest is 1x1",
        ),
        (
            |rig, params| {
                rig.info.max_bin_x = Some(4);
                rig.info.max_bin_y = Some(2);
                params.binnings = Some(vec![square(1), square(3)]);
            },
            "camera 'main-cam' offers no binning of 3x3; its largest symmetric one is 2x2",
        ),
        (
            |rig, _| rig.info.unique_id = Some(" ".to_owned()),
            "camera 'main-cam' reports no unique_id",
        ),
        (
            |rig, _| rig.info.driver_version = None,
            "camera 'main-cam' reports no driver_version",
        ),
        (
            |rig, _| rig.info.sensor_type = Some("RGGB".to_owned()),
            "camera 'main-cam' has a colour sensor (RGGB); only a monochrome one is characterized",
        ),
        (
            |rig, _| rig.info.sensor_type = None,
            "camera 'main-cam' reports no sensor_type; only a monochrome one is characterized",
        ),
        (
            |_, params| params.settings.gain = None,
            "camera 'main-cam' has a Gain; name the gain to characterize",
        ),
        (
            |rig, _| rig.info.gain = None,
            "camera 'main-cam' has no Gain; leave gain out",
        ),
        (
            |_, params| params.settings.offset = None,
            "camera 'main-cam' has an Offset; name the offset to characterize",
        ),
        (
            |rig, _| rig.info.offset = None,
            "camera 'main-cam' has no Offset; leave offset out",
        ),
        (
            |_, params| params.settings.readout_mode = None,
            "camera 'main-cam' has readout modes (Low Gain, High Gain); name the readout mode",
        ),
        (
            |rig, _| rig.info.readout_modes = None,
            "camera 'main-cam' has no readout modes; leave readout_mode out",
        ),
        (
            |_, params| params.settings.readout_mode = Some("Odd".to_owned()),
            "readout mode 'Odd' is not one of camera 'main-cam''s readout modes (Low Gain, High Gain)",
        ),
    ];
    for (change, expected) in cases {
        let mut rig = FakeRig::new();
        let mut params = params();
        change(&mut rig, &mut params);
        let err = run(&rig, &params).await.0.unwrap_err();
        assert!(err.to_string().starts_with(expected), "{err}");
        assert_eq!(rig.calls(), Vec::<String>::new(), "{expected}");
    }
}

#[tokio::test]
async fn a_camera_without_settings_is_measured_without_naming_any() {
    let mut rig = FakeRig::new();
    rig.info.gain = None;
    rig.info.offset = None;
    rig.info.readout_modes = None;
    rig.info.readout_mode_name = None;
    let params = CharacterizeParams {
        settings: CameraSettings::default(),
        ..params()
    };
    let outcome = run(&rig, &params).await.0.unwrap();
    assert_eq!(outcome.measured[0].readout_mode, None);
    assert_eq!(rig.taken(FrameKind::PutBack), []);
}

fn rp_error() -> ExposureModelError {
    ExposureModelError::Rp("the device said no".to_owned())
}

#[tokio::test]
async fn a_failed_read_of_the_cover_ends_the_run_with_nothing_moved() {
    let rig = FakeRig::new().failing("get_cover_state", rp_error);
    run(&rig, &params()).await.0.unwrap_err();
    assert_eq!(rig.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_cover_that_does_not_close_ends_the_run_after_cleanup() {
    let rig = FakeRig::new().failing("close_cover", rp_error);
    run(&rig, &params()).await.0.unwrap_err();
    // No frame was taken, so the camera is where it was.
    assert_eq!(rig.calls(), ["close_cover", "calibrator_off", "open_cover"]);
}

#[tokio::test]
async fn a_binning_that_fails_fails_alone() {
    let mut rig = FakeRig::new().failing("capture Bias 2x2", rp_error);
    rig.info.max_bin_x = Some(3);
    rig.info.max_bin_y = Some(4);
    let outcome = run(&rig, &params()).await.0.unwrap();
    let measured: Vec<String> = outcome
        .measured
        .iter()
        .map(|record| record.binning.to_string())
        .collect();
    assert_eq!(measured, ["1x1", "3x3"]);
    assert_eq!(
        outcome.failed,
        [Failed {
            binning: Binning { x: 2, y: 2 },
            error: "the device said no".to_owned()
        }]
    );
    assert!(outcome.published);
}

/// A camera's binnings can depend on its readout mode, so the largest is
/// read once the first frames have switched it.
#[tokio::test]
async fn the_binnings_are_the_measured_modes() {
    let mut rig = FakeRig::new();
    rig.max_bin_in_mode = Some(2);
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert_eq!(outcome.measured.len(), 2);
}

#[tokio::test]
async fn only_the_named_binnings_are_measured_in_ascending_order() {
    let mut rig = FakeRig::new();
    rig.info.max_bin_x = Some(4);
    rig.info.max_bin_y = Some(4);
    let outcome = run(&rig, &params_naming(&[3, 2])).await.0.unwrap();
    assert_eq!(measured_binnings(&outcome), [square(2), square(3)]);
    assert_eq!(outcome.failed, []);
}

/// The mode's own limits are known once the first binning's bias frames
/// are taken.
#[tokio::test]
async fn a_named_binning_the_mode_does_not_offer_fails_alone() {
    let mut rig = FakeRig::new();
    rig.info.max_bin_x = Some(3);
    rig.info.max_bin_y = Some(3);
    rig.max_bin_in_mode = Some(1);
    let outcome = run(&rig, &params_naming(&[1, 3])).await.0.unwrap();
    assert_eq!(measured_binnings(&outcome), [square(1)]);
    assert_eq!(
        outcome.failed,
        [Failed {
            binning: square(3),
            error: "camera 'main-cam' offers no binning of 3x3 in the measured mode; its largest symmetric one there is 1x1".to_owned()
        }]
    );
}

/// The frame the camera refuses has put it into the mode, so the limits
/// can be read, and the run goes on to the next named binning.
#[tokio::test]
async fn a_first_named_binning_the_mode_does_not_offer_fails_saying_so() {
    let mut rig = FakeRig::new().failing("capture Bias 2x2", rp_error);
    rig.info.max_bin_x = Some(3);
    rig.info.max_bin_y = Some(3);
    rig.max_bin_in_mode = Some(1);
    let outcome = run(&rig, &params_naming(&[2, 3])).await.0.unwrap();
    assert_eq!(
        outcome.failed,
        [
            Failed {
                binning: square(2),
                error: "camera 'main-cam' offers no binning of 2x2 in the measured mode; its largest symmetric one there is 1x1: the device said no".to_owned()
            },
            Failed {
                binning: square(3),
                error: "camera 'main-cam' offers no binning of 3x3 in the measured mode; its largest symmetric one there is 1x1".to_owned()
            },
        ]
    );
    assert_eq!(rig.taken(FrameKind::PutBack).len(), 1);
}

#[tokio::test]
async fn a_named_binning_the_mode_offers_fails_with_its_own_error() {
    let mut rig = FakeRig::new().failing("capture Bias 2x2", rp_error);
    rig.info.max_bin_x = Some(3);
    rig.info.max_bin_y = Some(3);
    let outcome = run(&rig, &params_naming(&[2, 3])).await.0.unwrap();
    assert_eq!(
        outcome.failed,
        [Failed {
            binning: square(2),
            error: "the device said no".to_owned()
        }]
    );
    assert_eq!(measured_binnings(&outcome), [square(3)]);
}

#[tokio::test]
async fn a_run_that_measured_nothing_publishes_nothing() {
    let rig = FakeRig::new().failing("capture Flat", rp_error);
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert_eq!(outcome.failed.len(), 1);
    assert!(!outcome.published);
    assert_eq!(rig.published.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn a_cancelled_run_puts_the_rig_back_and_publishes_what_it_measured() {
    let mut rig = FakeRig::new().failing("capture Flat 2x2", || {
        ExposureModelError::Cancelled("the caller cancelled".to_owned())
    });
    rig.info.max_bin_x = Some(3);
    rig.info.max_bin_y = Some(3);
    let (outcome, store) = run(&rig, &params()).await;
    assert!(matches!(
        outcome.unwrap_err(),
        ExposureModelError::Cancelled(_)
    ));
    assert_eq!(*rig.cover.lock().unwrap(), "Open");
    assert_eq!(*rig.brightness.lock().unwrap(), 0);
    assert_eq!(rig.taken(FrameKind::PutBack).len(), 1);
    assert_eq!(store.history().await.unwrap().len(), 1);
    assert_eq!(rig.published.lock().unwrap()[0].camera_modes.len(), 1);
    assert!(!rig.calls().contains(&"capture Bias 3x3".to_owned()));
}

#[tokio::test]
async fn the_end_of_the_lease_ends_the_run() {
    let mut rig = FakeRig::new().failing("capture Bias 1x1", || {
        ExposureModelError::LeaseEnded("lease 'x' is not held".to_owned())
    });
    rig.info.max_bin_x = Some(2);
    rig.info.max_bin_y = Some(2);
    run(&rig, &params()).await.0.unwrap_err();
    assert!(!rig.calls().contains(&"capture Bias 2x2".to_owned()));
    assert_eq!(rig.calls().last().unwrap(), "open_cover");
}

#[tokio::test]
async fn a_problem_in_cleanup_is_a_warning() {
    let rig = FakeRig::new()
        .failing("capture PutBack", rp_error)
        .failing("open_cover", || {
            ExposureModelError::SafetyRefused("open_cover: rain".to_owned())
        })
        .failing("publish", rp_error);
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert_eq!(outcome.measured.len(), 1);
    assert!(!outcome.cover_restored);
    assert!(!outcome.published);
    assert_eq!(
        outcome.warnings,
        [
            "the camera could not be put back to the settings it was at: the device said no",
            "the cover stays closed: rp refused the call for safety: open_cover: rain",
            "the camera table was not published: the device said no",
        ]
    );
}

#[tokio::test]
async fn a_panel_too_bright_for_the_shortest_flat_is_dimmed() {
    let mut rig = FakeRig::new();
    rig.saturates_in = 0.25;
    let outcome = run(&rig, &params()).await.0.unwrap();
    let record = &outcome.measured[0];
    assert!(record.brightness < 20, "{}", record.brightness);
    assert!(record.levels[0].exposure >= Duration::from_millis(250));
    assert_within(record.conversion_gain_e_per_adu.get(), GAIN, 0.02);
}

#[tokio::test]
async fn a_panel_too_bright_at_its_lowest_level_fails_the_binning() {
    let mut rig = FakeRig::new();
    rig.saturates_in = 0.0001;
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert!(
        outcome.failed[0].error.contains("too bright"),
        "{:?}",
        outcome.failed
    );
}

#[tokio::test]
async fn a_level_the_panel_refuses_fails_the_binning() {
    let mut rig = FakeRig::new().failing("calibrator_on 2", rp_error);
    rig.saturates_in = 0.25;
    // A quarter of 10 is the level the panel does not take.
    let params = CharacterizeParams {
        brightness: Some(10),
        ..params()
    };
    rig.saturates_in = 0.05;
    let outcome = run(&rig, &params).await.0.unwrap();
    assert_eq!(outcome.failed[0].error, "the device said no");
}

#[tokio::test]
async fn a_faint_panel_is_given_longer_exposures() {
    let mut rig = FakeRig::new();
    rig.saturates_in = 45.0;
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert_within(
        outcome.measured[0].levels[11].exposure.as_secs_f64(),
        54.0,
        0.03,
    );
}

#[tokio::test]
async fn a_panel_too_faint_for_the_longest_flat_fails_the_binning() {
    for saturates_in in [55.0, 100_000.0] {
        let mut rig = FakeRig::new();
        rig.saturates_in = saturates_in;
        let outcome = run(&rig, &params()).await.0.unwrap();
        assert!(
            outcome.failed[0].error.contains("set a broader filter")
                && outcome.failed[0].error.contains(ENDS_EARLY),
            "{:?}",
            outcome.failed
        );
    }
}

#[tokio::test]
async fn a_camera_without_exposures_long_enough_fails_the_binning() {
    let mut rig = FakeRig::new();
    rig.info.exposure_max = Duration::from_secs(1);
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert!(
        outcome.failed[0].error.contains("no exposure long enough"),
        "{:?}",
        outcome.failed
    );
}

#[tokio::test]
async fn a_max_adu_below_the_bias_fails_the_binning() {
    let mut rig = FakeRig::new();
    rig.info.max_adu = 100;
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert!(
        outcome.failed[0]
            .error
            .contains("not below the camera's MaxADU"),
        "{:?}",
        outcome.failed
    );
}

/// The probe is flat 0 and the levels are flats 1 to 24, so flat 11 is the
/// first of level 6.
#[tokio::test]
async fn a_panel_that_dims_between_the_levels_fails_the_binning() {
    let mut rig = FakeRig::new();
    rig.panel_share = |flat| if flat < 11 { 1.0 } else { 0.95 };
    let (outcome, store) = run(&rig, &params()).await;
    let outcome = outcome.unwrap();
    assert!(
        outcome.failed[0].error.contains("panel's light"),
        "{:?}",
        outcome.failed
    );
    assert_eq!(store.history().await.unwrap().len(), 0);
    assert_eq!(rig.published.lock().unwrap().len(), 0);
}

/// Behind saturated levels a change of the panel does not show, and the
/// repeated flat tells it.
#[tokio::test]
async fn a_panel_that_dims_while_the_camera_is_saturated_fails_the_binning() {
    let mut rig = FakeRig::new();
    rig.panel_share = |flat| if flat < 23 { 1.0 } else { 0.95 };
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert!(
        outcome.failed[0].error.contains("repeated"),
        "{:?}",
        outcome.failed
    );
}

#[tokio::test]
async fn bias_frames_without_noise_fail_the_binning() {
    let mut rig = FakeRig::new();
    rig.silent = true;
    let (outcome, store) = run(&rig, &params()).await;
    let outcome = outcome.unwrap();
    assert!(
        outcome.failed[0]
            .error
            .contains("the offset may be too low"),
        "{:?}",
        outcome.failed
    );
    assert_eq!(store.history().await.unwrap().len(), 0);
}

/// The spread of what is left of such a histogram is not the read noise.
#[tokio::test]
async fn a_bias_cut_off_at_0_adu_fails_the_binning() {
    let mut rig = FakeRig::new();
    // The spread is 4 ADU, so about a third of the pixels read 0.
    rig.bias = 2.0;
    let (outcome, store) = run(&rig, &params()).await;
    assert_eq!(store.history().await.unwrap().len(), 0);
    let failed = outcome.unwrap().failed;
    assert!(
        failed[0].error.contains("the offset may be too low"),
        "{failed:?}"
    );
}

/// One of the 128 rows is 0.8 % of the pixels, and two are 1.6 %.
#[tokio::test]
async fn dead_pixels_fail_no_binning_up_to_a_hundredth() {
    let mut rig = FakeRig::new();
    rig.dead_rows = 1;
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert_eq!(outcome.failed, []);
    assert_within(outcome.measured[0].read_noise_e.get(), READ_NOISE, 0.03);

    rig.dead_rows = 2;
    let outcome = run(&rig, &params()).await.0.unwrap();
    assert_eq!(outcome.failed.len(), 1);
}

#[tokio::test]
async fn an_rp_that_stays_away_ends_the_run() {
    let mut rig = FakeRig::new().failing("capture Bias 1x1", || {
        ExposureModelError::Unreachable("rp is away".to_owned())
    });
    rig.info.max_bin_x = Some(2);
    rig.info.max_bin_y = Some(2);
    run(&rig, &params()).await.0.unwrap_err();
    assert!(!rig.calls().contains(&"capture Bias 2x2".to_owned()));
}

/// The levels are laid out against the camera's maximum. Each panel here
/// leads to another of the messages.
#[tokio::test]
async fn a_mode_that_ends_below_half_the_range_fails_the_binning_and_says_so() {
    for (ends_at, saturates_in) in [
        (0.45, 0.25),
        (0.45, 2.0),
        (0.3, 0.1),
        (0.3, 0.5),
        (0.3, 20.0),
    ] {
        let mut rig = FakeRig::new();
        rig.ends_at = ends_at;
        rig.saturates_in = saturates_in / ends_at;
        let outcome = run(&rig, &params()).await.0.unwrap();
        assert!(
            outcome.failed[0].error.contains(ENDS_EARLY),
            "{:?}",
            outcome.failed
        );
    }
}

#[tokio::test]
async fn a_mode_that_ends_at_half_the_range_is_measured() {
    for saturates_in in [0.25, 2.0, 20.0] {
        let mut rig = FakeRig::new();
        rig.ends_at = 0.5;
        rig.saturates_in = saturates_in / rig.ends_at;
        let outcome = run(&rig, &params()).await.0.unwrap();
        assert_within(outcome.measured[0].usable_well_e.get(), 16_258.75, 0.02);
    }
}

/// Each frame's tick names its binning and purpose.
#[tokio::test]
async fn progress_ticks_once_a_frame() {
    #[derive(Default)]
    struct Ticks(Mutex<Vec<(f64, String)>>);
    #[async_trait]
    impl Progress for Ticks {
        async fn tick(&self, progress: f64, message: String) {
            self.0.lock().unwrap().push((progress, message));
        }
    }
    let rig = Arc::new(FakeRig::new());
    let ticks = Ticks::default();
    characterize_mode(
        Rig {
            active: rig.as_ref(),
            cleanup: rig.as_ref(),
        },
        &ExposureModelStore::in_memory(),
        &Characterize::default(),
        &params(),
        &ticks,
    )
    .await
    .unwrap();
    let ticks = ticks.0.lock().unwrap().clone();
    let frames = rig.taken(FrameKind::Bias).len() + rig.taken(FrameKind::Flat).len();
    assert_eq!(ticks.len(), frames);
    assert_eq!(ticks[0], (1.0, "1x1: bias, 40us".to_owned()));
    assert!(ticks
        .last()
        .unwrap()
        .1
        .starts_with("1x1: checking that the panel's light is steady"));
}

#[test]
fn exposures_round_to_milliseconds_and_below_one_to_microseconds() {
    for (exposure, expected) in [
        (Duration::from_nanos(8_833_333), Duration::from_millis(9)),
        (Duration::from_nanos(999_999_999), Duration::from_secs(1)),
        (Duration::from_nanos(123_456), Duration::from_micros(123)),
    ] {
        assert_eq!(rounded(exposure), expected);
    }
}

/// A rig of two binnings that takes its lease again at the calls
/// `takes_at` picks from those of a run with nothing amiss.
async fn rig_taking_its_lease_again(takes_at: impl Fn(&[String]) -> usize) -> FakeRig {
    let two_binnings = || {
        let mut rig = FakeRig::new();
        rig.info.max_bin_x = Some(2);
        rig.info.max_bin_y = Some(2);
        rig
    };
    let steady = two_binnings();
    run(&steady, &params()).await.0.unwrap();
    let mut rig = two_binnings();
    rig.takes_at = vec![takes_at(&steady.calls())];
    rig
}

/// The binnings a run of `rig` measured, and those it stored.
async fn measured_and_stored(rig: &FakeRig) -> (Outcome, Vec<String>) {
    let (outcome, store) = run(rig, &params()).await;
    let stored = store.history().await.unwrap();
    let stored = stored.iter().map(|record| record.binning.to_string());
    (outcome.unwrap(), stored.collect())
}

#[tokio::test]
async fn a_binning_whose_lease_was_taken_again_is_not_stored_and_the_next_one_is() {
    // The panel off before the bias frames, a level, and the last frame.
    let places: [fn(&[String]) -> usize; 3] = [
        |_| 1,
        |calls| {
            calls
                .iter()
                .position(|call| call == "capture Flat 1x1")
                .unwrap()
        },
        |calls| {
            calls
                .iter()
                .rposition(|call| call == "capture Flat 1x1")
                .unwrap()
        },
    ];
    for place in places {
        let rig = rig_taking_its_lease_again(place).await;
        let (outcome, stored) = measured_and_stored(&rig).await;
        assert_eq!(outcome.failed.len(), 1);
        assert_eq!(outcome.failed[0].binning.to_string(), "1x1");
        let error = &outcome.failed[0].error;
        assert!(error.contains("the train lease ended"), "{error}");
        assert_eq!(stored, ["2x2"]);
    }
}

#[tokio::test]
async fn a_lease_taken_again_as_the_cover_closes_costs_no_binning() {
    let rig = rig_taking_its_lease_again(|calls| {
        calls
            .iter()
            .rposition(|call| call == "close_cover")
            .unwrap()
    })
    .await;
    let (outcome, stored) = measured_and_stored(&rig).await;
    assert_eq!(outcome.failed, []);
    assert_eq!(stored.len(), 2);
}

#[tokio::test]
async fn each_binning_starts_by_closing_the_cover() {
    let mut rig = FakeRig::new();
    rig.info.max_bin_x = Some(2);
    rig.info.max_bin_y = Some(2);
    run(&rig, &params()).await.0.unwrap();
    let calls = rig.calls();
    for binning in ["1x1", "2x2"] {
        let first = calls
            .iter()
            .position(|call| *call == format!("capture Bias {binning}"))
            .unwrap();
        assert_eq!(calls[first - 2..first], ["close_cover", "calibrator_off"]);
    }
}
