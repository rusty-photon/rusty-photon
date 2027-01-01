//! A grade for each frame (docs/crates/rp-frame-grading.md § The grade).

use std::collections::BTreeMap;

use serde::Serialize;

use crate::frame::{Frame, Kind, Seen};
use crate::settings::Settings;
use crate::transparency::NoTransparency;
use crate::{background, sharpness, stars, transparency};

/// What a frame measures against the frames taken with it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(into = "Written")]
pub struct Grade {
    /// The frame's HFR, in pixels.
    pub hfr: Option<f64>,
    /// The stars detected in the frame.
    pub star_count: Option<u32>,
    /// The HFR over the median of the frames around it.
    pub hfr_ratio: Option<f64>,
    /// The star count over the clear count of the frame's kind.
    pub star_count_ratio: Option<f64>,
    /// The background above the bias over that of the darker frames
    /// around it.
    pub background_rise: Option<f64>,
    /// The bias the rise and the worth are measured against, in ADU.
    pub bias_adu: Option<f64>,
    /// How much of a clear sky's starlight reached the frame, from 0 to
    /// 1, or why nothing says.
    pub transparency: Result<f64, NoTransparency>,
    /// What the frame weighs in a stack against a clear frame of its run.
    pub worth: Option<f64>,
    /// Whether the guider guided through the whole exposure.
    pub guided_throughout: Option<bool>,
    /// The field's distance from the target, in arcseconds.
    pub offset_arcsec: Option<f64>,
}

/// A grade as it is written: the transparency and the reason it is
/// missing are two fields, one of them null.
#[derive(Serialize)]
struct Written {
    hfr: Option<f64>,
    star_count: Option<u32>,
    hfr_ratio: Option<f64>,
    star_count_ratio: Option<f64>,
    background_rise: Option<f64>,
    bias_adu: Option<f64>,
    transparency: Option<f64>,
    no_transparency: Option<NoTransparency>,
    worth: Option<f64>,
    guided_throughout: Option<bool>,
    offset_arcsec: Option<f64>,
}

impl From<Grade> for Written {
    fn from(grade: Grade) -> Self {
        Self {
            hfr: grade.hfr,
            star_count: grade.star_count,
            hfr_ratio: grade.hfr_ratio,
            star_count_ratio: grade.star_count_ratio,
            background_rise: grade.background_rise,
            bias_adu: grade.bias_adu,
            transparency: grade.transparency.ok(),
            no_transparency: grade.transparency.err(),
            worth: grade.worth,
            guided_throughout: grade.guided_throughout,
            offset_arcsec: grade.offset_arcsec,
        }
    }
}

/// A frame and its grade.
#[derive(Debug, Clone, PartialEq)]
pub struct Graded<'a> {
    /// The frame.
    pub frame: &'a Frame,
    /// What it measures.
    pub grade: Grade,
}

/// The frames of one kind in one night, in the order their exposures
/// began.
struct Run<'a> {
    kind: Kind<'a>,
    /// Where each frame stands among the frames handed in.
    places: Vec<usize>,
    seen: Vec<Seen<'a>>,
}

/// Grades every frame of `frames`, in the order given. The frames are a
/// train's: each is measured within its run, and its star count against
/// every night among them.
#[must_use]
pub fn grade<'a>(frames: &'a [Frame], settings: &Settings) -> Vec<Graded<'a>> {
    let runs = runs(frames);
    let clear_counts = clear_counts(&runs);
    let mut grades: Vec<Option<Grade>> = vec![None; frames.len()];
    for run in &runs {
        let clear_count = clear_counts.get(&run.kind).copied();
        for (place, grade) in run.places.iter().zip(grade_run(run, clear_count, settings)) {
            if let Some(slot) = grades.get_mut(*place) {
                *slot = Some(grade);
            }
        }
    }
    let frames = frames.iter().zip(grades);
    frames
        .filter_map(|(frame, grade)| {
            Some(Graded {
                frame,
                grade: grade?,
            })
        })
        .collect()
}

/// The runs among `frames`.
fn runs(frames: &[Frame]) -> Vec<Run<'_>> {
    let mut runs: BTreeMap<(Kind<'_>, &str), Vec<(usize, &Frame)>> = BTreeMap::new();
    for (place, frame) in frames.iter().enumerate() {
        let run = runs.entry((frame.kind(), frame.night.as_str()));
        run.or_default().push((place, frame));
    }
    let runs = runs.into_iter().map(|((kind, _), mut run)| {
        run.sort_by_key(|(_, frame)| frame.exposure_started_at);
        let (places, seen) = run
            .into_iter()
            .map(|(place, frame)| (place, Seen::of(frame)))
            .unzip();
        Run { kind, places, seen }
    });
    runs.collect()
}

/// The clear count of each kind that has one: the highest median star
/// count among its night-runs.
fn clear_counts<'a>(runs: &[Run<'a>]) -> BTreeMap<Kind<'a>, f64> {
    let mut medians: BTreeMap<Kind<'a>, Vec<f64>> = BTreeMap::new();
    for run in runs {
        let of_kind = medians.entry(run.kind).or_default();
        of_kind.extend(stars::run_median(&run.seen));
    }
    let counts = medians.into_iter();
    counts
        .filter_map(|(kind, medians)| Some((kind, stars::clear_count(medians)?)))
        .collect()
}

/// The grades of a run's frames, in its order.
fn grade_run(run: &Run<'_>, clear_count: Option<f64>, settings: &Settings) -> Vec<Grade> {
    let hfr_ratios = sharpness::hfr_ratios(&run.seen);
    let rises = background::of_run(&run.seen);
    let clear = transparency::of_run(&run.seen, settings);
    let measured = run.seen.iter().zip(hfr_ratios).zip(rises).zip(clear);
    measured
        .map(|(((seen, hfr_ratio), background_rise), clear)| Grade {
            hfr: seen.hfr,
            star_count: seen.stars,
            hfr_ratio,
            star_count_ratio: stars::ratio(seen, clear_count),
            background_rise,
            bias_adu: seen.frame.bias_adu.filter(|bias| bias.is_finite()),
            transparency: clear.map(|clear| clear.transparency),
            worth: clear.ok().and_then(|clear| clear.worth),
            guided_throughout: seen.frame.guided_throughout,
            offset_arcsec: seen.frame.offset_arcsec.filter(|offset| offset.is_finite()),
        })
        .collect()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::frame::tests::frame;

    /// `count` frames, a minute apart, as `of` makes each.
    fn frames(count: i64, of: impl Fn(i64) -> Frame) -> Vec<Frame> {
        (0..count).map(of).collect()
    }

    /// The grades of `frames` at the default settings.
    fn grades(frames: &[Frame]) -> Vec<Grade> {
        let graded = grade(frames, &Settings::default());
        graded.into_iter().map(|graded| graded.grade).collect()
    }

    #[test]
    fn a_clear_sharp_run_grades_at_one_throughout() {
        let frames = frames(6, frame);
        let graded = grade(&frames, &Settings::default());
        assert_eq!(graded.len(), 6);
        let third = graded.get(2).unwrap();
        assert_eq!(third.frame.document_id, "frame-2");
        assert_eq!(
            third.grade,
            Grade {
                hfr: Some(2.5),
                star_count: Some(20_000),
                hfr_ratio: Some(1.0),
                star_count_ratio: Some(1.0),
                background_rise: Some(1.0),
                bias_adu: Some(500.0),
                transparency: Ok(1.0),
                worth: Some(1.0),
                guided_throughout: Some(true),
                offset_arcsec: Some(4.0),
            }
        );
    }

    #[test]
    fn grades_come_back_in_the_order_the_frames_were_given() {
        // Two runs handed in interleaved and backwards in time.
        let mut frames = frames(12, |minute| Frame {
            filter: Some(if minute % 2 == 0 { "L" } else { "R" }.to_owned()),
            ..frame(minute)
        });
        frames.reverse();
        let graded = grade(&frames, &Settings::default());
        let ids: Vec<&str> = graded
            .iter()
            .map(|graded| graded.frame.document_id.as_str())
            .collect();
        let given: Vec<&str> = frames
            .iter()
            .map(|frame| frame.document_id.as_str())
            .collect();
        assert_eq!(ids, given);
    }

    #[test]
    fn a_frame_is_measured_within_its_run() {
        // Six frames in L through cloud and six in R under a clear sky,
        // interleaved: neither filter's flux is held against the other's.
        let frames = frames(12, |minute| {
            if minute % 2 == 0 {
                frame(minute)
            } else {
                Frame {
                    filter: Some("R".to_owned()),
                    hfr: Some(5.0),
                    star_count: Some(5_000),
                    background_adu: Some(550.0),
                    guide_flux: Some(crate::frame::tests::flux(0.5, 1)),
                    ..frame(minute)
                }
            }
        });
        let grades = grades(&frames);
        for grade in &grades {
            assert_eq!(grade.transparency, Ok(1.0));
            assert_eq!(grade.hfr_ratio, Some(1.0));
            assert_eq!(grade.star_count_ratio, Some(1.0));
        }
        // The third frame of each run has two of its run on each side.
        assert_eq!(grades.get(4).unwrap().background_rise, Some(1.0));
        assert_eq!(grades.get(5).unwrap().background_rise, Some(1.0));
    }

    #[test]
    fn frames_of_another_night_are_another_run() {
        // Four frames on each of two nights: eight share guide stars and
        // a field, and no night has its five.
        let frames = frames(8, |minute| Frame {
            night: if minute < 4 {
                "2026-12-29"
            } else {
                "2026-12-30"
            }
            .to_owned(),
            ..frame(minute)
        });
        for grade in grades(&frames) {
            assert_eq!(grade.transparency, Err(NoTransparency::ShortRun));
        }
    }

    #[test]
    fn a_run_is_read_in_the_order_its_exposures_began() {
        // An HFR that grows by a pixel a frame, handed in with the even
        // minutes first: the frames around the first one taken are the
        // twelve taken after it, at 1 to 13 px, and not the twelve handed
        // in after it, at 1 to 25 px.
        let mut frames = frames(40, |minute| Frame {
            hfr: Some(1.0 + f64::from(u8::try_from(minute).unwrap())),
            ..frame(minute)
        });
        frames.sort_by_key(|frame| frame.hfr.is_some_and(|hfr| hfr % 2.0 == 0.0));
        assert_eq!(frames.get(1).unwrap().document_id, "frame-2");
        let grades = grades(&frames);
        assert_eq!(grades.first().unwrap().hfr_ratio, Some(1.0 / 7.0));
    }

    #[test]
    fn a_night_under_thick_cloud_is_held_against_a_clear_night() {
        let frames = frames(12, |minute| {
            if minute < 6 {
                Frame {
                    night: "2026-12-27".to_owned(),
                    ..frame(minute)
                }
            } else {
                Frame {
                    night: "2026-12-31".to_owned(),
                    star_count: Some(2_000),
                    ..frame(minute)
                }
            }
        });
        let grades = grades(&frames);
        assert_eq!(grades.first().unwrap().star_count_ratio, Some(1.0));
        assert_eq!(grades.last().unwrap().star_count_ratio, Some(0.1));
    }

    #[test]
    fn a_kind_without_three_star_counts_in_a_night_has_no_ratio() {
        let frames = frames(2, frame);
        for grade in grades(&frames) {
            assert_eq!(grade.star_count_ratio, None);
            assert_eq!(grade.star_count, Some(20_000));
        }
    }

    #[test]
    fn a_frame_without_measurements_is_graded_with_what_it_has() {
        let bare = Frame {
            hfr: None,
            star_count: None,
            background_adu: None,
            guide_flux: None,
            solution: None,
            offset_arcsec: None,
            guided_throughout: None,
            ..frame(0)
        };
        assert_eq!(
            grades(&[bare]),
            [Grade {
                hfr: None,
                star_count: None,
                hfr_ratio: None,
                star_count_ratio: None,
                background_rise: None,
                bias_adu: Some(500.0),
                transparency: Err(NoTransparency::NoGuideFlux),
                worth: None,
                guided_throughout: None,
                offset_arcsec: None,
            }]
        );
    }

    #[test]
    fn no_frames_give_no_grades() {
        assert_eq!(grade(&[], &Settings::default()), []);
    }

    #[test]
    fn a_grade_is_written_with_a_transparency_or_the_reason_it_has_none() {
        let frames = frames(6, frame);
        let grades = grades(&frames);
        assert_eq!(
            serde_json::to_value(grades.first().unwrap()).unwrap(),
            serde_json::json!({
                "hfr": 2.5,
                "star_count": 20_000,
                "hfr_ratio": 1.0,
                "star_count_ratio": 1.0,
                "background_rise": null,
                "bias_adu": 500.0,
                "transparency": 1.0,
                "no_transparency": null,
                "worth": 1.0,
                "guided_throughout": true,
                "offset_arcsec": 4.0,
            })
        );
        let short = Grade {
            transparency: Err(NoTransparency::ShortRun),
            ..grades.first().unwrap().clone()
        };
        let written = serde_json::to_value(short).unwrap();
        assert_eq!(written.get("transparency"), Some(&serde_json::Value::Null));
        assert_eq!(written.get("no_transparency").unwrap(), "short_run");
    }
}
