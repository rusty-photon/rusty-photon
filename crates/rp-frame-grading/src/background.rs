//! A frame's background against the darker frames around it
//! (docs/crates/rp-frame-grading.md § The background).

use jiff::{SignedDuration, Timestamp};

use crate::frame::Seen;
use crate::stats::second_lowest;

/// How far from a frame, before and after, the frames lie that it is held
/// against.
const REACH: SignedDuration = SignedDuration::from_hours(2);

/// The least a background stands above the bias to be measured against:
/// below it the bias's own drift shows.
pub const LEAST_BACKGROUND_ADU: f64 = 3.0;

/// A frame's background above the bias, and when the frame was taken.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackgroundSample {
    /// When the exposure began.
    pub at: Timestamp,
    /// The background above the bias, in ADU.
    pub above_bias: f64,
}

impl BackgroundSample {
    /// Whether the background stands far enough above the bias.
    fn is_measured(&self) -> bool {
        self.above_bias.is_finite() && self.above_bias >= LEAST_BACKGROUND_ADU
    }
}

/// The background rise of each frame of a `run`, in the order given.
///
/// A rise is the frame's background above the bias over the second lowest
/// of the run's frames within two hours before it, or of those within two
/// hours after it, whichever is the higher. It is `None` for a frame with
/// fewer than two such frames on either side, and for one under
/// [`LEAST_BACKGROUND_ADU`], which is held against none either.
#[must_use]
pub fn rises(run: &[BackgroundSample]) -> Vec<Option<f64>> {
    run.iter().map(|sample| rise(sample, run)).collect()
}

/// The background rise of each frame of a `run`, in its order; `None`
/// for a frame without a background measured above its bias.
pub fn of_run(run: &[Seen<'_>]) -> Vec<Option<f64>> {
    let sample = |seen: &Seen<'_>| {
        Some(BackgroundSample {
            at: seen.frame.exposure_started_at,
            above_bias: seen.above_bias?,
        })
    };
    let samples: Vec<BackgroundSample> = run.iter().filter_map(sample).collect();
    let mut rises = rises(&samples).into_iter();
    let frames = run.iter();
    frames
        .map(|seen| seen.above_bias.and_then(|_| rises.next().flatten()))
        .collect()
}

/// The rise of `sample` among the frames of its `run`.
fn rise(sample: &BackgroundSample, run: &[BackgroundSample]) -> Option<f64> {
    if !sample.is_measured() {
        return None;
    }
    let near = |other: &&BackgroundSample| {
        other.is_measured() && other.at.duration_since(sample.at).abs() <= REACH
    };
    let darker = |is_on_side: fn(Timestamp, Timestamp) -> bool| {
        let side = run.iter().filter(near);
        let side = side.filter(|other| is_on_side(other.at, sample.at));
        second_lowest(side.map(|other| other.above_bias).collect())
    };
    let before = darker(|other, own| other < own)?;
    let after = darker(|other, own| other > own)?;
    Some(sample.above_bias / before.max(after))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// What a clear sky reads above the bias.
    const CLEAR: f64 = 100.0;

    /// A frame every `step` minutes, of what `above` says of its minute.
    fn run(step: usize, count: usize, above: impl Fn(f64) -> f64) -> Vec<BackgroundSample> {
        let dusk: Timestamp = "2026-12-31T02:00:00Z".parse().unwrap();
        (0_i32..)
            .step_by(step)
            .take(count)
            .map(|minutes| BackgroundSample {
                at: dusk
                    .checked_add(SignedDuration::from_mins(minutes.into()))
                    .unwrap(),
                above_bias: above(minutes.into()),
            })
            .collect()
    }

    /// The places of the frames whose rise is over `limit`.
    fn over(limit: f64, run: &[BackgroundSample]) -> Vec<usize> {
        let rises = rises(run).into_iter().enumerate();
        rises
            .filter(|(_, rise)| rise.is_some_and(|rise| rise > limit))
            .map(|(place, _)| place)
            .collect()
    }

    #[test]
    fn a_pass_of_cloud_stands_above_the_frames_around_it() {
        let sky = |minute: f64| {
            if (20.0..44.0).contains(&minute) {
                112.0
            } else {
                CLEAR
            }
        };
        let run = run(2, 32, sky);
        assert_eq!(over(1.06, &run), (10..22).collect::<Vec<_>>());
        assert_eq!(rises(&run).get(10).copied(), Some(Some(1.12)));
        assert_eq!(rises(&run).get(5).copied(), Some(Some(1.0)));
    }

    #[test]
    fn the_second_lowest_on_each_side_is_what_a_frame_is_held_against() {
        // One frame on each side reads too dark and raises no neighbour.
        let mut frames = run(2, 11, |_| CLEAR);
        frames.get_mut(1).unwrap().above_bias = 50.0;
        frames.get_mut(9).unwrap().above_bias = 50.0;
        assert_eq!(rises(&frames).get(5).copied(), Some(Some(1.0)));
    }

    #[test]
    fn a_clear_sky_that_only_brightens_or_fades_reads_no_rise() {
        assert_eq!(over(1.0, &run(5, 20, |minute| CLEAR + minute)), [0; 0]);
        assert_eq!(
            over(1.0, &run(5, 20, |minute| 2.0 * CLEAR - minute)),
            [0; 0]
        );
    }

    #[test]
    fn cloud_on_a_changing_sky_stands_above_both_sides() {
        let mut frames = run(5, 20, |minute| 0.2f64.mul_add(minute, CLEAR));
        frames.get_mut(10).unwrap().above_bias = 1.1 * 110.0;
        assert_eq!(over(1.06, &frames), [10]);
    }

    #[test]
    fn a_frame_without_two_frames_on_each_side_has_no_rise() {
        let rises = rises(&run(3, 6, |_| CLEAR));
        assert_eq!(
            rises,
            [None, None, Some(1.0), Some(1.0), None, None],
            "the first two and the last two have one side too short"
        );
    }

    #[test]
    fn frames_more_than_two_hours_away_are_not_held_against() {
        // A frame an hour: the third has its two before it within reach,
        // and of those after it only two.
        let sparse = run(60, 5, |_| CLEAR);
        assert_eq!(rises(&sparse).get(2).copied(), Some(Some(1.0)));
        let sparser = run(61, 5, |_| CLEAR);
        assert_eq!(rises(&sparser).get(2).copied(), Some(None));
    }

    #[test]
    fn a_background_under_3_adu_above_the_bias_is_left_out_on_both_sides() {
        let mut frames = run(2, 7, |_| CLEAR);
        frames.get_mut(3).unwrap().above_bias = 2.9;
        let rises = rises(&frames);
        assert_eq!(rises.get(3).copied(), Some(None), "not measured itself");
        // The fifth frame has three before it that are measured, the
        // unmeasured one not among them.
        assert_eq!(rises.get(4).copied(), Some(Some(1.0)));
        // The third has only two measured frames before it and three after.
        assert_eq!(rises.get(2).copied(), Some(Some(1.0)));
    }

    #[test]
    fn frames_given_out_of_order_are_placed_by_their_times() {
        let mut frames = run(2, 9, |minute| if minute == 8.0 { 120.0 } else { CLEAR });
        frames.reverse();
        assert_eq!(rises(&frames).get(4).copied(), Some(Some(1.2)));
    }
}
