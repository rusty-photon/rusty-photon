//! The sky's geometry (`docs/services/ui-htmx.md` § The sky, § The framing
//! view).
//!
//! The gnomonic projection the survey image is rendered in, an imaging
//! train's frame placed on the sky, a mosaic's panels, the frame's corners
//! on the image, a pixel of the image taken back to the sky, the part of the
//! image the framing view shows, and the share of a frame a moved frame
//! keeps.
//!
//! A frame's corners are placed on the tangent plane at the target's
//! centre, turned to the angle the train frames it at, and taken back to
//! the sky ([`frame_corners`]); the image's own projection then puts each on
//! the image ([`ImageProjection::pixel`]). The survey image is pointed at
//! the target's centre, so the two tangent planes are one; the frame is
//! still taken through the sky, so a frame whose centre is not the image's
//! lands where the image shows it. The framing view takes a dragged pixel
//! back to the sky the same way ([`ImageProjection::sky`]).
//!
//! A tangent-plane offset is measured in the plane's own linear unit,
//! written in degrees: a sensor's `x` millimetres at a focal length `f`
//! sit `x / f` radians from the axis, which is how `rp` derives a train's
//! field (`pixel_size × sensor_size / focal_length`, rp.md § Recorded
//! Camera Geometry) and how `sky-survey-camera` derives its plate scale.
//!
//! A mosaic's panels are `rp-targets`' [`Mosaic::panels`], the geometry
//! `rp` images them by ([`mosaic_panels`]), so the panels drawn are the
//! panels `rp` takes. The framing view's handles move the centre of a
//! mosaic without an anchor panel by half the spacing `rp` places its panels
//! at ([`Spacing`]), found through the same function; one laid out round its
//! anchor panel keeps its centre.

use rp_targets::{FieldOfView, IcrsCoord, Mosaic, PanelLayout};

/// Arcseconds in a radian.
const ARCSEC_PER_RADIAN: f64 = 206_264.806_247_096_36;

/// Right ascension in hours, `[0, 24)`, from degrees.
#[must_use]
pub fn hours(ra_deg: f64) -> f64 {
    let hours = ra_deg.rem_euclid(360.0) / 15.0;
    // `rem_euclid` can round a tiny negative angle up to 360 itself.
    if hours < 24.0 {
        hours
    } else {
        0.0
    }
}

/// A point on the sky: right ascension and declination in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyPoint {
    pub ra_deg: f64,
    pub dec_deg: f64,
}

impl SkyPoint {
    /// A target's centre as rp stores it: right ascension in hours,
    /// declination in degrees.
    #[must_use]
    pub fn from_hours(ra_hours: f64, dec_degrees: f64) -> Self {
        Self {
            ra_deg: ra_hours * 15.0,
            dec_deg: dec_degrees,
        }
    }
}

impl From<IcrsCoord> for SkyPoint {
    fn from(coord: IcrsCoord) -> Self {
        Self::from_hours(coord.ra_hours(), coord.dec_degrees())
    }
}

/// An offset on the tangent plane at a centre: toward the east and toward
/// the north, in the plane's linear unit, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tangent {
    pub east_deg: f64,
    pub north_deg: f64,
}

/// The gnomonic projection of `point` onto the tangent plane at `centre`;
/// `None` for a point 90° or more from the centre, which the plane cannot
/// hold.
#[must_use]
pub fn project(centre: SkyPoint, point: SkyPoint) -> Option<Tangent> {
    let (dec0, dec) = (centre.dec_deg.to_radians(), point.dec_deg.to_radians());
    let dra = (point.ra_deg - centre.ra_deg).to_radians();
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
    Some(Tangent {
        east_deg: east.to_degrees(),
        north_deg: north.to_degrees(),
    })
}

/// The point of the sky an `offset` on the tangent plane at `centre` is
/// the projection of: the gnomonic projection taken back.
#[must_use]
pub fn deproject(centre: SkyPoint, offset: Tangent) -> SkyPoint {
    let (east, north) = (offset.east_deg.to_radians(), offset.north_deg.to_radians());
    let rho = east.hypot(north);
    if rho == 0.0 {
        return centre;
    }
    let dec0 = centre.dec_deg.to_radians();
    let c = rho.atan();
    let (sin_c, cos_c) = c.sin_cos();
    let dec = cos_c
        .mul_add(dec0.sin(), north * sin_c * dec0.cos() / rho)
        .clamp(-1.0, 1.0)
        .asin();
    let dra =
        (east * sin_c).atan2((rho * dec0.cos()).mul_add(cos_c, -(north * dec0.sin() * sin_c)));
    SkyPoint {
        ra_deg: (centre.ra_deg + dra.to_degrees()).rem_euclid(360.0),
        dec_deg: dec.to_degrees(),
    }
}

/// An imaging train's field: its width along the sensor's `x` axis and its
/// height along `y`, in degrees, as `get_target_context` reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub width_deg: f64,
    pub height_deg: f64,
}

impl Field {
    /// The frame's diagonal, in degrees.
    #[must_use]
    pub fn diagonal_deg(self) -> f64 {
        self.width_deg.hypot(self.height_deg)
    }
}

/// A mosaic's panels as `rp` places them: `rp-targets`' [`Mosaic::panels`].
///
/// The panels lie round the centre `ra_hours`, `dec_degrees` (rp's units)
/// for a train of `field` whose camera frames the target at `angle_deg`.
/// `rp` places the panels it images with the same function, so each panel
/// is drawn where `rp` points the camera for it, numbered as `rp` numbers
/// it. `None` for a centre `rp` would not store, or a block, field or angle
/// `Mosaic::panels` refuses.
#[must_use]
pub fn mosaic_panels(
    mosaic: &Mosaic,
    ra_hours: f64,
    dec_degrees: f64,
    field: Field,
    angle_deg: f64,
) -> Option<PanelLayout> {
    let centre = IcrsCoord::try_new(ra_hours, dec_degrees).ok()?;
    mosaic.panels(
        centre,
        FieldOfView {
            width_degrees: field.width_deg,
            height_degrees: field.height_deg,
        },
        angle_deg,
    )
}

/// A side of a frame, or of a mosaic's grid, as `rp` numbers the grid.
///
/// The grid is drawn north up and east left at the frame's angle taken
/// within a half-turn of north ([`grid_angle`]): its left and right are the
/// ends of the frame's width, the sensor's `x` axis, and its top and bottom
/// the ends of its height. Panel 1 is the top-left panel (rp.md § Mosaics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    /// Every side, in the order the framing view draws their handles.
    pub const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    /// The side across the frame from this one.
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    /// Whether the side ends the frame's width, so that a column lies
    /// along it, rather than its height, along which a row lies.
    #[must_use]
    pub const fn ends_width(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// The angle a grid of frames at `angle_deg` is numbered at.
///
/// It is the angle within a half-turn of north, in `[−90°, 90°)`, which
/// turns the same rectangles with their `y` axis toward the north, as
/// `rp-targets`' [`Mosaic::panels`] numbers a grid (171.5° numbers as
/// 351.5° does).
#[must_use]
pub fn grid_angle(angle_deg: f64) -> f64 {
    (angle_deg + 90.0).rem_euclid(180.0) - 90.0
}

/// How many times [`Spacing::half_step_back`] corrects its guess before it
/// gives up: Newton's method settles in two to four away from the poles.
const BACK_STEPS: usize = 16;

/// How close to the point taken back from [`Spacing::half_step_back`]'s
/// half step must land, on that point's tangent plane: 0.36
/// microarcseconds.
const BACK_TOLERANCE_DEG: f64 = 1e-10;

/// How far along each axis of the plane [`Spacing::half_step_back`] probes
/// the half step's change, for Newton's method.
const BACK_PROBE_DEG: f64 = 1e-7;

/// The spacing of a mosaic's panels, as `rp`'s [`Mosaic::panels`] lays
/// them.
///
/// The panels are frames of `field` of the train `train`, whose camera
/// frames the target at `angle_deg`, neighbouring panels sharing
/// `overlap_percent` of a frame: on the tangent plane at the mosaic's
/// centre, a frame's width (or height) less the overlap apart, along the
/// frame's axes at the angle.
#[derive(Debug, Clone, Copy)]
pub struct Spacing<'a> {
    pub train: &'a str,
    pub field: Field,
    pub overlap_percent: u8,
    pub angle_deg: f64,
}

impl Spacing<'_> {
    /// Half a step from `from` toward `toward`: the panel on that side of
    /// `rp`'s own 2 × 1 grid round `from` (1 × 2 toward the top or the
    /// bottom). The centre of the block of panels a grid laid out round its
    /// own centre keeps when it loses the column or row on the other side.
    ///
    /// `None` for a centre `rp` would not store, or a spacing
    /// [`Mosaic::panels`] refuses.
    #[must_use]
    pub fn half_step(&self, from: SkyPoint, toward: Side) -> Option<SkyPoint> {
        let (columns, rows) = if toward.ends_width() { (2, 1) } else { (1, 2) };
        let pair = Mosaic {
            train_id: self.train.to_string(),
            columns,
            rows,
            overlap_percent: self.overlap_percent,
            numbers: None,
            anchor: None,
        };
        let layout = mosaic_panels(
            &pair,
            hours(from.ra_deg),
            from.dec_deg,
            self.field,
            self.angle_deg,
        )?;
        let index = match toward {
            Side::Left | Side::Top => 0,
            Side::Right | Side::Bottom => 1,
        };
        layout
            .panels
            .get(index)
            .map(|panel| SkyPoint::from(panel.centre))
    }

    /// The point from which [`half_step`](Self::half_step) toward `toward`
    /// lands on `to`: the half step taken back. The centre a grid laid out
    /// round its own centre moves to when it gains a column or row on the
    /// other side, the block of panels it had keeping its centre `to`.
    ///
    /// It is found by Newton's method on the tangent plane at `to`, from
    /// half a step the other way, until the half step lands within
    /// [`BACK_TOLERANCE_DEG`] of `to`. Away from the equator it differs from
    /// half a step the other way by the turn of north between the two
    /// points. `None` where the method does not settle, as it may not
    /// within a few degrees of a pole, where the grid turns as fast as it
    /// moves.
    #[must_use]
    pub fn half_step_back(&self, to: SkyPoint, toward: Side) -> Option<SkyPoint> {
        // Where the half step from the point at `at` on `to`'s plane lands,
        // on that plane.
        let landing = |at: Tangent| project(to, self.half_step(deproject(to, at), toward)?);
        let mut at = project(to, self.half_step(to, toward.opposite())?)?;
        for _ in 0..BACK_STEPS {
            let miss = landing(at)?;
            if miss.east_deg.hypot(miss.north_deg) <= BACK_TOLERANCE_DEG {
                return Some(deproject(to, at));
            }
            // How the landing changes along each axis of the plane.
            let east = landing(Tangent {
                east_deg: at.east_deg + BACK_PROBE_DEG,
                ..at
            })?;
            let north = landing(Tangent {
                north_deg: at.north_deg + BACK_PROBE_DEG,
                ..at
            })?;
            let (a, c) = (
                (east.east_deg - miss.east_deg) / BACK_PROBE_DEG,
                (east.north_deg - miss.north_deg) / BACK_PROBE_DEG,
            );
            let (b, d) = (
                (north.east_deg - miss.east_deg) / BACK_PROBE_DEG,
                (north.north_deg - miss.north_deg) / BACK_PROBE_DEG,
            );
            let det = a.mul_add(d, -(b * c));
            if !det.is_normal() {
                return None;
            }
            at = Tangent {
                east_deg: at.east_deg - d.mul_add(miss.east_deg, -(b * miss.north_deg)) / det,
                north_deg: at.north_deg - a.mul_add(miss.north_deg, -(c * miss.east_deg)) / det,
            };
        }
        None
    }
}

/// The extent of a grid of `columns` × `rows` frames of `field`.
///
/// Each frame shares `overlap_percent` of a frame with its neighbours. The
/// extent runs along the frame's width and height, in degrees on the
/// tangent plane: the neighbouring centres a frame less the overlap apart,
/// as [`Mosaic::panels`] places them, and half a frame beyond the outer
/// ones.
#[must_use]
pub fn mosaic_extent(field: Field, columns: u8, rows: u8, overlap_percent: u8) -> Field {
    let step = 1.0 - f64::from(overlap_percent) / 100.0;
    let span = |side: f64, count: u8| side * f64::from(count.saturating_sub(1)).mul_add(step, 1.0);
    Field {
        width_deg: span(field.width_deg, columns),
        height_deg: span(field.height_deg, rows),
    }
}

/// The corners of the frame a camera of `field` takes centred on `centre`
/// with its sensor's `y` axis at `angle_deg` east of north, in order round
/// the frame.
///
/// The `y` axis points at the angle; the `x` axis, along which the field's
/// width runs, at the angle plus 90°. At 0° the width runs east–west; at
/// 351.5° the width's eastern end lies north of its western one. A frame
/// turned 180° is the same rectangle.
#[must_use]
pub fn frame_corners(centre: SkyPoint, field: Field, angle_deg: f64) -> [SkyPoint; 4] {
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    // The unit vectors of the sensor's axes on the plane, as (east, north).
    let y_axis = (sin, cos);
    let x_axis = (cos, -sin);
    let (half_w, half_h) = (field.width_deg / 2.0, field.height_deg / 2.0);
    [(1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0), (1.0, -1.0)].map(|(sx, sy): (f64, f64)| {
        let along_x = sx * half_w;
        let along_y = sy * half_h;
        deproject(
            centre,
            Tangent {
                east_deg: along_x.mul_add(x_axis.0, along_y * y_axis.0),
                north_deg: along_x.mul_add(x_axis.1, along_y * y_axis.1),
            },
        )
    })
}

/// A point on an image in the image's own pixels: `x` to the right, `y`
/// down, `(0, 0)` the top-left corner of the top row's first pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pixel {
    pub x: f64,
    pub y: f64,
}

/// The size of the plain field a frame is drawn on when there is no survey
/// image, in pixels.
pub const PLAIN_FIELD_PX: (u32, u32) = (1200, 800);

/// The plain field's scale when there is no frame to size it by, in
/// arcseconds a pixel: 16.0° × 10.7°, the field of the instance the survey
/// image is designed around.
const PLAIN_FIELD_ARCSEC_PER_PX: f64 = 48.0;

/// A gnomonic image centred on `centre`, drawn north up and east left.
///
/// It is `width_px` × `height_px` at a scale in arcseconds a pixel on each
/// axis, its row 0 at the top. A `sky-survey-camera` frame at rotation 0 is
/// one (sky-survey-camera.md § Derived Quantities), and so is the plain
/// field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageProjection {
    pub centre: SkyPoint,
    pub width_px: u32,
    pub height_px: u32,
    pub arcsec_per_px_x: f64,
    pub arcsec_per_px_y: f64,
}

impl ImageProjection {
    /// The plain field centred on `centre`: [`PLAIN_FIELD_PX`], three frame
    /// diagonals wide, so the frame fits at any angle with room round it,
    /// or 48″ a pixel when there is no frame.
    #[must_use]
    pub fn plain(centre: SkyPoint, field: Option<Field>) -> Self {
        let (width_px, height_px) = PLAIN_FIELD_PX;
        let scale = field.map_or(PLAIN_FIELD_ARCSEC_PER_PX, |field| {
            3.0 * field.diagonal_deg() * 3600.0 / f64::from(width_px)
        });
        Self {
            centre,
            width_px,
            height_px,
            arcsec_per_px_x: scale,
            arcsec_per_px_y: scale,
        }
    }

    /// Where `point` lies on the image; `None` for a point the tangent
    /// plane cannot hold. The tangent point is the image's centre, and
    /// east is to the left, north up.
    #[must_use]
    pub fn pixel(&self, point: SkyPoint) -> Option<Pixel> {
        let offset = project(self.centre, point)?;
        let east_px = offset.east_deg.to_radians() * ARCSEC_PER_RADIAN / self.arcsec_per_px_x;
        let north_px = offset.north_deg.to_radians() * ARCSEC_PER_RADIAN / self.arcsec_per_px_y;
        Some(Pixel {
            x: f64::from(self.width_px) / 2.0 - east_px,
            y: f64::from(self.height_px) / 2.0 - north_px,
        })
    }

    /// The point of the sky at `pixel`: [`pixel`](Self::pixel) taken back,
    /// through the deprojection at the image's centre.
    #[must_use]
    pub fn sky(&self, pixel: Pixel) -> SkyPoint {
        let east_px = f64::from(self.width_px) / 2.0 - pixel.x;
        let north_px = f64::from(self.height_px) / 2.0 - pixel.y;
        deproject(
            self.centre,
            Tangent {
                east_deg: (east_px * self.arcsec_per_px_x / ARCSEC_PER_RADIAN).to_degrees(),
                north_deg: (north_px * self.arcsec_per_px_y / ARCSEC_PER_RADIAN).to_degrees(),
            },
        )
    }

    /// Whether `pixel` lies on the image, its edges included.
    #[must_use]
    pub fn holds(&self, pixel: Pixel) -> bool {
        (0.0..=f64::from(self.width_px)).contains(&pixel.x)
            && (0.0..=f64::from(self.height_px)).contains(&pixel.y)
    }

    /// The whole image: the part of it the framing view shows for a mosaic.
    #[must_use]
    pub fn whole_view(&self) -> ViewBox {
        ViewBox {
            x: 0.0,
            y: 0.0,
            width: f64::from(self.width_px),
            height: f64::from(self.height_px),
        }
    }

    /// The widest view the framing view shows: the part of the drawing
    /// round the image's centre [`WIDER`] times the image's width and
    /// height, which the wider survey image covers.
    #[must_use]
    pub fn widest_view(&self) -> ViewBox {
        let (width, height) = (f64::from(self.width_px), f64::from(self.height_px));
        ViewBox {
            x: width * (1.0 - WIDER) / 2.0,
            y: height * (1.0 - WIDER) / 2.0,
            width: width * WIDER,
            height: height * WIDER,
        }
    }

    /// The length of a degree along the image's `x` axis, in pixels.
    #[must_use]
    pub fn degree_px(&self) -> f64 {
        3600.0 / self.arcsec_per_px_x
    }

    /// The part of the image the framing view shows for a single frame: three
    /// diagonals of `field` wide round the image's centre, at the image's
    /// own proportions; the whole image when it is no wider than that, or
    /// when there is no frame to size the part by.
    #[must_use]
    pub fn single_view(&self, field: Option<Field>) -> ViewBox {
        let (width, height) = (f64::from(self.width_px), f64::from(self.height_px));
        let whole = self.whole_view();
        let Some(field) = field else {
            return whole;
        };
        let wanted = 3.0 * field.diagonal_deg() * 3600.0 / self.arcsec_per_px_x;
        if !(wanted > 0.0 && wanted < width) {
            return whole;
        }
        let tall = wanted * height / width;
        ViewBox {
            x: (width - wanted) / 2.0,
            y: (height - tall) / 2.0,
            width: wanted,
            height: tall,
        }
    }
}

/// A rectangle of an image in its own pixels: an SVG `viewBox`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl std::fmt::Display for ViewBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:.2} {:.2} {:.2} {:.2}",
            self.x, self.y, self.width, self.height
        )
    }
}

/// How far the framing view zooms into a framing's own part of the image: to
/// an eighth of its width.
///
/// There a target a few arcminutes across fills a good part of the drawing,
/// and the survey image's pixels are still a few screen pixels each.
pub const ZOOM_LIMIT: f64 = 8.0;

/// How many times the survey image's width and height the widest view is.
///
/// The wider survey image is as many times the survey image (target-framing.md
/// D19, D22): on rig2 it holds every grid of `main` up to 6 × 6 at 10 %
/// overlap round any anchor panel.
pub const WIDER: f64 = 4.0;

/// A rectangle of an image in its own pixels by its edges: the extent of a
/// framing on it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Bounds {
    /// The extent of `pixels`; `None` for none.
    #[must_use]
    pub fn of(pixels: &[Pixel]) -> Option<Self> {
        let first = pixels.first()?;
        Some(pixels.iter().fold(
            Self {
                left: first.x,
                top: first.y,
                right: first.x,
                bottom: first.y,
            },
            |bounds, pixel| Self {
                left: bounds.left.min(pixel.x),
                top: bounds.top.min(pixel.y),
                right: bounds.right.max(pixel.x),
                bottom: bounds.bottom.max(pixel.y),
            },
        ))
    }

    /// These bounds with `margin` pixels more on every side.
    #[must_use]
    pub fn grown(self, margin: f64) -> Self {
        Self {
            left: self.left - margin,
            top: self.top - margin,
            right: self.right + margin,
            bottom: self.bottom + margin,
        }
    }
}

/// How far, in pixels, a view may pass another and still be held by it: a
/// hair, for the floating point of the arithmetic that placed both.
const HOLD_TOLERANCE_PX: f64 = 1e-6;

impl ViewBox {
    /// The narrowest zoom of this view, in pixels across: [`ZOOM_LIMIT`]
    /// times narrower.
    #[must_use]
    pub fn min_width(&self) -> f64 {
        self.width / ZOOM_LIMIT
    }

    /// Whether `bounds` lie within this view, its edges included.
    #[must_use]
    pub fn holds(&self, bounds: Bounds) -> bool {
        bounds.left >= self.x - HOLD_TOLERANCE_PX
            && bounds.top >= self.y - HOLD_TOLERANCE_PX
            && bounds.right <= self.x + self.width + HOLD_TOLERANCE_PX
            && bounds.bottom <= self.y + self.height + HOLD_TOLERANCE_PX
    }

    /// This view's edges.
    #[must_use]
    pub fn bounds(&self) -> Bounds {
        Bounds {
            left: self.x,
            top: self.y,
            right: self.x + self.width,
            bottom: self.y + self.height,
        }
    }

    /// The smallest view at this view's proportions that holds this view
    /// and `bounds` with a margin round them of `margin` times the held
    /// view's own height; this view itself when it holds both.
    ///
    /// Along each axis the view must span this view and `bounds` grown by
    /// the margin, a length that grows with the view's height by up to two
    /// margins, so the least height is the most any pairing of the two
    /// views' ends asks for, each end of `bounds` moving out with the
    /// height. Centred on what it must span. A margin of half the view's
    /// proportions or more can hold nothing, and gives a view of infinite
    /// size, which a caller bounds.
    #[must_use]
    pub fn holding(&self, bounds: Bounds, margin: f64) -> Self {
        let aspect = self.width / self.height;
        // The height an axis whose length is `aspect` times the height asks
        // for: `low` and `high` are this view's ends and `bounds`', and an
        // end of `bounds` moves out by `margin` times the height.
        let least = |own: (f64, f64), framed: (f64, f64), aspect: f64| -> f64 {
            let lows = [(own.0, 0.0), (framed.0, margin)];
            let highs = [(own.1, 0.0), (framed.1, margin)];
            lows.iter()
                .flat_map(|&(low, low_out)| {
                    highs.iter().map(move |&(high, high_out)| {
                        let room = aspect - low_out - high_out;
                        if room > 0.0 {
                            (high - low) / room
                        } else {
                            f64::INFINITY
                        }
                    })
                })
                .fold(0.0, f64::max)
        };
        let own = self.bounds();
        let height = least((own.left, own.right), (bounds.left, bounds.right), aspect)
            .max(least(
                (own.top, own.bottom),
                (bounds.top, bounds.bottom),
                1.0,
            ))
            .max(self.height);
        let width = height * aspect;
        let out = margin * height;
        let span = |low: f64, high: f64| f64::midpoint(low, high);
        let middle_x = span(
            own.left.min(bounds.left - out),
            own.right.max(bounds.right + out),
        );
        let middle_y = span(
            own.top.min(bounds.top - out),
            own.bottom.max(bounds.bottom + out),
        );
        Self {
            x: middle_x - width / 2.0,
            y: middle_y - height / 2.0,
            width,
            height,
        }
    }

    /// `asked` as a zoom within this view shows it: as wide as `asked`, but
    /// no wider than this view and no narrower than `narrowest` pixels, at
    /// this view's proportions, centred where `asked` is centred, and moved
    /// back inside this view where it would reach beyond it.
    #[must_use]
    pub fn zoomed(&self, asked: Self, narrowest: f64) -> Self {
        // `max` then `min`, not `clamp`, which panics on bounds out of
        // order: the upper bound wins.
        let width = asked.width.max(narrowest).min(self.width);
        let height = width * self.height / self.width;
        // The room the zoom has to move in.
        let (room_x, room_y) = (self.width - width, self.height - height);
        let left = asked.width.mul_add(0.5, asked.x) - width / 2.0 - self.x;
        let top = asked.height.mul_add(0.5, asked.y) - height / 2.0 - self.y;
        Self {
            x: self.x + left.max(0.0).min(room_x),
            y: self.y + top.max(0.0).min(room_y),
            width,
            height,
        }
    }
}

/// The share of the frame a camera of `field` at `angle_deg` takes centred
/// on `saved` that the frame it takes centred on `moved` keeps.
///
/// It is the area the two frames have in common over a frame's, on the
/// tangent plane at `saved`. Each frame is the one [`frame_corners`]
/// places, so the frame at `moved` is turned to the angle at its own
/// centre, as the camera takes it; `0` when the frames share nothing, or a
/// corner is beyond the plane.
#[must_use]
pub fn shared_fraction(saved: SkyPoint, moved: SkyPoint, field: Field, angle_deg: f64) -> f64 {
    let on_plane = |centre: SkyPoint| -> Option<Vec<(f64, f64)>> {
        frame_corners(centre, field, angle_deg)
            .into_iter()
            .map(|corner| project(saved, corner).map(|t| (t.east_deg, t.north_deg)))
            .collect()
    };
    let (Some(saved_frame), Some(moved_frame)) = (on_plane(saved), on_plane(moved)) else {
        return 0.0;
    };
    let whole = signed_area(&saved_frame).abs();
    if whole <= 0.0 {
        return 0.0;
    }
    let common = signed_area(&clip_convex(&moved_frame, &saved_frame)).abs();
    (common / whole).clamp(0.0, 1.0)
}

/// Each corner of `polygon` with the next, the last with the first.
fn edges(polygon: &[(f64, f64)]) -> impl Iterator<Item = ((f64, f64), (f64, f64))> + '_ {
    polygon
        .iter()
        .copied()
        .zip(polygon.iter().copied().cycle().skip(1))
}

/// The area of `polygon`, positive when its corners run anticlockwise.
fn signed_area(polygon: &[(f64, f64)]) -> f64 {
    edges(polygon)
        .map(|(a, b)| a.0.mul_add(b.1, -(b.0 * a.1)))
        .sum::<f64>()
        / 2.0
}

/// The part of `subject` inside the convex polygon `clip`, by clipping
/// `subject` to each of `clip`'s edges in turn (Sutherland–Hodgman).
fn clip_convex(subject: &[(f64, f64)], clip: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let turn = signed_area(clip).signum();
    let mut kept = subject.to_vec();
    for (a, b) in edges(clip) {
        // Positive on the side of the edge the polygon's inside is on.
        let side =
            |p: (f64, f64)| turn * (b.0 - a.0).mul_add(p.1 - a.1, -((b.1 - a.1) * (p.0 - a.0)));
        let input = std::mem::take(&mut kept);
        for (p, q) in edges(&input) {
            let (at_p, at_q) = (side(p), side(q));
            if at_p >= 0.0 {
                kept.push(p);
            }
            if (at_p >= 0.0) != (at_q >= 0.0) {
                let t = at_p / (at_p - at_q);
                kept.push((t.mul_add(q.0 - p.0, p.0), t.mul_add(q.1 - p.1, p.1)));
            }
        }
        if kept.is_empty() {
            break;
        }
    }
    kept
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    /// rig2's `main`: 9576 × 6384 px of 3.76 µm at 530 mm.
    fn rig2_main() -> Field {
        Field {
            width_deg: (3.76e-3 * 9576.0 / 530.0_f64).to_degrees(),
            height_deg: (3.76e-3 * 6384.0 / 530.0_f64).to_degrees(),
        }
    }

    fn m31() -> SkyPoint {
        SkyPoint {
            ra_deg: 10.684_708,
            dec_deg: 41.268_75,
        }
    }

    fn close(a: f64, b: f64, within: f64) -> bool {
        (a - b).abs() <= within
    }

    #[test]
    fn a_targets_hours_become_degrees() {
        assert_eq!(SkyPoint::from_hours(0.5, 41.0).ra_deg, 7.5);
    }

    #[test]
    fn the_centre_projects_to_the_planes_origin() {
        let offset = project(m31(), m31()).unwrap();
        assert!(close(offset.east_deg, 0.0, 1e-12), "{offset:?}");
        assert!(close(offset.north_deg, 0.0, 1e-12), "{offset:?}");
    }

    #[test]
    fn a_point_due_north_projects_north_by_the_tangent_of_its_distance() {
        let north = SkyPoint {
            dec_deg: m31().dec_deg + 1.0,
            ..m31()
        };
        let offset = project(m31(), north).unwrap();
        assert!(close(offset.east_deg, 0.0, 1e-12), "{offset:?}");
        let expected = 1.0_f64.to_radians().tan().to_degrees();
        assert!(close(offset.north_deg, expected, 1e-12), "{offset:?}");
    }

    #[test]
    fn a_greater_right_ascension_projects_to_the_east() {
        let east = SkyPoint {
            ra_deg: m31().ra_deg + 1.0,
            ..m31()
        };
        let offset = project(m31(), east).unwrap();
        assert!(offset.east_deg > 0.7, "{offset:?}");
    }

    #[test]
    fn a_point_on_the_far_hemisphere_has_no_projection() {
        let opposite = SkyPoint {
            ra_deg: m31().ra_deg + 180.0,
            dec_deg: -m31().dec_deg,
        };
        assert_eq!(project(m31(), opposite), None);
    }

    #[test]
    fn an_offset_taken_to_the_sky_projects_back_to_itself() {
        for centre in [
            m31(),
            SkyPoint {
                ra_deg: 359.9,
                dec_deg: -5.0,
            },
            SkyPoint {
                ra_deg: 120.0,
                dec_deg: 85.0,
            },
        ] {
            for (east, north) in [(2.0, 1.5), (-3.0, 0.5), (0.0, -2.5), (4.0, -4.0)] {
                let offset = Tangent {
                    east_deg: east,
                    north_deg: north,
                };
                let back = project(centre, deproject(centre, offset)).unwrap();
                assert!(close(back.east_deg, east, 1e-9), "{centre:?} {back:?}");
                assert!(close(back.north_deg, north, 1e-9), "{centre:?} {back:?}");
            }
        }
    }

    #[test]
    fn the_planes_origin_is_the_centre() {
        let origin = Tangent {
            east_deg: 0.0,
            north_deg: 0.0,
        };
        assert_eq!(deproject(m31(), origin), m31());
    }

    /// The corners on the tangent plane at the frame's centre.
    fn plane_corners(angle_deg: f64) -> Vec<Tangent> {
        frame_corners(m31(), rig2_main(), angle_deg)
            .into_iter()
            .map(|corner| project(m31(), corner).unwrap())
            .collect()
    }

    #[test]
    fn at_zero_the_frames_width_runs_east_west() {
        let field = rig2_main();
        for corner in plane_corners(0.0) {
            assert!(
                close(corner.east_deg.abs(), field.width_deg / 2.0, 1e-9),
                "{corner:?}"
            );
            assert!(
                close(corner.north_deg.abs(), field.height_deg / 2.0, 1e-9),
                "{corner:?}"
            );
        }
    }

    #[test]
    fn at_ninety_the_frames_width_runs_north_south() {
        let field = rig2_main();
        for corner in plane_corners(90.0) {
            assert!(
                close(corner.east_deg.abs(), field.height_deg / 2.0, 1e-9),
                "{corner:?}"
            );
            assert!(
                close(corner.north_deg.abs(), field.width_deg / 2.0, 1e-9),
                "{corner:?}"
            );
        }
    }

    #[test]
    fn a_frame_turned_half_a_turn_is_the_same_rectangle() {
        let key = |t: &Tangent| {
            (
                (t.east_deg * 1e6).round().to_bits(),
                (t.north_deg * 1e6).round().to_bits(),
            )
        };
        let mut turned: Vec<_> = plane_corners(171.5).iter().map(key).collect();
        let mut original: Vec<_> = plane_corners(351.5).iter().map(key).collect();
        turned.sort_unstable();
        original.sort_unstable();
        assert_eq!(turned, original);
    }

    /// The image the frame is drawn on: 1200 × 800 px at 48″ a pixel,
    /// centred on the frame.
    fn survey_image() -> ImageProjection {
        ImageProjection {
            centre: m31(),
            width_px: 1200,
            height_px: 800,
            arcsec_per_px_x: 48.0,
            arcsec_per_px_y: 48.0,
        }
    }

    #[test]
    fn at_351_5_the_frames_long_side_runs_from_lower_right_to_upper_left() {
        let image = survey_image();
        let mut corners: Vec<Pixel> = frame_corners(m31(), rig2_main(), 351.5)
            .into_iter()
            .map(|corner| image.pixel(corner).unwrap())
            .collect();
        // Left to right: the two corners of the eastern short side first.
        corners.sort_by(|a, b| a.x.total_cmp(&b.x));
        let (left, right) = corners.split_at(2);
        let mean_y = |pixels: &[Pixel]| pixels.iter().map(|p| p.y).sum::<f64>() / 2.0;
        // The eastern end, drawn on the left, is raised: its corners sit
        // higher on the image (smaller y) by the long side's rise,
        // width × sin 8.5°.
        let rise = rig2_main().width_deg * 3600.0 / 48.0 * 8.5_f64.to_radians().sin();
        assert!(
            close(mean_y(right) - mean_y(left), rise, 1.0),
            "{corners:?}"
        );
    }

    #[test]
    fn the_images_centre_is_the_tangent_point() {
        let pixel = survey_image().pixel(m31()).unwrap();
        assert!(close(pixel.x, 600.0, 1e-9), "{pixel:?}");
        assert!(close(pixel.y, 400.0, 1e-9), "{pixel:?}");
    }

    #[test]
    fn north_is_up_and_east_is_left_on_the_image() {
        let image = survey_image();
        let north = image
            .pixel(SkyPoint {
                dec_deg: m31().dec_deg + 1.0,
                ..m31()
            })
            .unwrap();
        // tan 1° at 48″ a pixel: 75.0 px above the centre.
        let up = 1.0_f64.to_radians().tan() * ARCSEC_PER_RADIAN / 48.0;
        assert!(close(north.y, 400.0 - up, 1e-6), "{north:?}");
        assert!(close(north.x, 600.0, 1e-6), "{north:?}");
        let east = image
            .pixel(SkyPoint {
                ra_deg: m31().ra_deg + 1.0,
                ..m31()
            })
            .unwrap();
        assert!(east.x < 600.0 - 50.0, "{east:?}");
    }

    #[test]
    fn a_degree_spans_3600_over_the_scale() {
        assert!(close(survey_image().degree_px(), 75.0, 1e-12));
    }

    #[test]
    fn the_plain_field_is_three_frame_diagonals_wide() {
        let field = rig2_main();
        let plain = ImageProjection::plain(m31(), Some(field));
        assert_eq!((plain.width_px, plain.height_px), PLAIN_FIELD_PX);
        let width_deg = f64::from(plain.width_px) * plain.arcsec_per_px_x / 3600.0;
        assert!(close(width_deg, 3.0 * field.diagonal_deg(), 1e-9));
        assert_eq!(plain.arcsec_per_px_x, plain.arcsec_per_px_y);
    }

    #[test]
    fn the_plain_field_with_no_frame_is_48_arcseconds_a_pixel() {
        let plain = ImageProjection::plain(m31(), None);
        assert_eq!(plain.arcsec_per_px_x, 48.0);
    }

    #[test]
    fn a_pixel_taken_to_the_sky_lands_back_on_itself() {
        let image = ImageProjection {
            arcsec_per_px_y: 47.5,
            ..survey_image()
        };
        for (x, y) in [(600.0, 400.0), (0.0, 0.0), (1200.0, 800.0), (137.25, 712.5)] {
            let back = image.pixel(image.sky(Pixel { x, y })).unwrap();
            assert!(close(back.x, x, 1e-6), "{x},{y}: {back:?}");
            assert!(close(back.y, y, 1e-6), "{x},{y}: {back:?}");
        }
    }

    #[test]
    fn a_point_taken_to_the_image_and_back_is_itself() {
        let image = survey_image();
        let point = SkyPoint {
            ra_deg: m31().ra_deg + 3.0,
            dec_deg: m31().dec_deg - 2.0,
        };
        let back = image.sky(image.pixel(point).unwrap());
        // Well under a pixel: a pixel is 48″, the tolerance a thousandth
        // of an arcsecond.
        assert!(close(back.ra_deg, point.ra_deg, 1e-3 / 3600.0), "{back:?}");
        assert!(
            close(back.dec_deg, point.dec_deg, 1e-3 / 3600.0),
            "{back:?}"
        );
    }

    #[test]
    fn a_pixel_left_of_the_centre_is_east_and_one_above_is_north() {
        let image = survey_image();
        let left = image.sky(Pixel { x: 525.0, y: 400.0 });
        assert!(left.ra_deg > m31().ra_deg, "{left:?}");
        let above = image.sky(Pixel { x: 600.0, y: 325.0 });
        // 75 px at 48″ a pixel: a degree on the plane, the arctangent of
        // its tangent on the sky.
        let expected = (75.0 * 48.0 / ARCSEC_PER_RADIAN).atan().to_degrees();
        assert!(
            close(above.dec_deg, m31().dec_deg + expected, 1e-9),
            "{above:?}"
        );
        assert!(close(above.ra_deg, m31().ra_deg, 1e-9), "{above:?}");
    }

    #[test]
    fn the_single_view_is_three_frame_diagonals_wide_round_the_centre() {
        let field = rig2_main();
        let view = survey_image().single_view(Some(field));
        let wanted = 3.0 * field.diagonal_deg() * 3600.0 / 48.0;
        assert!(close(view.width, wanted, 1e-9), "{view:?}");
        assert!(
            close(view.height, wanted * 800.0 / 1200.0, 1e-9),
            "{view:?}"
        );
        assert!(close(view.x + view.width / 2.0, 600.0, 1e-9), "{view:?}");
        assert!(close(view.y + view.height / 2.0, 400.0, 1e-9), "{view:?}");
        assert_eq!(view.to_string(), "73.71 49.14 1052.57 701.71");
    }

    #[test]
    fn the_single_view_of_an_image_narrower_than_three_diagonals_is_the_whole_image() {
        let narrow = ImageProjection {
            width_px: 400,
            height_px: 300,
            ..survey_image()
        };
        let whole = ViewBox {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 300.0,
        };
        assert_eq!(narrow.single_view(Some(rig2_main())), whole);
    }

    #[test]
    fn the_single_view_with_no_frame_is_the_whole_image() {
        assert_eq!(
            survey_image().single_view(None).to_string(),
            "0.00 0.00 1200.00 800.00"
        );
    }

    // --- a zoom of a view ------------------------------------------------------

    /// A single frame's view of rig2's `main` on the survey image.
    fn single() -> ViewBox {
        survey_image().single_view(Some(rig2_main()))
    }

    /// A view `width` pixels across, at `view`'s proportions, centred on
    /// `(x, y)`.
    fn around(view: ViewBox, (x, y): (f64, f64), width: f64) -> ViewBox {
        let height = width * view.height / view.width;
        ViewBox {
            x: x - width / 2.0,
            y: y - height / 2.0,
            width,
            height,
        }
    }

    fn same_view(a: ViewBox, b: ViewBox) -> bool {
        close(a.x, b.x, 1e-9)
            && close(a.y, b.y, 1e-9)
            && close(a.width, b.width, 1e-9)
            && close(a.height, b.height, 1e-9)
    }

    #[test]
    fn the_narrowest_zoom_is_an_eighth_of_the_view() {
        assert!(close(single().min_width(), single().width / 8.0, 1e-12));
        assert!(close(survey_image().whole_view().min_width(), 150.0, 1e-12));
    }

    #[test]
    fn a_zoom_within_the_view_is_the_zoom_asked_for() {
        let asked = around(single(), (450.0, 380.0), 200.0);
        let zoomed = single().zoomed(asked, single().min_width());
        assert!(same_view(zoomed, asked), "{zoomed:?} {asked:?}");
    }

    #[test]
    fn a_zoom_wider_than_the_view_is_the_view() {
        let zoomed = single().zoomed(
            around(single(), (600.0, 400.0), 5000.0),
            single().min_width(),
        );
        assert!(same_view(zoomed, single()), "{zoomed:?}");
    }

    #[test]
    fn a_zoom_narrower_than_an_eighth_is_an_eighth_centred_where_asked() {
        let zoomed = single().zoomed(around(single(), (450.0, 380.0), 20.0), single().min_width());
        let eighth = around(single(), (450.0, 380.0), single().width / 8.0);
        assert!(same_view(zoomed, eighth), "{zoomed:?} {eighth:?}");
    }

    #[test]
    fn a_zoom_takes_the_views_proportions_round_its_centre() {
        let tall = ViewBox {
            x: 400.0,
            y: 200.0,
            width: 200.0,
            height: 400.0,
        };
        let zoomed = single().zoomed(tall, single().min_width());
        let expected = around(single(), (500.0, 400.0), 200.0);
        assert!(same_view(zoomed, expected), "{zoomed:?} {expected:?}");
    }

    #[test]
    fn a_zoom_reaching_beyond_the_view_is_moved_back_inside_it() {
        let view = single();
        let zoomed = view.zoomed(around(view, (1190.0, 790.0), 200.0), view.min_width());
        let height = 200.0 * view.height / view.width;
        assert!(
            close(zoomed.x + 200.0, view.x + view.width, 1e-9),
            "{zoomed:?}"
        );
        assert!(
            close(zoomed.y + height, view.y + view.height, 1e-9),
            "{zoomed:?}"
        );
        let zoomed = view.zoomed(around(view, (0.0, -300.0), 200.0), view.min_width());
        assert!(close(zoomed.x, view.x, 1e-9), "{zoomed:?}");
        assert!(close(zoomed.y, view.y, 1e-9), "{zoomed:?}");
        assert!(close(zoomed.width, 200.0, 1e-9), "{zoomed:?}");
    }

    #[test]
    fn a_zoom_no_narrower_than_asked_takes_the_narrowest_it_is_given() {
        let widest = survey_image().widest_view();
        let zoomed = widest.zoomed(around(single(), (600.0, 400.0), 20.0), 131.66);
        assert!(close(zoomed.width, 131.66, 1e-9), "{zoomed:?}");
        assert!(
            close(zoomed.x + zoomed.width / 2.0, 600.0, 1e-9),
            "{zoomed:?}"
        );
    }

    #[test]
    fn the_widest_view_is_four_times_the_image_round_its_centre() {
        assert_eq!(
            survey_image().widest_view().to_string(),
            "-1800.00 -1200.00 4800.00 3200.00"
        );
    }

    #[test]
    fn a_zoom_wider_than_the_image_is_drawn_as_wide_within_the_widest_view() {
        let widest = survey_image().widest_view();
        let asked = around(single(), (600.0, 400.0), 2400.0);
        let zoomed = widest.zoomed(asked, single().min_width());
        assert!(same_view(zoomed, asked), "{zoomed:?}");
        let beyond = widest.zoomed(around(single(), (3000.0, 400.0), 2400.0), 131.66);
        assert!(close(beyond.x + beyond.width, 3000.0, 1e-9), "{beyond:?}");
        let wider = widest.zoomed(around(single(), (600.0, 400.0), 9000.0), 131.66);
        assert!(same_view(wider, widest), "{wider:?}");
    }

    #[test]
    fn the_bounds_of_pixels_are_their_extent() {
        let bounds = Bounds::of(&[
            Pixel { x: 3.0, y: 9.0 },
            Pixel { x: -1.0, y: 4.0 },
            Pixel { x: 7.0, y: 2.0 },
        ])
        .unwrap();
        assert_eq!(
            bounds,
            Bounds {
                left: -1.0,
                top: 2.0,
                right: 7.0,
                bottom: 9.0
            }
        );
        assert_eq!(Bounds::of(&[]), None);
        assert_eq!(
            bounds.grown(1.0),
            Bounds {
                left: -2.0,
                top: 1.0,
                right: 8.0,
                bottom: 10.0
            }
        );
    }

    #[test]
    fn a_view_holds_bounds_within_it_edges_included() {
        let whole = survey_image().whole_view();
        assert!(whole.holds(whole.bounds()));
        assert!(!whole.holds(whole.bounds().grown(0.01)));
    }

    /// A view that holds framed bounds with their margin and its own part
    /// already is that part.
    #[test]
    fn a_view_holding_a_framing_within_it_is_itself() {
        let part = single();
        let framed = Bounds {
            left: 500.0,
            top: 350.0,
            right: 700.0,
            bottom: 450.0,
        };
        assert!(same_view(part.holding(framed, 0.1), part));
    }

    /// The handles' margin alone passing the part widens the view: a
    /// framing within the part whose margin is not.
    #[test]
    fn a_framing_whose_margin_passes_the_part_widens_the_view_to_hold_the_margin() {
        let part = single();
        let right = part.x + part.width;
        let framed = Bounds {
            left: 700.0,
            top: 350.0,
            right: right - 1.0,
            bottom: 450.0,
        };
        assert!(part.holds(framed));
        let held = part.holding(framed, 0.1);
        assert!(held.width > part.width, "{held:?}");
        assert!(held.holds(part.bounds()), "{held:?}");
        assert!(held.holds(framed.grown(0.1 * held.height)), "{held:?}");
        assert!(close(
            held.width / held.height,
            part.width / part.height,
            1e-12
        ));
        // The smallest such view: its right edge is where the margin ends.
        assert!(
            close(held.x + held.width, framed.right + 0.1 * held.height, 1e-9),
            "{held:?}"
        );
    }

    #[test]
    fn a_framing_past_the_part_on_both_sides_is_held_with_its_margin_centred() {
        let part = survey_image().whole_view();
        let framed = Bounds {
            left: -400.0,
            top: 300.0,
            right: 1600.0,
            bottom: 500.0,
        };
        let held = part.holding(framed, 0.1);
        let out = 0.1 * held.height;
        assert!(close(held.x, -400.0 - out, 1e-9), "{held:?}");
        assert!(close(held.x + held.width, 1600.0 + out, 1e-9), "{held:?}");
        assert!(held.holds(part.bounds()), "{held:?}");
    }

    #[test]
    fn a_margin_the_proportions_cannot_hold_gives_a_view_without_end() {
        let part = survey_image().whole_view();
        let framed = part.bounds().grown(100.0);
        assert!(part.holding(framed, 0.75).width.is_infinite());
    }

    /// The centre `along_deg` along the sensor's `x` axis and `across_deg`
    /// along its `y` axis from `centre`, for a frame at `angle_deg`.
    fn moved(centre: SkyPoint, angle_deg: f64, along_deg: f64, across_deg: f64) -> SkyPoint {
        let (sin, cos) = angle_deg.to_radians().sin_cos();
        deproject(
            centre,
            Tangent {
                east_deg: along_deg.mul_add(cos, across_deg * sin),
                north_deg: along_deg.mul_add(-sin, across_deg * cos),
            },
        )
    }

    fn on_the_equator() -> SkyPoint {
        SkyPoint {
            ra_deg: 120.0,
            dec_deg: 0.0,
        }
    }

    #[test]
    fn the_mosaic_view_is_the_whole_image() {
        assert_eq!(
            survey_image().whole_view().to_string(),
            "0.00 0.00 1200.00 800.00"
        );
    }

    #[test]
    fn the_image_holds_its_own_pixels_edges_included() {
        let image = survey_image();
        assert!(image.holds(Pixel { x: 0.0, y: 0.0 }));
        assert!(image.holds(Pixel {
            x: 1200.0,
            y: 800.0
        }));
        assert!(!image.holds(Pixel { x: -0.5, y: 10.0 }));
        assert!(!image.holds(Pixel { x: 10.0, y: 800.5 }));
    }

    fn grid(columns: u8, rows: u8, overlap_percent: u8) -> Mosaic {
        Mosaic {
            train_id: "main".to_string(),
            columns,
            rows,
            overlap_percent,
            numbers: None,
            anchor: None,
        }
    }

    #[test]
    fn a_mosaics_panels_are_rps_numbered_from_the_top_left() {
        let layout = mosaic_panels(&grid(2, 2, 15), 0.7, 41.25, rig2_main(), 351.5).unwrap();
        let numbers: Vec<(u16, u8, u8)> = layout
            .panels
            .iter()
            .map(|panel| (panel.number, panel.row, panel.column))
            .collect();
        assert_eq!(numbers, [(1, 0, 0), (2, 0, 1), (3, 1, 0), (4, 1, 1)]);
        // The geometry rp places them with, from the same centre, field and
        // angle.
        let centre = IcrsCoord::try_new(0.7, 41.25).unwrap();
        let rps = grid(2, 2, 15)
            .panels(
                centre,
                FieldOfView {
                    width_degrees: rig2_main().width_deg,
                    height_degrees: rig2_main().height_deg,
                },
                351.5,
            )
            .unwrap();
        assert_eq!(layout, rps);
    }

    #[test]
    fn a_mosaic_rp_would_not_place_has_no_panels() {
        assert_eq!(
            mosaic_panels(&grid(1, 1, 15), 0.7, 41.25, rig2_main(), 351.5),
            None
        );
        assert_eq!(
            mosaic_panels(&grid(2, 2, 15), 24.0, 41.25, rig2_main(), 351.5),
            None
        );
    }

    #[test]
    fn a_coord_is_the_point_of_the_sky_it_names() {
        let coord = IcrsCoord::try_new(0.7, 41.25).unwrap();
        assert_eq!(SkyPoint::from(coord), SkyPoint::from_hours(0.7, 41.25));
    }

    #[test]
    fn a_mosaics_extent_is_its_frames_less_the_overlaps() {
        let field = Field {
            width_deg: 4.0,
            height_deg: 2.0,
        };
        let extent = mosaic_extent(field, 3, 2, 25);
        // Three frames of 4° sharing a quarter of a frame each way: 4 + 2 × 3.
        assert!(close(extent.width_deg, 10.0, 1e-12), "{extent:?}");
        assert!(close(extent.height_deg, 3.5, 1e-12), "{extent:?}");
        let single = mosaic_extent(field, 1, 1, 15);
        assert_eq!(single, field);
    }

    #[test]
    fn a_frame_that_has_not_moved_keeps_all_of_itself() {
        let share = shared_fraction(m31(), m31(), rig2_main(), 351.5);
        assert!(close(share, 1.0, 1e-9), "{share}");
    }

    #[test]
    fn a_move_a_quarter_of_the_way_along_the_frame_keeps_three_quarters() {
        let field = rig2_main();
        for angle in [0.0, 351.5] {
            let to = moved(on_the_equator(), angle, field.width_deg / 4.0, 0.0);
            let share = shared_fraction(on_the_equator(), to, field, angle);
            assert!(close(share, 0.75, 2e-3), "{angle}: {share}");
        }
    }

    #[test]
    fn a_move_half_way_across_the_frame_keeps_half() {
        let field = rig2_main();
        for angle in [0.0, 351.5] {
            let to = moved(on_the_equator(), angle, 0.0, -field.height_deg / 2.0);
            let share = shared_fraction(on_the_equator(), to, field, angle);
            assert!(close(share, 0.5, 2e-3), "{angle}: {share}");
        }
    }

    #[test]
    fn a_move_along_and_across_keeps_the_product_of_the_two() {
        let field = rig2_main();
        let to = moved(
            on_the_equator(),
            351.5,
            -field.width_deg / 4.0,
            field.height_deg / 2.0,
        );
        let share = shared_fraction(on_the_equator(), to, field, 351.5);
        assert!(close(share, 0.375, 2e-3), "{share}");
    }

    #[test]
    fn a_move_beyond_the_frames_width_keeps_nothing() {
        let field = rig2_main();
        let to = moved(m31(), 351.5, field.width_deg * 1.05, 0.0);
        assert_eq!(shared_fraction(m31(), to, field, 351.5), 0.0);
    }

    #[test]
    fn a_move_in_right_ascension_away_from_the_equator_turns_the_frame() {
        // At Dec 41° a frame moved a degree east is turned on the saved
        // frame's plane, as the camera, held at its angle to the local
        // north, takes it: it keeps less than the 74.3 % a frame slid along
        // its own axis would.
        let field = rig2_main();
        let to = SkyPoint {
            ra_deg: m31().ra_deg + 1.0 / m31().dec_deg.to_radians().cos(),
            ..m31()
        };
        let slid = 1.0 - 1.0 / field.width_deg;
        let share = shared_fraction(m31(), to, field, 0.0);
        assert!(
            share < slid - 1e-3 && share > slid - 0.02,
            "{share} vs {slid}"
        );
    }

    // --- the handles' half step ------------------------------------------------

    #[test]
    fn each_side_has_its_opposite_and_ends_the_width_or_the_height() {
        for side in Side::ALL {
            assert_ne!(side.opposite(), side);
            assert_eq!(side.opposite().opposite(), side);
            assert_eq!(side.opposite().ends_width(), side.ends_width());
        }
        assert!(Side::Left.ends_width() && Side::Right.ends_width());
        assert!(!Side::Top.ends_width() && !Side::Bottom.ends_width());
    }

    #[test]
    fn a_grid_is_numbered_at_its_angle_within_a_half_turn_of_north() {
        assert!(close(grid_angle(351.5), -8.5, 1e-12));
        assert!(close(grid_angle(171.5), -8.5, 1e-12));
        assert!(close(grid_angle(0.0), 0.0, 1e-12));
        assert!(close(grid_angle(90.0), -90.0, 1e-12));
        assert!(close(grid_angle(89.0), 89.0, 1e-12));
        // A frame's corners at that angle are rp's panel's, in its order:
        // top-left, top-right, bottom-right, bottom-left as the grid is
        // drawn.
        for angle in [171.5, 351.5, 0.0, 30.0] {
            let layout = mosaic_panels(&grid(2, 1, 15), 0.7, 41.25, rig2_main(), angle).unwrap();
            let panel = &layout.panels[0];
            let corners =
                frame_corners(SkyPoint::from(panel.centre), rig2_main(), grid_angle(angle));
            for (ours, rps) in corners.iter().zip(panel.corners) {
                let rps = SkyPoint::from(rps);
                assert!(
                    close(ours.ra_deg, rps.ra_deg, 1e-9),
                    "{angle}: {ours:?} {rps:?}"
                );
                assert!(
                    close(ours.dec_deg, rps.dec_deg, 1e-9),
                    "{angle}: {ours:?} {rps:?}"
                );
            }
        }
    }

    fn spacing(angle_deg: f64) -> Spacing<'static> {
        Spacing {
            train: "main",
            field: rig2_main(),
            overlap_percent: 15,
            angle_deg,
        }
    }

    /// The separation of two points, in arcseconds: their offset's length
    /// on the plane at the first, to well under a microarcsecond at a few
    /// degrees.
    fn apart_arcsec(a: SkyPoint, b: SkyPoint) -> f64 {
        let offset = project(a, b).unwrap();
        offset.east_deg.hypot(offset.north_deg) * 3600.0
    }

    #[test]
    fn half_a_step_is_the_panel_rps_pair_of_panels_places_on_that_side() {
        let centre = SkyPoint::from_hours(0.7, 41.25);
        let pair = |columns, rows| {
            mosaic_panels(&grid(columns, rows, 15), 0.7, 41.25, rig2_main(), 351.5).unwrap()
        };
        let (wide, tall) = (pair(2, 1), pair(1, 2));
        let at = |layout: &PanelLayout, index: usize| SkyPoint::from(layout.panels[index].centre);
        let step = spacing(351.5);
        assert_eq!(step.half_step(centre, Side::Left).unwrap(), at(&wide, 0));
        assert_eq!(step.half_step(centre, Side::Right).unwrap(), at(&wide, 1));
        assert_eq!(step.half_step(centre, Side::Top).unwrap(), at(&tall, 0));
        assert_eq!(step.half_step(centre, Side::Bottom).unwrap(), at(&tall, 1));
        // Half of a frame less the overlap: 3.31° and 2.21° at 15 %.
        let half_width = rig2_main().width_deg * 0.85 / 2.0;
        let half_height = rig2_main().height_deg * 0.85 / 2.0;
        let along = |side| {
            let offset = project(centre, step.half_step(centre, side).unwrap()).unwrap();
            offset.east_deg.hypot(offset.north_deg)
        };
        assert!(close(along(Side::Left), half_width, 1e-9));
        assert!(close(along(Side::Right), half_width, 1e-9));
        assert!(close(along(Side::Top), half_height, 1e-9));
        assert!(close(along(Side::Bottom), half_height, 1e-9));
        // At 351.5° the left lies east and a little north, the top north
        // and a little west.
        let left = project(centre, step.half_step(centre, Side::Left).unwrap()).unwrap();
        assert!(left.east_deg > 0.0 && left.north_deg > 0.0, "{left:?}");
        assert!(close(
            left.north_deg.atan2(left.east_deg).to_degrees(),
            8.5,
            1e-6
        ));
        let top = project(centre, step.half_step(centre, Side::Top).unwrap()).unwrap();
        assert!(top.north_deg > 0.0 && top.east_deg < 0.0, "{top:?}");
    }

    #[test]
    fn a_spacing_rp_refuses_takes_no_step() {
        let wide = Spacing {
            overlap_percent: 60,
            ..spacing(351.5)
        };
        assert_eq!(wide.half_step(m31(), Side::Left), None);
        assert_eq!(wide.half_step_back(m31(), Side::Left), None);
    }

    #[test]
    fn the_half_step_taken_back_lands_on_the_point_it_was_taken_back_from() {
        for dec_deg in [0.0, 41.25, 70.0] {
            for angle in [351.5, 0.0] {
                for side in Side::ALL {
                    let to = SkyPoint {
                        ra_deg: 10.5,
                        dec_deg,
                    };
                    let step = spacing(angle);
                    let from = step.half_step_back(to, side).unwrap();
                    let landed = step.half_step(from, side).unwrap();
                    assert!(
                        apart_arcsec(to, landed) < 1e-3,
                        "Dec {dec_deg} at {angle} toward {side:?}: {to:?} {landed:?}"
                    );
                    // About half a step the other way.
                    let other = step.half_step(to, side.opposite()).unwrap();
                    assert!(
                        apart_arcsec(other, from) < 600.0,
                        "Dec {dec_deg} at {angle} toward {side:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn at_the_equator_and_due_north_the_half_step_taken_back_is_half_a_step_the_other_way() {
        // Along the equator, and along a meridian, north does not turn.
        let step = spacing(0.0);
        let on = on_the_equator();
        for side in Side::ALL {
            let back = step.half_step_back(on, side).unwrap();
            let other = step.half_step(on, side.opposite()).unwrap();
            assert!(apart_arcsec(back, other) < 1e-3, "{side:?}");
        }
        for side in [Side::Top, Side::Bottom] {
            let back = step.half_step_back(m31(), side).unwrap();
            let other = step.half_step(m31(), side.opposite()).unwrap();
            assert!(apart_arcsec(back, other) < 1e-3, "{side:?}");
        }
        // Away from the equator, a step east or west turns north under it.
        let back = step.half_step_back(m31(), Side::Left).unwrap();
        let other = step.half_step(m31(), Side::Right).unwrap();
        assert!(apart_arcsec(back, other) > 60.0);
    }
}
