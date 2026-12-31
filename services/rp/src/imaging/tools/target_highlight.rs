//! The target's highlight (docs/services/rp.md § The target's highlight).
//!
//! How bright the brightest region of a frame's target is, and how many of
//! the target's pixels are past what the camera's mode records. Pure logic
//! over a frame's exposure document and its pixels. The document alone
//! places the target's catalogue footprint on the frame, so a frame
//! measured long after it was taken is placed as it was taken.

use ndarray::ArrayView2;
use rp_exposure_model::Adu;
use rp_image_analysis::aperture::MeasuredStar;
use rp_image_analysis::background::BackgroundStats;
use rp_image_analysis::clipped::{star_like_regions, Clipped, LeftOutAsStars, StarLike};
use rp_image_analysis::pixel::Pixel;
use rp_image_analysis::region::{
    measure_region, Compact, Disc, Ellipse, LeftOut, Peak, Region, FAR_RING,
};
use rp_plate_solver::WcsMatrix;
use rp_vocabulary::FrameType;
use serde::{Deserialize, Serialize};

use super::center_on_target::haversine_arcsec;
use crate::persistence::document::{CatalogObject, SensorType};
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

/// The object types whose centre is their brightest part: a galaxy and a
/// globular cluster. The centre of a planetary nebula can be its star.
const CORED_TYPES: [&str; 2] = ["G", "GCl"];

/// The half-flux radius, over a star's, past which a detection is no point
/// source.
const EXTENDED: f64 = 1.8;

/// The largest half-flux radius a star is taken to have: a seeing of 10″
/// at full width, or what a coarse scale or its optics make of a point.
const WIDEST_STAR_ARCSEC: f64 = 5.0;
const WIDEST_STAR_PX: f64 = 2.0;

/// How many detections no wider than that say how wide a star is.
const STARS_NEEDED: usize = 5;

/// How many of the brightest of them are asked. A frame's many faint ones
/// measure narrower than its bright ones, which are those left out.
const STARS_ASKED: usize = 100;

/// The half-flux radius (px) of what is still told from the target on a
/// frame whose stars do not say how wide they are: a stray pixel.
const STRAY_PX: f64 = 1.0;

/// How much further than its aperture a saturated star's halo is masked.
const SATURATED_REACH: f64 = 2.0;

/// How many of the clipped regions left out as stars are listed.
const LISTED: usize = 20;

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
    #[error("the frame is not known to come from a monochrome sensor")]
    NotMonochrome,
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
    pub star_radius_px: Option<f64>,
    pub star_pixels: u64,
    pub peak_adu: Option<Adu>,
    pub peak_x: Option<usize>,
    pub peak_y: Option<usize>,
    pub usable_well_level_adu: Option<Adu>,
    pub pixels_at_usable_well: Option<u64>,
    pub clip_level_adu: Option<Adu>,
    pub pixels_at_clip: Option<u64>,
    /// The clipped regions left out of the fields above as stars, by their
    /// shape or under the mask of one, largest first, the [`LISTED`] largest
    /// at most.
    pub star_like_regions: Vec<StarLikeRegion>,
    /// The peak and the counts with every such region left in; `None` when
    /// there is none.
    pub with_star_like_regions: Option<WithStarLikeRegions>,
}

/// A clipped region of the footprint that is left out as a star.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StarLikeRegion {
    pub x: f64,
    pub y: f64,
    pub radius_px: f64,
    pub pixels_at_clip: u64,
}

impl From<&StarLike> for StarLikeRegion {
    fn from(star: &StarLike) -> Self {
        Self {
            x: star.x,
            y: star.y,
            radius_px: star.radius,
            pixels_at_clip: star.pixels_at_clip,
        }
    }
}

impl From<&Clipped> for StarLikeRegion {
    fn from(region: &Clipped) -> Self {
        Self {
            x: region.x,
            y: region.y,
            radius_px: region.radius,
            pixels_at_clip: region.pixels_at_clip,
        }
    }
}

/// The [`LISTED`] largest of `left_out`, largest first.
fn listed(left_out: &LeftOutAsStars) -> Vec<StarLikeRegion> {
    let stars = left_out.stars.iter().map(StarLikeRegion::from);
    let covered = left_out.covered.iter().map(StarLikeRegion::from);
    let mut regions: Vec<StarLikeRegion> = stars.chain(covered).collect();
    regions.sort_by(|a, b| b.radius_px.total_cmp(&a.radius_px));
    regions.truncate(LISTED);
    regions
}

/// What a highlight would be were its star-like regions the target's.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WithStarLikeRegions {
    pub peak_adu: Option<Adu>,
    pub peak_x: Option<usize>,
    pub peak_y: Option<usize>,
    pub pixels_at_usable_well: Option<u64>,
    pub pixels_at_clip: Option<u64>,
}

impl From<Region<2>> for WithStarLikeRegions {
    fn from(measured: Region<2>) -> Self {
        let [pixels_at_usable_well, pixels_at_clip] = measured.at_or_above;
        Self {
            peak_adu: measured.peak.and_then(peak_adu),
            peak_x: measured.peak.map(|peak| peak.x),
            peak_y: measured.peak.map(|peak| peak.y),
            pixels_at_usable_well,
            pixels_at_clip,
        }
    }
}

fn peak_adu(peak: Peak) -> Option<Adu> {
    Adu::try_from(peak.value).ok()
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
    /// The widest a star is on the frame, its half-flux radius (px).
    widest_star: f64,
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
        // A clipped colour of a mosaic hides among the others.
        if document.sensor_type != Some(SensorType::Monochrome) {
            return Err(NoFootprint::NotMonochrome);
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
            widest_star: (WIDEST_STAR_ARCSEC / placed.scale_x.max(placed.scale_y))
                .max(WIDEST_STAR_PX),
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
        let smaller_radius = self.region.radius_x.min(self.region.radius_y);
        // A target within a star's own reach cannot be told from one.
        let told = |radius: &f64| smaller_radius > FAR_RING * radius;
        let star_radius = self.star_radius(stars).filter(told);
        let mut masked = star_radius.map_or_else(Vec::new, |radius| self.masked(stars, radius));
        let left_out_as_stars = star_radius
            .zip(clip_level)
            .map_or_default(|(radius, clip)| {
                star_like_regions(view, &self.region, self.core, clip.get(), radius)
            });
        let star_like = &left_out_as_stars.stars;
        let compact = Some(star_radius.unwrap_or(STRAY_PX))
            .filter(told)
            .map(|star_radius| Compact {
                star_radius,
                background: stars.background.mean,
                noise: stars.background.stddev,
            });
        let levels = [usable_well_level.map(Adu::get), clip_level.map(Adu::get)];
        let measure = |masked: &[Disc], kept: &[Ellipse]| {
            let left_out = LeftOut {
                masked,
                compact,
                kept,
            };
            measure_region(view, &self.region, &left_out, levels)
        };
        let with_star_like = (!star_like.is_empty()).then(|| {
            let mut kept: Vec<Ellipse> = star_like.iter().map(|star| star.disc().into()).collect();
            let masked: Vec<Disc> = masked
                .iter()
                .filter(|disc| !kept.iter().any(|star| star.contains(disc.x, disc.y)))
                .copied()
                .collect();
            kept.extend(self.core);
            measure(&masked, &kept).into()
        });
        masked.extend(star_like.iter().map(StarLike::disc));
        let kept: Vec<Ellipse> = self.core.into_iter().collect();
        let measured = measure(&masked, &kept);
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
            star_radius_px: star_radius,
            star_pixels: measured.masked,
            peak_adu: measured.peak.and_then(peak_adu),
            peak_x: measured.peak.map(|peak| peak.x),
            peak_y: measured.peak.map(|peak| peak.y),
            usable_well_level_adu: usable_well_level,
            pixels_at_usable_well,
            clip_level_adu: clip_level,
            pixels_at_clip,
            star_like_regions: listed(&left_out_as_stars),
            with_star_like_regions: with_star_like,
        })
    }

    /// The half-flux radius of a star on the frame, the lower quartile of
    /// the brightest detections narrow enough to be one: what is wider is the
    /// target's or a clipped star's, and does not say. `None` when too few
    /// are left to say.
    fn star_radius(&self, stars: &FrameStars) -> Option<f64> {
        let mut narrow: Vec<&MeasuredStar> = stars
            .stars
            .iter()
            .filter(|star| !star.saturated && star.hfr <= self.widest_star)
            .collect();
        narrow.sort_by(|a, b| b.flux.total_cmp(&a.flux));
        let mut radii: Vec<f64> = narrow
            .iter()
            .take(STARS_ASKED)
            .map(|star| star.hfr)
            .collect();
        if radii.len() < STARS_NEEDED {
            return None;
        }
        radii.sort_by(f64::total_cmp);
        radii.get(radii.len() / 4).copied()
    }

    /// The discs of the detections that are stars, a star's half-flux
    /// radius being `star_radius`. None reaches into the aperture of a
    /// wider detection, which may be the target's, or into its core.
    fn masked(&self, stars: &FrameStars, star_radius: f64) -> Vec<Disc> {
        let (wide, narrow): (Vec<&MeasuredStar>, Vec<&MeasuredStar>) = stars
            .stars
            .iter()
            .partition(|star| star.hfr > EXTENDED * star_radius);
        let core = self.core.map(|core| Disc {
            x: core.x,
            y: core.y,
            radius: core.radius_x.max(core.radius_y),
        });
        let not_reached: Vec<Disc> = wide
            .into_iter()
            .map(|star| Disc {
                x: star.x,
                y: star.y,
                radius: star.radius,
            })
            .chain(core)
            .collect();
        narrow
            .into_iter()
            .filter(|star| !self.is_core(star))
            .map(|star| {
                let reach = if star.saturated {
                    star.radius * SATURATED_REACH
                } else {
                    star.radius
                };
                Disc {
                    x: star.x,
                    y: star.y,
                    radius: not_reached
                        .iter()
                        .map(|disc| (disc.x - star.x).hypot(disc.y - star.y) - disc.radius)
                        .fold(reach, f64::min),
                }
            })
            .filter(|disc| disc.radius > 0.0)
            .collect()
    }

    /// Whether `star` may be the object's own core.
    fn is_core(&self, star: &MeasuredStar) -> bool {
        self.core.is_some_and(|core| core.contains(star.x, star.y))
    }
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

    /// What `deep_sky` measures its frames with (`focus_max_area`).
    const MAX_AREA: usize = 65_536;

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
            sensor_type: Some(SensorType::Monochrome),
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

    #[test]
    fn only_a_frame_known_to_be_monochrome_has_a_footprint() {
        for sensor_type in [None, Some(SensorType::Rggb), Some(SensorType::Color)] {
            let document = ExposureDocument {
                sensor_type,
                ..centred()
            };
            assert_eq!(
                Footprint::on_frame(&document),
                Err(NoFootprint::NotMonochrome)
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

    /// Stars that say how wide a star is on the frame, away from the object.
    fn add_field_stars(frame: &mut Array2<u16>) {
        for x in [20.0, 60.0, 240.0, 280.0] {
            for y in [20.0, 180.0] {
                // Each of its own height: five alike would read as a clip.
                add(frame, (x, y), 1.5, 3.0_f64.mul_add(x, 20_000.0 + y));
            }
        }
    }

    fn highlight(
        frame: &Array2<u16>,
        document: &ExposureDocument,
        usable_well: Option<f64>,
    ) -> Option<TargetHighlight> {
        let measured = measure_basic(&frame.view(), 5.0, 5, MAX_AREA, Some(65_535)).unwrap();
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
    fn a_clipped_nebula_is_not_taken_for_a_star() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (150.0, 100.0), 15.0, 90_000.0);
        let clipped = frame.iter().filter(|value| **value == 65_535).count() as u64;
        assert!(clipped > 400, "{clipped}");
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert_near(peak(&found), 65_535.0);
        assert_eq!(found.pixels_at_clip, Some(clipped));
    }

    #[test]
    fn a_nebula_without_a_field_star_is_not_taken_for_one() {
        for (height, floor) in [(8000.0, 8500.0), (90_000.0, 65_000.0)] {
            let mut frame = sky();
            add(&mut frame, (150.0, 100.0), 15.0, height);
            let found = highlight(&frame, &nebula(), None).unwrap();
            assert!(peak(&found) > floor, "{found:?}");
            assert_eq!(found.star_pixels, 0);
            assert_eq!(found.pixels_at_clip.unwrap() > 0, height > 65_535.0);
        }
    }

    /// The nebula over the whole frame.
    fn wide_nebula() -> ExposureDocument {
        let nebula = CatalogObject {
            object_type: "HII".to_string(),
            ..wide()
        };
        solved(frame_of(nebula), (150.0, 20.0), NORTH_UP)
    }

    #[test]
    fn a_nebula_in_patches_that_outshine_the_stars_is_not_taken_for_stars() {
        let mut frame = sky();
        for (index, (x, y)) in [40.0, 110.0, 180.0, 250.0]
            .into_iter()
            .flat_map(|x| [35.0, 100.0, 165.0].map(|y| (x, y)))
            .enumerate()
        {
            add(&mut frame, (x, y), 6.0 + (index % 4) as f64, 9000.0);
        }
        add(&mut frame, (110.0, 100.0), 7.0, 75_000.0);
        // Stars the twenty brightest detections hold fewer of than patches.
        for (x, y) in [
            (75.0, 67.0),
            (145.0, 67.0),
            (215.0, 67.0),
            (75.0, 132.0),
            (145.0, 132.0),
            (215.0, 132.0),
        ] {
            add(&mut frame, (x, y), 1.5, 1500.0);
        }
        let found = highlight(&frame, &wide_nebula(), None).unwrap();
        assert_near(peak(&found), 65_535.0);
        assert!(found.pixels_at_clip.unwrap() > 50, "{found:?}");
    }

    #[test]
    fn a_planetary_nebula_s_central_star_is_not_its_highlight() {
        let planetary = CatalogObject {
            name: "NGC 1514".to_string(),
            object_type: "PN".to_string(),
            size_arcmin: Some(2.2),
            ..object()
        };
        let document = solved(frame_of(planetary), (150.0, 20.0), NORTH_UP);
        for star in [20_000.0, 120_000.0] {
            let mut frame = sky();
            add_field_stars(&mut frame);
            // A shell 40 arcseconds from the star.
            for ((r, c), value) in frame.indexed_iter_mut() {
                let d = (c as f64 - 150.0).hypot(r as f64 - 100.0);
                *value += (300.0 * (-((d - 20.0) / 5.0).powi(2)).exp()) as u16;
            }
            add(&mut frame, (150.0, 100.0), 1.5, star);
            let found = highlight(&frame, &document, None).unwrap();
            assert!((1200.0..1400.0).contains(&peak(&found)), "{found:?}");
            assert_eq!(found.pixels_at_clip, Some(0));
        }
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
        let star = |x, saturated| MeasuredStar {
            x,
            y: 100.0,
            hfr: 2.0,
            flux: 1e6,
            radius: 6.0,
            saturated,
            detection: 0,
        };
        // One in the footprint, and those that say how wide a star is.
        let frame_stars = |saturated| FrameStars {
            stars: std::iter::once(star(150.0, saturated))
                .chain((0..5).map(|_| star(10.0, false)))
                .collect(),
            ..no_stars()
        };
        let masked = |saturated| {
            region
                .highlight(&frame.view(), &frame_stars(saturated), None)
                .unwrap()
                .star_pixels
        };
        // The pixels within 6 px, and within 12 px, of a pixel's centre.
        assert_eq!(masked(false), 113);
        assert_eq!(masked(true), 441);
    }

    #[test]
    fn a_star_s_mask_stops_at_a_wider_detection() {
        let at = |x, hfr, saturated| MeasuredStar {
            x,
            y: 100.0,
            hfr,
            flux: 1e6,
            radius: 3.0 * hfr,
            saturated,
            detection: 0,
        };
        let stars = FrameStars {
            // A star 20 px from a patch whose aperture is 15 px.
            stars: [at(150.0, 2.0, true), at(170.0, 5.0, true)]
                .into_iter()
                .chain((0..5).map(|_| at(10.0, 2.0, false)))
                .collect(),
            ..no_stars()
        };
        let found = Footprint::on_frame(&nebula())
            .unwrap()
            .highlight(&sky().view(), &stars, None)
            .unwrap();
        // The pixels within 5 px of a pixel's centre, and not within 12.
        assert_eq!(found.star_pixels, 81);
        assert_eq!(found.star_radius_px, Some(2.0));
    }

    #[test]
    fn a_star_s_mask_stops_at_a_galaxy_s_core() {
        // A clipped nucleus as narrow as a star, and a clipped star 11 px
        // from it, 6 px outside the core, whose mask is 12 px.
        let mut frame = sky();
        add(&mut frame, (150.0, 100.0), 1.5, 90_000.0);
        let at = |x, saturated| MeasuredStar {
            x,
            y: 100.0,
            hfr: 2.0,
            flux: 1e6,
            radius: 6.0,
            saturated,
            detection: 0,
        };
        let stars = FrameStars {
            stars: std::iter::once(at(161.0, true))
                .chain((0..5).map(|_| at(10.0, false)))
                .collect(),
            clip_level: Some(65_535),
            ..no_stars()
        };
        let found = Footprint::on_frame(&centred())
            .unwrap()
            .highlight(&frame.view(), &stars, None)
            .unwrap();
        assert!(found.star_pixels > 0, "{found:?}");
        assert!(found.pixels_at_clip.unwrap() > 0, "{found:?}");
        assert!(peak(&found) > 30_000.0, "{found:?}");
    }

    #[test]
    fn a_target_no_wider_than_a_star_s_reach_keeps_everything() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        // Star-sized, clipped, on a planetary nebula 12 arcseconds across.
        add(&mut frame, (150.0, 100.0), 1.5, 90_000.0);
        let stellar = CatalogObject {
            object_type: "PN".to_string(),
            size_arcmin: Some(0.2),
            ..object()
        };
        let document = solved(frame_of(stellar), (150.0, 20.0), NORTH_UP);
        let found = highlight(&frame, &document, None).unwrap();
        assert!(found.pixels_at_clip.unwrap() > 0, "{found:?}");
        assert_eq!(found.star_radius_px, None);
        assert_eq!(found.star_pixels, 0);
    }

    #[test]
    fn a_frame_with_too_few_stars_to_say_leaves_none_out_but_stray_pixels() {
        let mut frame = sky();
        for x in [20.0, 280.0] {
            add(&mut frame, (x, 20.0), 2.0, 20_000.0);
        }
        add(&mut frame, (150.0, 80.0), 2.0, 40_000.0);
        frame[[110, 150]] = 65_535;
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert_eq!(found.star_radius_px, None);
        assert_eq!(found.star_pixels, 0);
        assert!(peak(&found) > 20_000.0, "{found:?}");
        assert_eq!(found.pixels_at_clip, Some(0));
    }

    #[test]
    fn a_clipped_star_on_a_nebula_is_not_the_nebula_s() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        // The nebula is measured, and its detection holds the star.
        add(&mut frame, (150.0, 100.0), 12.0, 8000.0);
        add(&mut frame, (158.0, 104.0), 1.5, 90_000.0);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert_eq!(found.pixels_at_clip, Some(0));
        assert_eq!(found.star_pixels, 0);
        assert!((8000.0..14_000.0).contains(&peak(&found)), "{found:?}");
    }

    /// Add a star of 1.8 px half-flux radius with the wings a real one has,
    /// a Moffat profile of exponent `beta`, `over` times the clip level.
    fn add_bright_star(frame: &mut Array2<u16>, (x, y): (f64, f64), beta: f64, over: f64) {
        let spread = (1.0 / (beta - 1.0)).exp2() - 1.0;
        for ((r, c), value) in frame.indexed_iter_mut() {
            let d2 = ((c as f64 - x).powi(2) + (r as f64 - y).powi(2)) / 1.8_f64.powi(2);
            let added = over * 64_535.0 * spread.mul_add(d2, 1.0).powf(-beta);
            *value = (f64::from(*value) + added).round().min(65_535.0) as u16;
        }
    }

    /// Whether alone or one of a pair, on a nebula of `height` ADU or on
    /// plain sky, and listed as what it is.
    fn assert_left_out(height: f64, beta: f64, over: f64, apart: Option<f64>) {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (150.0, 100.0), 40.0, height);
        add_bright_star(&mut frame, (175.0, 85.0), beta, over);
        if let Some(apart) = apart {
            add_bright_star(&mut frame, (175.0 + apart, 87.0), beta, over);
        }
        let found = highlight(&frame, &nebula(), None).unwrap();
        let case = format!("{height} {beta} {over} {apart:?}: {found:?}");
        assert_eq!(found.pixels_at_clip, Some(0), "{case}");
        assert!(peak(&found) < 1.3 * height + 2000.0, "{case}");
        assert!(peak(&found) > 0.95 * height + 1000.0, "{case}");
        assert!(!found.star_like_regions.is_empty(), "{case}");
        assert!(found.with_star_like_regions.is_some(), "{case}");
    }

    #[test]
    fn a_star_clipped_many_times_over_is_not_the_target_s() {
        for height in [0.0, 4000.0] {
            for beta in [2.5, 3.0] {
                for over in [5.0, 20.0, 100.0, 300.0, 1000.0] {
                    for apart in [None, Some(7.0), Some(14.0)] {
                        assert_left_out(height, beta, over, apart);
                    }
                }
            }
        }
    }

    /// The light around the most clipped stars of real frames falls off so.
    #[test]
    fn a_clipped_star_with_the_shallowest_wings_is_not_the_target_s() {
        for height in [0.0, 4000.0] {
            for over in [20.0, 100.0, 300.0, 1000.0] {
                for apart in [None, Some(7.0), Some(14.0)] {
                    assert_left_out(height, 2.0, over, apart);
                }
            }
        }
    }

    /// Wherever it lies on the pixels, and however wide its own clipped
    /// core is: the mask of the bright star covers it.
    #[test]
    fn a_slight_companion_of_a_bright_star_is_not_the_target_s() {
        for beta in [2.0, 2.5] {
            for over in [1.5, 2.0, 2.5, 3.0, 4.0, 6.0] {
                for apart in [10.5, 11.0, 12.0, 13.0, 14.0] {
                    let mut frame = sky();
                    add_field_stars(&mut frame);
                    add(&mut frame, (150.0, 100.0), 40.0, 1000.0);
                    add_bright_star(&mut frame, (175.0, 85.0), beta, 100.0);
                    let at = (175.0 - 0.6 * apart, 85.0 + 0.8 * apart);
                    add_bright_star(&mut frame, at, beta, over);
                    let found = highlight(&frame, &nebula(), None).unwrap();
                    let case = format!("{beta} {over} {apart}: {found:?}");
                    assert_eq!(found.pixels_at_clip, Some(0), "{case}");
                    assert!(peak(&found) < 4000.0, "{case}");
                }
            }
        }
    }

    /// Add a knot of uniform light of `radius` px, three times the clip
    /// level, as a star's light spreads it.
    fn add_knot(frame: &mut Array2<u16>, (x, y): (f64, f64), radius: i32) {
        let light = |d2: f64| (0.587 * d2 / 1.8_f64.powi(2) + 1.0).powf(-2.5);
        let grid = |reach: i32| {
            (-reach..=reach)
                .flat_map(move |dy| (-reach..=reach).map(move |dx| (f64::from(dx), f64::from(dy))))
        };
        let whole: f64 = grid(40).map(|(dx, dy)| light(dx * dx + dy * dy)).sum();
        let lit: Vec<(f64, f64)> = grid(radius)
            .filter(|(dx, dy)| dx.hypot(*dy) <= f64::from(radius))
            .collect();
        for ((r, c), value) in frame.indexed_iter_mut() {
            let sum: f64 = lit
                .iter()
                .map(|(dx, dy)| light((c as f64 - x - dx).powi(2) + (r as f64 - y - dy).powi(2)))
                .sum();
            let added = 3.0 * 64_535.0 * sum / whole;
            *value = (f64::from(*value) + added).round().min(65_535.0) as u16;
        }
    }

    #[test]
    fn a_wide_clipped_knot_with_steep_sides_is_the_target_s() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add_knot(&mut frame, (150.0, 100.0), 12);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert!(found.pixels_at_clip.unwrap() > 400, "{found:?}");
        assert_near(peak(&found), 65_535.0);
        assert_eq!(found.star_like_regions, []);
        assert_eq!(found.with_star_like_regions, None);
    }

    /// Nothing on the frame tells it from a star, so the record holds both
    /// readings.
    #[test]
    fn a_compact_clipped_knot_with_steep_sides_is_read_both_ways() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add_knot(&mut frame, (150.0, 100.0), 4);
        let clipped = frame.iter().filter(|value| **value == 65_535).count() as u64;
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert_eq!(found.pixels_at_clip, Some(0), "{found:?}");
        assert!(peak(&found) < 3000.0, "{found:?}");
        let [knot] = found.star_like_regions.as_slice() else {
            panic!("{found:?}");
        };
        assert_near(knot.x, 150.0);
        assert_near(knot.y, 100.0);
        assert_eq!(knot.pixels_at_clip, clipped);
        let with = found.with_star_like_regions.unwrap();
        assert_near(with.peak_adu.unwrap().get(), 65_535.0);
        assert_eq!(with.pixels_at_clip, Some(clipped));
    }

    /// A small clipped part of the target beside a bright star is under the
    /// star's mask, and the record says that something is.
    #[test]
    fn a_slight_clipped_knot_under_a_star_s_mask_is_listed_beside_the_star() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add(&mut frame, (150.0, 100.0), 40.0, 1000.0);
        add_bright_star(&mut frame, (175.0, 85.0), 2.5, 100.0);
        let alone = highlight(&frame, &nebula(), None).unwrap();
        for ((r, c), value) in frame.indexed_iter_mut() {
            if (161..166).contains(&c) && (83..88).contains(&r) {
                *value = 65_535;
            }
        }
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert_eq!(alone.star_like_regions.len(), 1, "{alone:?}");
        let [star, knot] = found.star_like_regions.as_slice() else {
            panic!("{found:?}");
        };
        assert_near(star.x, 175.0);
        assert_eq!((knot.x, knot.y, knot.pixels_at_clip), (163.0, 85.0, 25));
        assert_eq!(found.pixels_at_clip, Some(0));
        assert_eq!(found.peak_adu, alone.peak_adu);
        let with = |found: &TargetHighlight| {
            let with = found.with_star_like_regions.as_ref().unwrap();
            with.pixels_at_clip.unwrap()
        };
        assert_eq!(with(&found), with(&alone) + 25);
    }

    /// What the mask leaves of the knot is mostly its flank, whose peak does
    /// not say that the knot is clipped.
    #[test]
    fn a_slight_clipped_knot_a_star_s_mask_cuts_is_listed() {
        let mut frame = sky();
        add_field_stars(&mut frame);
        add_bright_star(&mut frame, (175.0, 85.0), 2.5, 100.0);
        add(&mut frame, (160.0, 85.0), 3.0, 100_000.0);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert!(peak(&found) < 45_000.0, "{found:?}");
        let [star, knot] = found.star_like_regions.as_slice() else {
            panic!("{found:?}");
        };
        assert_near(star.x, 175.0);
        assert!((knot.x - 160.0).abs() < 1.0, "{found:?}");
        assert!(
            knot.pixels_at_clip > 5 * found.pixels_at_clip.unwrap(),
            "{found:?}"
        );
    }

    #[test]
    fn a_clipped_star_beside_a_clipped_nebula_takes_none_of_it() {
        let mut nebula_alone = sky();
        add_field_stars(&mut nebula_alone);
        add(&mut nebula_alone, (130.0, 100.0), 12.0, 90_000.0);
        let alone = highlight(&nebula_alone, &nebula(), None).unwrap();
        let mut frame = nebula_alone.clone();
        add_bright_star(&mut frame, (175.0, 100.0), 2.5, 300.0);
        let found = highlight(&frame, &nebula(), None).unwrap();
        assert_eq!(found.pixels_at_clip, alone.pixels_at_clip, "{found:?}");
        assert_eq!(found.star_like_regions.len(), 1, "{found:?}");
        assert!(
            found.with_star_like_regions.unwrap().pixels_at_clip > found.pixels_at_clip,
            "{alone:?}"
        );
    }

    /// The width is that of the brightest detections, not of the many
    /// faint ones, which measure narrower.
    #[test]
    fn the_brightest_stars_say_how_wide_a_star_is() {
        let star = |hfr, flux| MeasuredStar {
            x: 10.0,
            y: 100.0,
            hfr,
            flux,
            radius: 3.0 * hfr,
            saturated: false,
            detection: 0,
        };
        let stars = FrameStars {
            stars: std::iter::repeat_n(star(1.0, 1e3), 1000)
                .chain(std::iter::repeat_n(star(1.4, 1e6), 100))
                .collect(),
            ..no_stars()
        };
        let found = Footprint::on_frame(&nebula())
            .unwrap()
            .highlight(&sky().view(), &stars, None)
            .unwrap();
        assert_eq!(found.star_radius_px, Some(1.4));
    }

    /// Whatever its size and height, and with field stars or without.
    #[test]
    fn a_clipped_nebula_wider_than_a_star_is_never_unclipped() {
        for sigma in [3.0, 4.0, 6.0, 10.0, 25.0] {
            for height in [66_000.0, 300_000.0] {
                for starred in [true, false] {
                    let mut frame = sky();
                    if starred {
                        add_field_stars(&mut frame);
                    }
                    add(&mut frame, (150.0, 100.0), sigma, height);
                    let found = highlight(&frame, &nebula(), None).unwrap();
                    assert!(
                        found.pixels_at_clip.unwrap() > 0,
                        "{sigma} {height} {starred}: {found:?}"
                    );
                }
            }
        }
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
        assert_eq!(record["star_like_regions"], json!([]));
        assert_eq!(record["with_star_like_regions"], json!(null));
        assert_eq!(record.as_object().unwrap().len(), 15);
    }
}
