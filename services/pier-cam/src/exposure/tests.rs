//! The controller against a modelled sky (docs/services/pier-cam.md
//! § Testing Strategy → Unit tests): `OmniSim`'s frames do not follow the
//! exposure, so the convergence, the deadbands, the order of exposure and
//! gain, the saturation cut and the limits are pinned here.

use serde_json::json;

use super::*;

const TARGET: f64 = 0.5;
const LONGEST: Duration = Duration::from_secs(55);
const SHORTEST: Duration = Duration::from_millis(1);

fn limits() -> Limits {
    Limits {
        exposure_min: SHORTEST,
        exposure_max: LONGEST,
        gain: Some(GainLimits {
            min: 0,
            max: 450,
            step: 30,
        }),
    }
}

fn at(exposure: Duration, gain: i32) -> Setting {
    Setting {
        exposure,
        gain: Some(gain),
    }
}

/// A sky and a camera: the mean a frame takes is the bias plus the sky's
/// light, which grows with the exposure and by `f` with each gain step.
#[derive(Debug, Clone, Copy)]
struct Sky {
    /// The light the sky gives at gain 0, as a fraction of full scale per
    /// second.
    rate: f64,
    /// What one gain step of the camera is truly worth.
    f: f64,
    bias: f64,
}

impl Sky {
    fn night(rate: f64) -> Self {
        Self {
            rate,
            f: 1.8,
            bias: 0.002,
        }
    }

    fn mean(self, setting: Setting) -> f64 {
        let steps = f64::from(setting.gain.unwrap_or(0)) / 30.0;
        (self.bias + self.rate * setting.exposure.as_secs_f64() * self.f.powf(steps)).min(1.0)
    }
}

/// `frames` frames from `start` under the sky `sky(frame)` gives: each
/// frame's setting and mean.
fn record(
    controller: &mut Controller,
    start: Setting,
    frames: usize,
    sky: impl Fn(usize) -> Sky,
) -> Vec<(Setting, f64)> {
    let mut setting = start;
    let mut taken = Vec::new();
    for frame in 0..frames {
        let mean = sky(frame).mean(setting);
        taken.push((setting, mean));
        setting = controller.next(setting, mean);
    }
    taken
}

#[test]
fn at_dusk_exposure_lengthens_to_its_longest_before_gain_rises() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // From daylight to a dark night: the sky darkens by a quarter each
    // frame.
    let frames = record(&mut controller, at(SHORTEST, 0), 120, |frame| {
        Sky::night((200.0 * 0.75_f64.powf(frame as f64)).max(1e-5))
    });
    for pair in frames.windows(2) {
        let ((before, _), (after, _)) = (pair[0], pair[1]);
        if after.gain > before.gain {
            assert_eq!(
                before.exposure, LONGEST,
                "gain rose from {before:?} with exposure below its longest"
            );
        }
    }
    let (last, _) = frames.last().copied().unwrap();
    assert_eq!(last.exposure, LONGEST);
    assert!(last.gain.unwrap() > 0, "the dark sky needs gain: {last:?}");
}

#[test]
fn at_dawn_gain_comes_down_before_exposure_shortens() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // From the night sky at its settings to daylight: the sky brightens by
    // a third each frame.
    let frames = record(&mut controller, at(LONGEST, 300), 120, |frame| {
        Sky::night((1e-4 * 1.33_f64.powf(frame as f64)).min(500.0))
    });
    for pair in frames.windows(2) {
        let ((before, _), (after, _)) = (pair[0], pair[1]);
        if after.exposure < before.exposure {
            assert_eq!(
                before.gain,
                Some(0),
                "exposure shortened from {before:?} with gain above its lowest"
            );
        }
    }
    let (last, mean) = frames.last().copied().unwrap();
    assert_eq!(last.gain, Some(0));
    assert!(last.exposure < Duration::from_millis(10), "{last:?}");
    assert!((mean - TARGET).abs() <= 0.1 * TARGET, "{mean}");
}

#[test]
fn a_steady_sky_settles_at_the_target_and_holds_still() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // The target is met at about 12.5 s, at gain 0.
    let frames = record(&mut controller, at(SHORTEST, 0), 60, |_| Sky::night(0.04));
    let settled = &frames[20..];
    for (setting, mean) in settled {
        assert_eq!(*setting, settled[0].0, "the setting moved on a steady sky");
        assert!((mean - TARGET).abs() <= 0.1 * TARGET, "{mean}");
    }
}

#[test]
fn a_steady_sky_between_two_gain_steps_holds_gain_still() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // At the longest exposure the target lies between gain 150, where the
    // mean is 0.3, and 180, where it is 0.6.
    let sky = Sky {
        rate: 0.3 / 55.0 / 32.0,
        f: 2.0,
        bias: 0.0,
    };
    let frames = record(&mut controller, at(LONGEST, 0), 80, |_| sky);
    let gains: Vec<i32> = frames
        .iter()
        .map(|(setting, _)| setting.gain.unwrap())
        .collect();
    let settled = &gains[20..];
    assert!(
        settled.iter().all(|gain| *gain == settled[0]),
        "gain stepped back and forth: {settled:?}"
    );
    assert!([150, 180].contains(&settled[0]), "{gains:?}");
}

#[test]
fn a_saturated_frame_asks_for_eight_times_less_through_gain_first() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // f = 2: eight times less is three steps down.
    let next = controller.next(at(LONGEST, 300), 0.97);
    assert_eq!(next, at(LONGEST, 210));
}

#[test]
fn a_saturated_frame_at_the_lowest_gain_shortens_exposure_eight_times() {
    let mut controller = Controller::new(TARGET, limits(), None);
    let next = controller.next(at(Duration::from_secs(40), 0), 1.0);
    assert_eq!(next, at(Duration::from_secs(5), 0), "past the 4x limit");
}

#[test]
fn exposure_moves_by_the_ratio_to_the_target() {
    let mut controller = Controller::new(TARGET, limits(), None);
    let darker = controller.next(at(Duration::from_secs(40), 0), 0.8);
    assert_eq!(
        darker.exposure,
        Duration::from_secs(25),
        "0.5 / 0.8 of 40 s"
    );
    let darker = controller.next(at(Duration::from_secs(40), 0), 0.85);
    assert_eq!(
        darker.exposure,
        Duration::from_micros(23_529_412),
        "to the whole microsecond"
    );
}

#[test]
fn exposure_moves_at_most_four_times_a_frame() {
    let mut controller = Controller::new(TARGET, limits(), None);
    let brighter = controller.next(at(Duration::from_millis(10), 0), 0.001);
    assert_eq!(brighter.exposure, Duration::from_millis(40));

    let mut controller = Controller::new(0.1, limits(), None);
    let darker = controller.next(at(Duration::from_secs(40), 0), 0.8);
    assert_eq!(
        darker.exposure,
        Duration::from_secs(10),
        "not the 8x asked for"
    );
}

#[test]
fn gain_moves_at_most_four_steps_a_frame() {
    let mut controller = Controller::new(TARGET, limits(), None);
    let next = controller.next(at(LONGEST, 0), 0.001);
    assert_eq!(next, at(LONGEST, 120));
}

#[test]
fn a_frame_inside_the_exposure_deadband_changes_nothing() {
    let mut controller = Controller::new(TARGET, limits(), None);
    for mean in [0.46, 0.5, 0.55] {
        let taken = at(Duration::from_secs(10), 0);
        assert_eq!(controller.next(taken, mean), taken, "mean {mean}");
    }
    let taken = at(Duration::from_secs(10), 0);
    assert_ne!(controller.next(taken, 0.44), taken, "outside, by r 1.14");
}

#[test]
fn a_frame_inside_the_gain_deadband_changes_nothing() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // f = 2: r from 1/1.414 to 1.414 holds gain still.
    for mean in [0.36, 0.5, 0.7] {
        let taken = at(LONGEST, 150);
        assert_eq!(controller.next(taken, mean), taken, "mean {mean}");
    }
}

#[test]
fn a_gain_step_whose_predicted_mean_reaches_saturation_is_not_taken() {
    // With the target at 0.8, a frame at 0.5 asks for a step up that f = 2
    // predicts at 1.0.
    let mut controller = Controller::new(0.8, limits(), None);
    let taken = at(LONGEST, 150);
    assert_eq!(controller.next(taken, 0.5), taken);
}

#[test]
fn a_sky_darker_than_the_limits_reach_is_recorded_at_the_limits() {
    let mut controller = Controller::new(TARGET, limits(), None);
    let frames = record(&mut controller, at(SHORTEST, 0), 40, |_| Sky::night(1e-6));
    let (last, mean) = frames.last().copied().unwrap();
    assert_eq!(last, at(LONGEST, 450));
    assert!(mean < TARGET);
    assert_eq!(
        controller.next(last, mean),
        last,
        "nothing is left to change"
    );
}

#[test]
fn f_is_measured_from_two_frames_differing_in_gain_alone() {
    let mut controller = Controller::new(TARGET, limits(), None);
    assert_eq!(controller.factor(), GainFactor::default());
    // r = 5 at f = 2: two steps up.
    let next = controller.next(at(LONGEST, 90), 0.1);
    assert_eq!(next, at(LONGEST, 150));
    controller.next(next, 0.1 * 1.5 * 1.5);
    let factor = controller.factor();
    assert!(factor.measured);
    assert!((factor.value - 1.5).abs() < 1e-9, "{factor:?}");
}

#[test]
fn f_is_measured_from_a_step_down_too() {
    let mut controller = Controller::new(0.2, limits(), None);
    // r = 0.25 at f = 2: two steps down.
    let next = controller.next(at(LONGEST, 300), 0.8);
    assert_eq!(next, at(LONGEST, 240));
    controller.next(next, 0.8 / 1.7 / 1.7);
    assert!((controller.factor().value - 1.7).abs() < 1e-9);
}

#[test]
fn f_is_not_measured_across_an_exposure_change() {
    let mut controller = Controller::new(TARGET, limits(), None);
    controller.next(at(Duration::from_secs(10), 0), 0.1);
    controller.next(at(Duration::from_secs(20), 30), 0.3);
    assert_eq!(controller.factor(), GainFactor::default());
}

#[test]
fn f_is_held_between_its_bounds() {
    let mut controller = Controller::new(TARGET, limits(), None);
    // Four steps up, then 800 times the mean: 5.3 a step.
    let next = controller.next(at(LONGEST, 0), 0.001);
    assert_eq!(next, at(LONGEST, 120));
    controller.next(next, 0.8);
    assert!((controller.factor().value - MAX_FACTOR).abs() < 1e-9);

    let mut controller = Controller::new(TARGET, limits(), None);
    let next = controller.next(at(LONGEST, 0), 0.1);
    controller.next(next, 0.1);
    assert!((controller.factor().value - MIN_FACTOR).abs() < 1e-9);
}

#[test]
fn a_frame_saturated_right_after_gain_rose_raises_f_to_its_lower_bound() {
    let mut controller = Controller::new(TARGET, limits(), Some(MIN_FACTOR));
    // r = 5 at f = 1.05: four steps up, predicted well below saturation.
    let next = controller.next(at(LONGEST, 0), 0.1);
    assert_eq!(next, at(LONGEST, 120));
    controller.next(next, 0.95);
    let bound = (0.9_f64 / 0.1).powf(0.25);
    assert!(
        (controller.factor().value - bound).abs() < 1e-9,
        "{:?}",
        controller.factor()
    );
}

#[test]
fn a_saturated_frame_never_lowers_a_measured_f() {
    let mut controller = Controller::new(TARGET, limits(), Some(3.5));
    // Two steps from 0.3 into saturation bound f from below at 1.73.
    controller.next(at(LONGEST, 0), 0.3);
    controller.next(at(LONGEST, 60), 0.95);
    assert!((controller.factor().value - 3.5).abs() < 1e-9);
}

#[test]
fn a_measured_f_starts_the_controller() {
    let controller = Controller::new(TARGET, limits(), Some(1.6));
    assert_eq!(
        controller.factor(),
        GainFactor {
            value: 1.6,
            measured: true
        }
    );
}

#[test]
fn recording_starts_from_the_saved_setting_within_the_limits() {
    let controller = Controller::new(TARGET, limits(), None);
    assert_eq!(controller.start(None), at(SHORTEST, 0));
    let saved = at(Duration::from_secs(30), 240);
    assert_eq!(controller.start(Some(saved)), saved);
    assert_eq!(
        controller.start(Some(at(Duration::from_secs(90), 900))),
        at(LONGEST, 450),
        "held within the limits"
    );
    assert_eq!(
        controller.start(Some(Setting {
            exposure: Duration::from_secs(30),
            gain: None
        })),
        at(Duration::from_secs(30), 0),
        "with no gain saved, the lowest"
    );
}

#[test]
fn a_camera_with_no_gain_range_is_held_by_exposure_alone() {
    let mut limits = limits();
    limits.gain = None;
    let mut controller = Controller::new(TARGET, limits, None);
    let start = controller.start(Some(at(Duration::from_secs(1), 300)));
    assert_eq!(start.gain, None);
    let next = controller.next(
        Setting {
            exposure: LONGEST,
            gain: None,
        },
        0.01,
    );
    assert_eq!(next.exposure, LONGEST);
    assert_eq!(next.gain, None);
}

fn capture(fields: serde_json::Value) -> CaptureConfig {
    serde_json::from_value(fields).unwrap()
}

#[test]
fn unset_gain_bounds_are_the_cameras() {
    let (limits, notes) = Limits::for_camera(
        &capture(json!({})),
        (Duration::from_micros(32), Duration::from_secs(2000)),
        Some((0, 450)),
    );
    assert_eq!(
        limits,
        Limits {
            exposure_min: SHORTEST,
            exposure_max: LONGEST,
            gain: Some(GainLimits {
                min: 0,
                max: 450,
                step: 30
            }),
        }
    );
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn a_gain_range_outside_the_cameras_is_narrowed_to_it_and_said_so() {
    let (limits, notes) = Limits::for_camera(
        &capture(json!({ "gain_min": -10, "gain_max": 600, "gain_step": 20 })),
        (Duration::from_micros(32), Duration::from_secs(2000)),
        Some((0, 450)),
    );
    assert_eq!(
        limits.gain,
        Some(GainLimits {
            min: 0,
            max: 450,
            step: 20
        })
    );
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].contains("capture.gain_min -10"), "{notes:?}");
    assert!(notes[1].contains("capture.gain_max 600"), "{notes:?}");
}

#[test]
fn a_gain_range_inside_the_cameras_is_kept() {
    let (limits, notes) = Limits::for_camera(
        &capture(json!({ "gain_min": 100, "gain_max": 300 })),
        (Duration::from_micros(32), Duration::from_secs(2000)),
        Some((0, 450)),
    );
    assert_eq!(
        limits.gain,
        Some(GainLimits {
            min: 100,
            max: 300,
            step: 30
        })
    );
    assert_eq!(notes, Vec::<String>::new());
}

#[test]
fn the_exposure_range_sits_inside_the_cameras() {
    let (limits, _) = Limits::for_camera(
        &capture(json!({ "exposure_min": "10us" })),
        (Duration::from_micros(32), Duration::from_secs(30)),
        None,
    );
    assert_eq!(limits.exposure_min, Duration::from_micros(32));
    assert_eq!(limits.exposure_max, Duration::from_secs(30));
}

#[test]
fn gain_bounds_set_for_a_camera_with_no_gain_range_are_said_unused() {
    let (limits, notes) = Limits::for_camera(
        &capture(json!({ "gain_min": 10 })),
        (Duration::from_micros(32), Duration::from_secs(2000)),
        None,
    );
    assert_eq!(limits.gain, None);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("unused"), "{notes:?}");
}
