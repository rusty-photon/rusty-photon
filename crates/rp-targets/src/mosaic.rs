//! A target as a mosaic of panels: the [`Mosaic`] block a [`crate::Target`]
//! carries, and the geometry that places its panels on the sky (rp.md
//! § Mosaics).
//!
//! The store keeps only the grid. A panel's centre, and the frame the
//! camera takes there, are derived when the target is read, from the
//! target's centre and the train's field and angle as they are then, by
//! [`Mosaic::panels`]: pure geometry, which `rp` images by and `ui-htmx`
//! draws by, so the two never disagree about where a panel is.

use std::collections::HashSet;

use rp_vocabulary::IcrsCoord;
use serde::{Deserialize, Serialize};

/// The most panels a mosaic takes along either axis.
pub const MAX_PANELS_PER_SIDE: u8 = 8;

/// The largest overlap two neighbouring panels may share, in percent of a
/// frame.
pub const MAX_OVERLAP_PERCENT: u8 = 50;

/// A grid of panels around the target's centre, each a frame of one
/// optical train (rp.md § Mosaics).
///
/// The store keeps the grid; each panel's centre is derived when the
/// target is read ([`Mosaic::panels`]), so moving the target moves every
/// panel, and a train's new field or angle resizes or turns them. A single
/// frame grown into a mosaic is its anchor panel, which stays at the
/// target's centre as the grid grows round it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mosaic {
    /// The optical train whose field sizes the panels.
    pub train_id: String,
    /// Panels along the frame's width, the sensor's x axis: 1–8.
    pub columns: u8,
    /// Panels along the frame's height, the sensor's y axis: 1–8.
    /// `columns × rows` is at least 2: a 1 × 1 grid is a single frame.
    pub rows: u8,
    /// How much of a frame two neighbouring panels share, in percent:
    /// 0–50.
    pub overlap_percent: u8,
    /// Each cell's panel number, along each row and then down the rows,
    /// from 1 and each a different one, with gaps where panels have gone.
    /// `None` numbers the cells 1, 2, … in that order.
    ///
    /// A panel's number names its slug, and so its frames: a panel keeps it
    /// as the grid grows round it, wherever its cell then falls, and a new
    /// panel takes one above every number the grid holds. Left out on the
    /// wire while unset, so a row written without it reads as `None`, with
    /// no schema-version step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numbers: Option<Vec<u16>>,
    /// The anchor panel, one of the numbers: the panel at the target's
    /// centre, round which the grid is laid out, as a single frame grown
    /// into a mosaic keeps its frame. `None` for a mosaic without one,
    /// laid out round its own centre. Left out on the wire while unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<u16>,
}

/// Why a [`Mosaic`] block is refused. Each names the field at fault.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MosaicError {
    /// `train_id` is empty.
    #[error("train_id must name an optical train")]
    NoTrain,
    /// `columns` is outside 1–8.
    #[error("columns must be 1 to {MAX_PANELS_PER_SIDE}; got {columns}")]
    Columns {
        /// The refused value.
        columns: u8,
    },
    /// `rows` is outside 1–8.
    #[error("rows must be 1 to {MAX_PANELS_PER_SIDE}; got {rows}")]
    Rows {
        /// The refused value.
        rows: u8,
    },
    /// The grid is 1 × 1, a single frame rather than a mosaic.
    #[error("a 1 × 1 grid is a single frame, not a mosaic: columns × rows must be at least 2")]
    SinglePanel,
    /// `overlap_percent` is above 50.
    #[error("overlap_percent must be 0 to {MAX_OVERLAP_PERCENT}; got {overlap_percent}")]
    Overlap {
        /// The refused value.
        overlap_percent: u8,
    },
    /// `numbers` does not hold one number for each cell.
    #[error("numbers must hold a number for each of the grid's {cells} cells; got {count}")]
    NumberCount {
        /// The grid's cells, `columns × rows`.
        cells: u16,
        /// How many numbers the block holds.
        count: usize,
    },
    /// A number of 0: a panel's slug counts from 1.
    #[error("numbers must be 1 or more; got 0")]
    NumberZero,
    /// Two cells of the same number, whose panels would share a slug.
    #[error("numbers must each be a different one; {number} is there twice")]
    NumberTwice {
        /// The repeated number.
        number: u16,
    },
    /// `anchor` is not one of the grid's numbers.
    #[error("anchor must be one of the grid's panel numbers; got {anchor}")]
    Anchor {
        /// The refused value.
        anchor: u16,
    },
}

impl MosaicError {
    /// The block's field the error is about, for a caller that reports
    /// it at a path (`mosaic.columns`).
    #[must_use]
    pub const fn field(&self) -> &'static str {
        match self {
            Self::NoTrain => "train_id",
            Self::Columns { .. } => "columns",
            Self::Rows { .. } | Self::SinglePanel => "rows",
            Self::Overlap { .. } => "overlap_percent",
            Self::NumberCount { .. } | Self::NumberZero | Self::NumberTwice { .. } => "numbers",
            Self::Anchor { .. } => "anchor",
        }
    }
}

/// An optical train's field, in degrees on the tangent plane.
///
/// Its width runs along the sensor's x axis and its height along the y
/// axis, each `pixel_size × sensor_size / focal_length` (rp.md
/// § Recorded Camera Geometry).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldOfView {
    /// Along the sensor's x axis.
    pub width_degrees: f64,
    /// Along the sensor's y axis.
    pub height_degrees: f64,
}

impl FieldOfView {
    /// Whether both sides are positive and finite.
    fn is_usable(self) -> bool {
        [self.width_degrees, self.height_degrees]
            .iter()
            .all(|side| side.is_finite() && *side > 0.0)
    }
}

/// One panel of a mosaic, as [`Mosaic::panels`] places it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Panel {
    /// The cell's number ([`Mosaic::numbers`]): without `numbers`, from 1
    /// at the top-left panel of the grid as drawn north up and east left,
    /// then along each row, then down the rows.
    pub number: u16,
    /// Whether the panel is the anchor panel, at the target's centre.
    pub anchor: bool,
    /// The panel's row, from 0 at the top.
    pub row: u8,
    /// The panel's column, from 0 at the left.
    pub column: u8,
    /// Where the camera points for the panel.
    pub centre: IcrsCoord,
    /// The frame the camera takes at the panel's centre, its sensor's y
    /// axis at the angle about north at that centre: its top-left,
    /// top-right, bottom-right and bottom-left corners, as the grid is
    /// drawn.
    pub corners: [IcrsCoord; 4],
}

/// A mosaic's panels, in the order the cells run, and how much of a frame
/// its neighbouring frames share where they share least.
#[derive(Debug, Clone, PartialEq)]
pub struct PanelLayout {
    /// Every panel, along each row and then down the rows.
    pub panels: Vec<Panel>,
    /// The smallest overlap between neighbouring frames, in percent of a
    /// frame along the axis they neighbour on; negative where a gap
    /// opens between them.
    pub min_overlap_percent: f64,
}

impl Mosaic {
    /// Checks the block's ranges: a train named, `columns` and `rows`
    /// 1–8 and not both 1, `overlap_percent` 0–50, `numbers` a different
    /// number from 1 for each cell, and `anchor` one of them.
    ///
    /// # Errors
    ///
    /// The first [`MosaicError`] the block breaks.
    pub fn validate(&self) -> Result<(), MosaicError> {
        if self.train_id.trim().is_empty() {
            return Err(MosaicError::NoTrain);
        }
        if !(1..=MAX_PANELS_PER_SIDE).contains(&self.columns) {
            return Err(MosaicError::Columns {
                columns: self.columns,
            });
        }
        if !(1..=MAX_PANELS_PER_SIDE).contains(&self.rows) {
            return Err(MosaicError::Rows { rows: self.rows });
        }
        if self.columns == 1 && self.rows == 1 {
            return Err(MosaicError::SinglePanel);
        }
        if self.overlap_percent > MAX_OVERLAP_PERCENT {
            return Err(MosaicError::Overlap {
                overlap_percent: self.overlap_percent,
            });
        }
        if let Some(numbers) = &self.numbers {
            if numbers.len() != usize::from(self.panel_count()) {
                return Err(MosaicError::NumberCount {
                    cells: self.panel_count(),
                    count: numbers.len(),
                });
            }
            let mut seen = HashSet::new();
            for &number in numbers {
                if number == 0 {
                    return Err(MosaicError::NumberZero);
                }
                if !seen.insert(number) {
                    return Err(MosaicError::NumberTwice { number });
                }
            }
        }
        if let Some(anchor) = self.anchor {
            if !self.numbers().contains(&anchor) {
                return Err(MosaicError::Anchor { anchor });
            }
        }
        Ok(())
    }

    /// How many panels the grid has, `columns × rows`, known whatever the
    /// train's field.
    #[must_use]
    pub fn panel_count(&self) -> u16 {
        u16::from(self.columns).saturating_mul(u16::from(self.rows))
    }

    /// Each cell's panel number, in the order the cells run: along each
    /// row, then down the rows.
    #[must_use]
    pub fn numbers(&self) -> Vec<u16> {
        self.numbers
            .clone()
            .unwrap_or_else(|| (1..=self.panel_count()).collect())
    }

    /// The row and column of the cell numbered `number`, each from 0;
    /// `None` for a number the grid does not hold.
    fn cell(&self, number: u16) -> Option<(u8, u8)> {
        let index = self.numbers().iter().position(|n| *n == number)?;
        let columns = usize::from(self.columns);
        let row = u8::try_from(index.checked_div(columns)?).ok()?;
        let column = u8::try_from(index.checked_rem(columns)?).ok()?;
        Some((row, column))
    }

    /// Whether `other`, a block written over this one, keeps the panels
    /// `numbers` at their places: the same train, each of them among its
    /// numbers, and each the same columns and rows from every other as
    /// here.
    ///
    /// A panel's frames count for the place it stood at, so `rp` refuses a
    /// write that does not keep the panels that have Light frames (rp.md
    /// § Mosaics). A new overlap moves the panels and keeps them.
    #[must_use]
    pub fn kept(&self, other: &Self, numbers: &[u16]) -> bool {
        if self.train_id != other.train_id {
            return false;
        }
        // Each panel's cell in `other` less its cell here: the same for
        // every panel when the grid grew or shrank round them.
        let mut moved: Option<(i16, i16)> = None;
        numbers.iter().all(|&number| {
            let Some(((row, column), (new_row, new_column))) =
                self.cell(number).zip(other.cell(number))
            else {
                return false;
            };
            let by = (
                i16::from(new_row).saturating_sub(i16::from(row)),
                i16::from(new_column).saturating_sub(i16::from(column)),
            );
            *moved.get_or_insert(by) == by
        })
    }

    /// Whether a grid whose camera turns from `before_degrees` to
    /// `after_degrees` runs its cells from another corner.
    ///
    /// The cells run from the same corner while the angle, taken within a
    /// half-turn of north, turns without crossing from one side of that
    /// half-turn to the other (80° to 85°, or 351.5° to 171.5°, which is the
    /// same rectangle). Where it crosses (80° to 100°) the grid turns by a
    /// little and every number changes to the opposite cell's place.
    #[must_use]
    pub fn runs_from_another_corner(before_degrees: f64, after_degrees: f64) -> bool {
        (half_turn_of_north(before_degrees) - half_turn_of_north(after_degrees)).abs() > 90.0
    }

    /// Places the panels around `centre` for a train of `field` whose
    /// camera frames the target at `angle_degrees`, the position angle of
    /// the sensor's y axis east of north (rp.md § Mosaics).
    ///
    /// On the tangent plane at `centre`, the grid is turned to the angle
    /// with its anchor panel there, or, without one, its middle, and
    /// neighbouring panels' centres lie a frame's width (or height) less the
    /// overlap apart along the frame's axes; each centre returns to the sky
    /// through the inverse gnomonic projection. An anchor panel therefore
    /// stays put as the grid grows round it, and every other panel a step
    /// apart from it stays put with it. The grid is laid out with the angle
    /// taken within a half-turn of north, which turns the same rectangles,
    /// so that its cells run from the top-left as the grid is drawn north
    /// up and east left at any angle (351.5° and 171.5° number alike).
    ///
    /// Each panel's frame is the one the camera takes there: an equatorial
    /// mount keeps the sensor's angle to the declination circle wherever it
    /// points, so the frame stands at the angle about north *at the panel's
    /// centre*, which away from the equator turns it against the grid.
    /// `min_overlap_percent` measures what that leaves between neighbours.
    ///
    /// `None` when the block is out of range ([`Mosaic::validate`]), the
    /// field is not a positive finite size, or the angle is not finite.
    #[must_use]
    pub fn panels(
        &self,
        centre: IcrsCoord,
        field: FieldOfView,
        angle_degrees: f64,
    ) -> Option<PanelLayout> {
        if self.validate().is_err() || !field.is_usable() || !angle_degrees.is_finite() {
            return None;
        }
        let grid_angle = half_turn_of_north(angle_degrees);
        let axes = Axes::at(grid_angle);
        let share = 1.0 - f64::from(self.overlap_percent) / 100.0;
        let step = Plane {
            east: field.width_degrees * share,
            north: field.height_degrees * share,
        };
        let origin = Sky::of(centre);
        // The row and column that lie at `centre`: the anchor panel's, or
        // the middle of the grid, between two cells where a side is even.
        let (centre_row, centre_column) = match self.anchor {
            Some(anchor) => {
                let (row, column) = self.cell(anchor)?;
                (f64::from(row), f64::from(column))
            }
            None => (
                f64::from(self.rows.saturating_sub(1)) / 2.0,
                f64::from(self.columns.saturating_sub(1)) / 2.0,
            ),
        };

        let mut panels = Vec::with_capacity(usize::from(self.panel_count()));
        let mut numbers = self.numbers().into_iter();
        for row in 0..self.rows {
            for column in 0..self.columns {
                let number = numbers.next()?;
                let anchor = self.anchor == Some(number);
                let along_left = (centre_column - f64::from(column)) * step.east;
                let along_up = (centre_row - f64::from(row)) * step.north;
                let at = deproject(origin, axes.offset(along_left, along_up));
                let [top_left, top_right, bottom_right, bottom_left] =
                    frame_corners(at, field, grid_angle);
                panels.push(Panel {
                    number,
                    anchor,
                    row,
                    column,
                    // The target's own centre, free of the rounding of the
                    // way through degrees and back.
                    centre: if anchor { centre } else { at.coord()? },
                    corners: [
                        top_left.coord()?,
                        top_right.coord()?,
                        bottom_right.coord()?,
                        bottom_left.coord()?,
                    ],
                });
            }
        }
        let min_overlap_percent = Self::min_overlap_percent(&panels, field)?;
        Some(PanelLayout {
            panels,
            min_overlap_percent,
        })
    }

    /// The smallest overlap between neighbouring frames, in percent of a
    /// frame: for each pair of neighbours, measured on the tangent plane
    /// at the midpoint of their centres, along the line from one centre
    /// to the other, at each end of the edge they share. `None` only for a
    /// grid with no neighbours, which validation refuses.
    fn min_overlap_percent(panels: &[Panel], field: FieldOfView) -> Option<f64> {
        let at = |row: u8, column: u8| {
            panels
                .iter()
                .find(|panel| panel.row == row && panel.column == column)
        };
        let mut least: Option<f64> = None;
        let mut take = |overlap: Option<f64>| {
            if let Some(overlap) = overlap {
                least = Some(least.map_or(overlap, |l| l.min(overlap)));
            }
        };
        for panel in panels {
            // The neighbour to the right: this frame's right edge (its
            // top-right and bottom-right corners) against that frame's
            // left edge (its top-left and bottom-left corners).
            if let Some(right) = at(panel.row, panel.column.saturating_add(1)) {
                take(
                    join_overlap(panel, right, [(1, 0), (2, 3)])
                        .map(|o| o / field.width_degrees * 100.0),
                );
            }
            // The neighbour below: this frame's bottom edge against that
            // frame's top edge.
            if let Some(below) = at(panel.row.saturating_add(1), panel.column) {
                take(
                    join_overlap(panel, below, [(3, 0), (2, 1)])
                        .map(|o| o / field.height_degrees * 100.0),
                );
            }
        }
        least
    }
}

/// The overlap of two neighbouring frames, in degrees on the tangent plane
/// at the midpoint of their centres: for each pair of `ends`, the index of
/// a corner of `near`'s shared edge and of the matching corner of `far`'s,
/// how far `near`'s corner reaches past `far`'s along the line from
/// `near`'s centre to `far`'s, the smaller of the two.
fn join_overlap(near: &Panel, far: &Panel, ends: [(usize, usize); 2]) -> Option<f64> {
    let (near_centre, far_centre) = (Sky::of(near.centre), Sky::of(far.centre));
    let between = project(near_centre, far_centre)?;
    let midpoint = deproject(
        near_centre,
        Plane {
            east: between.east / 2.0,
            north: between.north / 2.0,
        },
    );
    let a = project(midpoint, near_centre)?;
    let b = project(midpoint, far_centre)?;
    let length = (b.east - a.east).hypot(b.north - a.north);
    if length <= 0.0 {
        return None;
    }
    let toward = Plane {
        east: (b.east - a.east) / length,
        north: (b.north - a.north) / length,
    };
    let mut least: Option<f64> = None;
    for (near_index, far_index) in ends {
        let near_corner = project(midpoint, Sky::of(*near.corners.get(near_index)?))?;
        let far_corner = project(midpoint, Sky::of(*far.corners.get(far_index)?))?;
        let reach = (near_corner.east - far_corner.east).mul_add(
            toward.east,
            (near_corner.north - far_corner.north) * toward.north,
        );
        least = Some(least.map_or(reach, |l| l.min(reach)));
    }
    least
}

/// `angle_degrees` within a half-turn of north, in [−90°, 90°): the angle
/// that turns the same rectangle with its y axis toward the north.
fn half_turn_of_north(angle_degrees: f64) -> f64 {
    (angle_degrees + 90.0).rem_euclid(180.0) - 90.0
}

/// The unit vectors, as (east, north) on the tangent plane, of a frame's
/// up (its sensor's y axis, at the angle) and its left (the x axis's end
/// that lies east at 0°).
struct Axes {
    up: Plane,
    left: Plane,
}

impl Axes {
    fn at(angle_degrees: f64) -> Self {
        let (sin, cos) = angle_degrees.to_radians().sin_cos();
        Self {
            up: Plane {
                east: sin,
                north: cos,
            },
            left: Plane {
                east: cos,
                north: -sin,
            },
        }
    }

    /// The offset `along_left` toward the frame's left and `along_up`
    /// toward its top.
    fn offset(&self, along_left: f64, along_up: f64) -> Plane {
        Plane {
            east: along_left.mul_add(self.left.east, along_up * self.up.east),
            north: along_left.mul_add(self.left.north, along_up * self.up.north),
        }
    }
}

/// The corners of the frame of `field` centred on `centre` at
/// `angle_degrees`, in the order [`Panel::corners`] gives them.
fn frame_corners(centre: Sky, field: FieldOfView, angle_degrees: f64) -> [Sky; 4] {
    let axes = Axes::at(angle_degrees);
    let (half_w, half_h) = (field.width_degrees / 2.0, field.height_degrees / 2.0);
    [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)]
        .map(|(left, up): (f64, f64)| deproject(centre, axes.offset(left * half_w, up * half_h)))
}

/// An offset on the tangent plane, toward the east and the north, in
/// degrees of the plane's linear measure.
#[derive(Debug, Clone, Copy)]
struct Plane {
    east: f64,
    north: f64,
}

/// A point on the sky, right ascension and declination in degrees.
#[derive(Debug, Clone, Copy)]
struct Sky {
    ra_degrees: f64,
    dec_degrees: f64,
}

impl Sky {
    fn of(coord: IcrsCoord) -> Self {
        Self {
            ra_degrees: coord.ra_hours() * 15.0,
            dec_degrees: coord.dec_degrees(),
        }
    }

    /// The point as a validated coordinate. Right ascension folds into
    /// [0 h, 24 h), and a fold that rounds up to 24 h reads 0 h; `None`
    /// only for a point that is not finite.
    fn coord(self) -> Option<IcrsCoord> {
        let ra_hours = (self.ra_degrees / 15.0).rem_euclid(24.0);
        let ra_hours = if ra_hours >= 24.0 { 0.0 } else { ra_hours };
        IcrsCoord::try_new(ra_hours, self.dec_degrees.clamp(-90.0, 90.0)).ok()
    }
}

/// The gnomonic projection of `point` onto the tangent plane at `centre`;
/// `None` for a point 90° or more from the centre, which the plane cannot
/// hold.
fn project(centre: Sky, point: Sky) -> Option<Plane> {
    let (dec0, dec) = (
        centre.dec_degrees.to_radians(),
        point.dec_degrees.to_radians(),
    );
    let dra = (point.ra_degrees - centre.ra_degrees).to_radians();
    let cos_c = dec0
        .sin()
        .mul_add(dec.sin(), dec0.cos() * dec.cos() * dra.cos());
    if cos_c <= 0.0 {
        return None;
    }
    let east = dec.cos() * dra.sin() / cos_c;
    let north = dec0
        .cos()
        .mul_add(dec.sin(), -(dec0.sin() * dec.cos() * dra.cos()))
        / cos_c;
    Some(Plane {
        east: east.to_degrees(),
        north: north.to_degrees(),
    })
}

/// The point of the sky an `offset` on the tangent plane at `centre` is
/// the projection of: the gnomonic projection taken back.
fn deproject(centre: Sky, offset: Plane) -> Sky {
    let (east, north) = (offset.east.to_radians(), offset.north.to_radians());
    let rho = east.hypot(north);
    if rho == 0.0 {
        return centre;
    }
    let dec0 = centre.dec_degrees.to_radians();
    let c = rho.atan();
    let (sin_c, cos_c) = c.sin_cos();
    let dec = cos_c
        .mul_add(dec0.sin(), north * sin_c * dec0.cos() / rho)
        .clamp(-1.0, 1.0)
        .asin();
    let dra =
        (east * sin_c).atan2((rho * dec0.cos()).mul_add(cos_c, -(north * dec0.sin() * sin_c)));
    Sky {
        ra_degrees: centre.ra_degrees + dra.to_degrees(),
        dec_degrees: dec.to_degrees(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// rig2's `main`: 9576 × 6384 px of 3.76 µm at 530 mm.
    fn rig2_main() -> FieldOfView {
        let degrees = |px: f64| (px * 3.76e-3 / 530.0).to_degrees();
        FieldOfView {
            width_degrees: degrees(9576.0),
            height_degrees: degrees(6384.0),
        }
    }

    fn mosaic(columns: u8, rows: u8, overlap_percent: u8) -> Mosaic {
        Mosaic {
            train_id: "main".to_string(),
            columns,
            rows,
            overlap_percent,
            numbers: None,
            anchor: None,
        }
    }

    /// `block` with its cells numbered `numbers`, laid out round `anchor`.
    fn numbered(block: Mosaic, numbers: &[u16], anchor: Option<u16>) -> Mosaic {
        Mosaic {
            numbers: Some(numbers.to_vec()),
            anchor,
            ..block
        }
    }

    fn coord(ra_hours: f64, dec_degrees: f64) -> IcrsCoord {
        IcrsCoord::try_new(ra_hours, dec_degrees).unwrap()
    }

    /// Where `point` lies from `centre`, on the tangent plane at `centre`:
    /// (east, north) in degrees.
    fn offset(centre: IcrsCoord, point: IcrsCoord) -> (f64, f64) {
        let plane = project(Sky::of(centre), Sky::of(point)).unwrap();
        (plane.east, plane.north)
    }

    /// The position angle of `point` seen from `centre`, east of north,
    /// in [0°, 360°).
    fn position_angle(centre: IcrsCoord, point: IcrsCoord) -> f64 {
        let (east, north) = offset(centre, point);
        east.atan2(north).to_degrees().rem_euclid(360.0)
    }

    fn separation(a: IcrsCoord, b: IcrsCoord) -> f64 {
        let (east, north) = offset(a, b);
        east.hypot(north)
    }

    fn assert_close(actual: f64, expected: f64, within: f64, what: &str) {
        assert!(
            (actual - expected).abs() <= within,
            "{what}: {actual} is not within {within} of {expected}"
        );
    }

    #[test]
    fn a_valid_block_passes() {
        mosaic(1, 2, 15).validate().unwrap();
        mosaic(8, 8, 50).validate().unwrap();
        mosaic(2, 1, 0).validate().unwrap();
    }

    #[test]
    fn each_range_is_refused_naming_its_field() {
        for (block, field) in [
            (mosaic(0, 2, 15), "columns"),
            (mosaic(9, 2, 15), "columns"),
            (mosaic(2, 0, 15), "rows"),
            (mosaic(2, 9, 15), "rows"),
            (mosaic(1, 1, 15), "rows"),
            (mosaic(2, 2, 51), "overlap_percent"),
            (
                Mosaic {
                    train_id: " ".to_string(),
                    ..mosaic(2, 2, 15)
                },
                "train_id",
            ),
        ] {
            let err = block.validate().unwrap_err();
            assert_eq!(err.field(), field, "{block:?}: {err}");
        }
    }

    #[test]
    fn a_single_panel_grid_is_refused_as_a_single_frame() {
        assert_eq!(
            mosaic(1, 1, 15).validate().unwrap_err(),
            MosaicError::SinglePanel
        );
    }

    #[test]
    fn the_panel_count_is_columns_times_rows() {
        assert_eq!(mosaic(3, 2, 15).panel_count(), 6);
        assert_eq!(mosaic(8, 8, 15).panel_count(), 64);
    }

    #[test]
    fn a_block_without_numbers_numbers_its_cells_in_order() {
        assert_eq!(mosaic(2, 2, 15).numbers(), [1, 2, 3, 4]);
        assert_eq!(
            numbered(mosaic(1, 3, 15), &[3, 1, 2], None).numbers(),
            [3, 1, 2]
        );
    }

    #[test]
    fn numbers_that_do_not_number_each_cell_apart_are_refused() {
        for (numbers, expected) in [
            (vec![1], MosaicError::NumberCount { cells: 2, count: 1 }),
            (
                vec![1, 2, 3],
                MosaicError::NumberCount { cells: 2, count: 3 },
            ),
            (vec![], MosaicError::NumberCount { cells: 2, count: 0 }),
            (vec![0, 1], MosaicError::NumberZero),
            (vec![4, 4], MosaicError::NumberTwice { number: 4 }),
        ] {
            let err = numbered(mosaic(1, 2, 15), &numbers, None)
                .validate()
                .unwrap_err();
            assert_eq!(err, expected, "{numbers:?}");
            assert_eq!(err.field(), "numbers", "{numbers:?}");
        }
        // Gaps are where panels have gone.
        numbered(mosaic(1, 2, 15), &[7, 3], None)
            .validate()
            .unwrap();
    }

    #[test]
    fn an_anchor_that_is_no_panel_of_the_grid_is_refused() {
        let unnumbered = Mosaic {
            anchor: Some(3),
            ..mosaic(1, 2, 15)
        };
        for block in [unnumbered, numbered(mosaic(1, 2, 15), &[7, 4], Some(1))] {
            let err = block.validate().unwrap_err();
            assert_eq!(err.field(), "anchor", "{block:?}: {err}");
        }
        numbered(mosaic(1, 2, 15), &[7, 4], Some(4))
            .validate()
            .unwrap();
    }

    /// A grid grown by a row on top keeps the panels below it at their
    /// places relative to one another, as their numbers say, and so does
    /// one shrunk to them.
    #[test]
    fn a_grid_grown_or_shrunk_round_its_panels_keeps_them() {
        let pair = numbered(mosaic(1, 2, 15), &[1, 2], Some(1));
        let grown = numbered(mosaic(1, 3, 15), &[3, 1, 2], Some(1));
        assert!(pair.kept(&grown, &[1, 2]));
        assert!(grown.kept(&pair, &[1, 2]));
        assert!(!grown.kept(&pair, &[3]), "panel 3 has no cell in the pair");
        // A column on the left moves every cell's index, not its place.
        let wider = numbered(mosaic(2, 2, 15), &[3, 1, 4, 2], Some(1));
        assert!(pair.kept(&wider, &[1, 2]));
        assert!(pair.kept(
            &Mosaic {
                overlap_percent: 30,
                ..pair.clone()
            },
            &[1, 2]
        ));
    }

    #[test]
    fn panels_that_change_places_are_not_kept() {
        let pair = mosaic(1, 2, 15);
        let swapped = numbered(mosaic(1, 2, 15), &[2, 1], None);
        assert!(!pair.kept(&swapped, &[1, 2]));
        // A panel alone has no other to keep its place from.
        assert!(pair.kept(&swapped, &[2]));
        assert!(!pair.kept(&mosaic(2, 1, 15), &[1, 2]), "a 2 × 1 of a 1 × 2");
        // A grown grid whose numbers are left out counts its cells in order
        // again, so panel 2 moves from below panel 1 to beside it.
        assert!(!pair.kept(&mosaic(2, 2, 15), &[1, 2]));
    }

    #[test]
    fn another_train_keeps_no_panel() {
        let pair = mosaic(1, 2, 15);
        let wide = Mosaic {
            train_id: "wide".to_string(),
            ..mosaic(1, 2, 15)
        };
        assert!(!pair.kept(&wide, &[]));
    }

    #[test]
    fn the_cells_run_from_another_corner_where_the_angle_crosses_the_half_turn() {
        for (before, after) in [(80.0, 100.0), (100.0, 80.0), (271.0, 269.0)] {
            assert!(
                Mosaic::runs_from_another_corner(before, after),
                "{before} to {after}"
            );
        }
        for (before, after) in [
            (10.0, 350.0),
            (351.5, 171.5),
            (0.0, 45.0),
            (80.0, 80.0),
            (100.0, 280.0),
        ] {
            assert!(
                !Mosaic::runs_from_another_corner(before, after),
                "{before} to {after}"
            );
        }
    }

    /// Where the angle crosses the half-turn, each number moves to the
    /// opposite cell's place; where it does not, it stays by its own.
    #[test]
    fn a_number_moves_to_the_opposite_cell_where_the_corner_changes() {
        let centre = coord(6.0, 0.0);
        let first = |angle: f64| {
            mosaic(1, 2, 0)
                .panels(centre, rig2_main(), angle)
                .unwrap()
                .panels[0]
                .centre
        };
        let step = rig2_main().height_degrees;
        assert!(separation(first(80.0), first(89.0)) < step / 2.0);
        assert!(separation(first(80.0), first(100.0)) > step / 2.0);
    }

    #[test]
    fn a_block_round_trips_with_its_numbers_and_anchor() {
        let block = numbered(mosaic(1, 3, 15), &[3, 1, 2], Some(1));
        let wire = serde_json::to_value(&block).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "train_id": "main", "columns": 1, "rows": 3, "overlap_percent": 15,
                "numbers": [3, 1, 2], "anchor": 1
            })
        );
        assert_eq!(serde_json::from_value::<Mosaic>(wire).unwrap(), block);
    }

    /// A single frame grown into a mosaic keeps its frame: the anchor
    /// panel lies exactly at the target's centre, whatever its cell.
    #[test]
    fn the_anchor_panel_lies_at_the_targets_centre() {
        let centre = coord(4.026_81, 36.45);
        for (columns, rows, numbers, anchor) in [
            (1_u8, 2_u8, vec![1, 2], 1_u16),
            (1, 2, vec![2, 1], 1),
            (3, 3, vec![2, 3, 4, 5, 6, 7, 8, 9, 1], 1),
            (3, 2, vec![1, 2, 3, 4, 5, 6], 5),
        ] {
            let layout = numbered(mosaic(columns, rows, 15), &numbers, Some(anchor))
                .panels(centre, rig2_main(), 351.5)
                .unwrap();
            let anchored: Vec<_> = layout.panels.iter().filter(|p| p.anchor).collect();
            let [panel] = anchored.as_slice() else {
                panic!("one anchor panel expected: {layout:?}");
            };
            assert_eq!(panel.number, anchor);
            assert_eq!(panel.centre, centre, "{numbers:?}");
        }
    }

    /// Growing the grid moves neither the anchor panel nor the panels
    /// kept round it, on any side and with the target's centre as it was.
    #[test]
    fn growing_a_grid_round_its_anchor_moves_no_panel() {
        let centre = coord(4.026_81, 36.45);
        let at = |block: &Mosaic| {
            block
                .panels(centre, rig2_main(), 351.5)
                .unwrap()
                .panels
                .into_iter()
                .map(|p| (p.number, p.centre))
                .collect::<std::collections::HashMap<_, _>>()
        };
        let pair = numbered(mosaic(1, 2, 15), &[1, 2], Some(1));
        let before = at(&pair);
        for (side, grown) in [
            ("top", numbered(mosaic(1, 3, 15), &[3, 1, 2], Some(1))),
            ("bottom", numbered(mosaic(1, 3, 15), &[1, 2, 3], Some(1))),
            ("left", numbered(mosaic(2, 2, 15), &[3, 1, 4, 2], Some(1))),
            ("right", numbered(mosaic(2, 2, 15), &[1, 3, 2, 4], Some(1))),
        ] {
            let after = at(&grown);
            for (number, kept) in &before {
                assert_close(
                    separation(*kept, after[number]),
                    0.0,
                    1e-9,
                    &format!("panel {number} of a grid grown on the {side}"),
                );
            }
        }
    }

    /// A grid without an anchor panel lies round its own middle, so
    /// neither panel of a pair is at the target's centre.
    #[test]
    fn without_an_anchor_the_grid_lies_round_its_middle() {
        let centre = coord(6.0, 0.0);
        let field = rig2_main();
        let layout = mosaic(1, 2, 0).panels(centre, field, 0.0).unwrap();
        for panel in &layout.panels {
            assert!(!panel.anchor, "{panel:?}");
            assert_close(
                separation(centre, panel.centre),
                field.height_degrees / 2.0,
                1e-3,
                &format!("panel {}", panel.number),
            );
        }
    }

    #[test]
    fn a_layout_numbers_its_panels_by_the_blocks_numbers() {
        let layout = numbered(mosaic(2, 2, 15), &[5, 1, 6, 2], Some(1))
            .panels(coord(3.0, 30.0), rig2_main(), 0.0)
            .unwrap();
        let cells: Vec<_> = layout
            .panels
            .iter()
            .map(|p| (p.number, p.row, p.column))
            .collect();
        assert_eq!(cells, [(5, 0, 0), (1, 0, 1), (6, 1, 0), (2, 1, 1)]);
    }

    #[test]
    fn a_block_round_trips_through_its_stored_form() {
        let block = mosaic(1, 2, 15);
        let wire = serde_json::to_value(&block).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15})
        );
        assert_eq!(serde_json::from_value::<Mosaic>(wire).unwrap(), block);
    }

    /// At 0° a 1 × 2 grid stacks along the frame's height, which runs
    /// north–south: panel 1 is the northern one.
    #[test]
    fn at_zero_a_one_by_two_grid_numbers_north_then_south() {
        let centre = coord(0.712, 41.269);
        let layout = mosaic(1, 2, 15).panels(centre, rig2_main(), 0.0).unwrap();
        let [first, second] = layout.panels.as_slice() else {
            panic!("two panels expected: {layout:?}");
        };
        assert_eq!((first.number, first.row, first.column), (1, 0, 0));
        assert_eq!((second.number, second.row, second.column), (2, 1, 0));
        assert_close(position_angle(centre, first.centre), 0.0, 0.01, "panel 1");
        assert_close(
            position_angle(centre, second.centre),
            180.0,
            0.01,
            "panel 2",
        );
    }

    /// At 0° a 2 × 1 grid runs along the frame's width, east–west: panel 1
    /// is the eastern one, on the left as drawn north up and east left.
    #[test]
    fn at_zero_a_two_by_one_grid_numbers_east_then_west() {
        let centre = coord(5.0, 0.0);
        let layout = mosaic(2, 1, 15).panels(centre, rig2_main(), 0.0).unwrap();
        assert_close(
            position_angle(centre, layout.panels[0].centre),
            90.0,
            0.01,
            "panel 1",
        );
        assert_close(
            position_angle(centre, layout.panels[1].centre),
            270.0,
            0.01,
            "panel 2",
        );
        assert!(layout.panels[0].centre.ra_hours() > centre.ra_hours());
    }

    /// At rig2's 351.5° the frame's top points 8.5° west of north, so a
    /// 1 × 2 grid's panel 1 lies north and a little west of the centre.
    #[test]
    fn at_351_5_the_grid_turns_with_the_frame() {
        let centre = coord(0.712, 41.269);
        let layout = mosaic(1, 2, 15).panels(centre, rig2_main(), 351.5).unwrap();
        let first = layout.panels[0].centre;
        assert_close(position_angle(centre, first), 351.5, 0.01, "panel 1");
        assert!(first.dec_degrees() > centre.dec_degrees(), "{first:?}");
        assert!(first.ra_hours() < centre.ra_hours(), "{first:?}");
        assert_close(
            position_angle(centre, layout.panels[1].centre),
            171.5,
            0.01,
            "panel 2",
        );
        // Along the width, panel 1 lies at 81.5°: east, a little north.
        let row = mosaic(2, 1, 15).panels(centre, rig2_main(), 351.5).unwrap();
        assert_close(
            position_angle(centre, row.panels[0].centre),
            81.5,
            0.01,
            "panel 1 of a row",
        );
    }

    /// A frame turned a half-turn is the same rectangle, and the grid
    /// numbers the same: panel 1 stays the top-left as drawn.
    #[test]
    fn an_angle_a_half_turn_away_numbers_alike() {
        let centre = coord(0.712, 41.269);
        let at = |angle: f64| {
            mosaic(3, 3, 15)
                .panels(centre, rig2_main(), angle)
                .unwrap()
                .panels
        };
        for (a, b) in at(351.5).iter().zip(at(171.5).iter()) {
            assert_eq!(a.number, b.number);
            assert_close(separation(a.centre, b.centre), 0.0, 1e-9, "same centre");
        }
    }

    /// A 3 × 3 grid at 0° numbers along each row, then down: 1 north-east,
    /// 3 north-west, 5 the target's centre, 7 south-east and 9 south-west.
    #[test]
    fn a_three_by_three_grid_numbers_along_each_row_then_down() {
        let centre = coord(10.0, 20.0);
        let layout = mosaic(3, 3, 10).panels(centre, rig2_main(), 0.0).unwrap();
        let numbers: Vec<_> = layout
            .panels
            .iter()
            .map(|p| (p.number, p.row, p.column))
            .collect();
        assert_eq!(
            numbers,
            vec![
                (1, 0, 0),
                (2, 0, 1),
                (3, 0, 2),
                (4, 1, 0),
                (5, 1, 1),
                (6, 1, 2),
                (7, 2, 0),
                (8, 2, 1),
                (9, 2, 2)
            ]
        );
        let pa = |n: usize| position_angle(centre, layout.panels[n].centre);
        assert_close(separation(centre, layout.panels[4].centre), 0.0, 1e-9, "5");
        assert!((0.0..90.0).contains(&pa(0)), "1 is north-east: {}", pa(0));
        assert!(
            (270.0..360.0).contains(&pa(2)),
            "3 is north-west: {}",
            pa(2)
        );
        assert!((90.0..180.0).contains(&pa(6)), "7 is south-east: {}", pa(6));
        assert!(
            (180.0..270.0).contains(&pa(8)),
            "9 is south-west: {}",
            pa(8)
        );
        assert_close(pa(1), 0.0, 0.01, "2 is due north");
        assert_close(pa(3), 90.0, 0.01, "4 is due east");
    }

    /// Neighbouring centres lie a frame less the overlap apart along the
    /// frame's axes: at the equator, near enough the tangent plane's own
    /// measure.
    #[test]
    fn neighbours_lie_a_frame_less_the_overlap_apart() {
        let centre = coord(6.0, 0.0);
        let field = rig2_main();
        for overlap in [0_u8, 15, 50] {
            let share = 1.0 - f64::from(overlap) / 100.0;
            let column = mosaic(1, 2, overlap).panels(centre, field, 0.0).unwrap();
            let (_, north_0) = offset(centre, column.panels[0].centre);
            let (_, north_1) = offset(centre, column.panels[1].centre);
            assert_close(
                north_0 - north_1,
                field.height_degrees * share,
                1e-9,
                &format!("rows at {overlap}%"),
            );
            let row = mosaic(2, 1, overlap).panels(centre, field, 0.0).unwrap();
            let (east_0, _) = offset(centre, row.panels[0].centre);
            let (east_1, _) = offset(centre, row.panels[1].centre);
            assert_close(
                east_0 - east_1,
                field.width_degrees * share,
                1e-9,
                &format!("columns at {overlap}%"),
            );
        }
    }

    #[test]
    fn at_the_equator_the_least_overlap_is_the_overlap_asked_for() {
        let layout = mosaic(3, 3, 15)
            .panels(coord(6.0, 0.0), rig2_main(), 0.0)
            .unwrap();
        assert_close(layout.min_overlap_percent, 15.0, 0.2, "least overlap");
    }

    /// At Dec +70° the outer panels of a 3 × 1 row turn about 9° against
    /// the grid, so their overlap narrows on one side.
    #[test]
    fn far_from_the_equator_the_turned_frames_narrow_the_overlap() {
        let centre = coord(6.0, 70.0);
        let layout = mosaic(3, 1, 15).panels(centre, rig2_main(), 351.5).unwrap();
        assert!(
            layout.min_overlap_percent < 12.0,
            "least overlap {}",
            layout.min_overlap_percent
        );
        // The outer panel's frame stands at the angle about north at its
        // own centre: its top edge, top-left to top-right, runs at
        // 351.5° + 270°. On the tangent plane at the target's centre it
        // is turned about 9° from the grid's.
        let outer = &layout.panels[0];
        let edge_direction = |plane_centre: IcrsCoord| {
            let (left_east, left_north) = offset(plane_centre, outer.corners[0]);
            let (right_east, right_north) = offset(plane_centre, outer.corners[1]);
            (right_east - left_east)
                .atan2(right_north - left_north)
                .to_degrees()
                .rem_euclid(360.0)
        };
        assert_close(edge_direction(outer.centre), 261.5, 1e-6, "at its centre");
        let turn = (edge_direction(centre) - 261.5 + 180.0).rem_euclid(360.0) - 180.0;
        assert_close(turn.abs(), 9.0, 0.5, "the turn against the grid");
    }

    #[test]
    fn a_frame_at_a_panel_is_the_trains_field() {
        let field = rig2_main();
        let layout = mosaic(2, 1, 15)
            .panels(coord(3.0, 30.0), field, 351.5)
            .unwrap();
        for panel in &layout.panels {
            let [tl, tr, br, bl] = panel.corners;
            assert_close(separation(tl, tr), field.width_degrees, 0.01, "top edge");
            assert_close(separation(tr, br), field.height_degrees, 0.01, "right edge");
            assert_close(separation(br, bl), field.width_degrees, 0.01, "bottom edge");
            assert_close(separation(bl, tl), field.height_degrees, 0.01, "left edge");
        }
    }

    #[test]
    fn a_grid_across_zero_hours_folds_right_ascension() {
        let layout = mosaic(2, 1, 15)
            .panels(coord(0.01, 0.0), rig2_main(), 0.0)
            .unwrap();
        let west = layout.panels[1].centre.ra_hours();
        assert!(west > 23.0 && west < 24.0, "{west}");
    }

    #[test]
    fn no_panels_without_a_usable_field_or_angle_or_block() {
        let centre = coord(0.712, 41.269);
        let block = mosaic(1, 2, 15);
        for field in [
            FieldOfView {
                width_degrees: 0.0,
                height_degrees: 1.0,
            },
            FieldOfView {
                width_degrees: 1.0,
                height_degrees: f64::NAN,
            },
        ] {
            assert_eq!(block.panels(centre, field, 0.0), None);
        }
        assert_eq!(block.panels(centre, rig2_main(), f64::INFINITY), None);
        assert_eq!(mosaic(1, 1, 15).panels(centre, rig2_main(), 0.0), None);
    }

    #[test]
    fn the_half_turn_of_north_folds_into_a_half_open_range() {
        assert_close(half_turn_of_north(351.5), -8.5, 1e-12, "351.5");
        assert_close(half_turn_of_north(171.5), -8.5, 1e-12, "171.5");
        assert_close(half_turn_of_north(0.0), 0.0, 1e-12, "0");
        assert_close(half_turn_of_north(90.0), -90.0, 1e-12, "90");
        assert_close(half_turn_of_north(89.0), 89.0, 1e-12, "89");
    }
}
