//! The sky's geometry (`docs/services/ui-htmx.md` § The sky): the gnomonic
//! projection the survey image is rendered in, an imaging train's frame
//! placed on the sky, and the frame's corners on the image.
//!
//! A frame's corners are placed on the tangent plane at the target's
//! centre, turned to the angle the train frames it at, and taken back to
//! the sky ([`frame_corners`]); the image's own projection then puts each on
//! the image ([`ImageProjection::pixel`]). The survey image is pointed at
//! the target's centre, so the two tangent planes are one; the frame is
//! still taken through the sky, so a frame whose centre is not the image's
//! lands where the image shows it.
//!
//! A tangent-plane offset is measured in the plane's own linear unit,
//! written in degrees: a sensor's `x` millimetres at a focal length `f`
//! sit `x / f` radians from the axis, which is how `rp` derives a train's
//! field (`pixel_size × sensor_size / focal_length`, rp.md § Recorded
//! Camera Geometry) and how `sky-survey-camera` derives its plate scale.

/// Arcseconds in a radian.
const ARCSEC_PER_RADIAN: f64 = 206_264.806_247_096_36;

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

    /// The length of a degree along the image's `x` axis, in pixels.
    #[must_use]
    pub fn degree_px(&self) -> f64 {
        3600.0 / self.arcsec_per_px_x
    }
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
}
