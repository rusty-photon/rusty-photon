//! Star detection: hot-pixel suppression → smoothing → thresholding →
//! connected-components labelling → component filtering → centroiding →
//! half-flux-radius floor.
//!
//! Coordinate convention follows the rest of the imaging pipeline: the
//! frame is row-major, exactly as `capture` shapes the cache — ndarray's
//! first axis is "y" (rows, the image height / FITS `NAXIS2`), the second
//! axis is "x" (columns, the width / `NAXIS1`). `centroid_x` is the
//! flux-weighted mean of the column index; `centroid_y` of the row index.
//!
//! Saturated components are *not* rejected — they're flagged via
//! [`Star::saturated_pixel_count`] so downstream consumers (a focus
//! sweep, quality-screen tools) apply their own policy. See `docs/services/rp.md`
//! (`measure_basic` Contract, algorithm step 7) for the rationale.
//!
//! Connected-components is a hand-rolled 4-connectivity BFS over `Array2<bool>`
//! because `ndarray-ndimage` 0.6's `label` is 3D-only with a hard `assert!`
//! on a 3×3×3 structuring element.

use std::collections::VecDeque;

use ndarray::{Array2, ArrayView2};
use ndarray_ndimage::{gaussian_filter, BorderMode};
use tracing::debug;

use super::background::BackgroundStats;
use super::hfr::star_hfr;
use super::pixel::Pixel;

/// Smallest half-flux radius (px) a component may measure and still be
/// admitted as a star.
///
/// A component under it carries its flux in the one pixel under its
/// centroid: a hot pixel that suppression kept, beside a star's body or
/// where the sky changes within [`SKY_RING_PX`] of it, or a cosmic-ray
/// hit. A star measures under it when it is centred near a pixel's
/// centre and undersampled: FWHM under about 1.1 px, or about 1.3 px for
/// a faint star whose component is only its core and four neighbours. On
/// rig2's QHY600M frames, binned 1×, 98–100% of the detections it
/// removes are bright at the same sensor pixel in a frame taken on
/// another night.
pub const MIN_STAR_HFR: f64 = 0.25;

/// How far above the sky, in standard deviations of its noise, a
/// window's cells must be to count toward a star's body (capped at the
/// detection threshold): the frame's background, or the sky around a
/// pixel ([`suppress_hot_pixels`]); [`WINDOWS`] says how many make one.
/// Five of a full grid window's nine is its median, and the median of
/// nine background pixels scatters by about 0.4 σ, so a median 2 σ up is
/// signal, while a hot structure of up to four pixels leaves it in the
/// background's noise. A level at the threshold would also erase the
/// faint stars that have only one to four pixels above it.
const BODY_SIGMA: f64 = 2.0;

/// The 3×3 windows suppression tests for a star's body, as the spacing of
/// their cells in pixels and how many of the nine must be above the body
/// level: the pixel grid, and every second row and column, which on a raw
/// colour mosaic holds only the pixel's own colour. The second needs six:
/// with five, a hot pixel two pixels beyond a bright compact star's core
/// cross on that spacing completes a body with it and is kept. On rig2's
/// mono frames, six adds, drops or changes the measurement of about 0.4%
/// of the stars, five about 1%.
const WINDOWS: [(usize, usize); 2] = [(1, 5), (2, 6)];

/// How far from a pixel, along a row or a column, suppression reads the
/// sky around it: the 80 pixels of the square ring at that distance. The
/// ring lies beyond every cell of the windows that contain the pixel,
/// which reach 4 px, and beyond the core of a star a few pixels across,
/// whose light reaches too little of the ring to move its median.
const SKY_RING_PX: isize = 10;

/// The standard deviation of a Gaussian over the median absolute
/// deviation of its samples.
const MAD_TO_STDDEV: f64 = 1.4826;

/// A detected star.
#[derive(Debug, Clone)]
pub struct Star {
    /// Flux-weighted centroid along the second array axis ("x": columns,
    /// the image width).
    pub centroid_x: f64,
    /// Flux-weighted centroid along the first array axis ("y": rows, the
    /// image height).
    pub centroid_y: f64,
    /// Sum of background-subtracted, non-negative flux over the component.
    pub total_flux: f64,
    /// Maximum *raw* pixel value over the component (not background-subtracted).
    /// Useful for saturation awareness and as an FWHM-fit initial guess.
    pub peak: f64,
    /// Pixel coordinates `(row, column)` — `(y, x)` — belonging to this
    /// component, its hot pixels left out.
    pub pixels: Vec<(usize, usize)>,
    /// Inclusive bounding box `(min_x, min_y, max_x, max_y)` of the whole
    /// component, hot pixels included.
    pub bounding_box: (usize, usize, usize, usize),
    /// How many of `pixels` are at or above the frame's saturation level.
    /// Always `0` when `DetectionParams::saturation_level` is `None`.
    pub saturated_pixel_count: u32,
}

/// Configuration for [`detect_stars`].
///
/// `min_area` and `max_area` have no defaults at the tool boundary — they
/// encode pixel-scale assumptions the tool cannot make on the caller's
/// behalf. Construct directly; do not derive `Default`.
#[derive(Debug, Clone, Copy)]
pub struct DetectionParams {
    /// Detection threshold above sky in multiples of background stddev.
    pub threshold_sigma: f64,
    /// Gaussian smoothing kernel sigma (px). 1.0 is a reasonable default
    /// for noise suppression on most setups; the design doc pins it.
    pub smoothing_sigma: f64,
    /// Minimum component pixel area to admit as a star.
    pub min_area: usize,
    /// Maximum component pixel area to admit as a star.
    pub max_area: usize,
    /// The frame's saturation level ([`super::saturation::saturation_level`]).
    /// When `Some`, components with any pixel at or above it have their
    /// `saturated_pixel_count` reported. Saturation does *not* gate
    /// detection.
    pub saturation_level: Option<u32>,
}

/// What [`detect`] found in a frame.
#[derive(Debug, Clone, Default)]
pub struct Detection {
    /// The admitted stars in row-major scan order.
    pub stars: Vec<Star>,
    /// The hot pixels suppression replaced, in row-major order, which
    /// every measurement of the raw pixels leaves out.
    pub hot: Vec<(usize, usize)>,
}

/// Run the detection pipeline over `view` against `background`. Returns the
/// list of admitted stars in row-major scan order.
#[must_use]
pub fn detect_stars<T: Pixel>(
    view: &ArrayView2<T>,
    background: &BackgroundStats,
    params: &DetectionParams,
) -> Vec<Star> {
    detect(view, background, params).stars
}

/// [`detect_stars`], keeping the hot pixels it found for the
/// measurements that follow.
#[must_use]
pub fn detect<T: Pixel>(
    view: &ArrayView2<T>,
    background: &BackgroundStats,
    params: &DetectionParams,
) -> Detection {
    detect_with_defects(view, background, params, &[])
}

/// [`detect`], with the camera's known defects as hot pixels.
///
/// `defects`, in row-major order, are pixels known to be hot in every
/// frame, as a defect map made from dark frames holds them. Each is a hot
/// pixel whatever the light around it, replaced before smoothing, left
/// out of every measurement and counted toward no star's body
/// ([`suppress_hot_pixels`]).
#[must_use]
pub fn detect_with_defects<T: Pixel>(
    view: &ArrayView2<T>,
    background: &BackgroundStats,
    params: &DetectionParams,
    defects: &[(usize, usize)],
) -> Detection {
    let (rows, cols) = view.dim();
    if rows == 0 || cols == 0 {
        return Detection::default();
    }

    let frame = Sky::from(background);
    let (threshold, _) = frame.levels(params.threshold_sigma);

    // Clear hot pixels from a f64 copy of the input, then smooth it.
    let mut f64_data: Array2<f64> = view.mapv(super::pixel::Pixel::to_f64);
    let hot = suppress_hot_pixels(view, &mut f64_data, frame, params.threshold_sigma, defects);
    let smoothed = if params.smoothing_sigma > 0.0 && rows > 4 && cols > 4 {
        gaussian_filter(&f64_data, params.smoothing_sigma, 0, BorderMode::Reflect, 4)
    } else {
        f64_data
    };

    let mask = smoothed.mapv(|v| v > threshold);

    let components = connected_components_4(&mask.view());

    let mut rejected = Rejections::default();
    let stars: Vec<Star> = components
        .into_iter()
        .filter_map(|pixels| build_star(view, pixels, &hot, background.mean, params, &mut rejected))
        .collect();
    debug!(
        stars = stars.len(),
        ?rejected,
        "star detection admitted stars and rejected components"
    );
    Detection { stars, hot }
}

/// How many components [`build_star`] rejected, by reason.
#[derive(Debug, Default, PartialEq, Eq)]
struct Rejections {
    area: usize,
    border: usize,
    no_flux: usize,
    hfr_floor: usize,
}

/// A sky detection measures above: its level and its noise.
#[derive(Debug, Clone, Copy)]
struct Sky {
    level: f64,
    stddev: f64,
}

impl From<&BackgroundStats> for Sky {
    /// The frame's background.
    fn from(background: &BackgroundStats) -> Self {
        Self {
            level: background.mean,
            stddev: background.stddev,
        }
    }
}

impl Sky {
    /// The detection threshold `threshold_sigma` standard deviations above
    /// this sky, and the body level hot-pixel suppression tests windows
    /// against.
    #[expect(
        clippy::suboptimal_flops,
        reason = "level + k·stddev is the detection threshold in its textbook shape; fusing hides it for no observable gain"
    )]
    fn levels(self, threshold_sigma: f64) -> (f64, f64) {
        let threshold = self.level + threshold_sigma * self.stddev;
        (
            threshold,
            (self.level + BODY_SIGMA * self.stddev).min(threshold),
        )
    }
}

/// Replace, in `data`, every hot pixel of `view` with the median of the
/// pixels around it that are not hot, and return the hot pixels in
/// row-major order. A pixel is hot when it is above the detection
/// threshold, `threshold_sigma` standard deviations above `frame`, the
/// frame's background, and no star's body lies around it: none of the
/// 3×3 windows of [`WINDOWS`] that contain it holds enough cells above
/// the body level. That is judged twice, and either verdict makes the
/// pixel hot: against the frame's background, and against the sky around
/// the pixel ([`sky_around`], its noise at least the frame's), where the
/// pixel must also be above the threshold measured from that sky.
///
/// The frame's background describes the sky only where the frame is lit
/// evenly. Where a gradient, glow or the edge of a cover or a dome puts
/// the sky around a hot pixel above the frame's body level, every window
/// around the pixel holds a body against the frame's background, and the
/// sky around it does not. Only a pixel above the threshold from the sky
/// around it is judged against that sky: on a defocused star's annulus,
/// where the ring lies on the annulus, the annulus holds no body above
/// that sky, but its pixels are not above that threshold either.
///
/// Smoothing first would spread a hot pixel into a blob several pixels
/// wide that passes the area filter. A structure of up to four bright
/// pixels holds no body on the pixel grid, and one that fits in 2×2 puts
/// one pixel in a window on every second row and column, so single hot
/// pixels, pairs and 2×2 clusters go, whatever the light elsewhere in the
/// frame. So does a star with only one to four pixels above the body
/// level: a faint one, or a bright one
/// undersampled to a FWHM under about 1 px and centred near a pixel
/// corner. A star with at least five of them in one grid window, or six
/// in one on every second row and column, keeps every pixel: a window
/// around its core holds its body, and so does a window around the core
/// side of every pixel of its profile. The same holds for the edge of any
/// extended shape whose pixels above the body level are at least two
/// pixels wide. A line of them one pixel wide, one per column or one per
/// row at any angle, puts at most three in any window and goes, as a hot
/// line does. A faint, thin trail at a slant is wider than that near its
/// steps from one row or column to the next, where windows can hold a
/// body, so it keeps some pixels there and loses the rest. On a
/// raw colour mosaic no grid window holds more than four red or four
/// blue pixels, so a star seen in one of those colours only, as through
/// a narrowband filter, is kept by the windows on every second row and
/// column, which hold only its colour; that sees the star at half the
/// resolution, so the undersampling limit doubles.
///
/// A pixel of `defects`, the camera's defects in row-major order, is hot
/// whatever its value and the light around it, and counts toward no
/// window's body, so a defect beside a faint star leaves the star's
/// pixels to be judged as if it were not there.
///
/// Windows are read from `view`, so a replacement never feeds the next
/// pixel's test, and they are clipped at the frame's edge. A pixel whose
/// clipped window is all hot, a 2×2 cluster in a corner, is replaced by
/// the frame's background.
fn suppress_hot_pixels<T: Pixel>(
    view: &ArrayView2<T>,
    data: &mut Array2<f64>,
    frame: Sky,
    threshold_sigma: f64,
    defects: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let hot = find_hot_pixels(view, frame, threshold_sigma, defects);
    for &(r, c) in &hot {
        let replacement = median_of_the_rest(view, &hot, r, c).unwrap_or(frame.level);
        if let Some(slot) = data.get_mut((r, c)) {
            *slot = replacement;
        }
    }
    debug!(
        replaced = hot.len(),
        "hot pixels replaced before star detection"
    );
    hot
}

/// The hot pixels of `view` at `threshold_sigma`, in row-major order,
/// as [`detect`] finds and replaces them before it smooths: for a
/// measurement that leaves them out without detecting anything.
#[must_use]
pub fn hot_pixels<T: Pixel>(
    view: &ArrayView2<T>,
    background: &BackgroundStats,
    threshold_sigma: f64,
) -> Vec<(usize, usize)> {
    find_hot_pixels(view, Sky::from(background), threshold_sigma, &[])
}

/// The pixels of `defects`, and the pixels of `view` above the detection
/// threshold that no window of [`WINDOWS`] containing them shows to be
/// part of a star's body, against the frame's background `frame` or
/// against the sky around them, in row-major order
/// ([`suppress_hot_pixels`] has the rule).
fn find_hot_pixels<T: Pixel>(
    view: &ArrayView2<T>,
    frame: Sky,
    threshold_sigma: f64,
    defects: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let (threshold, body_level) = frame.levels(threshold_sigma);
    let dim = view.dim();
    let is_defect = |cell: &(usize, usize)| defects.binary_search(cell).is_ok();
    let holds_body = |(r, c): (usize, usize), body_level: f64| {
        WINDOWS.iter().any(|&(step, needed)| {
            window(dim, r, c, step).any(|(wr, wc)| {
                window(dim, wr, wc, step)
                    .filter(|cell| {
                        !is_defect(cell) && view.get(*cell).is_some_and(|v| v.to_f64() > body_level)
                    })
                    .count()
                    >= needed
            })
        })
    };
    let mut ring = Vec::with_capacity(80);
    view.indexed_iter()
        .filter(|&(cell, raw)| {
            let raw = raw.to_f64();
            if is_defect(&cell) {
                return true;
            }
            raw > threshold
                && (!holds_body(cell, body_level)
                    || sky_around(view, cell, frame.stddev, &mut ring).is_some_and(|sky| {
                        let (threshold, body_level) = sky.levels(threshold_sigma);
                        raw > threshold && !holds_body(cell, body_level)
                    }))
        })
        .map(|(cell, _)| cell)
        .collect()
}

/// The sky around `(r, c)`. Its level is the median of the pixels of
/// `view` on the square ring [`SKY_RING_PX`] from it along a row or a
/// column, those inside the frame. Its noise is read from the sums of the
/// ring's 40 pairs of opposite pixels, in each of which a plane's slope
/// cancels, so that a gradient across the ring is not taken for noise:
/// their median absolute deviation as a Gaussian's standard deviation,
/// over √2 for the two pixels of a sum, and at least `floor`. Where part
/// of the ring lies outside the frame, the noise is `floor`. `None` when
/// no pixel of the ring is inside. `ring` is scratch space, whatever it
/// held before.
fn sky_around<T: Pixel>(
    view: &ArrayView2<T>,
    (r, c): (usize, usize),
    floor: f64,
    ring: &mut Vec<f64>,
) -> Option<Sky> {
    let (near, far) = (SKY_RING_PX.saturating_neg(), SKY_RING_PX);
    // One pixel of each opposite pair, the ring's top row and its right
    // column below the corner; the other lies at the negated offset.
    let half = (near..=far)
        .map(move |i| (near, i))
        .chain((near.saturating_add(1)..far).map(move |i| (i, far)));
    let at = |(dr, dc): (isize, isize)| {
        let cell = (r.checked_add_signed(dr)?, c.checked_add_signed(dc)?);
        view.get(cell).map(|value| value.to_f64())
    };
    let opposite = |(dr, dc): (isize, isize)| (dr.saturating_neg(), dc.saturating_neg());
    ring.clear();
    ring.extend(
        half.clone()
            .flat_map(|offset| [at(offset), at(opposite(offset))])
            .flatten(),
    );
    let level = lower_median(ring)?;
    let mut stddev = floor;
    if ring.len() == half.clone().count().saturating_mul(2) {
        ring.clear();
        ring.extend(half.filter_map(|offset| Some(at(offset)? + at(opposite(offset))?)));
        if let Some(sum) = lower_median(ring) {
            for value in ring.iter_mut() {
                *value = (*value - sum).abs();
            }
            let deviation = lower_median(ring).unwrap_or(0.0);
            stddev = stddev.max(MAD_TO_STDDEV * deviation / std::f64::consts::SQRT_2);
        }
    }
    Some(Sky { level, stddev })
}

/// The cells of the 3×3 window centred on `(r, c)`, `step` pixels apart,
/// that lie in a frame of `(rows, cols)`: nine inside it, fewer at an edge.
fn window(
    (rows, cols): (usize, usize),
    r: usize,
    c: usize,
    step: usize,
) -> impl Iterator<Item = (usize, usize)> {
    let col_cells = axis_cells(c, step, cols);
    axis_cells(r, step, rows).flat_map(move |rr| col_cells.clone().map(move |cc| (rr, cc)))
}

/// `centre` and the indices `step` either side of it that are under `len`.
fn axis_cells(centre: usize, step: usize, len: usize) -> impl Iterator<Item = usize> + Clone {
    [
        centre.checked_sub(step),
        Some(centre),
        centre.checked_add(step),
    ]
    .into_iter()
    .flatten()
    .filter(move |&i| i < len)
}

/// Median of the pixels of the 3×3 window centred on `(r, c)` that are not
/// in `hot`, the hot pixels in row-major order; with an even count, the
/// lower of the two middle values. `None` when every pixel is hot.
fn median_of_the_rest<T: Pixel>(
    view: &ArrayView2<T>,
    hot: &[(usize, usize)],
    r: usize,
    c: usize,
) -> Option<f64> {
    let mut values: Vec<f64> = window(view.dim(), r, c, 1)
        .filter(|cell| hot.binary_search(cell).is_err())
        .filter_map(|cell| view.get(cell).copied())
        .map(Pixel::to_f64)
        .collect();
    lower_median(&mut values)
}

/// The median of `values`, the lower of the two middle ones for an even
/// count; `None` when there are none.
fn lower_median(values: &mut [f64]) -> Option<f64> {
    let middle = values.len().checked_sub(1)? / 2;
    let (_, median, _) = values.select_nth_unstable_by(middle, f64::total_cmp);
    Some(*median)
}

/// Admit `pixels`, one component, as a star and measure it. The area
/// and border verdicts are the whole component's; a pixel in `hot`, the
/// hot pixels suppression replaced in row-major order, is left out of
/// every measurement, since the measurements read raw pixels. A
/// rejection is counted in `rejected`.
fn build_star<T: Pixel>(
    view: &ArrayView2<T>,
    pixels: Vec<(usize, usize)>,
    hot: &[(usize, usize)],
    background_mean: f64,
    params: &DetectionParams,
    rejected: &mut Rejections,
) -> Option<Star> {
    let area = pixels.len();
    if area < params.min_area || area > params.max_area {
        rejected.area = rejected.area.saturating_add(1);
        return None;
    }

    let (mut min_x, mut min_y) = (usize::MAX, usize::MAX);
    let (mut max_x, mut max_y) = (0usize, 0usize);
    for &(r, c) in &pixels {
        if c < min_x {
            min_x = c;
        }
        if c > max_x {
            max_x = c;
        }
        if r < min_y {
            min_y = r;
        }
        if r > max_y {
            max_y = r;
        }
    }

    let (rows, cols) = view.dim();
    if min_x == 0
        || min_y == 0
        || max_y == rows.saturating_sub(1)
        || max_x == cols.saturating_sub(1)
    {
        rejected.border = rejected.border.saturating_add(1);
        return None;
    }

    let pixels: Vec<(usize, usize)> = pixels
        .into_iter()
        .filter(|cell| hot.binary_search(cell).is_err())
        .collect();

    let mut total_flux = 0.0;
    let mut weighted_sum_x = 0.0;
    let mut weighted_sum_y = 0.0;
    let mut saturated = 0u32;
    let mut peak = f64::NEG_INFINITY;
    for &(r, c) in &pixels {
        let raw = *view.get((r, c))?;
        // Component coordinates come from the same-dimensioned mask, so
        // they fit any in-memory image's u32 bound; `?` folds the
        // impossible overflow into the existing no-star result.
        let r_f = f64::from(u32::try_from(r).ok()?);
        let c_f = f64::from(u32::try_from(c).ok()?);
        let raw_f = raw.to_f64();
        let f = (raw_f - background_mean).max(0.0);
        total_flux += f;
        weighted_sum_x = f.mul_add(c_f, weighted_sum_x);
        weighted_sum_y = f.mul_add(r_f, weighted_sum_y);
        if raw_f > peak {
            peak = raw_f;
        }
        if let Some(level) = params.saturation_level {
            if raw.to_u32() >= level {
                saturated = saturated.saturating_add(1);
            }
        }
    }

    // A component with no flux above the background once its hot pixels
    // are out, or with no pixel left at all, has no centroid to weight,
    // and no half-flux radius either, so the floor below would reject it.
    if total_flux <= 0.0 {
        rejected.no_flux = rejected.no_flux.saturating_add(1);
        return None;
    }

    let star = Star {
        centroid_x: weighted_sum_x / total_flux,
        centroid_y: weighted_sum_y / total_flux,
        total_flux,
        peak,
        pixels,
        bounding_box: (min_x, min_y, max_x, max_y),
        saturated_pixel_count: saturated,
    };
    if star_hfr(view, &star, background_mean).is_none_or(|hfr| hfr < MIN_STAR_HFR) {
        rejected.hfr_floor = rejected.hfr_floor.saturating_add(1);
        return None;
    }
    Some(star)
}

/// 4-connectivity connected-components labelling. Returns one
/// `Vec<(usize, usize)>` per component in scan order.
fn connected_components_4(mask: &ArrayView2<bool>) -> Vec<Vec<(usize, usize)>> {
    let (rows, cols) = mask.dim();
    let mut visited = Array2::<bool>::from_elem((rows, cols), false);
    let mut components: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();

    for ((r0, c0), &seed) in mask.indexed_iter() {
        if !seed || visited.get((r0, c0)).is_none_or(|&v| v) {
            continue;
        }
        queue.clear();
        queue.push_back((r0, c0));
        if let Some(v) = visited.get_mut((r0, c0)) {
            *v = true;
        }
        let mut component: Vec<(usize, usize)> = Vec::new();
        while let Some((r, c)) = queue.pop_front() {
            component.push((r, c));
            // `checked_*` folds the borders into the same skip that
            // `mask.get` gives out-of-range neighbours.
            let neighbours = [
                (r.checked_sub(1), Some(c)),
                (r.checked_add(1), Some(c)),
                (Some(r), c.checked_sub(1)),
                (Some(r), c.checked_add(1)),
            ];
            for (nr, nc) in neighbours {
                let (Some(nr), Some(nc)) = (nr, nc) else {
                    continue;
                };
                if mask.get((nr, nc)) != Some(&true) {
                    continue;
                }
                if let Some(v) = visited.get_mut((nr, nc)) {
                    if !*v {
                        *v = true;
                        queue.push_back((nr, nc));
                    }
                }
            }
        }
        components.push(component);
    }
    components
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use std::f64::consts::E;

    fn make_gaussian(
        rows: usize,
        cols: usize,
        cx: f64,
        cy: f64,
        sigma: f64,
        peak: f64,
        bg: f64,
    ) -> Array2<u16> {
        let mut arr = Array2::<u16>::from_elem((rows, cols), bg as u16);
        for r in 0..rows {
            for c in 0..cols {
                let dx = c as f64 - cx;
                let dy = r as f64 - cy;
                let exponent = -(dx * dx + dy * dy) / (2.0 * sigma * sigma);
                let v = bg + peak * E.powf(exponent);
                arr[[r, c]] = v.round().clamp(0.0, 65535.0) as u16;
            }
        }
        arr
    }

    fn default_params(min_area: usize, max_area: usize) -> DetectionParams {
        DetectionParams {
            threshold_sigma: 5.0,
            smoothing_sigma: 1.0,
            min_area,
            max_area,
            saturation_level: Some(65535),
        }
    }

    #[test]
    fn detects_single_gaussian_with_recovered_centroid() {
        let arr = make_gaussian(64, 64, 32.5, 32.5, 1.5, 20_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert_eq!(
            stars.len(),
            1,
            "expected exactly one star, got {}",
            stars.len()
        );
        let s = &stars[0];
        assert!(
            (s.centroid_x - 32.5).abs() < 0.5,
            "centroid_x = {}",
            s.centroid_x
        );
        assert!(
            (s.centroid_y - 32.5).abs() < 0.5,
            "centroid_y = {}",
            s.centroid_y
        );
        assert!(s.total_flux > 0.0);
        assert!(s.pixels.len() >= 5);
    }

    /// The frame is row-major: a star placed at column 60 of a 40-row ×
    /// 80-column frame reports `x ≈ 60`, `y ≈ 10` — an `x` that could
    /// not exist if the axes were read the other way round.
    #[test]
    fn centroid_x_counts_columns_and_y_counts_rows() {
        let arr = make_gaussian(40, 80, 60.0, 10.0, 1.5, 20_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 3200,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert_eq!(
            stars.len(),
            1,
            "expected exactly one star, got {}",
            stars.len()
        );
        let s = &stars[0];
        assert!(
            (s.centroid_x - 60.0).abs() < 0.5,
            "centroid_x = {}",
            s.centroid_x
        );
        assert!(
            (s.centroid_y - 10.0).abs() < 0.5,
            "centroid_y = {}",
            s.centroid_y
        );
        let (min_x, min_y, max_x, max_y) = s.bounding_box;
        assert!(min_x <= 60 && 60 <= max_x, "bbox x range {min_x}..={max_x}");
        assert!(min_y <= 10 && 10 <= max_y, "bbox y range {min_y}..={max_y}");
    }

    #[test]
    fn detects_two_well_separated_stars() {
        let mut arr = make_gaussian(64, 64, 16.0, 16.0, 1.5, 20_000.0, 1000.0);
        let arr2 = make_gaussian(64, 64, 48.0, 48.0, 1.5, 20_000.0, 0.0);
        for r in 0..64 {
            for c in 0..64 {
                arr[[r, c]] = arr[[r, c]].saturating_add(arr2[[r, c]]);
            }
        }
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert_eq!(stars.len(), 2, "expected two stars, got {}", stars.len());
    }

    #[test]
    fn below_threshold_returns_empty() {
        // Peak only ~2σ above background — should not pass 5σ threshold.
        let arr = make_gaussian(64, 64, 32.0, 32.0, 1.5, 10.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert!(stars.is_empty(), "expected zero stars, got {}", stars.len());
    }

    #[test]
    fn rejects_too_small_area() {
        let arr = make_gaussian(64, 64, 32.0, 32.0, 1.5, 20_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let mut params = default_params(1000, 2000);
        params.min_area = 1000;
        let stars = detect_stars(&arr.view(), &bg, &params);
        assert!(stars.is_empty(), "min_area should reject the star");
    }

    #[test]
    fn rejects_too_large_area() {
        let arr = make_gaussian(64, 64, 32.0, 32.0, 1.5, 20_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let mut params = default_params(5, 5);
        params.max_area = 5;
        let stars = detect_stars(&arr.view(), &bg, &params);
        assert!(stars.is_empty(), "max_area should reject the star");
    }

    #[test]
    fn rejects_components_touching_border() {
        // Star centered at (0, 32) — its bbox necessarily touches the edge.
        let arr = make_gaussian(64, 64, 0.0, 32.0, 1.5, 20_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert!(
            stars.is_empty(),
            "border-touching component should be rejected"
        );
    }

    #[test]
    fn flags_saturated_pixels_without_rejecting() {
        // Saturated PSF: peak well above max_adu, so the core clips.
        let mut arr = make_gaussian(64, 64, 32.5, 32.5, 1.5, 200_000.0, 1000.0);
        // Force several center pixels to exact max_adu.
        for r in 30..35 {
            for c in 30..35 {
                arr[[r, c]] = 65535;
            }
        }
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 1000));
        assert_eq!(stars.len(), 1, "saturated star should still be detected");
        assert!(
            stars[0].saturated_pixel_count >= 25,
            "saturated count = {}",
            stars[0].saturated_pixel_count
        );
    }

    #[test]
    fn no_max_adu_means_zero_saturated_count() {
        let mut arr = make_gaussian(64, 64, 32.5, 32.5, 1.5, 200_000.0, 1000.0);
        for r in 30..35 {
            for c in 30..35 {
                arr[[r, c]] = 65535;
            }
        }
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let mut params = default_params(5, 1000);
        params.saturation_level = None;
        let stars = detect_stars(&arr.view(), &bg, &params);
        assert_eq!(stars.len(), 1);
        assert_eq!(stars[0].saturated_pixel_count, 0);
    }

    #[test]
    fn peak_is_raw_pixel_max_not_background_subtracted() {
        // Centered on an integer grid so the (32, 32) cell hits the full peak:
        // raw = bg + amplitude * exp(0) = 1000 + 20_000 = 21_000.
        let arr = make_gaussian(64, 64, 32.0, 32.0, 1.5, 20_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert_eq!(stars.len(), 1);
        let p = stars[0].peak;
        assert!(
            (p - 21_000.0).abs() < 1.0,
            "peak should be raw pixel max (~21000), got {p}"
        );
    }

    /// HDR-amplitude i32 Gaussian. Same shape as `make_gaussian` but builds
    /// `Array2<i32>` so we exercise the I32 monomorphization with values
    /// exceeding `u16::MAX`.
    fn make_gaussian_i32(
        rows: usize,
        cols: usize,
        cx: f64,
        cy: f64,
        sigma: f64,
        peak: f64,
        bg: f64,
    ) -> Array2<i32> {
        let mut arr = Array2::<i32>::zeros((rows, cols));
        for r in 0..rows {
            for c in 0..cols {
                let dx = c as f64 - cx;
                let dy = r as f64 - cy;
                let exponent = -(dx * dx + dy * dy) / (2.0 * sigma * sigma);
                arr[[r, c]] = (bg + peak * E.powf(exponent)).round() as i32;
            }
        }
        arr
    }

    #[test]
    fn detects_single_gaussian_in_hdr_i32_pixels() {
        let arr = make_gaussian_i32(64, 64, 32.5, 32.5, 1.5, 200_000.0, 1000.0);
        let bg = BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert_eq!(stars.len(), 1);
        let s = &stars[0];
        assert!(
            (s.centroid_x - 32.5).abs() < 0.5,
            "centroid_x = {}",
            s.centroid_x
        );
        assert!(
            (s.centroid_y - 32.5).abs() < 0.5,
            "centroid_y = {}",
            s.centroid_y
        );
        // Peak must retain HDR magnitude — a stray `as u16` cast would wrap.
        assert!(
            s.peak > 65_535.0,
            "peak = {} (expected HDR > u16::MAX)",
            s.peak
        );
    }

    #[test]
    fn empty_view_returns_empty() {
        let arr: Array2<u16> = Array2::zeros((0, 0));
        let bg = BackgroundStats {
            mean: 0.0,
            stddev: 0.0,
            median: 0.0,
            n_pixels: 0,
        };
        let stars = detect_stars(&arr.view(), &bg, &default_params(5, 200));
        assert!(stars.is_empty());
    }

    #[test]
    fn bfs_finds_4_connected_component() {
        // Build a 5x5 plus sign with arms of length 2 (full middle row + full
        // middle column = 5 + 5 − 1 shared center = 9 true pixels).
        // 4-connectivity should yield one component of 9 pixels.
        let mask = Array2::from_shape_vec(
            (5, 5),
            vec![
                false, false, true, false, false, false, false, true, false, false, true, true,
                true, true, true, false, false, true, false, false, false, false, true, false,
                false,
            ],
        )
        .unwrap();
        let comps = connected_components_4(&mask.view());
        assert_eq!(comps.len(), 1);
        assert_eq!(comps[0].len(), 9);
    }

    #[test]
    fn bfs_separates_disjoint_components() {
        // Two diagonal pixels — under 4-connectivity they are NOT connected.
        let mask = Array2::from_shape_vec(
            (3, 3),
            vec![true, false, false, false, false, false, false, false, true],
        )
        .unwrap();
        let comps = connected_components_4(&mask.view());
        assert_eq!(comps.len(), 2);
    }

    // ---- hot pixels ----

    /// The background every hot-pixel test pins: 1000 ± 5 ADU, so the
    /// detection threshold at 5σ is 1025 ADU and the body level at 2σ
    /// 1010 ADU.
    fn flat_background() -> BackgroundStats {
        BackgroundStats {
            mean: 1000.0,
            stddev: 5.0,
            median: 1000.0,
            n_pixels: 4096,
        }
    }

    /// A flat 64×64 frame at the pinned background with `pixels` set to
    /// `value`.
    fn flat_with(pixels: &[(usize, usize)], value: u16) -> Array2<u16> {
        let mut arr = Array2::<u16>::from_elem((64, 64), 1000);
        for &(r, c) in pixels {
            arr[(r, c)] = value;
        }
        arr
    }

    /// `suppress_hot_pixels` over `arr` against the pinned background, at
    /// the levels detection uses at `threshold_sigma` 5.
    fn suppressed(arr: &Array2<u16>) -> Array2<f64> {
        let mut data = arr.mapv(Pixel::to_f64);
        suppress_hot_pixels(
            &arr.view(),
            &mut data,
            Sky::from(&flat_background()),
            5.0,
            &[],
        );
        data
    }

    /// Detection with a `min_area` of 1, so only suppression and the HFR
    /// floor stand between a hot pixel and a star.
    fn detect_any(arr: &Array2<u16>) -> Vec<Star> {
        detect_stars(&arr.view(), &flat_background(), &default_params(1, 2000))
    }

    /// The pixels of the 7×7 square centred on (32, 32).
    fn square_at_the_centre() -> Vec<(usize, usize)> {
        (29..36)
            .flat_map(|r| (29..36).map(move |c| (r, c)))
            .collect()
    }

    /// A 7×7 plateau 100 ADU above the background, the shape a fragment
    /// of a defocused star's annulus takes, with an optional hot pixel at
    /// its centre.
    fn plateau(spike: Option<u16>) -> Array2<u16> {
        let mut arr = flat_with(&square_at_the_centre(), 1100);
        if let Some(value) = spike {
            arr[[32, 32]] = value;
        }
        arr
    }

    /// Detection over `arr` against the pinned background with `defects`,
    /// at a `min_area` of 1.
    fn detect_with(arr: &Array2<u16>, defects: &[(usize, usize)]) -> Detection {
        detect_with_defects(
            &arr.view(),
            &flat_background(),
            &default_params(1, 2000),
            defects,
        )
    }

    /// A 3×3 warm cluster holds a body on the pixel grid, so suppression
    /// keeps it and detection admits it; mapped as defects, its pixels are
    /// hot and replaced.
    #[test]
    fn a_cluster_of_defects_is_hot_whatever_the_body_it_holds() {
        let cluster: Vec<(usize, usize)> = (31..34)
            .flat_map(|r| (31..34).map(move |c| (r, c)))
            .collect();
        let arr = flat_with(&cluster, 1100);
        assert_eq!(detect_with(&arr, &[]).stars.len(), 1);
        let detection = detect_with(&arr, &cluster);
        assert!(detection.stars.is_empty(), "{:?}", detection.stars);
        assert_eq!(detection.hot, cluster);
    }

    /// A pixel above the threshold with four neighbours above the body
    /// level holds a body of five only with the defect among them; the
    /// defect counts toward none, so the pixel is hot.
    #[test]
    fn a_defect_counts_toward_no_body() {
        let mut arr = flat_with(&[(31, 32), (33, 32), (32, 31), (32, 33)], 1015);
        arr[[32, 32]] = 1100;
        assert_eq!(detect_with(&arr, &[]).hot, Vec::<(usize, usize)>::new());
        let detection = detect_with(&arr, &[(32, 33)]);
        assert_eq!(detection.hot, [(32, 32), (32, 33)]);
    }

    /// A defect below the threshold is hot all the same: its dark current
    /// may have moved since the map was made.
    #[test]
    fn a_defect_below_the_threshold_is_hot_and_replaced() {
        let mut data = flat_with(&[(32, 32)], 1003).mapv(Pixel::to_f64);
        let arr = flat_with(&[(32, 32)], 1003);
        let hot = suppress_hot_pixels(
            &arr.view(),
            &mut data,
            Sky::from(&flat_background()),
            5.0,
            &[(32, 32)],
        );
        assert_eq!(hot, [(32, 32)]);
        assert_eq!(data[[32, 32]], 1000.0);
    }

    #[test]
    fn suppression_replaces_an_isolated_pixel_with_its_neighbourhood_median() {
        let data = suppressed(&flat_with(&[(32, 32)], 30_000));
        assert_eq!(data[[32, 32]], 1000.0);
    }

    #[test]
    fn suppression_replaces_both_pixels_of_a_hot_pair() {
        let data = suppressed(&flat_with(&[(32, 32), (32, 33)], 30_000));
        assert_eq!((data[[32, 32]], data[[32, 33]]), (1000.0, 1000.0));
    }

    #[test]
    fn suppression_replaces_a_hot_pixel_in_the_corner() {
        let data = suppressed(&flat_with(&[(0, 0)], 30_000));
        assert_eq!(data[[0, 0]], 1000.0);
    }

    /// The corner's windows are clipped, not padded with copies of the
    /// pair, so the pair holds no body there either.
    #[test]
    fn suppression_replaces_a_hot_pair_in_the_corner() {
        let data = suppressed(&flat_with(&[(0, 0), (0, 1)], 30_000));
        assert_eq!((data[[0, 0]], data[[0, 1]]), (1000.0, 1000.0));
    }

    /// A 2×2 cluster against the top edge: the clipped windows of its top
    /// pixels hold four hot pixels of six, so each is replaced by the
    /// median of the two that are not hot.
    #[test]
    fn suppression_replaces_a_two_by_two_cluster_on_the_edge() {
        let cluster = [(0, 5), (0, 6), (1, 5), (1, 6)];
        let data = suppressed(&flat_with(&cluster, 30_000));
        let values: Vec<f64> = cluster.iter().map(|&cell| data[cell]).collect();
        assert_eq!(values, [1000.0; 4]);
    }

    /// A 2×2 cluster in the corner: the corner pixel's window holds only
    /// the cluster, so that pixel takes the background mean.
    #[test]
    fn suppression_replaces_a_two_by_two_cluster_in_the_corner() {
        let cluster = [(0, 0), (0, 1), (1, 0), (1, 1)];
        let data = suppressed(&flat_with(&cluster, 30_000));
        let values: Vec<f64> = cluster.iter().map(|&cell| data[cell]).collect();
        assert_eq!(values, [1000.0; 4]);
    }

    /// Stars with a 2 px FWHM, from near the detection limit to bright:
    /// none loses a pixel, so a star's footprint, and the verdict any
    /// `min_area` gives on it, is what it was without suppression.
    #[test]
    fn suppression_leaves_a_compact_star_untouched() {
        for peak in [80.0, 3_000.0, 20_000.0] {
            let arr = make_gaussian(64, 64, 32.0, 32.0, 0.85, peak, 1000.0);
            let data = suppressed(&arr);
            assert_eq!(data, arr.mapv(Pixel::to_f64), "peak {peak}");
        }
    }

    /// A 1.2 px FWHM star whose four arms are above the threshold but
    /// whose arms' own neighbourhood medians are not: its core is kept
    /// by its own neighbourhood median, the arms by the core's.
    #[test]
    fn suppression_leaves_an_undersampled_star_untouched() {
        let arr = make_gaussian(64, 64, 32.0, 32.0, 0.5, 1_000.0, 1000.0);
        assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64));
    }

    /// A star at the detection limit whose core alone is above the
    /// threshold: its arms, at 1020 ADU, put the core's window above the
    /// body level.
    #[test]
    fn suppression_leaves_a_faint_undersampled_star_untouched() {
        let arr = make_gaussian(64, 64, 32.0, 32.0, 0.5, 150.0, 1000.0);
        assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64));
    }

    /// A faint star centred on a pixel corner: four pixels above the
    /// threshold, the shape a 2×2 hot cluster takes, but its wings, at
    /// 1013 ADU, put the windows around them above the body level.
    #[test]
    fn suppression_leaves_a_faint_star_on_a_pixel_corner_untouched() {
        let arr = make_gaussian(64, 64, 32.5, 32.5, 0.85, 75.0, 1000.0);
        assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64));
    }

    /// Only a pixel above the threshold can be hot; one at it, alone on
    /// the background, is kept.
    #[test]
    fn suppression_leaves_a_pixel_at_the_threshold_alone() {
        let data = suppressed(&flat_with(&[(32, 32)], 1025));
        assert_eq!(data[[32, 32]], 1025.0);
    }

    /// The plateau's corners have a background neighbourhood median, but
    /// each sits beside the plateau's body, so the shape keeps them.
    #[test]
    fn suppression_leaves_an_extended_shape_untouched() {
        let arr = plateau(None);
        assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64));
    }

    /// A bright pixel on a plateau that is itself above the threshold
    /// has a neighbourhood median above it too, so suppression keeps it;
    /// the HFR floor is what rejects the component it dominates.
    #[test]
    fn suppression_leaves_a_hot_pixel_on_bright_signal() {
        let data = suppressed(&plateau(Some(60_000)));
        assert_eq!(data[[32, 32]], 60_000.0);
    }

    /// The sky of a frame lit unevenly where its hot structures lie: 1015
    /// ADU, 3σ above the pinned background, so every pixel around them is
    /// above the frame's body level, and none above its threshold.
    const RAISED_SKY: u16 = 1015;

    /// A 64×64 frame of [`RAISED_SKY`] with `pixels` set to `value`.
    fn raised_with(pixels: &[(usize, usize)], value: u16) -> Array2<u16> {
        let mut arr = Array2::<u16>::from_elem((64, 64), RAISED_SKY);
        for &(r, c) in pixels {
            arr[(r, c)] = value;
        }
        arr
    }

    /// A hot pixel, a pair and a 2×2 cluster on sky above the frame's
    /// body level: every window around them holds a body against the
    /// frame's background, and none against the sky around them.
    #[test]
    fn suppression_replaces_hot_structures_on_sky_above_the_frames_body_level() {
        for structure in [
            vec![(32, 32)],
            vec![(32, 32), (33, 32)],
            vec![(32, 32), (32, 33), (33, 32), (33, 33)],
        ] {
            let data = suppressed(&raised_with(&structure, 30_000));
            let values: Vec<f64> = structure.iter().map(|&cell| data[cell]).collect();
            assert_eq!(values, vec![f64::from(RAISED_SKY); structure.len()]);
        }
    }

    #[test]
    fn hot_pixel_pair_on_sky_above_the_frames_body_level_is_not_a_star() {
        let stars = detect_any(&raised_with(&[(32, 32), (33, 32)], 30_000));
        assert!(stars.is_empty(), "got {} stars", stars.len());
    }

    /// The stars of [`suppression_leaves_a_compact_star_untouched`] on
    /// sky above the frame's body level: their own pixels hold their body
    /// above the sky around them too.
    #[test]
    fn suppression_leaves_a_compact_star_on_sky_above_the_frames_body_level_untouched() {
        for peak in [80.0, 3_000.0, 20_000.0] {
            let arr = make_gaussian(64, 64, 32.0, 32.0, 0.85, peak, f64::from(RAISED_SKY));
            assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64), "peak {peak}");
        }
    }

    /// A 41×41 plateau at 1022 ADU, under the frame's threshold and above
    /// its body level, as a faint defocused star's annulus is, wide enough
    /// to fill the ring around its centre, with `centre` at the centre.
    fn wide_plateau(centre: u16) -> Array2<u16> {
        let mut arr = Array2::<u16>::from_elem((64, 64), 1000);
        for r in 12..53 {
            for c in 12..53 {
                arr[[r, c]] = 1022;
            }
        }
        arr[[32, 32]] = centre;
        arr
    }

    /// A pixel of the plateau above the frame's threshold, as the noise of
    /// an annulus near the threshold puts one: the ring lies on the
    /// plateau, so no window holds a body above the sky around it, but the
    /// pixel is not above the threshold measured from that sky either, and
    /// the plateau keeps it.
    #[test]
    fn suppression_leaves_a_pixel_of_a_shape_that_fills_the_ring_untouched() {
        let arr = wide_plateau(1030);
        assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64));
    }

    /// A hot pixel on the plateau is above the sky around it by the
    /// threshold, and the plateau holds no body above that sky.
    #[test]
    fn suppression_replaces_a_hot_pixel_on_a_shape_that_fills_the_ring() {
        let data = suppressed(&wide_plateau(30_000));
        assert_eq!(data[[32, 32]], 1022.0);
    }

    /// Sky noisier than the frame: 1030 ADU with noise spread evenly over
    /// ±48 ADU (a standard deviation near 28) from a hash of the pixel's
    /// place, so it repeats from run to run.
    fn noisy_sky() -> Array2<u16> {
        Array2::from_shape_fn((64, 64), |(r, c)| {
            let hash = (r.wrapping_mul(73_856_093) ^ c.wrapping_mul(19_349_663)) % 97;
            982 + u16::try_from(hash).unwrap()
        })
    }

    /// A hot pair on [`noisy_sky`]: above the ring's median by the
    /// frame's σ, its windows' brighter sky would make a body with the
    /// pair; above it by the ring's own noise, nothing but the pair is.
    /// Within 10 px of the edge the noise is the frame's, and the sky's
    /// own peaks go there as well.
    #[test]
    fn suppression_judges_the_sky_around_a_pixel_by_its_own_noise() {
        let mut arr = noisy_sky();
        arr[[31, 32]] = 30_000;
        arr[[32, 32]] = 30_000;
        let inside: Vec<_> = hot_pixels(&arr.view(), &flat_background(), 5.0)
            .into_iter()
            .filter(|&(r, c)| (10..54).contains(&r) && (10..54).contains(&c))
            .collect();
        assert_eq!(inside, [(31, 32), (32, 32)]);
    }

    /// A hot pair 150 ADU (30σ) up on sky that climbs 3 ADU a pixel along
    /// the rows, above the frame's body level around the pair. The ring's
    /// pixels spread by 30 ADU about their median, but their opposite pairs
    /// sum alike: the slope is no noise, and the pair stands above the
    /// threshold from the sky around it.
    #[test]
    fn suppression_reads_no_noise_from_a_gradient() {
        let mut arr = Array2::from_shape_fn((64, 64), |(_, c)| u16::try_from(924 + 3 * c).unwrap());
        arr[[32, 32]] = 1170;
        arr[[33, 32]] = 1170;
        let hot = hot_pixels(&arr.view(), &flat_background(), 5.0);
        assert_eq!(hot, [(32, 32), (33, 32)]);
    }

    /// The sky around a pixel is read from the ring alone, whatever lies
    /// nearer the pixel. Its bottom row and left column hold 1000; its top
    /// row and right column 990, 1000 and 1010 in turn, 14, 13 and 13 of
    /// them. The level is the ring's median, 1000; the opposite pairs sum to
    /// 1990, 2000 and 2010, whose median absolute deviation is 10, a noise
    /// of 10 × 1.4826 / √2.
    #[test]
    fn sky_around_is_the_ring_s_median_and_its_opposite_pairs_spread() {
        let mut arr = make_gaussian(64, 64, 32.0, 32.0, 1.5, 20_000.0, 1000.0);
        let half = (22..=42).map(|c| (22, c)).chain((23..42).map(|r| (r, 42)));
        for (k, (r, c)) in half.enumerate() {
            arr[[r, c]] = [990, 1000, 1010][k % 3];
            arr[[64 - r, 64 - c]] = 1000;
        }
        let sky = sky_around(&arr.view(), (32, 32), 0.0, &mut Vec::new()).unwrap();
        assert_eq!(sky.level, 1000.0);
        let stddev = 10.0 * MAD_TO_STDDEV / std::f64::consts::SQRT_2;
        assert!((sky.stddev - stddev).abs() < 1e-9, "stddev {}", sky.stddev);
    }

    /// Within 10 px of the frame's edge, part of the ring lies outside it,
    /// and its noise is the floor.
    #[test]
    fn sky_around_near_the_edge_takes_the_floor_for_its_noise() {
        let arr = noisy_sky();
        let inside = sky_around(&arr.view(), (32, 32), 5.0, &mut Vec::new()).unwrap();
        let near_the_edge = sky_around(&arr.view(), (5, 32), 5.0, &mut Vec::new()).unwrap();
        assert!(inside.stddev > 5.0, "stddev {}", inside.stddev);
        assert_eq!(near_the_edge.stddev, 5.0);
    }

    /// At a corner the ring keeps the 21 of its pixels that lie inside the
    /// frame, rather than padding the rest.
    #[test]
    fn sky_around_is_clipped_at_the_frame_s_edge() {
        let mut arr = Array2::<u16>::zeros((64, 64));
        for c in 0..=10 {
            arr[[10, c]] = 1000;
        }
        for r in 0..10 {
            arr[[r, 10]] = 1000;
        }
        let sky = sky_around(&arr.view(), (0, 0), 0.0, &mut Vec::new()).unwrap();
        assert_eq!((sky.level, sky.stddev), (1000.0, 0.0));
    }

    #[test]
    fn a_frame_smaller_than_the_ring_has_no_sky_around_a_pixel() {
        let arr = Array2::<u16>::from_elem((5, 5), 1000);
        assert!(sky_around(&arr.view(), (2, 2), 0.0, &mut Vec::new()).is_none());
    }

    /// `make_gaussian`'s star seen in the red pixels of an RGGB mosaic
    /// only, as through a narrowband filter: every pixel off an even row
    /// and column is background.
    fn one_colour(cx: f64, cy: f64, sigma: f64, peak: f64) -> Array2<u16> {
        let mut arr = make_gaussian(64, 64, cx, cy, sigma, peak, 1000.0);
        for ((r, c), v) in arr.indexed_iter_mut() {
            if r % 2 == 1 || c % 2 == 1 {
                *v = 1000;
            }
        }
        arr
    }

    /// A 3 px FWHM star in one colour, centred on one of its pixels and
    /// between four: no grid window holds more than four of its pixels,
    /// but the windows on every second row and column hold its body.
    #[test]
    fn suppression_leaves_a_star_seen_in_one_colour_untouched() {
        for centre in [32.0, 33.0] {
            let arr = one_colour(centre, centre, 1.3, 3_000.0);
            assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64), "centre {centre}");
        }
    }

    /// A 2.4 px FWHM star in one colour, centred between two of its
    /// pixels on a row: the windows on every second row and column hold
    /// six of its pixels above the body level, and none holds more.
    #[test]
    fn suppression_leaves_a_compact_star_seen_in_one_colour_untouched() {
        let arr = one_colour(33.0, 32.0, 1.0, 500.0);
        assert_eq!(suppressed(&arr), arr.mapv(Pixel::to_f64));
    }

    #[test]
    fn star_seen_in_one_colour_is_detected() {
        let stars = detect_any(&one_colour(32.0, 32.0, 1.3, 3_000.0));
        assert_eq!(stars.len(), 1, "got {} stars", stars.len());
    }

    /// At the frame's edge, a window on every second row and column leaves
    /// out the cells it has no room for, rather than taking the next pixel,
    /// which on a mosaic is another colour.
    #[test]
    fn window_on_every_second_row_and_column_is_clipped_at_the_edge() {
        let near: Vec<_> = window((10, 10), 1, 1, 2).collect();
        let far: Vec<_> = window((10, 10), 8, 8, 2).collect();
        assert_eq!(near, [(1, 1), (1, 3), (3, 1), (3, 3)]);
        assert_eq!(far, [(6, 6), (6, 8), (8, 6), (8, 8)]);
    }

    #[test]
    fn isolated_hot_pixel_is_not_a_star() {
        let stars = detect_any(&flat_with(&[(32, 32)], 30_000));
        assert!(stars.is_empty(), "got {} stars", stars.len());
    }

    #[test]
    fn hot_pixel_pair_is_not_a_star() {
        let stars = detect_any(&flat_with(&[(32, 32), (32, 33)], 30_000));
        assert!(stars.is_empty(), "got {} stars", stars.len());
    }

    #[test]
    fn two_by_two_hot_cluster_is_not_a_star() {
        let cluster = [(32, 32), (32, 33), (33, 32), (33, 33)];
        let stars = detect_any(&flat_with(&cluster, 30_000));
        assert!(stars.is_empty(), "got {} stars", stars.len());
    }

    /// A row of hot pixels, a bad column's segment: a grid window holds at
    /// most three of them, and so does a window on every second row and
    /// column.
    #[test]
    fn hot_line_is_not_a_star() {
        let line: Vec<(usize, usize)> = (28..37).map(|c| (32, c)).collect();
        let stars = detect_any(&flat_with(&line, 30_000));
        assert!(stars.is_empty(), "got {} stars", stars.len());
    }

    #[test]
    fn star_beside_a_hot_pixel_is_the_only_detection() {
        let mut arr = make_gaussian(64, 64, 32.0, 32.0, 1.5, 20_000.0, 1000.0);
        arr[[32, 46]] = 30_000;
        let stars = detect_any(&arr);
        assert_eq!(stars.len(), 1, "got {} stars", stars.len());
        assert!(
            (stars[0].centroid_x - 32.0).abs() < 0.5,
            "centroid_x = {}",
            stars[0].centroid_x
        );
    }

    /// A bright compact star's smoothed footprint reaches a hot pixel
    /// 4 px from its core that suppression replaced; the star is measured
    /// exactly as it is without the hot pixel.
    #[test]
    fn hot_pixel_in_a_stars_smoothed_footprint_is_not_measured() {
        let star = make_gaussian(64, 64, 32.0, 32.0, 0.6, 60_000.0, 1000.0);
        let mut with_hot = star.clone();
        with_hot[[32, 36]] = 30_000;
        let alone = detect_any(&star);
        let beside = detect_any(&with_hot);
        assert_eq!((alone.len(), beside.len()), (1, 1));
        assert_eq!(
            (beside[0].centroid_x, beside[0].total_flux),
            (alone[0].centroid_x, alone[0].total_flux)
        );
    }

    /// What `build_star` makes of one component of `arr`, with `hot` its
    /// hot pixels, against the pinned background and at `min_area`: the
    /// star, or the rejection it counted.
    fn verdict(
        arr: &Array2<u16>,
        pixels: Vec<(usize, usize)>,
        hot: &[(usize, usize)],
        min_area: usize,
    ) -> Result<Star, Rejections> {
        let mut rejected = Rejections::default();
        build_star(
            &arr.view(),
            pixels,
            hot,
            flat_background().mean,
            &default_params(min_area, 2000),
            &mut rejected,
        )
        .ok_or(rejected)
    }

    #[test]
    fn component_under_min_area_is_rejected_for_its_area() {
        let result = verdict(&plateau(None), square_at_the_centre(), &[], 50).map(|s| s.centroid_x);
        let area = Rejections {
            area: 1,
            ..Rejections::default()
        };
        assert_eq!(result, Err(area));
    }

    /// A star 3 px from the edge whose component reaches column 0 only at
    /// a hot pixel: the border verdict is the whole component's, so the
    /// truncated star is rejected rather than measured without that pixel.
    #[test]
    fn component_touching_the_border_only_at_a_hot_pixel_is_rejected() {
        let arr = make_gaussian(16, 16, 3.0, 8.0, 1.0, 5_000.0, 1000.0);
        let mut pixels: Vec<(usize, usize)> = (6..=10)
            .flat_map(|r| (1..=6).map(move |c| (r, c)))
            .collect();
        pixels.push((8, 0));
        let result = verdict(&arr, pixels, &[(8, 0)], 1).map(|s| s.bounding_box);
        let border = Rejections {
            border: 1,
            ..Rejections::default()
        };
        assert_eq!(result, Err(border));
    }

    #[test]
    fn component_of_hot_pixels_only_is_no_star() {
        let arr = flat_with(&[(8, 8), (8, 9)], 30_000);
        let result =
            verdict(&arr, vec![(8, 8), (8, 9)], &[(8, 8), (8, 9)], 1).map(|s| s.total_flux);
        let no_flux = Rejections {
            no_flux: 1,
            ..Rejections::default()
        };
        assert_eq!(result, Err(no_flux));
    }

    /// A component whose pixels, its hot ones left out, are all at the
    /// background has no centroid to weight and no half-flux radius.
    #[test]
    fn component_with_no_flux_above_the_background_is_no_star() {
        let arr = flat_with(&[], 1000);
        let result =
            verdict(&arr, vec![(8, 8), (8, 9)], &[], 1).map(|s| (s.centroid_x, s.centroid_y));
        let no_flux = Rejections {
            no_flux: 1,
            ..Rejections::default()
        };
        assert_eq!(result, Err(no_flux));
    }

    #[test]
    fn component_whose_flux_sits_in_one_pixel_is_rejected() {
        let stars = detect_any(&plateau(Some(60_000)));
        assert!(stars.is_empty(), "got {} stars", stars.len());
    }

    /// The spike on the plateau carries most of the square's flux, so its
    /// HFR is about 0, and the floor is what rejects it.
    #[test]
    fn component_whose_flux_sits_in_one_pixel_is_rejected_by_the_floor() {
        let arr = plateau(Some(60_000));
        let result = verdict(&arr, square_at_the_centre(), &[], 1).map(|s| s.centroid_x);
        let hfr_floor = Rejections {
            hfr_floor: 1,
            ..Rejections::default()
        };
        assert_eq!(result, Err(hfr_floor));
    }

    /// A star centred on a pixel, undersampled until its core holds just
    /// under half its light: its HFR, about 0.3 px, is just above the
    /// floor, and it is admitted.
    #[test]
    fn undersampled_star_centred_on_a_pixel_is_detected() {
        let arr = make_gaussian(64, 64, 32.0, 32.0, 0.583, 5_000.0, 1000.0);
        let stars = detect_any(&arr);
        assert_eq!(stars.len(), 1, "got {} stars", stars.len());
        let hfr = star_hfr(&arr.view(), &stars[0], 1000.0).unwrap();
        assert!(hfr < 0.4, "HFR {hfr} is not near the floor");
    }

    #[test]
    fn plateau_without_a_hot_pixel_is_a_star() {
        let stars = detect_any(&plateau(None));
        assert_eq!(stars.len(), 1, "got {} stars", stars.len());
    }

    /// The `(row, column)` of each of the nine hot pixels a detector that
    /// smooths first counts as stars on the real crop at `threshold_sigma`
    /// 5, `min_area` 4 and `max_area` 400; each is a single pixel.
    const CROP_HOT_PIXELS: [(usize, usize); 9] = [
        (54, 274),
        (71, 59),
        (81, 287),
        (113, 155),
        (212, 354),
        (274, 260),
        (378, 199),
        (380, 249),
        (448, 214),
    ];

    /// A 512×512 crop of a real QHY600M frame at best focus, one of
    /// `rp`'s star-detection fixtures, provenance in their README.
    /// `rp`'s `measure_basic.feature` pins what `measure_basic` reports
    /// on it; this pins that suppression, not the HFR floor, is what
    /// removes its hot pixels at those settings.
    #[test]
    fn real_frame_hot_pixels_are_replaced_before_smoothing() {
        let bytes: &[u8] = include_bytes!(
            "../../../services/rp/tests/fixtures/star_detection/qhy600m_best_focus_crop.fits"
        );
        let (pixels, width, height) =
            rp_fits::reader::read_primary_as_i32(std::io::Cursor::new(bytes)).unwrap();
        let arr = Array2::from_shape_vec((height, width), pixels).unwrap();
        let bg = super::super::background::estimate_background(&arr.view()).unwrap();
        let mut data = arr.mapv(Pixel::to_f64);
        let hot = suppress_hot_pixels(&arr.view(), &mut data, Sky::from(&bg), 5.0, &[]);
        let kept: Vec<_> = CROP_HOT_PIXELS
            .iter()
            .filter(|cell| hot.binary_search(cell).is_err())
            .collect();
        assert!(kept.is_empty(), "hot pixels left in place: {kept:?}");
    }

    #[test]
    fn hot_pixels_are_the_ones_detection_finds() {
        // A star and two hot pixels: the finder lists what detection
        // replaces before it smooths, and nothing of the star.
        let mut arr = Array2::<u16>::from_elem((64, 64), 1000);
        for ((r, c), v) in arr.indexed_iter_mut() {
            let d2 = (c as f64 - 32.0).powi(2) + (r as f64 - 32.0).powi(2);
            *v += (2000.0 * (-d2 / 8.0).exp()) as u16 + u16::from((r + c) % 2 == 0) * 4;
        }
        arr[(10, 50)] = 9000;
        arr[(50, 12)] = 9000;
        let view = arr.view();
        let background = crate::background::estimate_background(&view).unwrap();
        let params = DetectionParams {
            threshold_sigma: 5.0,
            smoothing_sigma: 1.0,
            min_area: 5,
            max_area: 4096,
            saturation_level: None,
        };
        let hot = hot_pixels(&view, &background, 5.0);
        assert_eq!(hot, [(10, 50), (50, 12)]);
        assert_eq!(hot, detect(&view, &background, &params).hot);
    }
}
