//! What a frame's pixels say.
//!
//! The level and the spread of a frame, and the variance between the two
//! frames of a pair, over a central square and clipped against outliers
//! (docs/services/exposure-model.md § The measurement).

use ndarray::{s, Array2};

use crate::error::{ExposureModelError, Result};

/// The side of the central square, at most.
const SQUARE_PX: usize = 1024;

/// A pixel further than this many standard deviations from the median
/// does not count.
const CLIP_SIGMAS: f64 = 5.0;

/// The standard deviation of a normal distribution over its median
/// absolute deviation.
const SIGMA_PER_MAD: f64 = 1.4826;

/// The smallest standard deviation the clip works with, in steps of the
/// pixels' values. A quiet frame's median absolute deviation is 0 when
/// more than half its pixels are at one value.
const SIGMA_FLOOR_STEPS: f64 = 1.0;

/// The pixels off the median that tell the step, as a share of all: fewer
/// are hot pixels, which a clip leaves out.
const STEP_SHARE: f64 = 0.001;

/// The clip has settled long before this many passes.
const MAX_PASSES: usize = 10;

/// The central square of a frame, up to 1024 pixels a side.
#[must_use]
pub fn central_square(frame: &Array2<i32>) -> Array2<i32> {
    let (height, width) = frame.dim();
    let side = height.min(width).min(SQUARE_PX);
    let top = height.saturating_sub(side) / 2;
    let left = width.saturating_sub(side) / 2;
    frame
        .slice(s![
            top..top.saturating_add(side),
            left..left.saturating_add(side)
        ])
        .to_owned()
}

/// A distribution's mean and variance, its outliers left out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clipped {
    pub mean: f64,
    pub variance: f64,
}

/// The level and the spread of a frame's pixels.
///
/// # Errors
///
/// [`ExposureModelError::Workflow`] for a frame without pixels.
pub fn frame_statistics(frame: &Array2<i32>) -> Result<Clipped> {
    clipped(frame.iter().copied().map(f64::from).collect())
        .ok_or_else(|| ExposureModelError::Workflow("the frame has no pixels".to_owned()))
}

/// The share of a frame's pixels that read 0 ADU, where a camera cuts off
/// what lies below. Every pixel counts, the ones the clip leaves out too.
#[must_use]
pub fn share_at_zero(frame: &Array2<i32>) -> f64 {
    let (mut count, mut at_zero) = (0.0, 0.0);
    for pixel in frame {
        count += 1.0;
        if *pixel <= 0 {
            at_zero += 1.0;
        }
    }
    at_zero / count
}

/// Half the variance of the difference of two frames: the noise of one of
/// them without what both have in common.
///
/// # Errors
///
/// [`ExposureModelError::Workflow`] for frames that are not of one size.
pub fn pair_variance(first: &Array2<i32>, second: &Array2<i32>) -> Result<f64> {
    if first.dim() != second.dim() {
        return Err(ExposureModelError::Workflow(format!(
            "the two frames of a pair differ in size: {:?} and {:?}",
            first.dim(),
            second.dim()
        )));
    }
    let differences = first
        .iter()
        .zip(second.iter())
        .map(|(a, b)| f64::from(*a) - f64::from(*b))
        .collect();
    clipped(differences)
        .map(|difference| difference.variance / 2.0)
        .ok_or_else(|| ExposureModelError::Workflow("the frame has no pixels".to_owned()))
}

/// The median, `None` without values. Reorders them.
fn median(values: &mut [f64]) -> Option<f64> {
    let middle = values.len() / 2;
    if middle >= values.len() {
        return None;
    }
    let (_, median, _) = values.select_nth_unstable_by(middle, f64::total_cmp);
    Some(*median)
}

/// The step between the values of a frame most of whose pixels are at one:
/// the median of the `deviations` that are not 0. A driver that shifts 12
/// bits into 16 delivers steps of 16. 1 when too few pixels deviate to
/// tell.
fn step(deviations: &[f64]) -> f64 {
    let (mut count, mut off) = (0.0, 0.0);
    let mut nonzero = Vec::new();
    for deviation in deviations {
        count += 1.0;
        if *deviation > 0.0 {
            off += 1.0;
            nonzero.push(*deviation);
        }
    }
    if off < STEP_SHARE * count {
        return 1.0;
    }
    median(&mut nonzero).unwrap_or(1.0)
}

/// The mean and variance of the values within [`CLIP_SIGMAS`] of the
/// median, starting from the median absolute deviation and repeated until
/// the spread settles.
fn clipped(mut values: Vec<f64>) -> Option<Clipped> {
    let centre = median(&mut values)?;
    let mut deviations: Vec<f64> = values.iter().map(|value| (value - centre).abs()).collect();
    let mut sigma = median(&mut deviations)? * SIGMA_PER_MAD;
    let floor = if sigma > 0.0 {
        SIGMA_FLOOR_STEPS
    } else {
        SIGMA_FLOOR_STEPS * step(&deviations)
    };
    let mut result = None;
    for _ in 0..MAX_PASSES {
        let limit = CLIP_SIGMAS * sigma.max(floor);
        let kept = moments(
            values
                .iter()
                .copied()
                .filter(|value| (value - centre).abs() <= limit),
        )?;
        let settled = result == Some(kept);
        sigma = kept.variance.sqrt();
        result = Some(kept);
        if settled {
            break;
        }
    }
    result
}

/// The mean and variance of `values`, `None` without any.
fn moments(values: impl Iterator<Item = f64>) -> Option<Clipped> {
    let mut count = 0.0_f64;
    let mut mean = 0.0_f64;
    let mut squares = 0.0_f64;
    for value in values {
        count += 1.0;
        let delta = value - mean;
        mean += delta / count;
        squares = delta.mul_add(value - mean, squares);
    }
    (count > 0.0).then_some(Clipped {
        mean,
        variance: squares / count,
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use num_traits::ToPrimitive as _;
    use rand::rngs::SmallRng;
    use rand::{RngExt as _, SeedableRng as _};

    use super::*;

    /// A frame of normally distributed pixels.
    fn noisy(side: usize, level: f64, sigma: f64, seed: u64) -> Array2<i32> {
        let mut rng = SmallRng::seed_from_u64(seed);
        Array2::from_shape_simple_fn((side, side), || {
            let radius = 1.0 - rng.random::<f64>();
            let turn = rng.random::<f64>() * std::f64::consts::TAU;
            (level + sigma * (-2.0 * radius.ln()).sqrt() * turn.cos())
                .round()
                .to_i32()
                .unwrap()
        })
    }

    fn assert_within(found: f64, expected: f64, fraction: f64) {
        assert!(
            (found - expected).abs() <= expected * fraction,
            "{found} is not within {fraction} of {expected}"
        );
    }

    #[test]
    fn the_central_square_is_centred_and_at_most_1024_a_side() {
        let mut frame = Array2::zeros((1100, 1300));
        frame[[550, 650]] = 7;
        let square = central_square(&frame);
        assert_eq!(square.dim(), (1024, 1024));
        assert_eq!(square[[512, 512]], 7);
        assert_eq!(central_square(&Array2::zeros((30, 40))).dim(), (30, 30));
    }

    #[test]
    fn a_frames_level_and_spread_are_its_distributions() {
        let found = frame_statistics(&noisy(512, 500.0, 12.0, 1)).unwrap();
        assert_within(found.mean, 500.0, 0.001);
        assert_within(found.variance, 144.0, 0.02);
    }

    #[test]
    fn hot_pixels_do_not_count() {
        let mut frame = noisy(256, 500.0, 12.0, 2);
        for x in 0..200 {
            frame[[3, x]] = 65_535;
        }
        let found = frame_statistics(&frame).unwrap();
        assert_within(found.mean, 500.0, 0.001);
        assert_within(found.variance, 144.0, 0.02);
    }

    /// Most pixels of a very quiet frame sit on one number, so their
    /// median absolute deviation is 0; the rest still count.
    #[test]
    fn a_frame_quieter_than_one_adu_keeps_its_spread() {
        let mut frame = Array2::from_elem((100, 100), 500);
        for x in 0..100 {
            for y in 0..10 {
                frame[[y, x]] = 501;
            }
        }
        let found = frame_statistics(&frame).unwrap();
        assert_within(found.variance, 0.09, 1e-9);
    }

    /// Twelve bits in a sixteen-bit container: every pixel is a multiple
    /// of 16, and most of a quiet frame's are one number.
    fn in_steps_of_16(side: usize, level: f64, sigma: f64, seed: u64) -> Array2<i32> {
        noisy(side, level, sigma, seed).mapv(|code| code << 4)
    }

    /// A quantized distribution's variance is its own and the step's.
    #[test]
    fn a_quiet_frame_in_steps_of_16_keeps_its_spread() {
        for sigma in [0.5_f64, 0.6, 0.9] {
            let expected = 256.0 * (sigma.mul_add(sigma, 1.0 / 12.0));
            let mut frame = in_steps_of_16(512, 30.0, sigma, 6);
            frame[[3, 3]] = 65_520;
            // One pixel off the steps does not make them smaller.
            frame[[4, 4]] = 481;
            let found = frame_statistics(&frame).unwrap();
            assert_within(found.mean, 480.0, 0.001);
            assert_within(found.variance, expected, 0.05);
            let pair = pair_variance(&frame, &in_steps_of_16(512, 30.0, sigma, 7)).unwrap();
            assert_within(pair, expected, 0.05);
        }
    }

    /// Hot pixels alone are no spread.
    #[test]
    fn hot_pixels_on_a_flat_frame_do_not_count() {
        let mut frame = Array2::from_elem((256, 256), 480);
        for x in 0..40 {
            frame[[3, x]] = 65_520;
        }
        assert_eq!(frame_statistics(&frame).unwrap().variance, 0.0);
    }

    #[test]
    fn the_share_at_zero_counts_the_pixels_the_clip_leaves_out() {
        let mut frame = noisy(100, 500.0, 12.0, 8);
        assert_eq!(share_at_zero(&frame), 0.0);
        frame.slice_mut(s![..2, ..]).fill(0);
        assert_eq!(share_at_zero(&frame), 0.02);
    }

    #[test]
    fn a_frame_without_pixels_is_refused() {
        frame_statistics(&Array2::zeros((0, 0))).unwrap_err();
        pair_variance(&Array2::zeros((0, 0)), &Array2::zeros((0, 0))).unwrap_err();
    }

    #[test]
    fn a_pairs_variance_leaves_out_what_both_frames_have_in_common() {
        let pattern = noisy(512, 0.0, 200.0, 3);
        let first = noisy(512, 5000.0, 30.0, 4) + &pattern;
        let second = noisy(512, 5000.0, 30.0, 5) + &pattern;
        assert_within(pair_variance(&first, &second).unwrap(), 900.0, 0.02);
    }

    #[test]
    fn a_pair_of_two_sizes_is_refused() {
        let err = pair_variance(&Array2::zeros((4, 4)), &Array2::zeros((4, 5))).unwrap_err();
        assert!(err.to_string().contains("differ in size"), "{err}");
    }
}
