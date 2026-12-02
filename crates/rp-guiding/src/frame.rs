//! The frame the guider measures: the camera's frame read for its sensor
//! type, less its master dark when one serves it, its pixels at full
//! scale marked, and its background. See `docs/services/guider.md`
//! (Sensor handling, Darks, Star selection and measurement).

use std::sync::Arc;

use ndarray::{Array2, ArrayView2};
use rp_image_analysis::background::BackgroundStats;
use rp_image_analysis::pixel::Pixel;
use rp_image_analysis::saturation::saturation_level;

use crate::background::sampled_background;
use crate::dark::Dark;

/// How the guider reads a camera's frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SensorType {
    /// The frame as read.
    Monochrome,
    /// A Bayer mosaic read unbinned: each 2×2 cell is summed into one
    /// pixel, a luminance frame wherever the cells start.
    Rggb,
}

/// Why a camera's frame cannot be measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The frame has no pixel, or an RGGB frame no whole 2×2 cell.
    #[error("the frame has no pixels to measure")]
    Empty,
    /// The master dark is not of the frame's size.
    #[error("the master dark is {dark_width} × {dark_height}, and the frame {width} × {height}")]
    DarkSize {
        width: usize,
        height: usize,
        dark_width: usize,
        dark_height: usize,
    },
}

/// A frame ready to measure.
#[derive(Debug, Clone)]
pub struct Frame {
    pixels: Array2<i32>,
    full_scale: Array2<bool>,
    background: BackgroundStats,
    /// The defects of the master dark taken from it, in row-major order.
    defects: Arc<[(usize, usize)]>,
}

impl Frame {
    /// Reads `camera`, a frame of a sensor of type `sensor`. A pixel is at
    /// full scale when it is at or above the camera frame's saturation
    /// level: its own clip, or `max_adu`, or the lower of the two. A
    /// summed pixel is at full scale when any of its four is. An RGGB
    /// frame's odd last row or column, half a cell, is left out.
    ///
    /// # Errors
    ///
    /// [`FrameError::Empty`] when nothing is left to measure.
    pub fn new<T: Pixel>(
        camera: &ArrayView2<T>,
        sensor: SensorType,
        max_adu: Option<u32>,
    ) -> Result<Self, FrameError> {
        Self::read(camera, sensor, max_adu, None)
    }

    /// Reads `camera` for the sensor type of `dark`, as [`Frame::new`]
    /// does, with each of its pixels less the master's pixel at the same
    /// place, as a signed value, before an RGGB frame is summed. Full
    /// scale is judged on the camera's frame before the subtraction. The
    /// master's defects are hot pixels in every selection on the frame.
    ///
    /// # Errors
    ///
    /// [`FrameError::DarkSize`] when the master is not of the camera
    /// frame's size, and [`FrameError::Empty`] when nothing is left to
    /// measure.
    pub fn with_dark<T: Pixel>(
        camera: &ArrayView2<T>,
        max_adu: Option<u32>,
        dark: &Dark,
    ) -> Result<Self, FrameError> {
        let ((rows, cols), (dark_rows, dark_cols)) = (camera.dim(), dark.pixels().dim());
        if (rows, cols) != (dark_rows, dark_cols) {
            return Err(FrameError::DarkSize {
                width: cols,
                height: rows,
                dark_width: dark_cols,
                dark_height: dark_rows,
            });
        }
        Self::read(camera, dark.sensor(), max_adu, Some(dark))
    }

    fn read<T: Pixel>(
        camera: &ArrayView2<T>,
        sensor: SensorType,
        max_adu: Option<u32>,
        dark: Option<&Dark>,
    ) -> Result<Self, FrameError> {
        let level = saturation_level(camera, max_adu);
        let at_full_scale = |value: T| level.is_some_and(|level| value.to_u32() >= level);
        let master = dark.map(Dark::pixels);
        let less_dark = |(at, value): ((usize, usize), &T)| {
            let dark = master
                .as_ref()
                .and_then(|master| master.get(at).copied())
                .unwrap_or(0);
            i64::from(value.to_u32()).saturating_sub(i64::from(dark))
        };
        let (pixels, full_scale) = match sensor {
            SensorType::Monochrome => (
                Array2::from_shape_vec(
                    camera.dim(),
                    camera
                        .indexed_iter()
                        .map(|cell| to_i32(less_dark(cell)))
                        .collect(),
                )
                .map_err(|_| FrameError::Empty)?,
                camera.mapv(at_full_scale),
            ),
            SensorType::Rggb => sum_cells(camera, at_full_scale, less_dark),
        };
        let background = sampled_background(&pixels.view()).ok_or(FrameError::Empty)?;
        Ok(Self {
            pixels,
            full_scale,
            background,
            defects: dark.map_or_else(|| Arc::from([]), Dark::shared_defects),
        })
    }

    /// The pixels measured, indexed `[[y, x]]`.
    #[must_use]
    pub fn pixels(&self) -> ArrayView2<'_, i32> {
        self.pixels.view()
    }

    /// The background, from a sample of the pixels.
    #[must_use]
    pub const fn background(&self) -> &BackgroundStats {
        &self.background
    }

    /// Whether the pixel at `row`, `col` is at full scale.
    pub(crate) fn at_full_scale(&self, row: usize, col: usize) -> bool {
        self.full_scale.get((row, col)).copied().unwrap_or(false)
    }

    /// The defects of the master dark taken from the frame, as `(row,
    /// column)` in row-major order; none without a master.
    #[must_use]
    pub fn defects(&self) -> &[(usize, usize)] {
        &self.defects
    }
}

/// Each 2×2 cell of `camera` summed into one pixel, each camera pixel as
/// `value` reads it, and whether any of the four is at full scale.
fn sum_cells<T: Pixel>(
    camera: &ArrayView2<T>,
    at_full_scale: impl Fn(T) -> bool,
    value: impl Fn(((usize, usize), &T)) -> i64,
) -> (Array2<i32>, Array2<bool>) {
    let (rows, cols) = camera.dim();
    let shape = (rows.div_euclid(2), cols.div_euclid(2));
    let cell = |(row, col): (usize, usize)| {
        let (top, left) = (row.saturating_mul(2), col.saturating_mul(2));
        [
            (top, left),
            (top, left.saturating_add(1)),
            (top.saturating_add(1), left),
            (top.saturating_add(1), left.saturating_add(1)),
        ]
        .into_iter()
        .filter_map(|at| camera.get(at).map(|pixel| (at, pixel)))
    };
    let sums = Array2::from_shape_fn(shape, |at| {
        to_i32(cell(at).fold(0_i64, |sum, pixel| sum.saturating_add(value(pixel))))
    });
    let full_scale =
        Array2::from_shape_fn(shape, |at| cell(at).any(|(_, pixel)| at_full_scale(*pixel)));
    (sums, full_scale)
}

/// A pixel's value as the measured frame holds it, held to `i32`. A sum
/// of four 16-bit pixels, less their dark, fits.
fn to_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(if value < 0 { i32::MIN } else { i32::MAX })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use ndarray::array;

    #[test]
    fn a_monochrome_frame_is_read_as_it_is() {
        let camera = array![[10_u16, 20, 30], [40, 50, 60]];
        let frame = Frame::new(&camera.view(), SensorType::Monochrome, None).unwrap();
        assert_eq!(frame.pixels(), array![[10, 20, 30], [40, 50, 60]]);
        assert!(!frame.at_full_scale(1, 2));
    }

    #[test]
    fn a_monochrome_pixel_at_max_adu_is_at_full_scale() {
        let camera = array![[10_u16, 20, 60], [40, 50, 61]];
        let frame = Frame::new(&camera.view(), SensorType::Monochrome, Some(60)).unwrap();
        assert!(frame.at_full_scale(0, 2));
        assert!(frame.at_full_scale(1, 2));
        assert!(!frame.at_full_scale(1, 1));
    }

    #[test]
    fn an_rggb_frame_sums_its_cells_and_leaves_out_half_a_cell() {
        let camera = array![[1_u16, 2, 3, 4, 99], [5, 6, 7, 8, 99], [99, 99, 99, 99, 99],];
        let frame = Frame::new(&camera.view(), SensorType::Rggb, None).unwrap();
        assert_eq!(frame.pixels(), array![[14, 22]]);
    }

    #[test]
    fn an_rggb_cell_whose_green_clips_is_at_full_scale_below_four_times_the_level() {
        let camera = array![[100_u16, 1000, 100, 100], [100, 100, 100, 100]];
        let frame = Frame::new(&camera.view(), SensorType::Rggb, Some(1000)).unwrap();
        assert_eq!(frame.pixels(), array![[1300, 400]]);
        assert!(frame.at_full_scale(0, 0));
        assert!(!frame.at_full_scale(0, 1));
    }

    #[test]
    fn a_monochrome_frame_is_read_less_its_dark_as_signed_values() {
        let camera = array![[10_u16, 20, 30], [40, 50, 60]];
        let dark = Dark::with_defects(
            array![[5, 25, 0], [40, 0, -10]],
            SensorType::Monochrome,
            vec![(1, 2)],
        );
        let frame = Frame::with_dark(&camera.view(), None, &dark).unwrap();
        assert_eq!(frame.pixels(), array![[5, -5, 30], [0, 50, 70]]);
        assert_eq!(frame.defects(), [(1, 2)]);
    }

    #[test]
    fn an_rggb_frame_is_summed_after_its_dark_is_taken() {
        let camera = array![[100_u16, 1000, 100, 100], [100, 100, 100, 100]];
        let dark = Dark::with_defects(
            array![[50, 50, 50, 50], [50, 50, 50, 400]],
            SensorType::Rggb,
            Vec::new(),
        );
        let frame = Frame::with_dark(&camera.view(), Some(1000), &dark).unwrap();
        assert_eq!(frame.pixels(), array![[1100, -150]]);
        assert!(frame.at_full_scale(0, 0));
    }

    /// Full scale is judged on the camera's frame: a hot pixel that clips
    /// in the frame and in the master is at full scale though their
    /// difference is nothing.
    #[test]
    fn full_scale_is_judged_before_the_dark_is_taken() {
        let camera = array![[100_u16, 4000], [100, 100]];
        let dark = Dark::with_defects(
            array![[100, 4000], [100, 100]],
            SensorType::Monochrome,
            Vec::new(),
        );
        let frame = Frame::with_dark(&camera.view(), Some(4000), &dark).unwrap();
        assert_eq!(frame.pixels(), array![[0, 0], [0, 0]]);
        assert!(frame.at_full_scale(0, 1));
    }

    #[test]
    fn a_dark_of_another_size_is_refused() {
        let camera = array![[10_u16, 20, 30], [40, 50, 60]];
        let dark = Dark::with_defects(array![[1, 2], [3, 4]], SensorType::Monochrome, Vec::new());
        assert_eq!(
            Frame::with_dark(&camera.view(), None, &dark).unwrap_err(),
            FrameError::DarkSize {
                width: 3,
                height: 2,
                dark_width: 2,
                dark_height: 2
            }
        );
    }

    #[test]
    fn a_frame_without_a_dark_has_no_defects() {
        let camera = array![[10_u16, 20], [40, 50]];
        let frame = Frame::new(&camera.view(), SensorType::Monochrome, None).unwrap();
        assert_eq!(frame.defects(), []);
    }

    #[test]
    fn a_frame_with_nothing_to_measure_is_refused() {
        let camera = ndarray::Array2::<u16>::zeros((1, 5));
        assert_eq!(
            Frame::new(&camera.view(), SensorType::Rggb, None).unwrap_err(),
            FrameError::Empty
        );
    }
}
