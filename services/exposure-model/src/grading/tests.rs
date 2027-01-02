use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::*;
use crate::config::parse_config;
use crate::error::ExposureModelError;
use crate::sky::tests::FakeRp;
use crate::store::tests::record;
use crate::workflow::NoProgress;

/// What a clear frame reads above the bias of 487.3 ADU.
const CLEAR: f64 = 100.0;

/// A clear, sharp 1-minute frame of M31 in L at gain 56, `minute` into the
/// evening of the January night `day`, with every figure a grade rests on.
fn shot(day: i8, minute: i8) -> Value {
    json!({
        "document_id": format!("{day}-{minute:02}"),
        "night": format!("2027-01-{day:02}"),
        "exposure_started_at": format!("2027-01-{:02}T03:{minute:02}:00Z", day.saturating_add(1)),
        "exposure_secs": 60.0,
        "target": { "slug": "m31", "ra_hours": 0.7123, "dec_degrees": 41.2688 },
        "filter": "L", "binning": "1x1",
        "readout_mode": 1, "readout_mode_name": "High Gain Mode 16BIT", "gain": 56, "offset": 30,
        "airmass": 1.0, "solved": true,
        "solution": { "ra_degrees": 10.68, "dec_degrees": 41.27, "offset_arcsec": 4.5 },
        "guiding": {
            "guided_throughout": true, "relative_flux": 1.0, "relative_flux_frames": 20,
            "selection": { "epoch": "e1", "selections": 3 }
        },
        "image_analysis": {
            "background_mean": 487.3 + CLEAR, "hfr": 2.5, "star_count": 20_000
        }
    })
}

/// The night's `count` frames, two minutes apart.
fn night(day: i8, count: usize) -> Vec<Value> {
    let minutes = (0..).step_by(2).take(count);
    minutes.map(|minute| shot(day, minute)).collect()
}

/// `frames` with the grade `rp` holds of each, made against `bias`.
fn with_grades(mut frames: Vec<Value>, bias: Option<f64>) -> Vec<Value> {
    for frame in &mut frames {
        frame["grading"] = json!({ "transparency": 1.0, "bias_adu": bias });
    }
    frames
}

fn rp(frames: Vec<Value>) -> FakeRp {
    FakeRp::with(serde_json::from_value(Value::Array(frames)).unwrap())
}

/// The store after the camera was measured at gain 56.
async fn characterized() -> ExposureModelStore {
    let store = ExposureModelStore::in_memory();
    store.put(record(56, "2026-12-30T20:00:00Z")).await.unwrap();
    store
}

fn all() -> GradeParams {
    GradeParams {
        train_id: "main".to_owned(),
        ..GradeParams::default()
    }
}

fn only_new() -> GradeParams {
    GradeParams {
        only_new: true,
        ..all()
    }
}

async fn try_grade(rp: &FakeRp, params: GradeParams) -> Result<Value> {
    let store = characterized().await;
    grade_frames(rp, &store, &Grading::default(), params, &NoProgress)
        .await
        .map(|outcome| serde_json::to_value(outcome).unwrap())
}

async fn grade(rp: &FakeRp, params: GradeParams) -> Value {
    try_grade(rp, params).await.unwrap()
}

/// The documents whose grade was recorded, in the order they were.
fn documents(rp: &FakeRp) -> Vec<String> {
    let graded = rp.graded.lock().unwrap();
    graded
        .iter()
        .map(|(document, _)| document.clone())
        .collect()
}

/// The grade recorded of `document`.
fn grade_of(rp: &FakeRp, document: &str) -> Value {
    let graded = rp.graded.lock().unwrap();
    let found = graded.iter().find(|(graded, _)| graded == document);
    found.unwrap().1.clone()
}

#[tokio::test]
async fn a_frame_is_graded_on_what_its_record_holds() {
    let mut frames = night(4, 7);
    frames[3]["guiding"]["relative_flux"] = json!(0.95);
    frames[3]["image_analysis"] =
        json!({ "background_mean": 487.3 + 104.0, "hfr": 3.0, "star_count": 15_000 });
    let rp = rp(frames);
    let outcome = grade(&rp, all()).await;
    let recorded = grade_of(&rp, "4-06");
    for (figure, expected) in [
        ("hfr", 3.0),
        ("star_count", 15_000.0),
        ("hfr_ratio", 1.2),
        ("star_count_ratio", 0.75),
        ("background_rise", 1.04),
        ("bias_adu", 487.3),
        ("transparency", 0.95),
        ("worth", 0.95 * 0.95 / 1.04),
        ("offset_arcsec", 4.5),
    ] {
        let found = recorded[figure].as_f64().unwrap();
        assert!((found / expected - 1.0).abs() < 1e-9, "{figure}: {found}");
    }
    assert_eq!(recorded["guided_throughout"], true);
    assert_eq!(recorded["no_transparency"], Value::Null);
    assert_eq!(
        outcome,
        json!({
            "train_id": "main", "camera_id": "main-cam", "nights": ["2027-01-04"],
            "frames": { "read": 7, "held": 0, "graded": 7, "left_out": [], "failed": [] },
            "verdicts": { "good": 7, "rejected": 0 },
            "fits_headers": { "written": 7, "behind": 0, "unreserved": 0, "unconfirmed": 0 },
            "failing": [],
            // The first two and the last two have one side too short.
            "without": {
                "transparency": [], "background_rise": 4, "hfr_ratio": 0,
                "star_count_ratio": 0, "worth": 0
            },
            "background_against_transparency": 0
        })
    );
}

#[tokio::test]
async fn the_answer_counts_what_frames_lack_and_what_they_fail() {
    let mut frames = night(4, 9);
    // Cloud by both witnesses, then a trailed frame without a solution.
    frames[4]["guiding"]["relative_flux"] = json!(0.7);
    frames[4]["image_analysis"]["background_mean"] = json!(487.3 + 120.0);
    frames[8]["solution"] = Value::Null;
    frames[8]["image_analysis"]["hfr"] = json!(21.0);
    frames[0]["guiding"] = Value::Null;
    frames[1]["airmass"] = Value::Null;
    let mut lone = shot(4, 50);
    lone["target"]["slug"] = json!("m-81");
    lone["image_analysis"] = Value::Null;
    frames.push(lone);
    let outcome = grade(&rp(frames), all()).await;
    assert_eq!(outcome["verdicts"], json!({ "good": 8, "rejected": 2 }));
    assert_eq!(
        outcome["failing"],
        json!([
            { "metric": "transparency", "frames": 1 },
            { "metric": "background_rise", "frames": 1 },
            { "metric": "hfr_ratio", "frames": 1 }
        ])
    );
    assert_eq!(
        outcome["without"],
        json!({
            "transparency": [
                { "reason": "no_guide_flux", "frames": 1 },
                { "reason": "no_airmass", "frames": 1 },
                { "reason": "unsolved", "frames": 1 },
                { "reason": "short_run", "frames": 1 }
            ],
            "background_rise": 5, "hfr_ratio": 1, "star_count_ratio": 1, "worth": 4
        })
    );
}

/// The record that says whether a good transparency should overrule the
/// background.
#[tokio::test]
async fn a_background_that_rejects_what_the_guide_stars_pass_is_counted_apart() {
    let mut frames = night(4, 9);
    frames[3]["image_analysis"]["background_mean"] = json!(487.3 + 110.0);
    // Both reject this one, and no transparency passes this other one.
    for place in [4, 5] {
        frames[place]["image_analysis"]["background_mean"] = json!(487.3 + 120.0);
    }
    frames[4]["guiding"]["relative_flux"] = json!(0.7);
    frames[5]["guiding"]["relative_flux"] = Value::Null;
    let outcome = grade(&rp(frames), all()).await;
    assert_eq!(
        outcome["failing"][0],
        json!({ "metric": "background_rise", "frames": 3 })
    );
    assert_eq!(outcome["background_against_transparency"], 1);
}

fn stars(mut frames: Vec<Value>, count: u32) -> Vec<Value> {
    for frame in &mut frames {
        frame["image_analysis"]["star_count"] = json!(count);
    }
    frames
}

#[tokio::test]
async fn a_night_graded_alone_is_held_against_the_stars_of_every_night() {
    let mut frames = stars(night(4, 5), 20_000);
    frames.extend(stars(night(5, 5), 2_000));
    frames.extend(stars(night(6, 5), 10_000));
    let rp = rp(frames);
    let asked = Some(jiff::civil::date(2027, 1, 5));
    let params = GradeParams {
        first_night: asked,
        last_night: asked,
        ..all()
    };
    let outcome = grade(&rp, params).await;
    assert_eq!(outcome["nights"], json!(["2027-01-05"]));
    assert_eq!(outcome["frames"]["read"], 5);
    assert_eq!(documents(&rp).len(), 5);
    assert_eq!(grade_of(&rp, "5-00")["star_count_ratio"], 0.1);
}

/// Another telescope shows another count of stars under a clear sky.
#[tokio::test]
async fn nights_on_either_side_of_the_reference_night_are_held_apart() {
    let config = parse_config(
        r#"{ "mcp_server_url": "http://x/mcp", "grading": {
             "reference_first_night": { "main": "2027-01-05", "guide": "2027-01-01" } } }"#,
        "test",
    )
    .unwrap();
    let mut frames = stars(night(3, 5), 30_000);
    frames.extend(stars(night(4, 5), 15_000));
    frames.extend(stars(night(5, 5), 2_000));
    frames.extend(stars(night(6, 5), 4_000));
    let rp = rp(frames);
    let store = characterized().await;
    grade_frames(&rp, &store, &config.grading, all(), &NoProgress)
        .await
        .unwrap();
    let ratios = ["3-00", "4-00", "5-00", "6-00"]
        .map(|document| grade_of(&rp, document)["star_count_ratio"].clone());
    assert_eq!(ratios, [json!(1.0), json!(0.5), json!(0.5), json!(1.0)]);
}

#[tokio::test]
async fn only_new_takes_a_night_whole_once_one_of_its_frames_has_no_grade() {
    let mut frames = with_grades(night(4, 3), Some(487.3));
    let mut going_on = with_grades(night(5, 4), Some(487.3));
    going_on[1]["grading"] = Value::Null;
    frames.extend(going_on);
    let rp = rp(frames);
    let outcome = grade(&rp, only_new()).await;
    assert_eq!(outcome["nights"], json!(["2027-01-05"]));
    assert_eq!(
        outcome["frames"],
        json!({ "read": 7, "held": 3, "graded": 4, "left_out": [], "failed": [] })
    );
    // The one without a grade last: until it has one the night is due.
    assert_eq!(documents(&rp), ["5-00", "5-04", "5-06", "5-02"]);
}

#[tokio::test]
async fn only_new_takes_a_night_again_once_its_camera_setting_is_measured() {
    let mut frames = with_grades(night(4, 3), None);
    let mut unmeasured = with_grades(night(5, 3), None);
    for frame in &mut unmeasured {
        frame["gain"] = json!(0);
    }
    frames.extend(unmeasured);
    let rp = rp(frames);
    let outcome = grade(&rp, only_new()).await;
    assert_eq!(outcome["nights"], json!(["2027-01-04"]));
    assert_eq!(outcome["frames"]["held"], 3);
    assert_eq!(grade_of(&rp, "4-00")["bias_adu"], 487.3);
}

/// A header no later grade would write either would make its night a new one
/// for ever.
#[tokio::test]
async fn only_new_takes_a_night_again_for_a_header_left_behind_alone() {
    let mut frames = Vec::new();
    for (day, status) in [
        (4, "written"),
        (5, "behind"),
        (6, "unreserved"),
        (7, "unconfirmed"),
    ] {
        let mut graded = with_grades(night(day, 3), Some(487.3));
        graded[0]["grading"]["fits_header"] = json!(status);
        frames.extend(graded);
    }
    let rp = rp(frames);
    let outcome = grade(&rp, only_new()).await;
    assert_eq!(outcome["nights"], json!(["2027-01-05"]));
    assert_eq!(outcome["frames"]["held"], 9);
    // Last, as a frame without a grade is, until its night is through.
    assert_eq!(documents(&rp), ["5-02", "5-04", "5-00"]);
}

#[tokio::test]
async fn the_answer_counts_the_headers_that_took_the_grade() {
    let mut rp = rp(night(4, 7));
    rp.headers = [
        ("4-00", HeaderStatus::Behind),
        ("4-02", HeaderStatus::Unreserved),
        ("4-04", HeaderStatus::Unreserved),
        ("4-06", HeaderStatus::Unconfirmed),
    ]
    .map(|(document, status)| (document.to_owned(), status))
    .to_vec();
    let outcome = grade(&rp, all()).await;
    assert_eq!(
        outcome["fits_headers"],
        json!({ "written": 3, "behind": 1, "unreserved": 2, "unconfirmed": 1 })
    );
}

#[tokio::test]
async fn nights_that_are_graded_leave_only_new_nothing_to_do() {
    let rp = rp(with_grades(night(4, 3), Some(487.3)));
    let outcome = grade(&rp, only_new()).await;
    assert_eq!(outcome["nights"], json!([]));
    assert_eq!(
        outcome["frames"],
        json!({ "read": 3, "held": 3, "graded": 0, "left_out": [], "failed": [] })
    );
    assert_eq!(documents(&rp), [""; 0]);
}

/// The star count and the HFR need no bias.
#[tokio::test]
async fn a_camera_without_a_measured_mode_is_graded_without_a_background_rise() {
    let rp = rp(night(4, 7));
    let store = ExposureModelStore::in_memory();
    let outcome = grade_frames(&rp, &store, &Grading::default(), all(), &NoProgress)
        .await
        .unwrap();
    assert_eq!(outcome.frames.graded, 7);
    assert_eq!(
        (outcome.without.background_rise, outcome.without.worth),
        (7, 7)
    );
    let recorded = grade_of(&rp, "4-06");
    assert_eq!(recorded["bias_adu"], Value::Null);
    assert_eq!(recorded["transparency"], 1.0);
    assert_eq!(recorded["hfr_ratio"], 1.0);
}

/// Nor do they make their night a new one each time.
#[tokio::test]
async fn a_frame_whose_record_holds_too_little_is_left_out() {
    let mut frames = with_grades(night(4, 3), Some(487.3));
    let changes: [fn(&mut Value); 4] = [
        |frame| frame["document_id"] = Value::Null,
        |frame| frame["night"] = Value::Null,
        |frame| frame["exposure_secs"] = Value::Null,
        |frame| frame["binning"] = Value::Null,
    ];
    for (minute, change) in (20..).zip(changes) {
        let mut frame = shot(4, minute);
        change(&mut frame);
        frames.push(frame);
    }
    let left_out = json!([
        { "reason": "it records no document id or night", "frames": 2 },
        { "reason": "it records no exposure or binning", "frames": 2 }
    ]);
    for (params, graded) in [(all(), 3), (only_new(), 0)] {
        let outcome = grade(&rp(frames.clone()), params).await;
        let counts = &outcome["frames"];
        assert_eq!(
            (&counts["read"], &counts["graded"]),
            (&json!(7), &json!(graded))
        );
        assert_eq!(counts["left_out"], left_out);
    }
    // Of a night not asked for they are not read.
    let params = GradeParams {
        first_night: Some(jiff::civil::date(2027, 1, 5)),
        ..all()
    };
    let outcome = grade(&rp(frames), params).await;
    assert_eq!(outcome["frames"]["read"], 1, "the one without a night");
}

#[tokio::test]
async fn frames_in_modes_without_names_are_runs_of_their_own() {
    let mut frames = night(4, 8);
    for (place, frame) in frames.iter_mut().enumerate() {
        frame["readout_mode_name"] = Value::Null;
        frame["readout_mode"] = json!(place / 4);
    }
    let outcome = grade(&rp(frames), all()).await;
    assert_eq!(
        outcome["without"]["transparency"],
        json!([{ "reason": "short_run", "frames": 8 }])
    );
    assert_eq!(outcome["without"]["background_rise"], 8);
}

#[tokio::test]
async fn a_grade_rp_does_not_store_is_counted_and_leaves_the_others() {
    let mut rp = rp(night(4, 7));
    rp.refuses = vec!["4-02".to_owned(), "4-06".to_owned()];
    let outcome = grade(&rp, all()).await;
    assert_eq!(outcome["frames"]["graded"], 5);
    assert_eq!(
        outcome["frames"]["failed"],
        json!([{
            "reason": "record_grading: document not found: <document_id>", "frames": 2
        }])
    );
    assert_eq!(outcome["verdicts"]["good"], 5);
}

/// A staging file's name is in the refusal, and differs for every frame.
#[test]
fn the_reasons_past_five_are_counted_together() {
    let mut sum = Sum::default();
    for staged in ["a", "b", "c", "d", "e", "f", "g", "a"] {
        sum.fail(format!("io error at path \".tmp{staged}\""));
    }
    let counted: Vec<_> = sum.failed.0.iter().map(|entry| entry.frames).collect();
    assert_eq!(counted, [2, 1, 1, 1, 1, 2]);
    assert_eq!(sum.failed.0[5].reason, "another reason");
}

#[tokio::test]
async fn a_call_none_of_whose_grades_is_stored_fails() {
    let mut rp = rp(night(4, 2));
    rp.refuses = vec!["4-00".to_owned(), "4-02".to_owned()];
    let err = try_grade(&rp, all()).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "rp stored no grade: 2 because record_grading: document not found: <document_id>"
    );
}

#[tokio::test]
async fn an_rp_that_stays_away_ends_the_call_and_keeps_what_is_recorded() {
    let mut rp = rp(night(4, 7));
    rp.takes = 3;
    let err = try_grade(&rp, all()).await.unwrap_err();
    assert!(matches!(err, ExposureModelError::Unreachable(_)), "{err:?}");
    assert_eq!(documents(&rp), ["4-00", "4-02", "4-04"]);
}

#[tokio::test]
async fn a_train_without_a_camera_is_refused() {
    let mut rp = rp(Vec::new());
    rp.train.camera_id = None;
    let err = try_grade(&rp, all()).await.unwrap_err();
    assert_eq!(err.to_string(), "train 'main' has no camera");
}

#[derive(Default)]
struct Ticks(Mutex<Vec<(f64, String)>>);

#[async_trait]
impl Progress for Ticks {
    async fn tick(&self, progress: f64, message: String) {
        self.0.lock().unwrap().push((progress, message));
    }
}

#[tokio::test]
async fn every_grade_recorded_is_progress() {
    let ticks = Ticks::default();
    let store = characterized().await;
    grade_frames(&rp(night(4, 2)), &store, &Grading::default(), all(), &ticks)
        .await
        .unwrap();
    assert_eq!(
        *ticks.0.lock().unwrap(),
        [
            (1.0, "frame 1 of 2".to_owned()),
            (2.0, "frame 2 of 2".to_owned())
        ]
    );
}
