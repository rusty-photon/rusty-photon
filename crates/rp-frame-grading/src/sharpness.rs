//! A frame's HFR against the frames around it
//! (docs/crates/rp-frame-grading.md § The sharpness).

use crate::frame::Seen;
use crate::stats::median;

/// The frames before a frame, and those after it, that it is held
/// against: 25 with itself.
const REACH: usize = 12;

/// The frames, itself among them, a frame needs to be held against.
const LEAST_FRAMES: usize = 3;

/// The share of a frame's star count a frame around it has to show to
/// count: thick cloud halves the HFR and leaves few stars.
const LEAST_STARS: f64 = 0.5;

/// The HFR ratio of each frame of a `run`, in its order.
pub fn hfr_ratios(run: &[Seen<'_>]) -> Vec<Option<f64>> {
    let ratios = run.iter().enumerate();
    ratios
        .map(|(place, seen)| hfr_ratio(place, seen, run))
        .collect()
}

/// The HFR of the frame at `place` over the median of the frames around
/// it that show at least half as many stars as it does.
fn hfr_ratio(place: usize, seen: &Seen<'_>, run: &[Seen<'_>]) -> Option<f64> {
    let (hfr, stars) = (seen.hfr?, f64::from(seen.stars?));
    let first = place.saturating_sub(REACH);
    let count = place
        .saturating_add(REACH)
        .saturating_add(1)
        .saturating_sub(first);
    let around = run.iter().skip(first).take(count);
    let sharp: Vec<f64> = around
        .filter_map(|other| {
            let shows_enough = f64::from(other.stars?) >= LEAST_STARS * stars;
            other.hfr.filter(|_| shows_enough)
        })
        .collect();
    let around = (sharp.len() >= LEAST_FRAMES)
        .then(|| median(sharp))
        .flatten()?;
    Some(hfr / around)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::frame::tests::{frame, seen};
    use crate::frame::Frame;

    /// A run of `count` frames, a minute apart, as `of` makes each.
    fn run(count: i32, of: impl Fn(i32) -> Frame) -> Vec<Frame> {
        (0..count).map(of).collect()
    }

    #[test]
    fn a_trailed_frame_stands_above_the_sharp_ones_around_it() {
        let frames = run(9, |minute| Frame {
            hfr: Some(if minute == 4 { 25.0 } else { 2.5 }),
            ..frame(minute.into())
        });
        let ratios = hfr_ratios(&seen(&frames));
        assert_eq!(ratios.get(4).copied(), Some(Some(10.0)));
        assert_eq!(ratios.get(3).copied(), Some(Some(1.0)));
    }

    #[test]
    fn a_frame_is_held_against_twelve_frames_on_each_side() {
        // An HFR that grows by a pixel a frame, from 1 px: the median of
        // the frames around a frame is the HFR in their middle.
        let frames = run(40, |minute| Frame {
            hfr: Some(1.0 + f64::from(minute)),
            ..frame(minute.into())
        });
        let ratios = hfr_ratios(&seen(&frames));
        // The first frame has itself and the twelve after it: 1 to 13 px.
        assert_eq!(ratios.first().copied(), Some(Some(1.0 / 7.0)));
        // A frame in the middle has twelve on each side.
        assert_eq!(ratios.get(20).copied(), Some(Some(1.0)));
        // The last has the twelve before it and itself: 28 to 40 px.
        assert_eq!(ratios.get(39).copied(), Some(Some(40.0 / 34.0)));
    }

    #[test]
    fn frames_with_few_stars_do_not_set_a_clear_frames_median() {
        // Thick cloud: half the HFR and a tenth of the stars.
        let frames = run(9, |minute| {
            if minute == 4 {
                frame(minute.into())
            } else {
                Frame {
                    hfr: Some(1.2),
                    star_count: Some(2_000),
                    ..frame(minute.into())
                }
            }
        });
        let ratios = hfr_ratios(&seen(&frames));
        assert_eq!(
            ratios.get(4).copied(),
            Some(None),
            "the one clear frame has no frame to be held against"
        );
        // A cloudy frame is held against the others, the clear one among
        // them: it shows more than half as many stars.
        assert_eq!(ratios.get(3).copied(), Some(Some(1.0)));
    }

    #[test]
    fn a_frame_with_half_as_many_stars_counts() {
        let frames = run(3, |minute| Frame {
            star_count: Some(if minute == 1 { 20_000 } else { 10_000 }),
            hfr: Some(if minute == 1 { 3.0 } else { 2.0 }),
            ..frame(minute.into())
        });
        assert_eq!(hfr_ratios(&seen(&frames)).get(1).copied(), Some(Some(1.5)));
    }

    #[test]
    fn fewer_than_three_frames_give_no_ratio() {
        let frames = run(2, |minute| frame(minute.into()));
        assert_eq!(hfr_ratios(&seen(&frames)), [None, None]);
    }

    #[test]
    fn a_frame_without_an_hfr_or_a_star_count_has_no_ratio_and_sets_none() {
        let frames = run(5, |minute| match minute {
            1 => Frame {
                hfr: None,
                ..frame(minute.into())
            },
            2 => Frame {
                star_count: None,
                hfr: Some(9.0),
                ..frame(minute.into())
            },
            _ => frame(minute.into()),
        });
        let ratios = hfr_ratios(&seen(&frames));
        assert_eq!(ratios.get(1).copied(), Some(None));
        assert_eq!(ratios.get(2).copied(), Some(None));
        assert_eq!(ratios.first().copied(), Some(Some(1.0)));
    }
}
