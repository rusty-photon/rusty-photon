//! How much of a clear sky's starlight reached a frame, by the guide
//! stars' flux, and what the frame is worth in a stack
//! (docs/crates/rp-frame-grading.md § The transparency, § The worth).

use serde::Serialize;

use crate::frame::{GuideFlux, Seen, Solution};
use crate::settings::Settings;
use crate::stats::{second_highest, second_lowest};

/// How far in airmass the frames lie that a frame's clear level is taken
/// from.
const AIRMASS_REACH: f64 = 0.5;

/// The frames, itself among them, a frame needs to take its clear level
/// from.
const LEAST_FRAMES: usize = 5;

/// Why a frame has no transparency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoTransparency {
    /// No guide frame of the exposure had a flux, or the selection of
    /// guide stars changed during it.
    NoGuideFlux,
    /// The frame has no plate solution, so nothing says where its field
    /// was.
    Unsolved,
    /// The frame records no airmass to correct its flux by.
    NoAirmass,
    /// Fewer than five frames, itself among them, share its guide stars
    /// with the field in place, within half an airmass.
    ShortRun,
}

/// A frame's transparency, and what it is worth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clear {
    /// The frame's flux over its clear level, 1 at most.
    pub transparency: f64,
    /// The transparency squared over the background ratio; `None` without
    /// the backgrounds to take the ratio from.
    pub worth: Option<f64>,
}

/// A frame that can be held against others: it has a guide flux, a plate
/// solution and an airmass.
#[derive(Debug, Clone, Copy)]
struct Member<'a> {
    /// Its place in its run.
    place: usize,
    /// Its flux, as it would be at the zenith.
    corrected: f64,
    airmass: f64,
    above_bias: Option<f64>,
    guide: &'a GuideFlux,
}

impl Member<'_> {
    /// Whether `other` was taken on the same selection of guide stars.
    fn shares_selection(&self, other: &Self) -> bool {
        self.guide.epoch == other.guide.epoch && self.guide.selections == other.guide.selections
    }
}

/// Where a run's field has been since the last frame that joined a group.
#[derive(Default)]
struct Field<'a> {
    /// The plate solution of the last frame that had one.
    solved: Option<&'a Solution>,
    /// Whether a frame since lay elsewhere, or had no plate solution.
    has_moved: bool,
}

impl<'a> Field<'a> {
    /// Takes the next frame of the run: a frame with no plate solution
    /// says nothing of where the field was, and one more than the field
    /// step from the last solved frame says that it moved.
    fn follow(&mut self, solution: Option<&'a Solution>, settings: &Settings) {
        let Some(solution) = solution else {
            self.has_moved = true;
            return;
        };
        let step = self.solved.map(|last| last.separation_arcsec(solution));
        if step.is_some_and(|step| step > settings.field_step.arcseconds()) {
            self.has_moved = true;
        }
        self.solved = Some(solution);
    }
}

/// The transparency of each frame of a `run`, in its order, or why it has
/// none.
pub fn of_run(run: &[Seen<'_>], settings: &Settings) -> Vec<Result<Clear, NoTransparency>> {
    let mut read = Vec::with_capacity(run.len());
    let mut groups: Vec<Vec<Member<'_>>> = Vec::new();
    let mut field = Field::default();
    for (place, seen) in run.iter().enumerate() {
        field.follow(seen.solution, settings);
        match member(place, seen, settings) {
            Err(why) => read.push(Err(why)),
            Ok(member) => {
                // Until its group gives it a clear level.
                read.push(Err(NoTransparency::ShortRun));
                let before = groups.last_mut().filter(|group| {
                    let last = group.last();
                    !field.has_moved && last.is_some_and(|last| last.shares_selection(&member))
                });
                match before {
                    Some(group) => group.push(member),
                    None => groups.push(vec![member]),
                }
                field.has_moved = false;
            }
        }
    }
    for group in &groups {
        for member in group {
            if let (Some(clear), Some(slot)) = (clear(member, group), read.get_mut(member.place)) {
                *slot = Ok(clear);
            }
        }
    }
    read
}

/// The frame at `place` as a member of a group, or what it lacks.
fn member<'a>(
    place: usize,
    seen: &Seen<'a>,
    settings: &Settings,
) -> Result<Member<'a>, NoTransparency> {
    let (flux, guide) = seen.guide.ok_or(NoTransparency::NoGuideFlux)?;
    seen.solution.ok_or(NoTransparency::Unsolved)?;
    let airmass = seen.airmass.ok_or(NoTransparency::NoAirmass)?;
    Ok(Member {
        place,
        corrected: settings.extinction.at_zenith(flux, airmass),
        airmass,
        above_bias: seen.above_bias,
        guide,
    })
}

/// The transparency of `member` against the frames of its `group` within
/// half an airmass of it; `None` with fewer than five of them.
fn clear(member: &Member<'_>, group: &[Member<'_>]) -> Option<Clear> {
    let near: Vec<&Member<'_>> = group
        .iter()
        .filter(|other| (other.airmass - member.airmass).abs() <= AIRMASS_REACH)
        .collect();
    if near.len() < LEAST_FRAMES {
        return None;
    }
    let clear_level = second_highest(near.iter().map(|other| other.corrected).collect())?;
    let transparency = (member.corrected / clear_level).min(1.0);
    let darkest = second_lowest(near.iter().filter_map(|other| other.above_bias).collect());
    let worth = member.above_bias.zip(darkest).map(|(own, darkest)| {
        let background_ratio = (own / darkest).max(1.0);
        transparency * transparency / background_ratio
    });
    Some(Clear {
        transparency,
        worth,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::frame::tests::{flux, frame, seen};
    use crate::frame::Frame;
    use crate::settings::{Extinction, FieldStep};

    /// A run of `count` frames, a minute apart, as `of` makes each.
    fn run(count: i64, of: impl Fn(i64) -> Frame) -> Vec<Frame> {
        (0..count).map(of).collect()
    }

    /// The transparencies of `frames` at the default settings.
    fn read(frames: &[Frame]) -> Vec<Result<f64, NoTransparency>> {
        let read = of_run(&seen(frames), &Settings::default());
        read.into_iter()
            .map(|clear| clear.map(|clear| clear.transparency))
            .collect()
    }

    /// `frame` with a relative flux of `relative_flux`.
    fn with_flux(frame: Frame, relative_flux: f64) -> Frame {
        Frame {
            guide_flux: Some(flux(relative_flux, 1)),
            ..frame
        }
    }

    #[test]
    fn a_frame_through_cloud_reads_its_share_of_the_clear_level() {
        let frames = run(6, |minute| {
            with_flux(frame(minute), if minute == 2 { 0.8 } else { 1.0 })
        });
        assert_eq!(
            read(&frames),
            [Ok(1.0), Ok(1.0), Ok(0.8), Ok(1.0), Ok(1.0), Ok(1.0)]
        );
    }

    #[test]
    fn the_clear_level_is_the_second_highest_flux() {
        // One frame reads too bright and raises no other frame's level.
        let frames = run(6, |minute| {
            with_flux(frame(minute), if minute == 0 { 1.5 } else { 1.0 })
        });
        assert_eq!(read(&frames), [Ok(1.0); 6]);
    }

    #[test]
    fn a_flux_is_corrected_for_the_air_it_came_through() {
        // The target sets from the zenith to an airmass of 1.4 and its
        // guide stars dim by just what the extinction takes.
        let settings = Settings::default();
        let frames = run(6, |minute| {
            let airmass = 0.08f64.mul_add(f64::from(u8::try_from(minute).unwrap()), 1.0);
            let dimmed = 10f64.powf(-0.4 * 0.15 * (airmass - 1.0));
            Frame {
                airmass: Some(airmass),
                ..with_flux(frame(minute), dimmed)
            }
        });
        for clear in of_run(&seen(&frames), &settings) {
            let transparency = clear.unwrap().transparency;
            assert!((transparency - 1.0).abs() < 1e-12, "{transparency}");
        }
        // Uncorrected, the last frame reads what the air took between the
        // clear level's airmass of 1.08 and its own of 1.4.
        let uncorrected = Settings {
            extinction: Extinction::try_from(0.0).unwrap(),
            ..settings
        };
        let last = of_run(&seen(&frames), &uncorrected).pop().unwrap().unwrap();
        let taken = 10f64.powf(-0.4 * 0.15 * (1.4 - 1.08));
        assert!(
            (last.transparency - taken).abs() < 1e-12,
            "{}",
            last.transparency
        );
    }

    #[test]
    fn a_frame_is_held_against_the_frames_within_half_an_airmass() {
        // Five frames high in the sky and five low, the low ones through
        // cloud that halves their flux: each five is its own clear level.
        let frames = run(10, |minute| {
            let (airmass, relative_flux) = if minute < 5 { (1.0, 1.0) } else { (1.6, 0.5) };
            Frame {
                airmass: Some(airmass),
                ..with_flux(frame(minute), relative_flux)
            }
        });
        let read = read(&frames);
        assert_eq!(read.get(..5).unwrap(), [Ok(1.0); 5]);
        assert_eq!(read.get(5..).unwrap(), [Ok(1.0); 5]);
    }

    #[test]
    fn fewer_than_five_frames_have_no_clear_level() {
        let frames = run(4, frame);
        assert_eq!(read(&frames), [Err(NoTransparency::ShortRun); 4]);
    }

    #[test]
    fn a_new_selection_of_guide_stars_begins_a_new_group() {
        // Five frames on one selection and three on the next.
        let frames = run(8, |minute| Frame {
            guide_flux: Some(flux(1.0, if minute < 5 { 1 } else { 2 })),
            ..frame(minute)
        });
        let read = read(&frames);
        assert_eq!(read.get(..5).unwrap(), [Ok(1.0); 5]);
        assert_eq!(read.get(5..).unwrap(), [Err(NoTransparency::ShortRun); 3]);
    }

    #[test]
    fn a_selection_of_another_run_of_the_guider_is_another_selection() {
        let frames = run(8, |minute| {
            let mut guide = flux(1.0, 1);
            if minute >= 5 {
                guide.epoch = "epoch-2".to_owned();
            }
            Frame {
                guide_flux: Some(guide),
                ..frame(minute)
            }
        });
        assert_eq!(
            read(&frames).get(5..).unwrap(),
            [Err(NoTransparency::ShortRun); 3]
        );
    }

    /// `frame` with its field `arcsec` north of the run's.
    fn moved(frame: Frame, arcsec: f64) -> Frame {
        let solution = frame.solution.map(|centre| Solution {
            dec_degrees: centre.dec_degrees + arcsec / 3600.0,
            ..centre
        });
        Frame { solution, ..frame }
    }

    #[test]
    fn a_field_that_moves_begins_a_new_group() {
        // After a slip of 90″ the guider measures other stars at the
        // places of the ones it selected: half the flux, on a clear sky.
        let frames = run(12, |minute| {
            if minute < 6 {
                frame(minute)
            } else {
                moved(with_flux(frame(minute), 0.5), 90.0)
            }
        });
        assert_eq!(read(&frames), [Ok(1.0); 12]);
    }

    #[test]
    fn a_dither_keeps_the_group() {
        let frames = run(6, |minute| {
            let dither = 9.0 * f64::from(u8::try_from(minute % 2).unwrap());
            moved(frame(minute), dither)
        });
        assert_eq!(read(&frames), [Ok(1.0); 6]);
    }

    #[test]
    fn the_field_step_is_the_settings() {
        let frames = run(10, |minute| {
            moved(frame(minute), if minute < 5 { 0.0 } else { 45.0 })
        });
        let wide = Settings {
            field_step: FieldStep::try_from(60.0).unwrap(),
            ..Settings::default()
        };
        // One group of ten at 60″, two of five at the default of 30″;
        // either way each frame has its five.
        let dimmed: Vec<Frame> = frames
            .iter()
            .cloned()
            .map(|frame| {
                let is_moved = frame
                    .solution
                    .is_some_and(|centre| centre.dec_degrees > 36.455);
                with_flux(frame, if is_moved { 0.5 } else { 1.0 })
            })
            .collect();
        let at = |settings: &Settings| {
            let read = of_run(&seen(&dimmed), settings);
            read.into_iter()
                .map(|clear| clear.unwrap().transparency)
                .collect::<Vec<_>>()
        };
        assert_eq!(at(&Settings::default()), [1.0; 10]);
        assert_eq!(
            at(&wide),
            [1.0, 1.0, 1.0, 1.0, 1.0, 0.5, 0.5, 0.5, 0.5, 0.5]
        );
    }

    #[test]
    fn a_frame_without_a_solution_ends_the_group() {
        // A slip trails a frame, which has no solution, and the field is
        // back in its place after it with other stars under the guider:
        // 1.7 times the flux, on a clear sky before and after.
        let frames = run(11, |minute| match minute {
            0..=4 => frame(minute),
            5 => Frame {
                solution: None,
                ..frame(minute)
            },
            _ => with_flux(frame(minute), 1.7),
        });
        let read = read(&frames);
        assert_eq!(read.get(..5).unwrap(), [Ok(1.0); 5]);
        assert_eq!(read.get(5).copied(), Some(Err(NoTransparency::Unsolved)));
        assert_eq!(read.get(6..).unwrap(), [Ok(1.0); 5]);
    }

    #[test]
    fn the_frames_on_each_side_of_an_unsolved_one_are_held_apart() {
        let frames = run(6, |minute| {
            if minute == 2 {
                Frame {
                    solution: None,
                    ..frame(minute)
                }
            } else {
                frame(minute)
            }
        });
        // Two frames before it and three after it: neither side has five.
        let short = Err(NoTransparency::ShortRun);
        assert_eq!(
            read(&frames),
            [
                short,
                short,
                Err(NoTransparency::Unsolved),
                short,
                short,
                short
            ]
        );
    }

    #[test]
    fn a_frame_without_a_guide_flux_still_says_where_the_field_is() {
        // The guider loses its stars for the frame that a slip displaces,
        // and the field is back in its place after it with other stars
        // under the guider.
        let frames = run(11, |minute| match minute {
            0..=4 => frame(minute),
            5 => Frame {
                guide_flux: None,
                ..moved(frame(minute), 90.0)
            },
            _ => with_flux(frame(minute), 1.7),
        });
        let read = read(&frames);
        assert_eq!(read.get(..5).unwrap(), [Ok(1.0); 5]);
        assert_eq!(read.get(5).copied(), Some(Err(NoTransparency::NoGuideFlux)));
        assert_eq!(read.get(6..).unwrap(), [Ok(1.0); 5]);
    }

    #[test]
    fn a_frame_without_a_guide_flux_in_place_keeps_the_group() {
        let frames = run(6, |minute| {
            if minute == 2 {
                Frame {
                    guide_flux: None,
                    ..frame(minute)
                }
            } else {
                frame(minute)
            }
        });
        let read = read(&frames);
        assert_eq!(read.iter().filter(|clear| clear.is_ok()).count(), 5);
    }

    #[test]
    fn what_a_frame_lacks_is_named_in_order() {
        let bare = Frame {
            guide_flux: None,
            solution: None,
            airmass: None,
            ..frame(0)
        };
        let unsolved = Frame {
            solution: None,
            airmass: None,
            ..frame(1)
        };
        let unplaced = Frame {
            airmass: None,
            ..frame(2)
        };
        assert_eq!(
            read(&[bare, unsolved, unplaced]),
            [
                Err(NoTransparency::NoGuideFlux),
                Err(NoTransparency::Unsolved),
                Err(NoTransparency::NoAirmass),
            ]
        );
    }

    #[test]
    fn a_frame_is_worth_its_transparency_squared_over_its_background_ratio() {
        // Cloud takes a fifth of the light and lifts the background from
        // 100 to 125 ADU above the bias.
        let frames = run(6, |minute| {
            if minute == 2 {
                Frame {
                    background_adu: Some(625.0),
                    ..with_flux(frame(minute), 0.8)
                }
            } else {
                frame(minute)
            }
        });
        let read = of_run(&seen(&frames), &Settings::default());
        let cloudy = read.get(2).copied().unwrap().unwrap();
        assert!((cloudy.worth.unwrap() - 0.8 * 0.8 / 1.25).abs() < 1e-12);
        assert_eq!(read.first().copied().unwrap().unwrap().worth, Some(1.0));
    }

    #[test]
    fn a_background_under_the_clear_one_does_not_raise_the_worth() {
        let frames = run(6, |minute| Frame {
            background_adu: Some(if minute == 2 { 580.0 } else { 600.0 }),
            ..frame(minute)
        });
        let read = of_run(&seen(&frames), &Settings::default());
        assert_eq!(read.get(2).copied().unwrap().unwrap().worth, Some(1.0));
    }

    #[test]
    fn a_frame_without_a_bias_has_no_worth() {
        let frames = run(6, |minute| Frame {
            bias_adu: None,
            ..frame(minute)
        });
        let read = of_run(&seen(&frames), &Settings::default());
        let first = read.first().copied().unwrap().unwrap();
        assert_eq!(first.transparency, 1.0);
        assert_eq!(first.worth, None);
    }

    #[test]
    fn the_reasons_are_written_in_snake_case() {
        let written = |why: NoTransparency| serde_json::to_value(why).unwrap();
        assert_eq!(written(NoTransparency::NoGuideFlux), "no_guide_flux");
        assert_eq!(written(NoTransparency::Unsolved), "unsolved");
        assert_eq!(written(NoTransparency::NoAirmass), "no_airmass");
        assert_eq!(written(NoTransparency::ShortRun), "short_run");
    }
}
