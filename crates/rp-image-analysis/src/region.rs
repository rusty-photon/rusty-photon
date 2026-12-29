//! The brightest part of a region of a frame, stars left out, and how
//! many of the region's pixels reach given levels.
//!
//! `rp` measures the part of a frame its target covers with it: see
//! `docs/services/rp.md` (The target's highlight).
//!
//! The brightest part is the largest median of a 5 × 5 px window, which a
//! hot pixel or a cosmic-ray hit does not reach. A frame holds tens of
//! millions of windows, so a window's median is taken only when it can
//! beat the largest found so far: 13 of its 25 pixels must then exceed
//! that, so one of its rows has at least 3 that do, and one pass along
//! the rows finds those. A coarse grid of windows measured first puts the
//! value to beat near the region's brightest part from the start.
//!
//! A star is left out in either of two ways. The caller masks the ones it
//! has measured or knows by their clipped discs ([`crate::clipped`]). The ones it cannot have, because on a bright part of the
//! region they are one detection with it, are told by falling away around
//! them as a star does ([`Compact`]).

use std::ops::Range;

use ndarray::{s, ArrayView2};

use super::aperture::{coordinate, indices_between};
use super::pixel::Pixel;

/// How far a window reaches from its centre (px).
const WINDOW_REACH: usize = 2;

/// The pixels of a window.
const WINDOW_PIXELS: usize = 25;

/// The place of a window's median among its sorted pixels.
const MEDIAN: usize = WINDOW_PIXELS / 2;

/// How many pixels of one row of a window exceed a value its median
/// exceeds, in at least one of its rows: 13 pixels over 5 rows.
const ROW_QUORUM: u32 = 3;

/// The last five pixels along a row, one bit each.
const LAST_FIVE: u8 = 0b1_1111;

/// The spacing (px) of the windows measured first.
const SEED_STEP: usize = 16;

/// The pixels of a ring a place is held against.
const RING_POINTS: u32 = 16;
const RING_POINTS_LEN: usize = 16;

/// The ring by which a star has fallen away, in its half-flux radii: to 2 %
/// of its height for a Moffat star of exponent 3, where a Gaussian patch
/// 1.8 times as wide is at 26 %.
const NEAR_RING: f64 = 2.5;

/// The ring on what a star stands on, in its half-flux radii.
pub const FAR_RING: f64 = 5.0;

/// The least part of its rise above the far ring that a star has over the
/// near one.
const STEEPEST: f64 = 0.75;

/// The largest part of its height above the background by which a place
/// that is no star rises above the far ring.
const LARGEST_RISE: f64 = 1.0 / 3.0;

/// The rise, in the background's standard deviations, that is noise.
const NOISE_RISE: f64 = 3.0;

/// How much further than the ellipse the rows are read (px), so that every
/// row of a window centred in it is: a window's corner lies 2.83 px from
/// its centre, and an ellipse of longer semi-axes gains a little less than
/// their growth between them.
const READ_MARGIN: f64 = 4.0;

/// A disc on the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Disc {
    /// The centre along the columns.
    pub x: f64,
    /// The centre along the rows.
    pub y: f64,
    pub radius: f64,
}

impl From<Disc> for Ellipse {
    fn from(disc: Disc) -> Self {
        Self {
            x: disc.x,
            y: disc.y,
            radius_x: disc.radius,
            radius_y: disc.radius,
        }
    }
}

/// An ellipse on the frame, its axes along the columns and the rows: a
/// disc on the sky, seen through pixels that need not be square.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ellipse {
    /// The centre along the columns.
    pub x: f64,
    /// The centre along the rows.
    pub y: f64,
    /// The semi-axis along the columns (px).
    pub radius_x: f64,
    /// The semi-axis along the rows (px).
    pub radius_y: f64,
}

impl Ellipse {
    /// The columns, of `cols`, that the ellipse covers in row `r`.
    pub(crate) fn columns(&self, r: usize, cols: usize) -> Range<usize> {
        let across = coordinate(r)
            .map(|row| (row - self.y) / self.radius_y)
            .map(|v| v.mul_add(-v, 1.0))
            .filter(|rest| *rest >= 0.0);
        across.map_or(0..0, |rest| {
            let half = self.radius_x * rest.sqrt();
            indices_between(self.x - half, self.x + half, cols)
        })
    }

    /// Whether the ellipse covers column `x` of row `y`.
    #[must_use]
    pub fn contains(&self, x: f64, y: f64) -> bool {
        ((x - self.x) / self.radius_x).hypot((y - self.y) / self.radius_y) <= 1.0
    }

    /// The rows, of `rows`, that the ellipse reaches.
    pub(crate) fn rows(&self, rows: usize) -> Range<usize> {
        indices_between(self.y - self.radius_y, self.y + self.radius_y, rows)
    }

    fn grown(&self, by: f64) -> Self {
        Self {
            radius_x: self.radius_x + by,
            radius_y: self.radius_y + by,
            ..*self
        }
    }
}

/// What tells a star that is not masked from the region it is on.
///
/// Such a star, a hot pixel and a cosmic-ray hit rise above the pixels
/// five star radii from them by more than a third of their own height
/// above the background, and have lost three quarters of that rise at two and
/// a half. A wider part of the region has not, whatever its height.
/// Nor has a star clipped so far out that its light at two and a half
/// radii is still a quarter of the clip: it is taken for the region, unless
/// the caller masks it ([`crate::clipped`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Compact {
    /// The half-flux radius of a star on the frame (px).
    pub star_radius: f64,
    /// The frame's background (ADU).
    pub background: f64,
    /// Its standard deviation (ADU).
    pub noise: f64,
}

/// What is left out of a region, and what is not.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeftOut<'a> {
    /// The stars already known: no pixel inside one is measured.
    pub masked: &'a [Disc],
    /// How to tell the others; `None` to leave out no other.
    pub compact: Option<Compact>,
    /// Where a compact place belongs to the region: it is measured there.
    pub kept: &'a [Ellipse],
}

/// The window with the largest median.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Peak {
    /// The window's median (ADU).
    pub value: f64,
    /// The column of the window's centre.
    pub x: usize,
    /// The row of the window's centre.
    pub y: usize,
}

/// What a region of a frame holds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region<const LEVELS: usize> {
    /// The region's pixels on the frame, masked ones included.
    pub pixels: u64,
    /// Those of them that are masked.
    pub masked: u64,
    /// The largest median of a 5 × 5 window centred in the region, wholly
    /// on the frame, that holds no masked pixel and is not compact. `None`
    /// when there is no such window.
    pub peak: Option<Peak>,
    /// For each level asked, how many pixels of the region, neither masked
    /// nor compact, are at or above it. `None` for a level not given.
    pub at_or_above: [Option<u64>; LEVELS],
}

/// Measure the part of `view` inside `region`, but for what is `left_out`,
/// and count its pixels at the `levels` (ADU).
#[must_use]
pub fn measure_region<T: Pixel, const LEVELS: usize>(
    view: &ArrayView2<T>,
    region: &Ellipse,
    left_out: &LeftOut<'_>,
    levels: [Option<f64>; LEVELS],
) -> Region<LEVELS> {
    let (rows, cols) = view.dim();
    let mask = Mask::of(left_out.masked, (rows, cols));
    let around = left_out
        .compact
        .map(|compact| Around::new(view, left_out.kept, compact));
    let (mut pixels, mut free) = (0_usize, 0_usize);
    let mut counts = levels.map(|level| level.map(|_| 0_usize));
    let lowest = levels.iter().flatten().copied().fold(f64::NAN, f64::min);
    for r in region.rows(rows) {
        let columns = region.columns(r, cols);
        pixels = pixels.saturating_add(columns.len());
        for run in mask.free_runs(r, columns) {
            free = free.saturating_add(run.len());
            for (c, value) in run.clone().zip(view.slice(s![r, run])) {
                let value = value.to_f64();
                // Never so when no level is asked: `lowest` is no number.
                if value >= lowest && !is_compact(around.as_ref(), (r, c), value) {
                    for (level, count) in levels.iter().zip(&mut counts) {
                        if let Some((level, count)) = level.zip(count.as_mut()) {
                            *count = count.saturating_add(usize::from(value >= level));
                        }
                    }
                }
            }
        }
    }
    Region {
        pixels: count_of(pixels),
        masked: count_of(pixels.saturating_sub(free)),
        peak: Search::new(view, region, &mask, around.as_ref()).run(),
        at_or_above: counts.map(|count| count.map(count_of)),
    }
}

fn count_of(pixels: usize) -> u64 {
    u64::try_from(pixels).unwrap_or(u64::MAX)
}

/// The masked columns of each row, in order and apart from one another.
struct Mask {
    rows: Vec<Vec<Range<usize>>>,
}

impl Mask {
    fn of(discs: &[Disc], (rows, cols): (usize, usize)) -> Self {
        let mut spans: Vec<Vec<Range<usize>>> = vec![Vec::new(); rows];
        for disc in discs {
            let disc = Ellipse::from(*disc);
            for r in disc.rows(rows) {
                let columns = disc.columns(r, cols);
                if let Some(row) = spans.get_mut(r).filter(|_| !columns.is_empty()) {
                    row.push(columns);
                }
            }
        }
        for row in &mut spans {
            row.sort_by_key(|span| span.start);
            row.dedup_by(|next, kept| {
                let joined = next.start <= kept.end;
                if joined {
                    kept.end = kept.end.max(next.end);
                }
                joined
            });
        }
        Self { rows: spans }
    }

    fn row(&self, r: usize) -> &[Range<usize>] {
        self.rows.get(r).map_or(&[], Vec::as_slice)
    }

    /// Whether a masked pixel of row `r` lies in `columns`.
    fn touches(&self, r: usize, columns: &Range<usize>) -> bool {
        self.row(r)
            .iter()
            .any(|span| span.start < columns.end && columns.start < span.end)
    }

    /// The parts of `columns` in row `r` that are not masked.
    fn free_runs(&self, r: usize, columns: Range<usize>) -> Vec<Range<usize>> {
        let mut runs = Vec::new();
        let mut from = columns.start;
        for span in self.row(r) {
            if span.end <= from {
                continue;
            }
            if span.start >= columns.end {
                break;
            }
            if span.start > from {
                runs.push(from..span.start);
            }
            from = span.end;
        }
        if from < columns.end {
            runs.push(from..columns.end);
        }
        runs
    }
}

/// The test of a place against the pixels around it.
struct Around<'a, T: Pixel> {
    view: &'a ArrayView2<'a, T>,
    kept: &'a [Ellipse],
    compact: Compact,
    near: Ring,
    far: Ring,
}

impl<'a, T: Pixel> Around<'a, T> {
    fn new(view: &'a ArrayView2<'a, T>, kept: &'a [Ellipse], compact: Compact) -> Self {
        let longest = view.nrows().max(view.ncols());
        Self {
            view,
            kept,
            compact,
            near: Ring::new(NEAR_RING * compact.star_radius, longest),
            far: Ring::new(FAR_RING * compact.star_radius, longest),
        }
    }

    /// Whether `value`, found at `(r, c)`, is a star's or a stray pixel's
    /// and not the region's.
    fn is_compact(&self, (r, c): (usize, usize), value: f64) -> bool {
        let Some(far) = self.far.median(self.view, (r, c)) else {
            return false;
        };
        let rise = value - far;
        rise > LARGEST_RISE * (value - self.compact.background)
            && rise > NOISE_RISE * self.compact.noise
            && self
                .near
                .median(self.view, (r, c))
                .is_some_and(|near| value - near >= STEEPEST * rise)
            && !self.is_kept((r, c))
    }

    fn is_kept(&self, (r, c): (usize, usize)) -> bool {
        coordinate(c)
            .zip(coordinate(r))
            .is_some_and(|(x, y)| self.kept.iter().any(|kept| kept.contains(x, y)))
    }
}

/// [`Around::is_compact`], and never so when nothing tells.
fn is_compact<T: Pixel>(around: Option<&Around<'_, T>>, at: (usize, usize), value: f64) -> bool {
    around.is_some_and(|around| around.is_compact(at, value))
}

/// The pixels at one distance from a place.
struct Ring {
    /// Each as many rows and columns past the corner `back` before the
    /// ring's centre.
    pixels: Vec<(usize, usize)>,
    back: usize,
}

impl Ring {
    /// The ring of `radius` px on a frame whose longer side is `longest`.
    fn new(radius: f64, longest: usize) -> Self {
        // One past the last whole number of pixels the ring reaches.
        let back = indices_between(0.0, radius, longest).end;
        let pixels = coordinate(back).map_or_else(Vec::new, |centre| {
            let side = back.saturating_mul(2).saturating_add(1);
            let nearest = |at: f64| indices_between(at - 0.5, at + 0.5, side).start;
            (0..RING_POINTS)
                .map(|point| {
                    let angle = std::f64::consts::TAU * f64::from(point) / f64::from(RING_POINTS);
                    (
                        nearest(radius.mul_add(angle.sin(), centre)),
                        nearest(radius.mul_add(angle.cos(), centre)),
                    )
                })
                .collect()
        });
        Self { pixels, back }
    }

    /// The median of the ring's pixels around `(r, c)` that are on the
    /// frame, the upper of an even count: it makes a place less of a star.
    fn median<T: Pixel>(&self, view: &ArrayView2<T>, (r, c): (usize, usize)) -> Option<f64> {
        let mut values = [0.0; RING_POINTS_LEN];
        let on_frame = self.pixels.iter().filter_map(|(down, right)| {
            let row = r.saturating_add(*down).checked_sub(self.back)?;
            let column = c.saturating_add(*right).checked_sub(self.back)?;
            view.get((row, column)).map(|value| value.to_f64())
        });
        let mut seen = 0_usize;
        for (slot, value) in values.iter_mut().zip(on_frame) {
            *slot = value;
            seen = seen.saturating_add(1);
        }
        let values = values.get_mut(..seen).filter(|seen| !seen.is_empty())?;
        let (_, median, _) = values.select_nth_unstable_by(seen / 2, f64::total_cmp);
        Some(*median)
    }
}

/// The search for the window with the largest median.
struct Search<'a, T: Pixel> {
    view: &'a ArrayView2<'a, T>,
    region: &'a Ellipse,
    mask: &'a Mask,
    around: Option<&'a Around<'a, T>>,
    best: Option<Peak>,
}

impl<'a, T: Pixel> Search<'a, T> {
    const fn new(
        view: &'a ArrayView2<'a, T>,
        region: &'a Ellipse,
        mask: &'a Mask,
        around: Option<&'a Around<'a, T>>,
    ) -> Self {
        Self {
            view,
            region,
            mask,
            around,
            best: None,
        }
    }

    fn run(mut self) -> Option<Peak> {
        let (rows, cols) = self.view.dim();
        for r in self.region.rows(rows).step_by(SEED_STEP) {
            for c in self.region.columns(r, cols).step_by(SEED_STEP) {
                self.consider(r, c);
            }
        }
        let read = self.region.grown(READ_MARGIN);
        for r in read.rows(rows) {
            for run in self.mask.free_runs(r, read.columns(r, cols)) {
                self.scan(r, run);
            }
        }
        self.best
    }

    /// The value a window has to beat.
    fn to_beat(&self) -> f64 {
        self.best.map_or(f64::NEG_INFINITY, |peak| peak.value)
    }

    /// Consider every window that has [`ROW_QUORUM`] pixels in this run of
    /// row `r` above the value to beat.
    fn scan(&mut self, r: usize, run: Range<usize>) {
        let view = self.view;
        let mut above = 0_u8;
        let mut to_beat = self.to_beat();
        for (c, value) in run.clone().zip(view.slice(s![r, run])) {
            above = ((above << 1) | u8::from(value.to_f64() > to_beat)) & LAST_FIVE;
            if above.count_ones() < ROW_QUORUM {
                continue;
            }
            let Some(centre) = c.checked_sub(WINDOW_REACH) else {
                continue;
            };
            for row in window_of(r) {
                self.consider(row, centre);
            }
            to_beat = self.to_beat();
        }
    }

    /// Keep the window centred on `(r, c)` when it qualifies and its
    /// median is the largest yet.
    fn consider(&mut self, r: usize, c: usize) {
        let (rows, cols) = self.view.dim();
        let window = window_of(c);
        if r < WINDOW_REACH
            || c < WINDOW_REACH
            || window_of(r).end > rows
            || window.end > cols
            || !self.region.columns(r, cols).contains(&c)
        {
            return;
        }
        let to_beat = self.to_beat();
        let mut values = [0.0; WINDOW_PIXELS];
        let pixels = self.view.slice(s![window_of(r), window.clone()]);
        for (slot, value) in values.iter_mut().zip(pixels.iter()) {
            *slot = value.to_f64();
        }
        if values.iter().filter(|value| **value > to_beat).count() <= MEDIAN
            || window_of(r).any(|row| self.mask.touches(row, &window))
        {
            return;
        }
        let (_, median, _) = values.select_nth_unstable_by(MEDIAN, f64::total_cmp);
        if is_compact(self.around, (r, c), *median) {
            return;
        }
        self.best = Some(Peak {
            value: *median,
            x: c,
            y: r,
        });
    }
}

/// The five indices around `centre`, fewer at the start of the axis.
const fn window_of(centre: usize) -> Range<usize> {
    centre.saturating_sub(WINDOW_REACH)..centre.saturating_add(WINDOW_REACH).saturating_add(1)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use ndarray::Array2;

    /// A frame of `rows` × `cols` at 1000 ADU with noise of up to ±50, the
    /// same every run.
    fn noisy(rows: usize, cols: usize) -> Array2<u16> {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        Array2::from_shape_fn((rows, cols), |_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            950 + (state % 101) as u16
        })
    }

    fn fill(frame: &mut Array2<u16>, x: Range<usize>, y: Range<usize>, value: u16) {
        for r in y {
            for c in x.clone() {
                frame[[r, c]] = value;
            }
        }
    }

    const fn disc(x: f64, y: f64, radius: f64) -> Disc {
        Disc { x, y, radius }
    }

    const fn circle(x: f64, y: f64, radius: f64) -> Ellipse {
        Ellipse {
            x,
            y,
            radius_x: radius,
            radius_y: radius,
        }
    }

    /// The `masked` discs left out, and nothing else.
    const fn only(masked: &[Disc]) -> LeftOut<'_> {
        LeftOut {
            masked,
            compact: None,
            kept: &[],
        }
    }

    /// Stars of 2 px told from what they are on, but where they are `kept`.
    const fn with_compact(kept: &[Ellipse]) -> LeftOut<'_> {
        LeftOut {
            masked: &[],
            compact: Some(Compact {
                star_radius: 2.0,
                background: 1000.0,
                noise: 10.0,
            }),
            kept,
        }
    }

    /// Add a Gaussian of `sigma` px and `peak` ADU at column `x`, row `y`.
    fn add(frame: &mut Array2<u16>, (x, y): (f64, f64), sigma: f64, peak: f64) {
        for ((r, c), value) in frame.indexed_iter_mut() {
            let d2 = (c as f64 - x).powi(2) + (r as f64 - y).powi(2);
            let added = peak * (-d2 / (2.0 * sigma * sigma)).exp();
            *value = (f64::from(*value) + added).min(60_000.0) as u16;
        }
    }

    fn peak_of(frame: &Array2<u16>, region: &Ellipse, masked: &[Disc]) -> Option<Peak> {
        measure_region(&frame.view(), region, &only(masked), []).peak
    }

    /// Every window's median, one by one: what the search must find.
    fn largest_median(frame: &Array2<u16>, region: &Ellipse, masked: &[Disc]) -> Option<f64> {
        let (rows, cols) = frame.dim();
        let inside = |r: usize, c: usize| {
            let across = (c as f64 - region.x) / region.radius_x;
            let down = (r as f64 - region.y) / region.radius_y;
            across * across + down * down <= 1.0
        };
        let is_masked = |r: usize, c: usize| {
            masked
                .iter()
                .any(|d| (c as f64 - d.x).hypot(r as f64 - d.y) <= d.radius)
        };
        let mut largest: Option<f64> = None;
        for r in 2..rows - 2 {
            for c in 2..cols - 2 {
                let window: Vec<_> = (r - 2..=r + 2)
                    .flat_map(|y| (c - 2..=c + 2).map(move |x| (y, x)))
                    .collect();
                if !inside(r, c) || window.iter().any(|&(y, x)| is_masked(y, x)) {
                    continue;
                }
                let mut values: Vec<u16> = window.iter().map(|&at| frame[at]).collect();
                values.sort_unstable();
                let median = f64::from(values[12]);
                largest = Some(largest.map_or(median, |l| l.max(median)));
            }
        }
        largest
    }

    #[test]
    fn the_peak_is_the_largest_window_median() {
        let mut frame = noisy(120, 150);
        // A slope, so the brightest window is at no special place.
        for ((r, c), value) in frame.indexed_iter_mut() {
            *value += (r + 2 * c) as u16;
        }
        for (region, masked) in [
            (circle(75.0, 60.0, 40.0), vec![]),
            (circle(0.0, 0.0, 30.0), vec![]),
            (circle(140.0, 110.0, 300.0), vec![disc(145.0, 115.0, 9.0)]),
            (
                Ellipse {
                    x: 70.3,
                    y: 50.8,
                    radius_x: 60.0,
                    radius_y: 15.0,
                },
                vec![disc(120.0, 50.0, 12.0), disc(110.0, 55.0, 6.5)],
            ),
            (circle(60.0, 60.0, 1.0), vec![]),
        ] {
            let found = peak_of(&frame, &region, &masked).map(|peak| peak.value);
            assert!(found.is_some(), "{region:?}");
            assert_eq!(
                found,
                largest_median(&frame, &region, &masked),
                "{region:?}"
            );
        }
    }

    #[test]
    fn the_peak_is_placed_at_its_window_s_centre() {
        let mut frame = Array2::from_elem((60, 80), 1000_u16);
        fill(&mut frame, 40..45, 20..25, 5000);
        let peak = peak_of(&frame, &circle(40.0, 30.0, 25.0), &[]).unwrap();
        // Any window with 13 of the patch's 25 pixels has its value.
        assert_eq!(peak.value, 5000.0);
        assert!(
            peak.x.abs_diff(42) <= 2 && peak.y.abs_diff(22) <= 2,
            "{peak:?}"
        );
    }

    #[test]
    fn up_to_twelve_bright_pixels_do_not_reach_the_peak() {
        let mut frame = Array2::from_elem((60, 60), 1000_u16);
        fill(&mut frame, 30..34, 30..33, 60_000);
        let region = circle(30.0, 30.0, 20.0);
        assert_eq!(peak_of(&frame, &region, &[]).unwrap().value, 1000.0);
        frame[[33, 30]] = 60_000;
        assert_eq!(peak_of(&frame, &region, &[]).unwrap().value, 60_000.0);
    }

    #[test]
    fn a_bright_patch_outside_the_region_is_not_its_peak() {
        let mut frame = Array2::from_elem((80, 80), 1000_u16);
        fill(&mut frame, 60..70, 60..70, 9000);
        assert_eq!(
            peak_of(&frame, &circle(30.0, 30.0, 20.0), &[])
                .unwrap()
                .value,
            1000.0
        );
    }

    #[test]
    fn masked_pixels_are_in_no_window_and_no_count() {
        let mut frame = Array2::from_elem((80, 80), 1000_u16);
        fill(&mut frame, 35..46, 35..46, 60_000);
        let region = circle(40.0, 40.0, 30.0);
        let mask = [disc(40.0, 40.0, 9.0)];
        let measured = measure_region(&frame.view(), &region, &only(&mask), [Some(60_000.0)]);
        assert_eq!(measured.peak.unwrap().value, 1000.0);
        assert_eq!(measured.at_or_above, [Some(0)]);
        // The pixels within 9 px of a pixel's centre.
        assert_eq!(measured.masked, 253);
        let open = measure_region(&frame.view(), &region, &only(&[]), [Some(60_000.0)]);
        assert_eq!(open.at_or_above, [Some(121)]);
        assert_eq!(open.masked, 0);
        assert_eq!(open.pixels, measured.pixels);
    }

    #[test]
    fn a_pixel_under_two_masks_is_counted_once() {
        let frame = Array2::from_elem((80, 80), 1000_u16);
        let region = circle(40.0, 40.0, 30.0);
        let once = [disc(40.0, 40.0, 9.0)];
        let twice = [disc(40.0, 40.0, 9.0), disc(40.0, 40.0, 5.0), once[0]];
        let masked = |discs: &[Disc]| {
            measure_region::<_, 0>(&frame.view(), &region, &only(discs), []).masked
        };
        assert_eq!(masked(&twice), masked(&once));
    }

    #[test]
    fn a_level_counts_the_pixels_at_it_and_above() {
        let mut frame = Array2::from_elem((40, 40), 1000_u16);
        frame[[20, 20]] = 5000;
        frame[[20, 21]] = 5001;
        frame[[20, 22]] = 4999;
        frame[[0, 0]] = 60_000;
        let measured = measure_region(
            &frame.view(),
            &circle(20.0, 20.0, 10.0),
            &only(&[]),
            [Some(5000.0), Some(5000.5), None],
        );
        assert_eq!(measured.at_or_above, [Some(2), Some(1), None]);
    }

    #[test]
    fn a_star_on_a_bright_region_is_neither_its_peak_nor_counted() {
        let mut frame = noisy(200, 200);
        add(&mut frame, (100.0, 100.0), 40.0, 9000.0);
        let region = circle(100.0, 100.0, 90.0);
        let bare = measure_region(&frame.view(), &region, &with_compact(&[]), [Some(50_000.0)]);
        add(&mut frame, (110.0, 95.0), 2.0, 60_000.0);
        let starred = measure_region(&frame.view(), &region, &with_compact(&[]), [Some(50_000.0)]);
        let (bare, starred) = (bare.peak.unwrap(), starred);
        assert!(bare.value > 9500.0, "{bare:?}");
        // The star's wings lift it by less than half the region's height.
        let peak = starred.peak.unwrap();
        assert!(peak.value < 1.5 * bare.value, "{peak:?} on {bare:?}");
        assert_eq!(starred.at_or_above, [Some(0)]);
        let read = measure_region(&frame.view(), &region, &only(&[]), [Some(50_000.0)]);
        assert!(read.peak.unwrap().value > 40_000.0, "{read:?}");
        assert!(read.at_or_above[0].unwrap() > 0, "{read:?}");
    }

    #[test]
    fn a_compact_part_of_the_region_is_measured_where_it_is_kept() {
        let mut frame = noisy(120, 120);
        add(&mut frame, (60.0, 60.0), 1.7, 55_000.0);
        let region = circle(60.0, 60.0, 50.0);
        let kept = [circle(60.0, 60.0, 7.0)];
        let measured = |left_out: &LeftOut<'_>| {
            measure_region(&frame.view(), &region, left_out, [Some(30_000.0)])
        };
        let with = measured(&with_compact(&kept));
        assert!(with.peak.unwrap().value > 20_000.0, "{with:?}");
        assert!(with.at_or_above[0].unwrap() > 5, "{with:?}");
        let without = measured(&with_compact(&[]));
        assert!(without.peak.unwrap().value < 1200.0, "{without:?}");
        assert_eq!(without.at_or_above, [Some(0)]);
    }

    #[test]
    fn a_wide_clipped_part_is_counted_and_a_hot_pixel_is_not() {
        let mut frame = noisy(120, 120);
        add(&mut frame, (60.0, 60.0), 20.0, 90_000.0);
        frame[[105, 60]] = 60_000;
        let clipped = frame.iter().filter(|value| **value == 60_000).count() as u64;
        assert!(clipped > 900, "{clipped}");
        let measured = measure_region(
            &frame.view(),
            &circle(60.0, 60.0, 55.0),
            &with_compact(&[]),
            [Some(60_000.0)],
        );
        assert_eq!(measured.at_or_above, [Some(clipped - 1)]);
        assert_eq!(measured.peak.unwrap().value, 60_000.0);
    }

    /// A part of the region a little wider than a star: just clipped or
    /// far past it, round, cusped or flat, on a pixel's centre or corner.
    #[test]
    fn a_clipped_part_wider_than_a_star_is_never_unclipped() {
        type Profile = fn(f64) -> f64;
        // Each falls from 1 with the distance in its half-flux radii, the
        // cusp no sharper than a star a third as wide.
        let profiles: [(&str, Profile); 3] = [
            ("gaussian", |d| (-d * d * std::f64::consts::LN_2).exp()),
            ("cusped", |d| (1.678 * (0.33 - d.hypot(0.33))).exp()),
            ("flat", |d| {
                if d <= std::f64::consts::SQRT_2 {
                    1.0
                } else {
                    0.0
                }
            }),
        ];
        for (name, profile) in profiles {
            for width in [4.0, 5.0, 6.0, 10.0, 20.0] {
                if name == "cusped" && width < 6.0 {
                    // A cusp keeps a star's shape to three times its width.
                    continue;
                }
                for peak in [59_500.0_f64, 70_000.0, 120_000.0, 600_000.0] {
                    for centre in [100.0, 100.5] {
                        let mut frame = noisy(200, 200);
                        for ((r, c), value) in frame.indexed_iter_mut() {
                            let d = (c as f64 - centre).hypot(r as f64 - centre) / width;
                            *value =
                                peak.mul_add(profile(d), f64::from(*value)).min(60_000.0) as u16;
                        }
                        let clipped = frame.iter().filter(|value| **value == 60_000).count();
                        let found = measure_region(
                            &frame.view(),
                            &circle(100.0, 100.0, 90.0),
                            &with_compact(&[]),
                            [Some(60_000.0)],
                        );
                        let counted = found.at_or_above[0].unwrap();
                        assert_eq!(
                            counted > 0,
                            clipped > 0,
                            "{name} {width} {peak} {centre}: {counted} of {clipped}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_star_clipped_up_to_eight_times_over_is_not_the_region_s() {
        for peak in [60_000.0_f64, 120_000.0, 480_000.0] {
            let mut frame = noisy(120, 120);
            for ((r, c), value) in frame.indexed_iter_mut() {
                let d2 = ((c as f64 - 60.0).powi(2) + (r as f64 - 60.0).powi(2)) / 4.0;
                // A Moffat star of exponent 3 whose half-flux radius is 2.
                let star = peak * d2.mul_add(0.414, 1.0).powi(-3);
                *value = (f64::from(*value) + star).min(60_000.0) as u16;
            }
            let found = measure_region(
                &frame.view(),
                &circle(60.0, 60.0, 50.0),
                &with_compact(&[]),
                [Some(60_000.0)],
            );
            assert_eq!(found.at_or_above, [Some(0)], "{peak}");
        }
    }

    #[test]
    fn a_place_at_the_frame_s_corner_is_held_against_what_is_there() {
        let mut frame = noisy(120, 120);
        add(&mut frame, (119.0, 119.0), 20.0, 90_000.0);
        frame[[0, 0]] = 60_000;
        let clipped = frame.iter().filter(|value| **value == 60_000).count() as u64;
        let measured = measure_region(
            &frame.view(),
            &circle(60.0, 60.0, 90.0),
            &with_compact(&[]),
            [Some(60_000.0)],
        );
        assert_eq!(measured.at_or_above, [Some(clipped - 1)]);
    }

    #[test]
    fn a_region_partly_off_the_frame_counts_what_is_on_it() {
        let frame = noisy(50, 50);
        let measured =
            measure_region::<_, 0>(&frame.view(), &circle(-0.5, 24.5, 20.0), &only(&[]), []);
        let whole =
            measure_region::<_, 0>(&frame.view(), &circle(24.5, 24.5, 20.0), &only(&[]), []);
        assert_eq!(measured.pixels * 2, whole.pixels);
    }

    #[test]
    fn a_region_off_the_frame_holds_nothing() {
        let frame = noisy(50, 50);
        let measured = measure_region(
            &frame.view(),
            &circle(200.0, 200.0, 20.0),
            &only(&[]),
            [Some(0.0)],
        );
        assert_eq!(measured.pixels, 0);
        assert_eq!(measured.peak, None);
        assert_eq!(measured.at_or_above, [Some(0)]);
    }

    #[test]
    fn a_region_all_masked_has_no_peak() {
        let frame = noisy(50, 50);
        let region = circle(25.0, 25.0, 10.0);
        let measured =
            measure_region::<_, 0>(&frame.view(), &region, &only(&[disc(25.0, 25.0, 11.0)]), []);
        assert_eq!(measured.peak, None);
        assert_eq!(measured.masked, measured.pixels);
    }

    #[test]
    fn an_i32_frame_measures_past_the_u16_range() {
        let mut frame = Array2::from_elem((40, 40), 1000_i32);
        for r in 18..23 {
            for c in 18..23 {
                frame[[r, c]] = 200_000;
            }
        }
        let measured = measure_region(
            &frame.view(),
            &circle(20.0, 20.0, 10.0),
            &only(&[]),
            [Some(200_000.0)],
        );
        assert_eq!(measured.peak.unwrap().value, 200_000.0);
        assert_eq!(measured.at_or_above, [Some(25)]);
    }

    #[test]
    fn a_frame_smaller_than_a_window_has_no_peak() {
        let frame = noisy(4, 4);
        assert_eq!(peak_of(&frame, &circle(2.0, 2.0, 10.0), &[]), None);
    }
}
