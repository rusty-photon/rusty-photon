//! Sigma-clipped background statistics.
//!
//! Iteratively rejects pixels more than `k * stddev` from the running mean
//! until the surviving pixel set stops shrinking (or `max_iters` runs out).
//! The final mean and stddev are robust against bright stars and hot pixels.
//! A frame whose pixels all hold values from 0 to 65,535 — every `u16`
//! frame, and an `i32` frame read from a 16-bit FITS file — is clipped over
//! a histogram of those values, a quarter of a megabyte whatever the
//! frame's size; its mean, median and surviving count are those of the
//! pixels themselves, and its stddev differs from theirs only by rounding.
//! Any other set of values is clipped as values, its median taken with
//! `select_nth_unstable`.
//!
//! Used by `measure_basic`, `measure_stars`, `compute_snr`, the aperture
//! annulus, the `estimate_background` tool and the guider's frame
//! measurement. See
//! `docs/services/rp.md` (`measure_basic` Contract, algorithm step 2,
//! and `estimate_background` Contract).

use std::ops::RangeInclusive;

use ndarray::ArrayView2;

use super::pixel::Pixel;

/// The last value a histogram bin counts: a `u16`'s largest.
const LAST_U16_BIN: usize = 65_535;

/// Result of a sigma-clipped statistics pass.
#[derive(Debug, Clone, Copy)]
pub struct BackgroundStats {
    pub mean: f64,
    pub stddev: f64,
    pub median: f64,
    pub n_pixels: u64,
}

/// Iterative sigma-clip with caller-controlled `k` and iteration cap.
///
/// Returns `None` if the input view is empty or all pixels are clipped away.
#[must_use]
pub fn sigma_clipped_stats<T: Pixel>(
    view: &ArrayView2<T>,
    k: f64,
    max_iters: usize,
) -> Option<BackgroundStats> {
    Histogram::of(view).map_or_else(
        || sigma_clipped_values(view.iter().map(|p| p.to_f64()).collect(), k, max_iters),
        |histogram| histogram.sigma_clipped(k, max_iters),
    )
}

/// [`sigma_clipped_stats`] over a set of pixel values rather than a
/// view: the annulus around a star's aperture is not rectangular.
///
/// Returns `None` if `values` is empty or all of them are clipped away.
#[must_use]
pub fn sigma_clipped_values(
    mut values: Vec<f64>,
    k: f64,
    max_iters: usize,
) -> Option<BackgroundStats> {
    let (mean, stddev) = clip(&mut values, k, max_iters)?;
    let median = median_of(&mut values);
    Some(BackgroundStats {
        mean,
        stddev,
        median,
        n_pixels: u64::try_from(values.len()).unwrap_or(u64::MAX),
    })
}

/// The mean of [`sigma_clipped_values`], clipping `values` in place and
/// taking no median: for a caller that clips many sets and reuses one
/// buffer for them.
///
/// Returns `None` if `values` is empty or all of them are clipped away.
pub fn sigma_clipped_mean(values: &mut Vec<f64>, k: f64, max_iters: usize) -> Option<f64> {
    clip(values, k, max_iters).map(|(mean, _)| mean)
}

/// Clip `values` in place, `k` stddevs either side of their mean, until
/// they stop shrinking or `max_iters` passes have run, and return the
/// mean and the stddev of what survives. `None` once nothing does.
fn clip(values: &mut Vec<f64>, k: f64, max_iters: usize) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }

    let (mut mean, mut stddev) = mean_and_stddev(values);

    for _ in 0..max_iters {
        let before = values.len();
        let (lo, hi) = clip_bounds(mean, stddev, k);
        values.retain(|&v| v >= lo && v <= hi);
        if values.is_empty() {
            return None;
        }
        let (m, s) = mean_and_stddev(values);
        mean = m;
        stddev = s;
        if values.len() == before {
            break;
        }
    }
    Some((mean, stddev))
}

/// The values a clipping pass keeps: from `mean − k·stddev` to
/// `mean + k·stddev`, both included.
#[expect(
    clippy::suboptimal_flops,
    reason = "mean ± k·stddev is the sigma-clip bound in its plain shape; fusing hides it for no observable gain"
)]
fn clip_bounds(mean: f64, stddev: f64, k: f64) -> (f64, f64) {
    (mean - k * stddev, mean + k * stddev)
}

/// How many pixels of a frame hold each value from 0 to 65,535.
struct Histogram {
    counts: Vec<u32>,
}

impl Histogram {
    /// The histogram of `view`; `None` when a pixel has no bin
    /// ([`Pixel::histogram_bin`]), or when more pixels hold one value
    /// than a bin counts.
    fn of<T: Pixel>(view: &ArrayView2<T>) -> Option<Self> {
        let mut counts = vec![0_u32; LAST_U16_BIN.saturating_add(1)];
        for pixel in view {
            let slot = counts.get_mut(pixel.histogram_bin()?)?;
            *slot = slot.checked_add(1)?;
        }
        Some(Self { counts })
    }

    /// The value and the count of each bin in `bins`, both as `f64`.
    fn bins(&self, bins: RangeInclusive<usize>) -> impl Iterator<Item = (f64, f64)> + '_ {
        let first = *bins.start();
        self.counts
            .get(bins)
            .unwrap_or_default()
            .iter()
            .zip(first..)
            .filter_map(|(&count, bin)| Some((bin_value(bin)?, f64::from(count))))
    }

    /// The count, the mean and the stddev of the pixels in `bins`, as
    /// `mean_and_stddev` computes them over the pixels themselves: the
    /// sum of integer values is exact either way, and so is the mean.
    /// `None` when no pixel is in them.
    fn moments(&self, bins: RangeInclusive<usize>) -> Option<(u64, f64, f64)> {
        let count: u64 = self
            .counts
            .get(bins.clone())
            .unwrap_or_default()
            .iter()
            .map(|&c| u64::from(c))
            .sum();
        if count == 0 {
            return None;
        }
        let (n, sum) = self
            .bins(bins.clone())
            .fold((0.0, 0.0), |(n, sum), (value, c)| {
                (n + c, c.mul_add(value, sum))
            });
        let mean = sum / n;
        let squares = self.bins(bins).fold(0.0, |squares, (value, c)| {
            let d = value - mean;
            c.mul_add(d * d, squares)
        });
        Some((count, mean, (squares / n).sqrt()))
    }

    /// [`sigma_clipped_values`] over the frame's pixels: the same
    /// passes, each keeping the bins whose value lies within the bounds,
    /// and the median the value at the middle rank of what survives.
    fn sigma_clipped(&self, k: f64, max_iters: usize) -> Option<BackgroundStats> {
        let mut kept = 0..=LAST_U16_BIN;
        let (mut count, mut mean, mut stddev) = self.moments(kept.clone())?;
        for _ in 0..max_iters {
            let before = count;
            let (lo, hi) = clip_bounds(mean, stddev, k);
            let inside = |bin: &usize| bin_value(*bin).is_some_and(|v| v >= lo && v <= hi);
            let first = kept.clone().find(inside)?;
            let last = kept.clone().rev().find(inside).unwrap_or(first);
            kept = first..=last;
            (count, mean, stddev) = self.moments(kept.clone())?;
            if count == before {
                break;
            }
        }
        let middle = count / 2;
        let upper = self.value_at_rank(kept.clone(), middle)?;
        let median = if count % 2 == 1 {
            upper
        } else {
            f64::midpoint(self.value_at_rank(kept, middle.checked_sub(1)?)?, upper)
        };
        Some(BackgroundStats {
            mean,
            stddev,
            median,
            n_pixels: count,
        })
    }

    /// The value of the pixel at 0-based `rank` in value order among the
    /// pixels in `bins`.
    fn value_at_rank(&self, bins: RangeInclusive<usize>, rank: u64) -> Option<f64> {
        let first = *bins.start();
        let mut below = 0_u64;
        for (&c, bin) in self
            .counts
            .get(bins)
            .unwrap_or_default()
            .iter()
            .zip(first..)
        {
            below = below.saturating_add(u64::from(c));
            if below > rank {
                return bin_value(bin);
            }
        }
        None
    }
}

/// The value a histogram bin counts.
fn bin_value(bin: usize) -> Option<f64> {
    u16::try_from(bin).ok().map(f64::from)
}

/// Convenience: `k = 3.0`, `max_iters = 5`.
#[must_use]
pub fn estimate_background<T: Pixel>(view: &ArrayView2<T>) -> Option<BackgroundStats> {
    sigma_clipped_stats(view, 3.0, 5)
}

fn mean_and_stddev(values: &[f64]) -> (f64, f64) {
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "pixel counts are exact below 2^53 in f64 and no total usize-to-f64 spelling exists"
    )]
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    let variance = values
        .iter()
        .map(|v| {
            let d = v - mean;
            d * d
        })
        .sum::<f64>()
        / n;
    (mean, variance.sqrt())
}

fn median_of(values: &mut [f64]) -> f64 {
    let n = values.len();
    if n == 0 {
        // Callers guarantee non-empty; NaN poisons the stats
        // conspicuously instead of panicking in select_nth_unstable_by.
        return f64::NAN;
    }
    let mid = n / 2;
    values.select_nth_unstable_by(mid, |a, b| {
        a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
    });
    // In bounds: `mid < n` for the non-empty slice checked above.
    let upper = values.get(mid).copied().unwrap_or(f64::NAN);
    if n % 2 == 1 {
        upper
    } else {
        let lower = values
            .get(..mid)
            .unwrap_or_default()
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        f64::midpoint(lower, upper)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use ndarray::Array2;

    #[test]
    fn constant_image_stats_are_exact() {
        let arr: Array2<u16> = Array2::from_elem((100, 100), 1000);
        let stats = estimate_background(&arr.view()).unwrap();
        assert_eq!(stats.mean, 1000.0);
        assert_eq!(stats.stddev, 0.0);
        assert_eq!(stats.median, 1000.0);
        assert_eq!(stats.n_pixels, 10_000);
    }

    #[test]
    fn rejects_bright_outliers() {
        let mut arr: Array2<u16> = Array2::from_elem((100, 100), 100);
        arr[[0, 0]] = 60_000;
        arr[[1, 1]] = 60_000;
        arr[[2, 2]] = 60_000;
        arr[[3, 3]] = 60_000;
        arr[[4, 4]] = 60_000;
        let stats = estimate_background(&arr.view()).unwrap();
        assert!(
            (stats.mean - 100.0).abs() < 1e-9,
            "outliers should be clipped, got mean = {}",
            stats.mean
        );
        assert_eq!(stats.median, 100.0);
        assert!(stats.n_pixels < 10_000);
        assert!(stats.n_pixels >= 9_995);
    }

    #[test]
    fn empty_view_returns_none() {
        let arr: Array2<u16> = Array2::zeros((0, 0));
        assert!(estimate_background(&arr.view()).is_none());
    }

    #[test]
    fn known_gaussian_recovers_mean_and_stddev() {
        // Deterministic noise: write a fixed pattern of values that has a known
        // mean and stddev so the test is reproducible without an RNG dependency.
        // Use two-point distribution at mean ± stddev — gives mean=mu, stddev=sigma exactly.
        let mu = 1000.0_f64;
        let sigma = 10.0_f64;
        let mut data: Vec<u16> = Vec::with_capacity(10_000);
        for i in 0..10_000_u32 {
            let v = if i % 2 == 0 { mu - sigma } else { mu + sigma };
            data.push(v as u16);
        }
        let arr = Array2::from_shape_vec((100, 100), data).unwrap();
        let stats = estimate_background(&arr.view()).unwrap();
        assert!((stats.mean - mu).abs() < 0.5, "mean = {}", stats.mean);
        assert!(
            (stats.stddev - sigma).abs() < 0.5,
            "stddev = {}",
            stats.stddev
        );
    }

    #[test]
    fn median_of_constant_set() {
        let arr: Array2<u16> = Array2::from_elem((10, 10), 42);
        let stats = estimate_background(&arr.view()).unwrap();
        assert_eq!(stats.median, 42.0);
    }

    #[test]
    fn i32_pixels_round_trip() {
        let arr: Array2<i32> = Array2::from_elem((20, 20), 100_000);
        let stats = estimate_background(&arr.view()).unwrap();
        assert_eq!(stats.mean, 100_000.0);
        assert_eq!(stats.stddev, 0.0);
        assert_eq!(stats.median, 100_000.0);
    }

    #[test]
    fn caller_controlled_k_tightens_clip() {
        // Two-bin distribution with one extreme → tighter k should reject it,
        // looser k should keep it.
        let mut arr: Array2<u16> = Array2::from_elem((10, 10), 100);
        arr[[0, 0]] = 200;
        let tight = sigma_clipped_stats(&arr.view(), 1.0, 5).unwrap();
        let loose = sigma_clipped_stats(&arr.view(), 100.0, 5).unwrap();
        assert!(tight.n_pixels < loose.n_pixels);
        assert_eq!(loose.n_pixels, 100);
    }

    /// A frame of `rows × cols` pixels around 1000 ADU with noise, a few
    /// bright stars and hot pixels, from a fixed seed.
    fn noisy(rows: usize, cols: usize, seed: u64) -> Array2<u16> {
        let mut state = seed;
        let mut next = move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            state >> 33
        };
        Array2::from_shape_fn((rows, cols), |_| match next() % 1000 {
            0 => 60_000,
            1..=20 => 3_000 + (next() % 20_000) as u16,
            _ => 960 + (next() % 81) as u16,
        })
    }

    /// The statistics of `view` clipped as the values of its pixels.
    fn as_values<T: Pixel>(
        view: &ArrayView2<T>,
        k: f64,
        max_iters: usize,
    ) -> Option<BackgroundStats> {
        sigma_clipped_values(view.iter().map(|p| p.to_f64()).collect(), k, max_iters)
    }

    fn assert_same_clip(histogram: BackgroundStats, values: BackgroundStats) {
        assert_eq!(histogram.mean, values.mean);
        assert_eq!(histogram.median, values.median);
        assert_eq!(histogram.n_pixels, values.n_pixels);
        let difference = (histogram.stddev - values.stddev).abs() / values.stddev;
        assert!(
            difference < 1e-9,
            "stddev {} against {}",
            histogram.stddev,
            values.stddev
        );
    }

    #[test]
    fn a_u16_frame_clips_over_its_histogram_as_over_its_values() {
        // Odd and even surviving counts, and a clip that stops early.
        for (rows, cols, seed, k, max_iters) in [
            (101, 103, 1, 3.0, 5),
            (128, 64, 2, 3.0, 5),
            (37, 41, 3, 2.0, 10),
            (64, 64, 4, 3.0, 1),
        ] {
            let frame = noisy(rows, cols, seed);
            let histogram = sigma_clipped_stats(&frame.view(), k, max_iters).unwrap();
            let values = as_values(&frame.view(), k, max_iters).unwrap();
            assert_same_clip(histogram, values);
        }
    }

    #[test]
    fn the_median_of_distinct_values_is_their_middle_one_or_two() {
        // No value repeats, so the median rests on the rank alone.
        let odd = Array2::from_shape_vec((1, 101), (1000_u16..1101).collect()).unwrap();
        let stats = sigma_clipped_stats(&odd.view(), 3.0, 5).unwrap();
        assert_eq!(stats.median, 1050.0);
        assert_same_clip(stats, as_values(&odd.view(), 3.0, 5).unwrap());
        let even = Array2::from_shape_vec((1, 100), (1000_u16..1100).collect()).unwrap();
        let stats = sigma_clipped_stats(&even.view(), 3.0, 5).unwrap();
        assert_eq!(stats.median, 1049.5);
        assert_same_clip(stats, as_values(&even.view(), 3.0, 5).unwrap());
    }

    #[test]
    fn an_i32_frame_within_the_u16_range_clips_over_its_histogram() {
        let frame = noisy(90, 70, 5).mapv(i32::from);
        assert!(Histogram::of(&frame.view()).is_some());
        let histogram = sigma_clipped_stats(&frame.view(), 3.0, 5).unwrap();
        assert_same_clip(histogram, as_values(&frame.view(), 3.0, 5).unwrap());
    }

    #[test]
    fn an_i32_frame_beyond_the_u16_range_clips_over_its_values() {
        let mut frame = noisy(90, 70, 6).mapv(i32::from);
        frame[(3, 4)] = -5;
        frame[(10, 20)] = 100_000;
        assert!(Histogram::of(&frame.view()).is_none());
        let stats = sigma_clipped_stats(&frame.view(), 3.0, 5).unwrap();
        let values = as_values(&frame.view(), 3.0, 5).unwrap();
        assert_eq!(stats.mean, values.mean);
        assert_eq!(stats.stddev, values.stddev);
        assert_eq!(stats.median, values.median);
        assert_eq!(stats.n_pixels, values.n_pixels);
    }

    #[test]
    fn a_frame_clipped_to_nothing_has_no_statistics_either_way() {
        // Two values, and a clip so tight that their mean keeps neither.
        let frame = Array2::from_shape_vec((1, 2), vec![1000_u16, 1002]).unwrap();
        assert!(sigma_clipped_stats(&frame.view(), 0.5, 5).is_none());
        assert!(as_values(&frame.view(), 0.5, 5).is_none());
    }

    #[test]
    fn the_clipped_mean_is_the_mean_of_the_clipped_values() {
        let values: Vec<f64> = noisy(30, 30, 7).iter().map(|&p| f64::from(p)).collect();
        let mut buffer = values.clone();
        let mean = sigma_clipped_mean(&mut buffer, 3.0, 5).unwrap();
        assert_eq!(mean, sigma_clipped_values(values, 3.0, 5).unwrap().mean);
        assert!(sigma_clipped_mean(&mut Vec::new(), 3.0, 5).is_none());
    }
}
