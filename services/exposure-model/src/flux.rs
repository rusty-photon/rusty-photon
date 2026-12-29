//! What the rig collects of light of a known magnitude.
//!
//! docs/services/exposure-model.md § Estimated: the flux scale of a
//! filter, and from it a target's brightest region and a star's peak by
//! the catalogue.

use std::f64::consts::PI;

use rp_catalog::{Catalog, FieldStar};
use rp_ephemeris::IcrsCoord;
use rp_exposure_model::{ElectronsPerSecond, HalfFluxRadius, PixelScale};
use rp_vocabulary::Binning;
use serde::{Deserialize, Serialize};

use crate::highlights::{Estimate, FluxBasis};
use crate::sky::{Field, SkyFitRecord, TargetRow};

/// A sky of V 0 per square arcsecond, in nanoLamberts
/// (docs/references/moonlight.md § The model).
const NL_OF_V0: f64 = 3.408e10;
/// The darkest sky there is, V 22 per square arcsecond, in nanoLamberts.
const NL_OF_DARKEST: f64 = 54.0;

/// What the rig collects through a filter of a star of V 0.
#[derive(Debug, Clone, PartialEq)]
pub struct FluxScale {
    pub filter: Option<String>,
    /// Electrons a second, over the whole star.
    pub e_per_s: f64,
    pub basis: FluxBasis,
}

impl FluxScale {
    /// The electrons a second of a light of `magnitude`.
    fn of(&self, magnitude: f64) -> f64 {
        self.e_per_s * 10_f64.powf(-0.4 * magnitude)
    }
}

/// The unbinned pixels in one output pixel.
fn pixels(binning: Binning) -> f64 {
    f64::from(binning.x) * f64::from(binning.y)
}

/// The flux scale of each filter `fit` holds a sky of, on a train whose
/// unbinned pixels see `scale`.
#[must_use]
pub fn flux_scales(fit: &SkyFitRecord, scale: PixelScale) -> Vec<FluxScale> {
    let square = scale.get() * scale.get();
    fit.filters
        .iter()
        .filter_map(|filter| {
            let (e_per_s_per_nl, basis) = match filter.scale_e_per_s_per_nl {
                Some(scale) => (scale.get(), FluxBasis::Moonlight),
                None => (
                    brightest_dark_level(fit, filter.filter.as_deref())? / NL_OF_DARKEST,
                    FluxBasis::DarkSky,
                ),
            };
            Some(FluxScale {
                filter: filter.filter.clone(),
                e_per_s: e_per_s_per_nl * NL_OF_V0 / square,
                basis,
            })
        })
        .collect()
}

/// The largest typical dark level of `filter` in any mode, per unbinned
/// pixel.
fn brightest_dark_level(fit: &SkyFitRecord, filter: Option<&str>) -> Option<f64> {
    fit.typical_dark_levels
        .iter()
        .filter(|level| level.filter.as_deref() == filter)
        .map(|level| level.rate_e_per_s.get() / pixels(level.mode.binning))
        .reduce(f64::max)
}

/// How a type of object spreads its light.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Light {
    /// Of stars: a filter passes as much of it as of the sky's.
    Continuum { concentration: f64 },
    /// In lines, which a narrow filter passes whole.
    Lines { concentration: f64 },
}

/// What a target is, as far as its estimate goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Galaxy,
    Nebula,
    GlobularCluster,
    PlanetaryNebula,
    /// The catalogue gives no estimate of it.
    None,
}

impl TargetKind {
    /// The kind the catalogue's `object_type` is of; [`Self::None`] for a
    /// type without a brightest region of its own.
    #[must_use]
    pub fn of(object_type: &str) -> Self {
        match object_type {
            "G" | "GPair" | "GTrpl" | "GGroup" => Self::Galaxy,
            "GCl" => Self::GlobularCluster,
            "HII" | "EmN" | "RfN" | "Neb" | "SNR" | "Cl+N" => Self::Nebula,
            "PN" => Self::PlanetaryNebula,
            _ => Self::None,
        }
    }
}

/// How many times brighter than its mean the brightest region of an object
/// of this kind can be.
const fn light_of(kind: TargetKind) -> Option<Light> {
    match kind {
        TargetKind::Galaxy => Some(Light::Continuum {
            concentration: 1000.0,
        }),
        TargetKind::GlobularCluster => Some(Light::Continuum {
            concentration: 100.0,
        }),
        TargetKind::Nebula => Some(Light::Lines {
            concentration: 300.0,
        }),
        TargetKind::PlanetaryNebula => Some(Light::Lines {
            concentration: 10.0,
        }),
        TargetKind::None => None,
    }
}

/// The part of a Gaussian star's light in the output pixel under its
/// centre, for a half-flux radius of `hfr` unbinned pixels.
fn central_share(hfr: HalfFluxRadius, binning: Binning) -> f64 {
    let area = PI * hfr.get() * hfr.get() / pixels(binning);
    1.0 - (-std::f64::consts::LN_2 / area).exp()
}

/// The brightest region of `target` through `filter` in one output pixel
/// over the sky, by its catalogue magnitude and size.
///
/// Too bright rather than too dim. `None` for an object the catalogue does not say enough
/// of, and in a filter without a flux scale.
#[must_use]
pub fn estimate(
    target: &TargetRow,
    filter: Option<&str>,
    scales: &[FluxScale],
    scale: PixelScale,
    hfr: Option<HalfFluxRadius>,
    binning: Binning,
) -> Option<(ElectronsPerSecond, Estimate)> {
    let object_type = target.object_type.as_deref()?;
    let magnitude = target.magnitude?;
    let size_arcmin = target.size_arcmin.filter(|size| *size > 0.0)?;
    let (concentration, flux) = match light_of(TargetKind::of(object_type))? {
        Light::Continuum { concentration } => (
            concentration,
            scales
                .iter()
                .find(|flux| flux.filter.as_deref() == filter)?,
        ),
        Light::Lines { concentration } => (
            concentration,
            scales
                .iter()
                .max_by(|a, b| a.e_per_s.total_cmp(&b.e_per_s))?,
        ),
    };
    let whole = flux.of(magnitude);
    let radius = size_arcmin * 60.0 / 2.0;
    let share = scale.get() * scale.get() * pixels(binning) / (PI * radius * radius);
    let region = whole * share * concentration;
    let star = hfr.map_or(whole, |hfr| whole * central_share(hfr, binning));
    let peak = ElectronsPerSecond::try_from(region.min(star)).ok()?;
    Some((
        peak,
        Estimate {
            object_type: object_type.to_owned(),
            magnitude,
            size_arcmin,
            concentration,
            limited_as_a_star: star < region,
            flux_scale_e_per_s: flux.e_per_s,
            flux_scale_basis: flux.basis,
            flux_scale_filter: flux.filter.clone(),
            pixel_scale_arcsec: scale,
        },
    ))
}

/// What the brightest pixel of a star collects, by its magnitude.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarPeaks {
    /// Of a star of V 0, in one output pixel.
    e_per_s_of_v0: f64,
}

impl StarPeaks {
    #[must_use]
    pub fn new(flux: &FluxScale, hfr: HalfFluxRadius, binning: Binning) -> Self {
        Self {
            e_per_s_of_v0: flux.e_per_s * central_share(hfr, binning),
        }
    }

    /// The electrons a second of a star of `magnitude`.
    #[must_use]
    pub fn of(&self, magnitude: f64) -> f64 {
        self.e_per_s_of_v0 * 10_f64.powf(-0.4 * magnitude)
    }

    /// The magnitude of a star that collects `e_per_s`.
    #[must_use]
    pub fn magnitude(&self, e_per_s: f64) -> f64 {
        -2.5 * (e_per_s / self.e_per_s_of_v0).log10()
    }
}

/// The catalogue stars, brightest first, in a frame of `field` centred on
/// `centre` whose y axis points `angle` degrees east of north.
#[must_use]
pub fn stars_in(centre: IcrsCoord, field: Field, angle: f64) -> Vec<FieldStar> {
    let Ok(coord) = rp_vocabulary::IcrsCoord::try_new(centre.ra_hours, centre.dec_degrees) else {
        return Vec::new();
    };
    let reach = field.width.hypot(field.height) / 2.0;
    // The corners lie further out on the sky than on the frame's plane by
    // no more than this at any field a telescope has.
    let mut stars = Catalog::embedded().stars_within(&coord, reach * 60.0 * 1.01);
    let (sin_angle, cos_angle) = angle.to_radians().sin_cos();
    stars.retain(|star| {
        offset(&coord, &star.coord).is_some_and(|(east, north)| {
            let up = east.mul_add(sin_angle, north * cos_angle);
            let across = east.mul_add(cos_angle, -(north * sin_angle));
            up.abs() <= field.height / 2.0 && across.abs() <= field.width / 2.0
        })
    });
    stars
}

/// How far east and north of `centre` a star stands on the plane of a frame
/// centred there, in degrees. `None` of one 90° or more away.
fn offset(
    centre: &rp_vocabulary::IcrsCoord,
    star: &rp_vocabulary::IcrsCoord,
) -> Option<(f64, f64)> {
    let turn = ((star.ra_hours() - centre.ra_hours()) * 15.0).to_radians();
    let (sin_dec, cos_dec) = star.dec_degrees().to_radians().sin_cos();
    let (sin_centre, cos_centre) = centre.dec_degrees().to_radians().sin_cos();
    let toward = sin_centre.mul_add(sin_dec, cos_centre * cos_dec * turn.cos());
    if toward <= 0.0 {
        return None;
    }
    let east = cos_dec * turn.sin() / toward;
    let north = cos_centre.mul_add(sin_dec, -(sin_centre * cos_dec * turn.cos())) / toward;
    Some((east.to_degrees(), north.to_degrees()))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const UNBINNED: Binning = Binning { x: 1, y: 1 };

    fn scale() -> PixelScale {
        PixelScale::try_from(1.463).unwrap()
    }

    fn hfr(pixels: f64) -> HalfFluxRadius {
        HalfFluxRadius::try_from(pixels).unwrap()
    }

    /// A sky in L, fitted with moonlight at a scale of the size a rig like
    /// rig2 has, and in S, never imaged with the Moon up.
    fn fit() -> SkyFitRecord {
        let filter = |name: &str, scale: Option<f64>| {
            serde_json::json!({
                "filter": name, "scale_e_per_s_per_nl": scale, "frames": 9, "moonlit_frames": 0,
                "typical_airmass": 1.2, "typical_moonlight_nl": 0.0
            })
        };
        let level = |filter: &str, binning: &str, rate: f64| {
            serde_json::json!({
                "filter": filter, "binning": binning, "rate_e_per_s": rate, "targets": 2
            })
        };
        serde_json::from_value(serde_json::json!({
            "train_id": "main", "camera_id": "main-cam", "unique_id": "cam-1",
            "fitted_at": "2026-12-28T12:00:00Z",
            "frames": {
                "read": 9, "used": 9, "moonlit": 0, "no_sky_temperature": 0, "left_out": []
            },
            "airmass_term": 0.37, "airmass_term_fitted": false,
            "extinction_mag_per_airmass": 0.061, "extinction_fitted": false,
            "residuals": { "rms_ln": 0.04, "median_abs_ln": 0.02, "outliers": 0 },
            "filters": [filter("L", Some(0.0119)), filter("S", None), filter("Red", None)],
            "typical_dark_levels": [
                level("L", "1x1", 0.657), level("S", "1x1", 0.014), level("S", "2x2", 0.060)
            ]
        }))
        .unwrap()
    }

    fn target(object_type: &str, magnitude: f64, size: f64) -> TargetRow {
        serde_json::from_value(serde_json::json!({
            "coord": { "ra_hours": 0.7, "dec_degrees": 41.3 },
            "object_type": object_type, "magnitude": magnitude, "size_arcmin": size
        }))
        .unwrap()
    }

    #[test]
    fn a_filters_moonlight_scale_says_what_a_star_gives() {
        let scales = flux_scales(&fit(), scale());
        let l = &scales[0];
        assert_eq!(l.basis, FluxBasis::Moonlight);
        assert!((l.of(10.0) - 18_950.0).abs() < 50.0, "{}", l.of(10.0));
    }

    /// No sky is darker than V 22 per square arcsecond, so the scale it
    /// gives is an upper limit; the brightest mode's level is taken, per
    /// unbinned pixel. A filter without a level has none.
    #[test]
    fn a_filter_without_moonlight_takes_its_dark_sky_for_the_darkest() {
        let scales = flux_scales(&fit(), scale());
        assert_eq!(scales.len(), 2);
        let s = &scales[1];
        assert_eq!(s.basis, FluxBasis::DarkSky);
        let expected = 0.015 / 54.0 * 3.408e10 / (1.463 * 1.463);
        assert!((s.e_per_s / expected - 1.0).abs() < 1e-9, "{}", s.e_per_s);
    }

    fn estimate_of(target: &TargetRow, filter: &str) -> Option<(f64, Estimate)> {
        let scales = flux_scales(&fit(), scale());
        let hfr = Some(hfr(1.4));
        estimate(target, Some(filter), &scales, scale(), hfr, UNBINNED)
            .map(|(peak, estimate)| (peak.get(), estimate))
    }

    /// M31's nucleus gives rig2 129 e⁻/s in L
    /// (docs/plans/exposure-model.md § Worked example).
    #[test]
    fn the_estimate_of_m31_is_on_the_bright_side_of_its_nucleus() {
        let (peak, estimate) = estimate_of(&target("G", 3.44, 177.8), "L").unwrap();
        assert!((129.0..260.0).contains(&peak), "{peak}");
        assert_eq!(estimate.flux_scale_filter.as_deref(), Some("L"));
        assert!(!estimate.limited_as_a_star);
    }

    #[test]
    fn a_small_object_is_no_brighter_than_a_star_of_all_its_light() {
        let (peak, estimate) = estimate_of(&target("G", 10.0, 0.2), "L").unwrap();
        assert!(estimate.limited_as_a_star);
        let scales = flux_scales(&fit(), scale());
        let star = StarPeaks::new(&scales[0], hfr(1.4), UNBINNED).of(10.0);
        assert!((peak / star - 1.0).abs() < 1e-9, "{peak} and {star}");
    }

    /// A line filter passes a nebula's lines whole.
    #[test]
    fn a_nebula_takes_the_largest_flux_scale_in_any_filter() {
        let nebula = target("HII", 4.0, 85.0);
        let (narrow, estimate) = estimate_of(&nebula, "S").unwrap();
        assert_eq!(estimate.flux_scale_filter.as_deref(), Some("L"));
        assert_eq!(narrow, estimate_of(&nebula, "L").unwrap().0);
    }

    #[test]
    fn an_object_the_catalogue_says_too_little_of_has_no_estimate() {
        for object_type in ["OCl", "DrkN", "*"] {
            assert!(estimate_of(&target(object_type, 5.0, 60.0), "L").is_none());
        }
        assert!(estimate_of(&target("G", 5.0, 0.0), "L").is_none());
        let mut unknown = target("HII", 5.0, 60.0);
        unknown.magnitude = None;
        assert!(estimate_of(&unknown, "L").is_none());
        // A galaxy through a filter without a flux scale.
        assert!(estimate_of(&target("G", 5.0, 60.0), "Red").is_none());
    }

    #[test]
    fn a_binned_pixel_collects_more_of_an_object_and_of_a_star() {
        let scales = flux_scales(&fit(), scale());
        let bins = Binning { x: 2, y: 2 };
        let m31 = target("G", 3.44, 177.8);
        let peak = |binning| {
            estimate(&m31, Some("L"), &scales, scale(), None, binning)
                .unwrap()
                .0
                .get()
        };
        assert!((peak(bins) / peak(UNBINNED) - 4.0).abs() < 1e-9);
        let share = central_share(hfr(1.4), bins);
        assert!((0.3..0.4).contains(&share), "{share}");
    }

    #[test]
    fn a_stars_peak_and_its_magnitude_go_both_ways() {
        let scales = flux_scales(&fit(), scale());
        let peaks = StarPeaks::new(&scales[0], hfr(1.4), UNBINNED);
        assert!((peaks.magnitude(peaks.of(7.3)) - 7.3).abs() < 1e-9);
    }

    fn stars(width: f64, height: f64, angle: f64) -> Vec<String> {
        // Alcyone, with Atlas 0.38° east and a little south of it.
        let centre = IcrsCoord {
            ra_hours: 3.791_4,
            dec_degrees: 24.105_1,
        };
        stars_in(centre, Field { width, height }, angle)
            .into_iter()
            .map(|star| star.name)
            .collect()
    }

    #[test]
    fn the_stars_in_a_frame_follow_its_angle() {
        let holds_atlas = |stars: &[String]| stars.iter().any(|name| name == "Atlas");
        let wide = stars(1.0, 0.2, 0.0);
        assert_eq!(wide[0], "Alcyone");
        assert!(holds_atlas(&wide));
        let turned = stars(1.0, 0.2, 90.0);
        assert_eq!(turned[0], "Alcyone");
        assert!(!holds_atlas(&turned));
    }

    #[test]
    fn a_centre_that_is_no_place_has_no_stars() {
        let nowhere = IcrsCoord {
            ra_hours: 25.0,
            dec_degrees: 0.0,
        };
        let field = Field {
            width: 1.0,
            height: 1.0,
        };
        assert_eq!(stars_in(nowhere, field, 0.0), []);
    }

    #[test]
    fn a_star_behind_the_plane_has_no_place_on_it() {
        let at = |ra| rp_vocabulary::IcrsCoord::try_new(ra, 0.0).unwrap();
        assert_eq!(offset(&at(0.0), &at(12.0)), None);
        let (east, north) = offset(&at(0.0), &at(23.9)).unwrap();
        assert!((east + 1.5).abs() < 0.01 && north.abs() < 1e-9, "{east}");
    }
}
