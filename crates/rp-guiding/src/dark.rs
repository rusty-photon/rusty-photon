//! A master dark: the dark of one exposure, which the guider takes from
//! every frame it serves, and the defect map made from it. See
//! `docs/services/guider.md` (Darks).

use std::sync::Arc;

use ndarray::{Array2, ArrayView2};

use crate::background::{clipped, sample_cells};
use crate::frame::SensorType;

/// How far above the dark around it a pixel stands to be a defect, in the
/// larger of the darks' noise and the master's scatter.
const DEFECT_SIGMAS: f64 = 3.0;

/// How far from a pixel, along a row or a column, the dark around it is
/// read: the square ring on which detection reads the sky around a pixel.
const RING_PX: usize = 10;

/// A master dark, in the camera's pixels at the binning the guider reads
/// the camera at, and its defects in the pixels of the measured frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dark {
    pixels: Array2<i32>,
    sensor: SensorType,
    defects: Arc<[(usize, usize)]>,
}

impl Dark {
    /// The master `pixels`, indexed `[[y, x]]`, of a sensor of type
    /// `sensor`, with its defects mapped. `noise_adu` is the noise of one
    /// of the darks it is the mean of.
    ///
    /// A defect is a pixel that stands above the dark around it by more
    /// than three times the larger of `noise_adu` and the master's
    /// scatter. The dark around a pixel is the median of the master's
    /// pixels on the square ring [`RING_PX`] from it, those inside the
    /// frame. The master's scatter is the standard deviation of every
    /// pixel's height above the dark around it, from the sample a frame's
    /// background is estimated from, sigma-clipped as that is. On an RGGB
    /// sensor the map holds the pixel of the summed frame each defect's
    /// cell sums into.
    #[must_use]
    pub fn new(pixels: Array2<i32>, sensor: SensorType, noise_adu: f64) -> Self {
        let view = pixels.view();
        let mut ring = Vec::with_capacity(8 * RING_PX);
        let heights: Vec<f64> = sample_cells(view.dim())
            .filter_map(|cell| height(&view, cell, &mut ring))
            .collect();
        let scatter = clipped(heights).map_or(0.0, |stats| stats.stddev);
        let threshold = DEFECT_SIGMAS * noise_adu.max(scatter);
        let mut defects: Vec<(usize, usize)> = view
            .indexed_iter()
            .filter(|&(cell, &value)| stands_above(&view, cell, f64::from(value) - threshold))
            .filter_map(|(cell, _)| measured_cell(cell, view.dim(), sensor))
            .collect();
        defects.sort_unstable();
        defects.dedup();
        Self {
            pixels,
            sensor,
            defects: defects.into(),
        }
    }

    /// The master `pixels` of a sensor of type `sensor` with the
    /// `defects` mapped from it before, in the pixels of the measured
    /// frame.
    #[must_use]
    pub fn with_defects(
        pixels: Array2<i32>,
        sensor: SensorType,
        mut defects: Vec<(usize, usize)>,
    ) -> Self {
        defects.sort_unstable();
        defects.dedup();
        Self {
            pixels,
            sensor,
            defects: defects.into(),
        }
    }

    /// The master's pixels, indexed `[[y, x]]`.
    #[must_use]
    pub fn pixels(&self) -> ArrayView2<'_, i32> {
        self.pixels.view()
    }

    /// The sensor type the master was taken with.
    #[must_use]
    pub const fn sensor(&self) -> SensorType {
        self.sensor
    }

    /// The defects, as `(row, column)` of the measured frame, in row-major
    /// order.
    #[must_use]
    pub fn defects(&self) -> &[(usize, usize)] {
        &self.defects
    }

    pub(crate) fn shared_defects(&self) -> Arc<[(usize, usize)]> {
        Arc::clone(&self.defects)
    }

    /// The share of the measured frame's pixels that are defects.
    #[must_use]
    pub fn defect_fraction(&self) -> f64 {
        let (rows, cols) = measured_dim(self.pixels.dim(), self.sensor);
        let pixels = rows.saturating_mul(cols);
        if pixels == 0 {
            return 0.0;
        }
        count(self.defects.len()) / count(pixels)
    }
}

/// How far the pixel at `cell` stands above the dark around it; `None`
/// when no pixel of its ring lies inside the frame. `ring` is scratch
/// space.
fn height(view: &ArrayView2<i32>, cell: (usize, usize), ring: &mut Vec<f64>) -> Option<f64> {
    ring.clear();
    ring.extend(ring_cells(cell, view.dim()).filter_map(|at| view.get(at).map(|v| f64::from(*v))));
    let middle = ring.len().checked_sub(1)? / 2;
    let (_, median, _) = ring.select_nth_unstable_by(middle, f64::total_cmp);
    Some(f64::from(*view.get(cell)?) - *median)
}

/// Whether the dark around `cell`, the lower median of its ring, lies
/// below `level`: more than half the ring's pixels inside the frame do.
fn stands_above(view: &ArrayView2<i32>, cell: (usize, usize), level: f64) -> bool {
    let (mut inside, mut below) = (0_usize, 0_usize);
    for at in ring_cells(cell, view.dim()) {
        if let Some(value) = view.get(at) {
            inside = inside.saturating_add(1);
            if f64::from(*value) < level {
                below = below.saturating_add(1);
            }
        }
    }
    // The lower median of `inside` values is the one at index
    // (inside - 1) / 2, which lies below `level` when that many and one
    // more do.
    inside > 0 && below > inside.saturating_sub(1) / 2
}

/// The cells of the square ring [`RING_PX`] from `(r, c)` along a row or
/// a column that lie in a frame of `(rows, cols)`.
fn ring_cells(
    (r, c): (usize, usize),
    (rows, cols): (usize, usize),
) -> impl Iterator<Item = (usize, usize)> {
    let span = |centre: usize| {
        (centre.saturating_sub(RING_PX)..=centre.saturating_add(RING_PX))
            .filter(move |&i| i.abs_diff(centre) <= RING_PX)
    };
    let edges = [r.checked_sub(RING_PX), r.checked_add(RING_PX)];
    let sides = [c.checked_sub(RING_PX), c.checked_add(RING_PX)];
    let top_bottom = edges
        .into_iter()
        .flatten()
        .filter(move |&row| row < rows)
        .flat_map(move |row| {
            span(c)
                .filter(move |&col| col < cols)
                .map(move |col| (row, col))
        });
    let left_right = sides
        .into_iter()
        .flatten()
        .filter(move |&col| col < cols)
        .flat_map(move |col| {
            span(r)
                .filter(move |&row| row.abs_diff(r) < RING_PX && row < rows)
                .map(move |row| (row, col))
        });
    top_bottom.chain(left_right)
}

/// The pixel of the measured frame the camera's pixel at `cell` is read
/// into; `None` for the half cell an RGGB frame leaves out.
fn measured_cell(
    (row, col): (usize, usize),
    dim: (usize, usize),
    sensor: SensorType,
) -> Option<(usize, usize)> {
    let (rows, cols) = measured_dim(dim, sensor);
    let cell = match sensor {
        SensorType::Monochrome => (row, col),
        SensorType::Rggb => (row / 2, col / 2),
    };
    (cell.0 < rows && cell.1 < cols).then_some(cell)
}

/// The dimensions of the measured frame of a camera's frame of `dim`.
const fn measured_dim((rows, cols): (usize, usize), sensor: SensorType) -> (usize, usize) {
    match sensor {
        SensorType::Monochrome => (rows, cols),
        SensorType::Rggb => (rows / 2, cols / 2),
    }
}

/// A count as a float: exact below 2⁵³.
fn count(n: usize) -> f64 {
    u32::try_from(n).map_or(f64::MAX, f64::from)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::test_support::gaussian_noise;

    /// A 100 × 120 master at `level` with the noise a mean of darks has
    /// left, `noise` ADU, drawn from `seed`.
    fn master(level: i32, noise: f64, seed: u64) -> Array2<i32> {
        gaussian_noise((100, 120), f64::from(level), noise, seed)
    }

    #[test]
    fn a_pixel_three_times_the_darks_noise_above_the_dark_around_it_is_a_defect() {
        let mut pixels = master(500, 1.0, 1);
        pixels[[40, 50]] += 40;
        pixels[[70, 20]] += 8;
        let dark = Dark::new(pixels, SensorType::Monochrome, 3.0);
        assert_eq!(dark.defects(), [(40, 50)]);
    }

    #[test]
    fn a_hot_pair_and_a_pixel_in_a_corner_are_defects() {
        let mut pixels = master(500, 1.0, 2);
        pixels[[30, 30]] += 200;
        pixels[[31, 30]] += 200;
        pixels[[0, 0]] += 200;
        pixels[[99, 119]] += 200;
        let dark = Dark::new(pixels, SensorType::Monochrome, 3.0);
        assert_eq!(dark.defects(), [(0, 0), (30, 30), (31, 30), (99, 119)]);
    }

    /// Glow climbs 100 ADU toward one corner over hundreds of pixels, on a
    /// gradient across the sensor: smooth on the ring's scale, so neither
    /// is mapped, and a hot pixel on them is.
    #[test]
    fn glow_and_a_gradient_are_not_defects_and_a_hot_pixel_on_them_is() {
        let mut pixels = master(500, 1.0, 3);
        for ((row, col), value) in pixels.indexed_iter_mut() {
            let distance = ((row * row + col * col) as f64).sqrt();
            *value += (100.0 * (-distance / 400.0).exp()) as i32 + (col as i32) / 4;
        }
        pixels[[10, 12]] += 60;
        let dark = Dark::new(pixels, SensorType::Monochrome, 3.0);
        assert_eq!(dark.defects(), [(10, 12)]);
    }

    /// A fixed pattern far stronger than the darks' noise sets the
    /// threshold: three times the master's scatter maps its outliers and
    /// not its ordinary pixels.
    #[test]
    fn a_strong_fixed_pattern_maps_its_outliers_only() {
        let mut pixels = master(500, 20.0, 4);
        pixels[[50, 60]] += 400;
        let dark = Dark::new(pixels, SensorType::Monochrome, 1.0);
        assert!(dark.defects().contains(&(50, 60)));
        assert!(dark.defect_fraction() < 0.005, "{}", dark.defect_fraction());
    }

    #[test]
    fn an_rggb_defect_maps_the_pixel_of_the_summed_frame_its_cell_sums_into() {
        let mut pixels = master(500, 1.0, 5);
        pixels[[41, 50]] += 100;
        pixels[[40, 51]] += 100;
        pixels[[99, 30]] += 100;
        let dark = Dark::new(pixels, SensorType::Rggb, 3.0);
        assert_eq!(dark.defects(), [(20, 25), (49, 15)]);
        assert_eq!(dark.defect_fraction(), 2.0 / 3000.0);
    }

    #[test]
    fn an_rggb_defect_in_the_half_cell_left_out_maps_nothing() {
        let mut pixels = gaussian_noise((101, 121), 500.0, 1.0, 6);
        pixels[[100, 40]] += 100;
        pixels[[30, 120]] += 100;
        let dark = Dark::new(pixels, SensorType::Rggb, 3.0);
        assert_eq!(dark.defects(), []);
    }

    #[test]
    fn the_share_of_defects_counts_the_measured_frames_pixels() {
        let mut pixels = master(500, 1.0, 7);
        for col in (0..120).step_by(10) {
            pixels[[50, col]] += 100;
        }
        let dark = Dark::new(pixels, SensorType::Monochrome, 3.0);
        assert_eq!(dark.defects().len(), 12);
        assert_eq!(dark.defect_fraction(), 12.0 / 12_000.0);
    }

    #[test]
    fn defects_mapped_before_are_kept_in_row_major_order() {
        let dark = Dark::with_defects(
            Array2::zeros((4, 4)),
            SensorType::Monochrome,
            vec![(3, 1), (0, 2), (3, 1)],
        );
        assert_eq!(dark.defects(), [(0, 2), (3, 1)]);
    }

    #[test]
    fn the_ring_holds_eighty_pixels_inside_the_frame() {
        assert_eq!(ring_cells((50, 50), (100, 120)).count(), 80);
        assert_eq!(ring_cells((0, 0), (100, 120)).count(), 21);
        let ring: Vec<_> = ring_cells((50, 50), (100, 120)).collect();
        assert!(ring
            .iter()
            .all(|&(r, c)| r.abs_diff(50).max(c.abs_diff(50)) == 10));
    }

    #[test]
    fn a_master_with_no_ring_inside_maps_nothing() {
        let mut pixels = Array2::from_elem((5, 5), 500);
        pixels[[2, 2]] = 5_000;
        let dark = Dark::new(pixels, SensorType::Monochrome, 1.0);
        assert_eq!(dark.defects(), []);
    }
}
