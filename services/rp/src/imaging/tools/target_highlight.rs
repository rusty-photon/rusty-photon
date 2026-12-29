//! The target's highlight (docs/services/rp.md § The target's highlight).
//!
//! How bright the brightest region of a frame's target is, and how many of
//! the target's pixels are past what the camera's mode records. Pure logic over a frame's exposure document and its pixels. The
//! document alone places the target's catalogue footprint on the frame,
//! so a frame measured long after it was taken is placed as it was taken.

use ndarray::ArrayView2;
use rp_exposure_model::Adu;
use rp_image_analysis::aperture::{MeasuredStar, APERTURE_FACTOR, MIN_APERTURE_RADIUS};
use rp_image_analysis::background::BackgroundStats;
use rp_image_analysis::pixel::Pixel;
use rp_image_analysis::region::{measure_region, Compact, Disc, Ellipse, LeftOut};
use rp_plate_solver::WcsMatrix;
use rp_vocabulary::FrameType;
use serde::{Deserialize, Serialize};

use super::center_on_target::haversine_arcsec;
use crate::persistence::document::CatalogObject;
use crate::persistence::ExposureDocument;

/// How far a frame's recorded pointing may lie from its target and still
/// be that target's: a mount may report the equinox of the date, over a
/// third of a degree from J2000.
const POINTING_AGREES_ARCSEC: f64 = 1800.0;

/// How far off its target a frame placed by its pointing may be: a run's
/// centring and the drift after it.
const POINTING_ERROR_ARCSEC: f64 = 120.0;

/// The largest share of the footprint's radius its centre may be uncertain
/// by, for its pointing to place it.
const CENTRE_SHARE: f64 = 0.5;

/// How far from the catalogue centre an object's core is found on a frame
/// placed by its plate solution.
const CORE_ARCSEC: f64 = 10.0;

/// The object types whose centre is their brightest part: a galaxy, a
/// planetary nebula and a globular cluster.
const CORED_TYPES: [&str; 3] = ["G", "PN", "GCl"];

/// The half-flux radius, over the frame's own, past which an unsaturated
/// detection is no point source.
const EXTENDED: f64 = 2.0;

/// How much further than its aperture a saturated star's halo is masked.
const SATURATED_REACH: f64 = 2.0;

/// The `wcs` section's part that places a sky position on the frame.
#[derive(Debug, Clone, Copy, Deserialize)]
struct Solution {
    ra_center: f64,
    dec_center: f64,
    wcs_matrix: WcsMatrix,
}

/// How a footprint was placed on its frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacedBy {
    PlateSolution,
    Pointing,
}

/// Why a frame has no footprint to measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NoFootprint {
    #[error("the frame is no target's light frame")]
    NotALightFrame,
    #[error("the target has no catalogue object")]
    NoCatalogObject,
    #[error("the catalogue holds no size for the object")]
    NoSize,
    #[error(
        "the frame has no plate solution, and its pointing cannot place the object's footprint"
    )]
    NotPlaced,
}

/// The stars a frame's measurement found and the background they are on,
/// for a region measured on the same frame.
#[derive(Debug, Clone)]
pub struct FrameStars {
    pub stars: Vec<MeasuredStar>,
    pub background: BackgroundStats,
    /// The frame's half-flux radius (px).
    pub hfr: Option<f64>,
    /// The frame's saturation level (ADU).
    pub clip_level: Option<u32>,
}

/// The `target_highlight` of a frame's measurement.
///
/// Field names match the JSON contract
/// (docs/services/rp.md § The target's highlight). Every
/// level is a pixel value as the frame holds it, bias and sky included.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TargetHighlight {
    pub object: String,
    pub placed_by: PlacedBy,
    pub footprint_pixels: u64,
    pub footprint_fraction: f64,
    pub star_pixels: u64,
    pub peak_adu: Option<Adu>,
    pub peak_x: Option<usize>,
    pub peak_y: Option<usize>,
    pub usable_well_level_adu: Option<Adu>,
    pub pixels_at_usable_well: Option<u64>,
    pub clip_level_adu: Option<Adu>,
    pub pixels_at_clip: Option<u64>,
}

/// A catalogue object's disc, placed on a frame's pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct Footprint {
    object: String,
    placed_by: PlacedBy,
    region: Ellipse,
    /// Where the object's core may lie; `None` for an object whose centre
    /// is not its brightest part.
    core: Option<Ellipse>,
}

impl Footprint {
    /// The footprint of the target `document`'s frame was taken of.
    ///
    /// # Errors
    ///
    /// [`NoFootprint`] when the frame has none, or none that can be placed.
    pub fn on_frame(document: &ExposureDocument) -> Result<Self, NoFootprint> {
        if document.frame_type != Some(FrameType::Light) {
            return Err(NoFootprint::NotALightFrame);
        }
        let object = document
            .target
            .as_ref()
            .and_then(|target| target.catalog_object.as_ref())
            .ok_or(NoFootprint::NoCatalogObject)?;
        let radius_arcsec = object
            .size_arcmin
            .map(|size| size * 60.0 / 2.0)
            .filter(|radius| radius.is_finite() && *radius > 0.0)
            .ok_or(NoFootprint::NoSize)?;
        let placed = Placed::by_solution(document, object)
            .or_else(|| Placed::by_pointing(document, object, radius_arcsec))
            .ok_or(NoFootprint::NotPlaced)?;
        Ok(Self {
            object: object.name.clone(),
            placed_by: placed.by,
            region: placed.disc(radius_arcsec),
            core: CORED_TYPES
                .contains(&object.object_type.as_str())
                .then(|| placed.disc(placed.core_arcsec)),
        })
    }

    #[must_use]
    pub const fn placed_by(&self) -> PlacedBy {
        self.placed_by
    }

    /// The highlight of the footprint in `view`, the frame `stars` were
    /// measured on. `usable_well` is where the mode's usable well ends.
    /// `None` when none of the footprint lies on the frame.
    #[must_use]
    pub fn highlight<T: Pixel>(
        &self,
        view: &ArrayView2<T>,
        stars: &FrameStars,
        usable_well: Option<Adu>,
    ) -> Option<TargetHighlight> {
        let clip_level = stars
            .clip_level
            .and_then(|level| Adu::try_from(f64::from(level)).ok());
        // A clipped pixel is past its usable well whatever the table says.
        let usable_well_level = usable_well.map(|well| {
            clip_level
                .filter(|clip| clip.get() < well.get())
                .unwrap_or(well)
        });
        let masked: Vec<Disc> = stars
            .stars
            .iter()
            .filter(|star| !self.is_core(star) && !is_extended(star, stars.hfr))
            .map(|star| Disc {
                x: star.x,
                y: star.y,
                radius: if star.saturated {
                    star.radius * SATURATED_REACH
                } else {
                    star.radius
                },
            })
            .collect();
        let extended = stars
            .stars
            .iter()
            .filter(|star| is_extended(star, stars.hfr))
            .map(|star| Ellipse {
                x: star.x,
                y: star.y,
                radius_x: star.radius,
                radius_y: star.radius,
            });
        let kept: Vec<Ellipse> = extended.chain(self.core).collect();
        let left_out = LeftOut {
            masked: &masked,
            kept: &kept,
            compact: Compact {
                reach: stars
                    .hfr
                    .map_or(MIN_APERTURE_RADIUS, |hfr| APERTURE_FACTOR * hfr),
                background: stars.background.mean,
                noise: stars.background.stddev,
            },
        };
        let measured = measure_region(
            view,
            &self.region,
            &left_out,
            [usable_well_level.map(Adu::get), clip_level.map(Adu::get)],
        );
        if measured.pixels == 0 {
            return None;
        }
        let area = std::f64::consts::PI * self.region.radius_x * self.region.radius_y;
        let [pixels_at_usable_well, pixels_at_clip] = measured.at_or_above;
        Some(TargetHighlight {
            object: self.object.clone(),
            placed_by: self.placed_by,
            footprint_pixels: measured.pixels,
            footprint_fraction: (as_f64(measured.pixels) / area).min(1.0),
            star_pixels: measured.masked,
            peak_adu: measured
                .peak
                .and_then(|peak| Adu::try_from(peak.value).ok()),
            peak_x: measured.peak.map(|peak| peak.x),
            peak_y: measured.peak.map(|peak| peak.y),
            usable_well_level_adu: usable_well_level,
            pixels_at_usable_well,
            clip_level_adu: clip_level,
            pixels_at_clip,
        })
    }

    /// Whether `star` may be the object's own core.
    fn is_core(&self, star: &MeasuredStar) -> bool {
        self.core.is_some_and(|core| core.contains(star.x, star.y))
    }
}

/// Whether `star` is an extended patch the detector found, and no point
/// source.
fn is_extended(star: &MeasuredStar, frame_hfr: Option<f64>) -> bool {
    !star.saturated && frame_hfr.is_some_and(|frame_hfr| star.hfr > EXTENDED * frame_hfr)
}

/// A count of pixels as a number to divide; one past `u32`, more than any
/// sensor has, reads as `u32`'s largest.
fn as_f64(pixels: u64) -> f64 {
    u32::try_from(pixels).map_or_else(|_| f64::from(u32::MAX), f64::from)
}

/// Where a catalogue object's centre lies on a frame, and the frame's
/// scale.
#[derive(Debug, Clone, Copy)]
struct Placed {
    by: PlacedBy,
    /// The column and the row of the centre, from 0.
    x: f64,
    y: f64,
    /// Arcseconds per pixel along the columns and the rows.
    scale_x: f64,
    scale_y: f64,
    /// How far from that centre the object's core may lie.
    core_arcsec: f64,
}

impl Placed {
    /// By the document's `wcs` section; `None` without a usable one.
    fn by_solution(document: &ExposureDocument, object: &CatalogObject) -> Option<Self> {
        let solution = document
            .sections
            .get("wcs")
            .and_then(|section| Solution::deserialize(section).ok())?;
        let matrix = solution.wcs_matrix;
        let (east, north) = on_tangent_plane(
            (solution.ra_center, solution.dec_center),
            (object.ra_hours * 15.0, object.dec_degrees),
        )?;
        let determinant = matrix
            .cd1_1
            .mul_add(matrix.cd2_2, -(matrix.cd1_2 * matrix.cd2_1));
        let along_x = matrix.cd2_2.mul_add(east, -(matrix.cd1_2 * north)) / determinant;
        let along_y = matrix.cd1_1.mul_add(north, -(matrix.cd2_1 * east)) / determinant;
        Self {
            by: PlacedBy::PlateSolution,
            // The reference pixel is counted from 1, a column from 0.
            x: matrix.crpix1 - 1.0 + along_x,
            y: matrix.crpix2 - 1.0 + along_y,
            scale_x: matrix.cd1_1.hypot(matrix.cd2_1) * 3600.0,
            scale_y: matrix.cd1_2.hypot(matrix.cd2_2) * 3600.0,
            core_arcsec: CORE_ARCSEC,
        }
        .usable()
    }

    /// By where the frame's mount pointed: the object's centre is taken at
    /// the frame's, when it is known to lie near enough to it whichever way
    /// the frame is turned.
    fn by_pointing(
        document: &ExposureDocument,
        object: &CatalogObject,
        radius_arcsec: f64,
    ) -> Option<Self> {
        let target = document.target.as_ref()?;
        let (ra, dec) = (target.ra_hours? * 15.0, target.dec_degrees?);
        let pointing = document.pointing?;
        let off_target = haversine_arcsec(pointing.ra_hours * 15.0, pointing.dec_degrees, ra, dec);
        let off_centre = haversine_arcsec(ra, dec, object.ra_hours * 15.0, object.dec_degrees)
            + POINTING_ERROR_ARCSEC;
        if !(off_target <= POINTING_AGREES_ARCSEC && off_centre <= radius_arcsec * CENTRE_SHARE) {
            return None;
        }
        let optics = document.optics.as_ref()?;
        let binning = document.binning?;
        Self {
            by: PlacedBy::Pointing,
            x: (f64::from(document.width) - 1.0) / 2.0,
            y: (f64::from(document.height) - 1.0) / 2.0,
            scale_x: optics.pixel_scale_x_arcsec_per_pixel? * f64::from(binning.x),
            scale_y: optics.pixel_scale_y_arcsec_per_pixel? * f64::from(binning.y),
            core_arcsec: off_centre,
        }
        .usable()
    }

    /// A singular matrix or a zero scale places nothing.
    fn usable(self) -> Option<Self> {
        let scaled = |scale: f64| scale.is_finite() && scale > 0.0;
        (self.x.is_finite() && self.y.is_finite() && scaled(self.scale_x) && scaled(self.scale_y))
            .then_some(self)
    }

    /// The disc on the sky of `radius_arcsec` about the centre.
    fn disc(&self, radius_arcsec: f64) -> Ellipse {
        Ellipse {
            x: self.x,
            y: self.y,
            radius_x: radius_arcsec / self.scale_x,
            radius_y: radius_arcsec / self.scale_y,
        }
    }
}

/// The degrees east and north of `centre` at which `point` lies on the
/// tangent plane there, both given as right ascension and declination in
/// degrees; `None` for a point 90° or more away, which the plane cannot
/// hold.
fn on_tangent_plane(centre: (f64, f64), point: (f64, f64)) -> Option<(f64, f64)> {
    let (sin_dec0, cos_dec0) = centre.1.to_radians().sin_cos();
    let (sin_dec, cos_dec) = point.1.to_radians().sin_cos();
    let (sin_dra, cos_dra) = (point.0 - centre.0).to_radians().sin_cos();
    let cos_c = sin_dec0.mul_add(sin_dec, cos_dec0 * cos_dec * cos_dra);
    (cos_c > 0.0).then(|| {
        let east = cos_dec * sin_dra / cos_c;
        let north = cos_dec0.mul_add(sin_dec, -(sin_dec0 * cos_dec * cos_dra)) / cos_c;
        (east.to_degrees(), north.to_degrees())
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use ndarray::Array2;
    use serde_json::json;

    use super::*;
    use crate::imaging::measure_basic;
    use crate::persistence::document::MountPointing;
    use crate::persistence::{ExposureTarget, Optics};

    /// The frames here: 300 × 200 px at 2 arcseconds a pixel.
    const WIDTH: u32 = 300;
    const HEIGHT: u32 = 200;
    const SCALE_DEG: f64 = 2.0 / 3600.0;

    /// A galaxy at 10h +20°, 4 arcminutes across: 60 px of radius.
    fn object() -> CatalogObject {
        CatalogObject {
            name: "NGC 1".to_string(),
            object_type: "G".to_string(),
            ra_hours: 10.0,
            dec_degrees: 20.0,
            size_arcmin: Some(4.0),
        }
    }

    /// A light frame of `object`, pointed at its centre.
    fn frame_of(object: CatalogObject) -> ExposureDocument {
        ExposureDocument {
            width: WIDTH,
            height: HEIGHT,
            frame_type: Some(FrameType::Light),
            target: Some(ExposureTarget {
                slug: "ngc1".to_string(),
                display_name: None,
                ra_hours: Some(object.ra_hours),
                dec_degrees: Some(object.dec_degrees),
                catalog_object: Some(object),
                mosaic: None,
            }),
            ..ExposureDocument::default()
        }
    }

    /// `document`, solved: `(ra, dec)` in degrees lies on the 1-based pixel
    /// (151, 101), and `cd` turns pixels into degrees.
    fn solved(
        mut document: ExposureDocument,
        (ra, dec): (f64, f64),
        cd: [f64; 4],
    ) -> ExposureDocument {
        document.sections.insert(
            "wcs".to_string(),
            json!({
                "ra_center": ra,
                "dec_center": dec,
                "pixel_scale_arcsec": 2.0,
                "rotation_deg": 0.0,
                "solver": "stub",
                "wcs_matrix": {
                    "crpix1": 151.0, "crpix2": 101.0,
                    "cd1_1": cd[0], "cd1_2": cd[1], "cd2_1": cd[2], "cd2_2": cd[3],
                },
            }),
        );
        document
    }

    /// North up the rows, east to the left.
    const NORTH_UP: [f64; 4] = [-SCALE_DEG, 0.0, 0.0, SCALE_DEG];

    /// A frame of the object on its centre, solved.
    fn centred() -> ExposureDocument {
        solved(frame_of(object()), (150.0, 20.0), NORTH_UP)
    }

    /// `document` as a rig with a mount and a focal length records it.
    fn pointed(mut document: ExposureDocument) -> ExposureDocument {
        document.pointing = Some(MountPointing {
            ra_hours: 10.02,
            dec_degrees: 20.1,
        });
        document.binning = Some(rp_vocabulary::Binning { x: 2, y: 2 });
        document.optics = Some(Optics {
            pixel_scale_x_arcsec_per_pixel: Some(1.0),
            pixel_scale_y_arcsec_per_pixel: Some(1.0),
            ..Optics::default()
        });
        document
    }

    /// The galaxy twenty arcminutes across: what a pointing can place.
    fn wide() -> CatalogObject {
        CatalogObject {
            size_arcmin: Some(20.0),
            ..object()
        }
    }

    fn assert_near(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-3,
            "{actual} is not {expected}"
        );
    }

    // --- Placement ---

    #[test]
    fn a_solution_places_the_object_at_its_own_centre() {
        let footprint = Footprint::on_frame(&centred()).unwrap();
        assert_eq!(footprint.placed_by, PlacedBy::PlateSolution);
        // The 1-based reference pixel, counted from 0.
        assert_near(footprint.region.x, 150.0);
        assert_near(footprint.region.y, 100.0);
        assert_near(footprint.region.radius_x, 60.0);
        assert_near(footprint.region.radius_y, 60.0);
    }

    #[test]
    fn a_solution_places_an_object_off_the_frame_s_centre() {
        // The frame's centre is 40 arcseconds south of the object.
        let south = (150.0, 20.0 - 40.0 / 3600.0);
        let up = Footprint::on_frame(&solved(frame_of(object()), south, NORTH_UP)).unwrap();
        assert_near(up.region.x, 150.0);
        assert_near(up.region.y, 120.0);
        // The same frame turned half round, as after a meridian flip.
        let turned = NORTH_UP.map(|value| -value);
        let down = Footprint::on_frame(&solved(frame_of(object()), south, turned)).unwrap();
        assert_near(down.region.y, 80.0);
        // And turned a quarter: north along the columns.
        let quarter = [0.0, SCALE_DEG, SCALE_DEG, 0.0];
        let side = Footprint::on_frame(&solved(frame_of(object()), south, quarter)).unwrap();
        assert_near(side.region.x, 170.0);
        assert_near(side.region.y, 100.0);
    }

    #[test]
    fn a_solution_places_east_by_the_declination() {
        // 40 arcseconds of right ascension at 20 degrees is 37.6 on the sky.
        let west = (150.0 - 40.0 / 3600.0, 20.0);
        let footprint = Footprint::on_frame(&solved(frame_of(object()), west, NORTH_UP)).unwrap();
        assert_near(
            footprint.region.x,
            20.0_f64.to_radians().cos().mul_add(-20.0, 150.0),
        );
    }

    #[test]
    fn an_object_across_the_sky_is_not_placed_by_the_solution() {
        let away = solved(frame_of(object()), (330.0, -20.0), NORTH_UP);
        assert_eq!(Footprint::on_frame(&away), Err(NoFootprint::NotPlaced));
    }

    #[test]
    fn a_solution_without_a_usable_matrix_places_nothing() {
        let singular = solved(frame_of(object()), (150.0, 20.0), [0.0; 4]);
        assert_eq!(Footprint::on_frame(&singular), Err(NoFootprint::NotPlaced));
        let mut without = centred();
        without.sections["wcs"]["wcs_matrix"] = json!(null);
        assert_eq!(Footprint::on_frame(&without), Err(NoFootprint::NotPlaced));
    }

    #[test]
    fn a_pointing_places_a_wide_object_on_the_frame_s_centre() {
        let footprint = Footprint::on_frame(&pointed(frame_of(wide()))).unwrap();
        assert_eq!(footprint.placed_by, PlacedBy::Pointing);
        assert_near(footprint.region.x, 149.5);
        assert_near(footprint.region.y, 99.5);
        // Ten arcminutes at one arcsecond a pixel, binned 2x2.
        assert_near(footprint.region.radius_x, 300.0);
        // The centre is uncertain by the pointing's two arcminutes.
        assert_near(footprint.core.unwrap().radius_x, 60.0);
    }

    #[test]
    fn a_solution_is_preferred_to_the_pointing() {
        let both = solved(pointed(frame_of(wide())), (150.0, 20.0), NORTH_UP);
        assert_eq!(
            Footprint::on_frame(&both).unwrap().placed_by(),
            PlacedBy::PlateSolution
        );
    }

    #[test]
    fn a_pointing_does_not_place_an_object_too_small_for_it() {
        // Two arcminutes of uncertainty against two of radius.
        assert_eq!(
            Footprint::on_frame(&pointed(frame_of(object()))),
            Err(NoFootprint::NotPlaced)
        );
    }

    #[test]
    fn a_pointing_does_not_place_an_object_framed_off_centre() {
        let mut framed = pointed(frame_of(wide()));
        // 2.9 arcminutes off, and 2 of pointing: within half of ten.
        framed.target.as_mut().unwrap().dec_degrees = Some(20.0 + 2.9 / 60.0);
        Footprint::on_frame(&framed).unwrap();
        framed.target.as_mut().unwrap().dec_degrees = Some(20.0 + 3.1 / 60.0);
        assert_eq!(Footprint::on_frame(&framed), Err(NoFootprint::NotPlaced));
    }

    #[test]
    fn a_pointing_away_from_the_target_places_nothing() {
        let mut away = pointed(frame_of(wide()));
        away.pointing = Some(MountPointing {
            ra_hours: 10.0,
            dec_degrees: 20.6,
        });
        assert_eq!(Footprint::on_frame(&away), Err(NoFootprint::NotPlaced));
        away.pointing = None;
        assert_eq!(Footprint::on_frame(&away), Err(NoFootprint::NotPlaced));
    }

    #[test]
    fn a_pointing_needs_the_frame_s_scale() {
        let mut document = pointed(frame_of(wide()));
        document.binning = None;
        assert_eq!(Footprint::on_frame(&document), Err(NoFootprint::NotPlaced));
        let mut document = pointed(frame_of(wide()));
        document.optics = None;
        assert_eq!(Footprint::on_frame(&document), Err(NoFootprint::NotPlaced));
    }

    // --- Frames with no footprint ---

    #[test]
    fn only_a_light_frame_has_a_footprint() {
        for frame_type in [None, Some(FrameType::Dark), Some(FrameType::Flat)] {
            let document = ExposureDocument {
                frame_type,
                ..centred()
            };
            assert_eq!(
                Footprint::on_frame(&document),
                Err(NoFootprint::NotALightFrame)
            );
        }
    }

    #[test]
    fn a_target_added_by_coordinates_has_no_footprint() {
        let mut document = centred();
        document.target.as_mut().unwrap().catalog_object = None;
        assert_eq!(
            Footprint::on_frame(&document),
            Err(NoFootprint::NoCatalogObject)
        );
    }

    #[test]
    fn an_object_of_no_known_size_has_no_footprint() {
        for size_arcmin in [None, Some(0.0)] {
            let sizeless = CatalogObject {
                size_arcmin,
                ..object()
            };
            assert_eq!(
                Footprint::on_frame(&solved(frame_of(sizeless), (150.0, 20.0), NORTH_UP)),
                Err(NoFootprint::NoSize)
            );
        }
    }

    // --- The highlight ---

    /// A frame at 1000 ADU, dithered so that its background has a spread,
    /// with one brighter pixel so that its maximum is no clip.
    fn sky() -> Array2<u16> {
        let mut frame = Array2::from_shape_fn((HEIGHT as usize, WIDTH as usize), |(r, c)| {
            if (r + c) % 2 == 0 {
                998
            } else {
                1002
            }
        });
        frame[[0, 0]] = 1100;
        frame
    }

    /// Add a Gaussian of `sigma` px and `peak` ADU at column `x`, row `y`,
    /// clipped at 65535.
    fn add(frame: &mut Array2<u16>, (x, y): (f64, f64), sigma: f64, peak: f64) {
        for ((r, c), value) in frame.indexed_iter_mut() {
            let d2 = (c as f64 - x).powi(2) + (r as f64 - y).powi(2);
            let added = peak * (-d2 / (2.0 * sigma * sigma)).exp();
            *value = (f64::from(*value) + added).round().min(65_535.0) as u16;
        }
    }

    /// Stars that set the frame's half-flux radius, away from the object.
    fn add_field_stars(frame: &mut Array2<u16>) {
        for (x, y) in [(20.0, 20.0), (280.0, 20.0), (20.0, 180.0), (280.0, 180.0)] {
            add(frame, (x, y), 1.5, 20_000.0);
        }
    }

    fn highlight(
        frame: &Array2<u16>,
        document: &ExposureDocument,
        usable_well: Option<f64>,
    ) -> Option<TargetHighlight> {
        let measured = measure_basic(&frame.view(), 5.0, 5, 2000, Some(65_535)).unwrap();
        Footprint::on_frame(document).unwrap().highlight(
            &frame.view(),
            &measured.stars,
            usable_well.map(|level| Adu::try_from(level).unwrap()),
        )
    }

    /// What the measurement of [`sky`] finds when it finds nothing.
    const fn no_stars() -> FrameStars {
        FrameStars {
            stars: Vec::new(),
            background: BackgroundStats {
                mean: 1000.0,
                stddev: 2.0,
                median: 1000.0,
                n_pixels: 0,
            },
            hfr: None,
            clip_level: None,
        }
    }

    fn peak(found: &TargetHighlight) -> f64 {
        found.peak_adu.unwrap().get()
    }

    /// The object as one whose centre is not its brightest part.
    fn nebula() -> ExposureDocument {
        let nebula = CatalogObject {
            object_type: "HII".to_string(),
            ..object()
        };
        solved(frame_of(nebula), (150.0, 20.0), NORTH_UP)
    }

    #[test]
    fn a_star_in_the_footprint_is_not_the_highlight() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (170.0, 100.0), 1.5, 50_000.0);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert!(peak(&found) < 1010.0, "{found:?}");
        assert!(found.star_pixels > 0, "{found:?}");
    }

    #[test]
    fn an_extended_patch_of_the_target_is_the_highlight() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (170.0, 90.0), 8.0, 5000.0);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert!(peak(&found) > 5500.0, "{found:?}");
        assert!(found.peak_x.unwrap().abs_diff(170) <= 1, "{found:?}");
        assert!(found.peak_y.unwrap().abs_diff(90) <= 1, "{found:?}");
        assert_eq!(found.star_pixels, 0);
    }

    #[test]
    fn a_star_on_a_bright_part_of_the_target_is_not_the_highlight() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (150.0, 100.0), 25.0, 8000.0);
        // One detection with the nebula it is on, so no star is measured.
        add(&mut frame, (165.0, 110.0), 1.5, 90_000.0);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert!(peak(&found) > 8500.0, "{found:?}");
        assert!(peak(&found) < 1.5 * 9000.0, "{found:?}");
        assert_eq!(found.pixels_at_clip, Some(0));
    }

    #[test]
    fn a_galaxy_s_core_is_the_highlight_however_compact() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        // Two pixels from the catalogue centre: 4 arcseconds.
        add(&mut frame, (152.0, 100.0), 2.0, 30_000.0);
        let galaxy = highlight(&frame, &centred(), None).unwrap();
        assert!(peak(&galaxy) > 15_000.0, "{galaxy:?}");
        let nebula = highlight(&frame, &nebula(), None).unwrap();
        assert!(peak(&nebula) < 1100.0, "{nebula:?}");
    }

    #[test]
    fn a_saturated_star_is_masked_past_its_aperture() {
        let region = Footprint::on_frame(&nebula()).unwrap();
        let frame = sky();
        let star = |saturated| FrameStars {
            stars: vec![MeasuredStar {
                x: 150.0,
                y: 100.0,
                hfr: 3.0,
                flux: 1e6,
                radius: 9.0,
                saturated,
                detection: 0,
            }],
            hfr: Some(3.0),
            ..no_stars()
        };
        let masked = |saturated| {
            region
                .highlight(&frame.view(), &star(saturated), None)
                .unwrap()
                .star_pixels
        };
        // The pixels within 9 px, and within 18 px, of a pixel's centre.
        assert_eq!(masked(false), 253);
        assert_eq!(masked(true), 1009);
    }

    #[test]
    fn a_clipped_target_counts_its_pixels_at_both_levels() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (150.0, 100.0), 12.0, 90_000.0);
        let found = highlight(&frame, &centred(), Some(40_000.0)).unwrap();
        assert_near(peak(&found), 65_535.0);
        assert_near(found.clip_level_adu.unwrap().get(), 65_535.0);
        assert_near(found.usable_well_level_adu.unwrap().get(), 40_000.0);
        let at = |level: u16| {
            frame
                .indexed_iter()
                .filter(|((r, c), value)| {
                    (*r as f64 - 100.0).hypot(*c as f64 - 150.0) <= 60.0 && **value >= level
                })
                .count() as u64
        };
        assert_eq!(found.pixels_at_clip, Some(at(65_535)));
        assert_eq!(found.pixels_at_usable_well, Some(at(40_000)));
    }

    #[test]
    fn a_usable_well_past_the_clip_is_held_at_the_clip() {
        let found = highlight(&sky(), &centred(), Some(70_000.0)).unwrap();
        assert_near(found.usable_well_level_adu.unwrap().get(), 65_535.0);
    }

    #[test]
    fn a_level_nobody_knows_is_missing_with_its_count() {
        let frame = sky();
        let found = Footprint::on_frame(&centred())
            .unwrap()
            .highlight(&frame.view(), &no_stars(), None)
            .unwrap();
        assert_eq!(found.usable_well_level_adu, None);
        assert_eq!(found.pixels_at_usable_well, None);
        assert_eq!(found.clip_level_adu, None);
        assert_eq!(found.pixels_at_clip, None);
        assert!(found.peak_adu.is_some());
    }

    #[test]
    fn a_frame_holding_part_of_the_object_says_how_much() {
        let frame = sky();
        let whole = highlight(&frame, &centred(), None).unwrap();
        assert!((whole.footprint_fraction - 1.0).abs() < 0.01, "{whole:?}");
        // The object's centre on the frame's left edge.
        let east = (150.0 - 300.0 / 3600.0 / 20.0_f64.to_radians().cos(), 20.0);
        let half = highlight(&frame, &solved(frame_of(object()), east, NORTH_UP), None).unwrap();
        assert!((half.footprint_fraction - 0.5).abs() < 0.01, "{half:?}");
    }

    #[test]
    fn an_object_off_the_frame_has_no_highlight() {
        let away = solved(frame_of(object()), (150.0, 21.0), NORTH_UP);
        assert_eq!(highlight(&sky(), &away, None), None);
    }

    #[test]
    fn the_record_names_its_fields_and_units() {
        let found = highlight(&sky(), &centred(), Some(40_000.0)).unwrap();
        let record = serde_json::to_value(&found).unwrap();
        assert_eq!(record["object"], json!("NGC 1"));
        assert_eq!(record["placed_by"], json!("plate_solution"));
        assert_eq!(record["usable_well_level_adu"], json!(40_000.0));
        assert_eq!(record["pixels_at_clip"], json!(0));
        assert_eq!(record.as_object().unwrap().len(), 12);
    }
}
