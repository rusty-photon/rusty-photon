//! A frame's star count against the clear count of its kind
//! (docs/crates/rp-frame-grading.md § The star count).

use crate::frame::Seen;
use crate::stats::median;

/// The frames with a star count a night-run needs to give a median.
const LEAST_FRAMES: usize = 3;

/// The median star count of a night-run; `None` with fewer than three
/// frames that have one.
pub fn run_median(run: &[Seen<'_>]) -> Option<f64> {
    let counts: Vec<f64> = run
        .iter()
        .filter_map(|seen| seen.stars)
        .map(f64::from)
        .collect();
    (counts.len() >= LEAST_FRAMES)
        .then(|| median(counts))
        .flatten()
}

/// The clear count of a kind: the highest of its night-runs' medians. A
/// median of no stars is no reference.
pub fn clear_count(medians: impl IntoIterator<Item = f64>) -> Option<f64> {
    let medians = medians.into_iter().filter(|median| *median > 0.0);
    medians.reduce(f64::max)
}

/// The frame's star count over the `clear` count of its kind.
pub fn ratio(seen: &Seen<'_>, clear: Option<f64>) -> Option<f64> {
    Some(f64::from(seen.stars?) / clear?)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::frame::tests::{frame, seen};
    use crate::frame::Frame;

    /// A run whose frames show `counts` stars.
    fn run(counts: &[Option<u32>]) -> Vec<Frame> {
        let frames = (0..).zip(counts);
        frames
            .map(|(minute, count)| Frame {
                star_count: *count,
                ..frame(minute)
            })
            .collect()
    }

    #[test]
    fn a_runs_median_is_of_the_frames_that_have_a_count() {
        let frames = run(&[Some(10), None, Some(30), Some(20)]);
        assert_eq!(run_median(&seen(&frames)), Some(20.0));
    }

    #[test]
    fn a_run_with_two_counts_gives_no_median() {
        let frames = run(&[Some(10), None, Some(30)]);
        assert_eq!(run_median(&seen(&frames)), None);
    }

    #[test]
    fn the_clear_count_is_the_best_nights() {
        assert_eq!(clear_count([2_372.0, 25_988.0, 25_805.0]), Some(25_988.0));
        assert_eq!(clear_count([]), None);
        assert_eq!(clear_count([0.0]), None);
    }

    #[test]
    fn a_frame_reads_its_share_of_the_clear_count() {
        let frames = run(&[Some(5_000), None]);
        let seen = seen(&frames);
        assert_eq!(ratio(seen.first().unwrap(), Some(20_000.0)), Some(0.25));
        assert_eq!(ratio(seen.first().unwrap(), None), None);
        assert_eq!(ratio(seen.get(1).unwrap(), Some(20_000.0)), None);
    }
}
