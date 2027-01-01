//! rig2's nights, graded: the light frames of four nights and of the
//! opening of a fifth, in `tests/nights/*.json`, are graded as one train
//! and held against the counts docs/plans/frame-grader.md gives for them.
//!
//! The unit tests hold each figure against small made-up runs. This test
//! holds the whole grade against nights whose sky is on record: two clear
//! ones, one with a field that moves under the guider, one with thin
//! cloud after a meridian flip, and a run that opens under thick cloud.
//! `tests/nights/README.md` says how the files were made.

// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![allow(
    clippy::needless_pass_by_ref_mut,
    clippy::needless_pass_by_value,
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    clippy::used_underscore_binding,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::suboptimal_flops,
    clippy::too_many_lines,
    clippy::option_if_let_else,
    clippy::match_same_arms,
    clippy::float_cmp,
    clippy::similar_names,
    clippy::struct_excessive_bools
)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use rp_frame_grading::{grade, Frame, Grade, NoTransparency, Settings};

/// The defaults of `rp`'s four thresholds on a grade
/// (docs/plans/frame-grader.md § What the grader measures).
const MIN_TRANSPARENCY: f64 = 0.9;
const MAX_BACKGROUND_RISE: f64 = 1.06;
const MAX_HFR_RATIO: f64 = 1.4;
const MIN_STAR_COUNT_RATIO: f64 = 0.25;

/// `tests/nights/`, under the crate's directory as the test runs: Cargo
/// sets `CARGO_MANIFEST_DIR` for the test, and Bazel sets it to the
/// crate's path in the test's runfiles.
fn nights_dir() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
        .join("tests/nights")
}

/// The frames of the nights whose file name begins with one of `nights`,
/// or of every night for none, or why not: an error names the file, and
/// finding none is an error too.
fn frames(nights: &[&str]) -> Result<Vec<Frame>, String> {
    let directory = nights_dir();
    let is_asked_for = |path: &PathBuf| {
        let name = path.file_name().and_then(|name| name.to_str());
        let is_night = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        let is_named = nights
            .iter()
            .any(|night| name.is_some_and(|name| name.starts_with(night)));
        is_night && (nights.is_empty() || is_named)
    };
    let mut files: Vec<PathBuf> = fs::read_dir(&directory)
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(is_asked_for)
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("no night in {}", directory.display()));
    }
    let mut frames = Vec::new();
    for file in files {
        let body = fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        let night: Vec<Frame> = serde_json::from_slice(&body)
            .map_err(|error| format!("{}: {error}", file.display()))?;
        frames.extend(night);
    }
    Ok(frames)
}

/// Every frame of `nights` with its grade, graded together at the default
/// settings.
fn graded(nights: &[&str]) -> Result<Vec<(Frame, Grade)>, String> {
    let frames = frames(nights)?;
    let graded = grade(&frames, &Settings::default());
    Ok(graded
        .into_iter()
        .map(|graded| (graded.frame.clone(), graded.grade))
        .collect())
}

/// The first of `rp`'s four thresholds the grade fails at its default, or
/// `good`.
fn verdict(grade: &Grade) -> &'static str {
    if grade.hfr_ratio.is_some_and(|ratio| ratio > MAX_HFR_RATIO) {
        "hfr_ratio"
    } else if grade
        .transparency
        .is_ok_and(|clear| clear < MIN_TRANSPARENCY)
    {
        "transparency"
    } else if grade
        .background_rise
        .is_some_and(|rise| rise > MAX_BACKGROUND_RISE)
    {
        "background_rise"
    } else if grade
        .star_count_ratio
        .is_some_and(|ratio| ratio < MIN_STAR_COUNT_RATIO)
    {
        "star_count_ratio"
    } else {
        "good"
    }
}

/// Why the grade has no transparency, or `has_one`.
const fn lacking(grade: &Grade) -> &'static str {
    match grade.transparency {
        Ok(_) => "has_one",
        Err(NoTransparency::NoGuideFlux) => "no_guide_flux",
        Err(NoTransparency::Unsolved) => "unsolved",
        Err(NoTransparency::NoAirmass) => "no_airmass",
        Err(NoTransparency::ShortRun) => "short_run",
    }
}

/// How many of `grades` each of `name`'s answers counts.
fn counts<'a>(
    grades: impl IntoIterator<Item = &'a Grade>,
    name: fn(&Grade) -> &'static str,
) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for grade in grades {
        let count: &mut usize = counts.entry(name(grade)).or_default();
        *count = count.saturating_add(1);
    }
    counts
}

/// The grades of the night `night` among `graded`.
fn of_night<'a>(graded: &'a [(Frame, Grade)], night: &str) -> Vec<&'a Grade> {
    let of_night = graded.iter().filter(|(frame, _)| frame.night == night);
    of_night.map(|(_, grade)| grade).collect()
}

/// The grade of the frame whose document is `document_id`.
fn of_frame<'a>(graded: &'a [(Frame, Grade)], document_id: &str) -> Option<&'a Grade> {
    let found = graded
        .iter()
        .find(|(frame, _)| frame.document_id == document_id);
    found.map(|(_, grade)| grade)
}

/// The lowest transparency among `grades`.
fn lowest_transparency(grades: &[&Grade]) -> f64 {
    let read = grades.iter().filter_map(|grade| grade.transparency.ok());
    read.fold(f64::INFINITY, f64::min)
}

/// Whether `figure` is `expected` to three decimals.
fn is_near(figure: Option<f64>, expected: f64) -> bool {
    figure.is_some_and(|figure| (figure - expected).abs() < 5e-4)
}

#[test]
fn every_frame_of_the_five_nights_is_graded() {
    let graded = graded(&[]).unwrap();
    assert_eq!(graded.len(), 978);
    let night = |night: &str| of_night(&graded, night).len();
    assert_eq!(night("2026-12-26"), 123);
    assert_eq!(night("2026-12-27"), 213);
    assert_eq!(night("2026-12-28"), 224);
    assert_eq!(night("2026-12-30"), 333);
    assert_eq!(night("2026-12-31"), 85);
    let with = |has: fn(&Grade) -> bool| graded.iter().filter(|(_, grade)| has(grade)).count();
    assert_eq!(with(|grade| grade.transparency.is_ok()), 814);
    assert_eq!(with(|grade| grade.worth.is_some()), 814);
    assert_eq!(with(|grade| grade.background_rise.is_some()), 843);
    assert_eq!(with(|grade| grade.hfr_ratio.is_some()), 968);
    assert_eq!(with(|grade| grade.star_count_ratio.is_some()), 968);
}

#[test]
fn a_clear_night_rejects_only_its_soft_frames() {
    let graded = graded(&[]).unwrap();

    let night = of_night(&graded, "2026-12-26");
    assert_eq!(
        counts(night.iter().copied(), verdict),
        BTreeMap::from([("good", 118), ("hfr_ratio", 5)])
    );
    assert_eq!(
        counts(night.iter().copied(), lacking),
        BTreeMap::from([
            ("has_one", 91),
            ("no_guide_flux", 1),
            ("short_run", 27),
            ("unsolved", 4),
        ])
    );
    assert!(is_near(Some(lowest_transparency(&night)), 0.926));

    let night = of_night(&graded, "2026-12-27");
    assert_eq!(
        counts(night.iter().copied(), verdict),
        BTreeMap::from([("good", 210), ("hfr_ratio", 3)])
    );
    assert_eq!(
        counts(night.iter().copied(), lacking),
        BTreeMap::from([("has_one", 198), ("no_guide_flux", 2), ("short_run", 13)])
    );
    assert!(is_near(Some(lowest_transparency(&night)), 0.964));
}

#[test]
fn a_night_with_a_moving_field_and_a_little_cloud_at_dawn() {
    let graded = graded(&[]).unwrap();
    let night = of_night(&graded, "2026-12-28");
    assert_eq!(
        counts(night.iter().copied(), verdict),
        BTreeMap::from([
            ("good", 216),
            ("hfr_ratio", 3),
            ("star_count_ratio", 1),
            ("transparency", 4),
        ])
    );
    assert_eq!(
        counts(night.iter().copied(), lacking),
        BTreeMap::from([
            ("has_one", 203),
            ("no_guide_flux", 2),
            ("short_run", 16),
            ("unsolved", 3),
        ])
    );
    // The dimmest frame, at 10:46 UTC.
    let dimmest = of_frame(&graded, "6cb60ee1").unwrap();
    assert!(is_near(dimmest.transparency.ok(), 0.831));
    assert!(is_near(Some(lowest_transparency(&night)), 0.831));
    assert!(is_near(dimmest.worth, 0.535));
}

#[test]
fn a_field_that_moves_across_an_unsolved_frame_reads_no_cloud() {
    // 2026-12-28, 03:39 to 03:45 UTC: the field slips by more than 30″
    // and the guider measures brighter stars at the places of the ones it
    // selected, until it selects again. No frame of it reads as cloud,
    // and none is held against the frames before the slip.
    let graded = graded(&[]).unwrap();
    let of_frame = |document_id: &str| of_frame(&graded, document_id).unwrap();
    let transparency = |document_id: &str| of_frame(document_id).transparency;
    assert!(is_near(transparency("026bec53").ok(), 0.983), "before it");
    assert_eq!(transparency("d19db6b8"), Err(NoTransparency::ShortRun));
    assert_eq!(transparency("bd6bb623"), Err(NoTransparency::Unsolved));
    assert_eq!(transparency("c2d1e9ce"), Err(NoTransparency::ShortRun));
    assert_eq!(transparency("a6564160"), Err(NoTransparency::NoGuideFlux));
    assert_eq!(transparency("7d23bf6c"), Ok(1.0), "on the new selection");
    // The unsolved frame shows under a quarter of its kind's stars.
    assert_eq!(verdict(of_frame("bd6bb623")), "star_count_ratio");
}

#[test]
fn a_field_back_in_its_place_after_an_unsolved_frame_is_another_measurement() {
    // 2026-12-30, 02:15 UTC: the frame that the first slip trails has no
    // plate solution. The frames on each side of it lie 0.5″ apart on one
    // selection of guide stars, and the one after it reads 1.43 times the
    // flux of those before it. It is the one frame of its group, and the
    // frames before it are held against each other alone.
    let graded = graded(&[]).unwrap();
    let transparency = |document_id: &str| of_frame(&graded, document_id).unwrap().transparency;
    assert_eq!(transparency("9a172f2d"), Err(NoTransparency::Unsolved));
    assert_eq!(transparency("ad7f50f3"), Err(NoTransparency::ShortRun));
    assert!(is_near(transparency("ae236623").ok(), 1.0));
    assert!(is_near(transparency("dcbf8e56").ok(), 0.994));
}

#[test]
fn thin_cloud_after_a_meridian_flip_is_read_by_the_guide_stars() {
    let graded = graded(&[]).unwrap();
    let night = of_night(&graded, "2026-12-30");
    assert_eq!(
        counts(night.iter().copied(), verdict),
        BTreeMap::from([("good", 252), ("hfr_ratio", 4), ("transparency", 77)])
    );
    assert_eq!(
        counts(night.iter().copied(), lacking),
        BTreeMap::from([
            ("has_one", 322),
            ("no_guide_flux", 2),
            ("short_run", 7),
            ("unsolved", 2),
        ])
    );
    let dimmed = night.iter().filter(|grade| {
        let transparency = grade.transparency;
        transparency.is_ok_and(|clear| clear < MIN_TRANSPARENCY)
    });
    assert_eq!(dimmed.count(), 78, "one of them is trailed as well");

    let of_target = |target: &str| {
        let frames = graded.iter().filter(|(frame, _)| {
            frame.night == "2026-12-30" && frame.target.as_deref() == Some(target)
        });
        counts(frames.map(|(_, grade)| grade), verdict)
    };
    assert_eq!(
        of_target("j0401p3627"),
        BTreeMap::from([("good", 188), ("hfr_ratio", 3), ("transparency", 70)])
    );
    assert_eq!(
        of_target("rosette-nebula"),
        BTreeMap::from([("good", 29), ("transparency", 5)])
    );
    assert_eq!(
        of_target("ngc-2264"),
        BTreeMap::from([("good", 31), ("hfr_ratio", 1), ("transparency", 2)])
    );
    assert_eq!(of_target("m-106"), BTreeMap::from([("good", 4)]));

    // The dimmest frame, at 05:57 UTC: three fifths of the light under a
    // background more than a quarter up, worth little over a quarter of a
    // clear frame.
    let dimmest = of_frame(&graded, "55334d41").unwrap();
    assert!(is_near(dimmest.transparency.ok(), 0.597));
    assert!(is_near(Some(lowest_transparency(&night)), 0.597));
    assert!(is_near(dimmest.background_rise, 1.273));
    assert!(is_near(dimmest.worth, 0.276));
    assert!(
        is_near(dimmest.hfr_ratio, 0.919),
        "cloud does not soften it"
    );
}

#[test]
fn a_run_that_opens_under_thick_cloud_is_held_against_a_clear_night() {
    // 2026-12-31: the guider finds no star to guide on, so no frame has a
    // transparency, and the star count and the background judge.
    let graded = graded(&[]).unwrap();
    let night = of_night(&graded, "2026-12-31");
    assert_eq!(
        counts(night.iter().copied(), lacking),
        BTreeMap::from([("no_guide_flux", 85)])
    );
    assert_eq!(
        counts(night.iter().copied(), verdict),
        BTreeMap::from([
            ("background_rise", 12),
            ("good", 54),
            ("hfr_ratio", 1),
            ("star_count_ratio", 18),
        ])
    );
    // The emptiest frame, at 01:18 UTC, against the night of 2026-12-27.
    let emptiest = of_frame(&graded, "3647119c").unwrap();
    assert!(is_near(emptiest.star_count_ratio, 0.036));
}

#[test]
fn a_run_held_against_itself_alone_passes_more_of_its_cloud() {
    let alone = graded(&["2026-12-31"]).unwrap();
    assert_eq!(alone.len(), 85);
    let grades: Vec<&Grade> = alone.iter().map(|(_, grade)| grade).collect();
    assert_eq!(
        counts(grades.iter().copied(), verdict),
        BTreeMap::from([
            ("background_rise", 12),
            ("good", 57),
            ("hfr_ratio", 1),
            ("star_count_ratio", 15),
        ])
    );
    let emptiest = of_frame(&alone, "3647119c").unwrap();
    assert!(is_near(emptiest.star_count_ratio, 0.044));
}
