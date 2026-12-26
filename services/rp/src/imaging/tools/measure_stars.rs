//! `measure_stars`: per-star photometry and PSF metrics.
//!
//! Composes background estimation → star detection → the aperture
//! measurement (HFR, flux, one star per aperture) → 2D Gaussian fit (FWHM,
//! eccentricity) into a single result; or, for a list of stars already
//! known, measures those stars where they were last seen instead of
//! detecting any ([`measure_listed_stars`]). Pure logic — no I/O, no MCP
//! types. The MCP wrapper resolves pixels (cache or FITS) and serializes
//! the result; this module only computes.
//!
//! When the Gaussian fit fails (centroid too close to the edge, divergent
//! solver, degenerate sigma), the row is *kept* with `fwhm: None` and
//! `eccentricity: None`. Dropping failures would lose information the
//! caller needs to decide whether the frame is usable.
//!
//! A star's fit reads no other star's, so the fits of many stars run on
//! all but one of the host's cores, in the process's turn
//! ([`rp_image_analysis::parallel::each`]); the rows and their order are
//! those of fitting the stars one after another.

use ndarray::ArrayView2;
use serde::Serialize;

use crate::error::{Result, RpError};
use rp_image_analysis::aperture::{
    aggregate_hfr, aperture_snr, measure_in_apertures, measure_listed, peak_in_aperture, Listed,
    MeasuredStar, MIN_LISTED_SNR,
};
use rp_image_analysis::background::{estimate_background, BackgroundStats};
use rp_image_analysis::fwhm::fit_2d_gaussian;
use rp_image_analysis::parallel::each;
use rp_image_analysis::pixel::Pixel;
use rp_image_analysis::saturation::saturation_level;
use rp_image_analysis::stars::{detect, hot_pixels, DetectionParams};

/// Default postage-stamp half-size (pixels). 8 ⇒ 17×17 stamp, comfortably
/// captures a PSF with σ ≤ 4 px (FWHM ≤ ~9 px).
pub const DEFAULT_STAMP_HALF_SIZE: usize = 8;

/// Per-star measurement. Field names match the JSON contract returned by
/// the MCP tool — change only with intent.
#[derive(Debug, Clone, Serialize)]
pub struct StarMeasurement {
    /// The centre the star's aperture settled on, along the columns.
    pub x: f64,
    /// The centre the star's aperture settled on, along the rows.
    pub y: f64,
    /// The radius of the aperture the star settled in (pixels).
    pub radius: f64,
    /// Aperture half-flux radius (pixels). `None` only for a listed star
    /// that was not measured, which keeps the place it was listed at.
    pub hfr: Option<f64>,
    /// Geometric-mean FWHM (pixels) from the 2D Gaussian fit. `None` when
    /// the fit failed.
    pub fwhm: Option<f64>,
    /// PSF eccentricity from the 2D Gaussian fit. `None` when the fit
    /// failed.
    pub eccentricity: Option<f64>,
    /// Aperture flux: the sum of the aperture's signed,
    /// background-subtracted pixels (ADU).
    pub flux: Option<f64>,
    /// The aperture flux's signal-to-noise ratio
    /// ([`aperture_snr`]).
    pub snr: Option<f64>,
}

impl StarMeasurement {
    /// A listed star that was not measured, at the place it was listed.
    const fn unmeasured(listed: Listed) -> Self {
        Self {
            x: listed.x,
            y: listed.y,
            radius: listed.radius,
            hfr: None,
            fwhm: None,
            eccentricity: None,
            flux: None,
            snr: None,
        }
    }
}

/// Aggregate result of the `measure_stars` pipeline.
#[derive(Debug, Clone, Serialize)]
pub struct MeasureStarsResult {
    /// One per star, brightest first; for a list of stars, one per listed
    /// star in the order given.
    pub stars: Vec<StarMeasurement>,
    /// The stars measured.
    pub star_count: u32,
    /// The aggregate HFR `measure_basic` reports: the median aperture HFR
    /// of the brightest stars; for a list, the median over every listed
    /// star measured. `None` when there are no stars.
    pub hfr: Option<f64>,
    /// Median FWHM across stars whose fit succeeded. `None` when no fits
    /// converged (or no stars were detected).
    pub median_fwhm: Option<f64>,
    /// Median aperture HFR across every star. `None` when there are no
    /// stars.
    pub median_hfr: Option<f64>,
    pub background_mean: f64,
    pub background_stddev: f64,
}

/// Run the measurement pipeline.
///
/// `max_area` bounds a star's half-flux disc, not a component's area, as
/// in `measure_basic`. `max_adu` is the camera's, for the frame's
/// saturation level as in `measure_basic`; the per-star saturation count
/// is not surfaced in the result (callers wanting it call `detect_stars`
/// directly).
///
/// # Errors
///
/// Returns [`RpError::Imaging`] if background estimation fails; a frame
/// with no detectable stars is not an error.
pub fn measure_stars<T: Pixel>(
    view: &ArrayView2<T>,
    threshold_sigma: f64,
    min_area: usize,
    max_area: usize,
    max_adu: Option<u32>,
    stamp_half_size: usize,
) -> Result<MeasureStarsResult> {
    let background = estimate_background(view)
        .ok_or_else(|| RpError::Imaging("background estimation failed".to_string()))?;

    let saturation_level = saturation_level(view, max_adu);
    let detection = DetectionParams {
        threshold_sigma,
        smoothing_sigma: 1.0,
        min_area,
        max_area: usize::MAX,
        saturation_level,
    };
    let detected = detect(view, &background, &detection);
    let stars = measure_in_apertures(view, &detected, background.mean, max_area, saturation_level);

    let measurements: Vec<StarMeasurement> = each(&stars, |star| {
        // The peak is the detection's own, an initial amplitude for the fit.
        let peak = detected
            .stars
            .get(star.detection)
            .map_or(background.mean, |d| d.peak);
        measurement(view, star, peak, &background, stamp_half_size)
    });
    let hfr = aggregate_hfr(&stars);
    Ok(result(measurements, hfr, &background))
}

/// Measure `listed`, stars already known, where they were last seen,
/// detecting nothing.
///
/// Each is measured in an aperture that starts at its place and radius
/// and follows it, kept when it settles as a star, lies inside no
/// brighter listed star's aperture and clears the SNR threshold
/// ([`measure_listed`]). The hot pixels left out are the ones detection
/// at `threshold_sigma` would find. The stars come back in the order
/// given, one not measured at the place it was listed, and the aggregate
/// HFR is the median over every star measured.
///
/// # Errors
///
/// Returns [`RpError::Imaging`] if background estimation fails.
pub fn measure_listed_stars<T: Pixel>(
    view: &ArrayView2<T>,
    threshold_sigma: f64,
    max_area: usize,
    listed: &[Listed],
    stamp_half_size: usize,
) -> Result<MeasureStarsResult> {
    let background = estimate_background(view)
        .ok_or_else(|| RpError::Imaging("background estimation failed".to_string()))?;
    let hot = hot_pixels(view, &background, threshold_sigma);
    let measured = measure_listed(
        view,
        listed,
        &hot,
        background.stddev,
        max_area,
        MIN_LISTED_SNR,
    );

    let places: Vec<(Listed, Option<MeasuredStar>)> = listed
        .iter()
        .copied()
        .zip(measured.iter().copied())
        .collect();
    let measurements: Vec<StarMeasurement> = each(&places, |&(place, star)| {
        star.map_or_else(
            || StarMeasurement::unmeasured(place),
            |star| {
                // No detection gives a peak; the aperture's brightest
                // pixel seeds the fit's amplitude.
                let peak = peak_in_aperture(view, &star, &hot).unwrap_or(background.mean);
                measurement(view, &star, peak, &background, stamp_half_size)
            },
        )
    });
    let hfr = median_of(measured.iter().flatten().map(|s| s.hfr));
    Ok(result(measurements, hfr, &background))
}

/// A measured star with its Gaussian fit and SNR.
fn measurement<T: Pixel>(
    view: &ArrayView2<T>,
    star: &MeasuredStar,
    peak: f64,
    background: &BackgroundStats,
    stamp_half_size: usize,
) -> StarMeasurement {
    let fit = fit_2d_gaussian(
        view,
        star.x,
        star.y,
        peak,
        background.mean,
        1.5,
        stamp_half_size,
    );
    StarMeasurement {
        x: star.x,
        y: star.y,
        radius: star.radius,
        hfr: Some(star.hfr),
        fwhm: fit.map(|f| f.fwhm),
        eccentricity: fit.map(|f| f.eccentricity),
        flux: Some(star.flux),
        snr: Some(aperture_snr(star.flux, star.radius, background.stddev)),
    }
}

/// The result over `measurements`, with `hfr` its aggregate.
fn result(
    measurements: Vec<StarMeasurement>,
    hfr: Option<f64>,
    background: &BackgroundStats,
) -> MeasureStarsResult {
    let median_fwhm = median_of(measurements.iter().filter_map(|m| m.fwhm));
    let median_hfr = median_of(measurements.iter().filter_map(|m| m.hfr));
    let measured = measurements.iter().filter(|m| m.hfr.is_some()).count();
    MeasureStarsResult {
        stars: measurements,
        star_count: u32::try_from(measured).unwrap_or(u32::MAX),
        hfr,
        median_fwhm,
        median_hfr,
        background_mean: background.mean,
        background_stddev: background.stddev,
    }
}

fn median_of<I: IntoIterator<Item = f64>>(iter: I) -> Option<f64> {
    let mut values: Vec<f64> = iter.into_iter().filter(|v| v.is_finite()).collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values.get(mid).copied()
    } else {
        let hi = values.get(mid)?;
        let lo = values.get(mid.checked_sub(1)?)?;
        Some(0.5 * (lo + hi))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use ndarray::Array2;
    use std::f64::consts::E;

    fn make_gaussian_with_dither(
        rows: usize,
        cols: usize,
        cx: f64,
        cy: f64,
        sigma: f64,
        amplitude: f64,
        background: f64,
    ) -> Array2<u16> {
        let mut arr = Array2::<u16>::zeros((rows, cols));
        for r in 0..rows {
            for c in 0..cols {
                let dx = c as f64 - cx;
                let dy = r as f64 - cy;
                let star_v = amplitude * E.powf(-(dx * dx + dy * dy) / (2.0 * sigma * sigma));
                let dither = if (r + c) % 2 == 0 { -2.0 } else { 2.0 };
                let v = background + dither + star_v;
                arr[[r, c]] = v.round().clamp(0.0, 65535.0) as u16;
            }
        }
        arr
    }

    #[test]
    fn one_star_yields_finite_hfr_and_fwhm() {
        let arr = make_gaussian_with_dither(64, 64, 32.0, 32.0, 2.0, 20_000.0, 1000.0);
        let r = measure_stars(&arr.view(), 5.0, 5, 4096, Some(65535), 10).unwrap();
        assert_eq!(r.star_count, 1);
        let s = &r.stars[0];
        let hfr = s.hfr.expect("hfr should be Some");
        let fwhm = s.fwhm.expect("fwhm should be Some");
        let ecc = s.eccentricity.expect("eccentricity should be Some");
        assert!(hfr > 0.0 && hfr.is_finite(), "hfr = {hfr}");
        // Input σ = 2 ⇒ FWHM ≈ 4.71. Allow generous slop for the noisy fit.
        assert!((fwhm - 4.71).abs() < 0.6, "fwhm = {fwhm} (expected ≈ 4.71)");
        assert!(
            ecc < 0.2,
            "circular PSF eccentricity should be ~0, got {ecc}"
        );
    }

    /// The tool reports image coordinates: a star at column 60, row 20
    /// of a 40 × 80 frame comes back as `x ≈ 60`, `y ≈ 20`, with the
    /// PSF fit converging on that same spot. Row 20 leaves the star's
    /// background annulus inside the frame.
    #[test]
    fn star_x_and_y_are_column_and_row() {
        let arr = make_gaussian_with_dither(40, 80, 60.0, 20.0, 2.0, 20_000.0, 1000.0);
        let r = measure_stars(&arr.view(), 5.0, 5, 4096, Some(65535), 8).unwrap();
        assert_eq!(r.star_count, 1);
        let s = &r.stars[0];
        assert!((s.x - 60.0).abs() < 0.5, "x = {}", s.x);
        assert!((s.y - 20.0).abs() < 0.5, "y = {}", s.y);
        assert!(s.fwhm.is_some(), "fit should converge inside the frame");
    }

    #[test]
    fn aggregates_medians_across_two_stars() {
        let mut arr = make_gaussian_with_dither(96, 96, 24.0, 24.0, 2.0, 20_000.0, 1000.0);
        let arr2 = make_gaussian_with_dither(96, 96, 72.0, 72.0, 2.0, 20_000.0, 0.0);
        for r in 0..96 {
            for c in 0..96 {
                arr[[r, c]] = arr[[r, c]].saturating_add(arr2[[r, c]]);
            }
        }
        let r = measure_stars(&arr.view(), 5.0, 5, 4096, Some(65535), 10).unwrap();
        assert_eq!(r.star_count, 2);
        assert!(r.median_fwhm.is_some());
        assert!(r.median_hfr.is_some());
    }

    #[test]
    fn no_stars_yields_null_aggregates() {
        let arr: Array2<u16> = Array2::from_elem((32, 32), 1000);
        let r = measure_stars(&arr.view(), 5.0, 5, 200, None, 8).unwrap();
        assert_eq!(r.star_count, 0);
        assert!(r.median_fwhm.is_none());
        assert!(r.median_hfr.is_none());
        assert!(r.stars.is_empty());
    }

    #[test]
    fn fit_failure_keeps_row_with_null_fwhm() {
        // Detect a star comfortably inside the frame, then call
        // `measure_stars` with a `stamp_half_size` larger than the image so
        // the postage-stamp bounds check in `fit_2d_gaussian` rejects every
        // candidate. This exercises the documented "fit failure → row kept
        // with null fwhm/eccentricity" path deterministically; trying to
        // engineer a centroid close enough to the edge to fail the stamp
        // check while keeping the component's bbox off the border is
        // brittle (the threshold-cross radius depends on smoothing + noise
        // and easily makes detect_stars reject the component instead).
        let arr = make_gaussian_with_dither(64, 64, 32.0, 32.0, 2.0, 20_000.0, 1000.0);
        let r = measure_stars(&arr.view(), 5.0, 5, 1024, Some(65535), 70).unwrap();
        assert!(
            r.star_count >= 1,
            "test setup must detect at least one star so fit-failure behavior is exercised \
             (got star_count = 0)"
        );
        let s = &r.stars[0];
        assert!(
            s.fwhm.is_none(),
            "expected fit to fail for oversized stamp, got fwhm = {:?}",
            s.fwhm
        );
        assert!(s.eccentricity.is_none());
    }

    fn make_gaussian_i32_with_dither(
        rows: usize,
        cols: usize,
        cx: f64,
        cy: f64,
        sigma: f64,
        amplitude: f64,
        background: f64,
    ) -> Array2<i32> {
        let mut arr = Array2::<i32>::zeros((rows, cols));
        for r in 0..rows {
            for c in 0..cols {
                let dx = c as f64 - cx;
                let dy = r as f64 - cy;
                let star_v = amplitude * E.powf(-(dx * dx + dy * dy) / (2.0 * sigma * sigma));
                let dither = if (r + c) % 2 == 0 { -2.0 } else { 2.0 };
                arr[[r, c]] = (background + dither + star_v).round() as i32;
            }
        }
        arr
    }

    #[test]
    fn one_star_in_hdr_i32_yields_finite_fwhm_and_hfr() {
        // Amplitude 200_000 > u16::MAX exposes a stray `as u16` cast in the
        // i32 path; FWHM ≈ 2.355σ for σ=2 should still recover.
        let arr = make_gaussian_i32_with_dither(64, 64, 32.0, 32.0, 2.0, 200_000.0, 1000.0);
        let r = measure_stars(&arr.view(), 5.0, 5, 4096, Some(1 << 20), 10).unwrap();
        assert_eq!(r.star_count, 1);
        let s = &r.stars[0];
        assert!(s.hfr.expect("hfr").is_finite());
        let fwhm = s.fwhm.expect("fwhm");
        assert!((fwhm - 4.71).abs() < 0.6, "fwhm = {fwhm} (expected ≈ 4.71)");
    }

    fn two_stars() -> Array2<u16> {
        let mut arr = make_gaussian_with_dither(96, 96, 30.0, 30.0, 2.0, 20_000.0, 1000.0);
        let arr2 = make_gaussian_with_dither(96, 96, 66.0, 66.0, 2.0, 5_000.0, 0.0);
        for r in 0..96 {
            for c in 0..96 {
                arr[[r, c]] = arr[[r, c]].saturating_add(arr2[[r, c]]);
            }
        }
        arr
    }

    /// A 400×400 frame of a 10×10 grid of stars 40 px apart, each
    /// `(x, y, σ)`, its σ one of ten values 0.1 px apart, on the dither of
    /// [`make_gaussian_with_dither`].
    fn star_grid() -> (Array2<u16>, Vec<(f64, f64, f64)>) {
        let mut stars = Vec::new();
        for i in 0..10_i32 {
            for j in 0..10_i32 {
                let sigma = 0.1_f64.mul_add(f64::from((i * 3 + j) % 10), 1.2);
                stars.push((
                    40.0_f64.mul_add(f64::from(j), 20.0),
                    40.0_f64.mul_add(f64::from(i), 20.0),
                    sigma,
                ));
            }
        }
        let mut flux = Array2::<f64>::from_shape_fn((400, 400), |(r, c)| {
            1000.0 + if (r + c) % 2 == 0 { -2.0 } else { 2.0 }
        });
        for &(x, y, sigma) in &stars {
            let (col, row) = (x as usize, y as usize);
            for r in row - 15..=row + 15 {
                for c in col - 15..=col + 15 {
                    let (dx, dy) = (c as f64 - x, r as f64 - y);
                    flux[[r, c]] += 20_000.0 * E.powf(-(dx * dx + dy * dy) / (2.0 * sigma * sigma));
                }
            }
        }
        (flux.mapv(|v| v.round().clamp(0.0, 65535.0) as u16), stars)
    }

    /// A row's fields, for comparing two rows.
    type Row = (
        f64,
        f64,
        f64,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
        Option<f64>,
    );

    fn row(star: &StarMeasurement) -> Row {
        (
            star.x,
            star.y,
            star.radius,
            star.hfr,
            star.fwhm,
            star.eccentricity,
            star.flux,
            star.snr,
        )
    }

    #[test]
    fn many_listed_stars_are_fitted_as_one_after_another() {
        // From 64 listed stars the fits run on the host's cores; each row is
        // the one fitting the stars in turn on one thread gives.
        let (arr, stars) = star_grid();
        let view = arr.view();
        let listed: Vec<Listed> = stars
            .iter()
            .map(|&(x, y, _)| Listed { x, y, radius: 4.0 })
            .collect();
        assert!(listed.len() >= rp_image_analysis::parallel::MANY_STARS);
        let together = measure_listed_stars(&view, 5.0, 4096, &listed, 8).unwrap();

        let background = estimate_background(&view).unwrap();
        let hot = hot_pixels(&view, &background, 5.0);
        let measured = measure_listed(
            &view,
            &listed,
            &hot,
            background.stddev,
            4096,
            MIN_LISTED_SNR,
        );
        let one_after_another: Vec<StarMeasurement> = listed
            .iter()
            .zip(&measured)
            .map(|(&place, star)| {
                star.map_or_else(
                    || StarMeasurement::unmeasured(place),
                    |star| {
                        let peak = peak_in_aperture(&view, &star, &hot).unwrap_or(background.mean);
                        measurement(&view, &star, peak, &background, 8)
                    },
                )
            })
            .collect();
        assert_eq!(
            together.stars.iter().map(row).collect::<Vec<_>>(),
            one_after_another.iter().map(row).collect::<Vec<_>>()
        );
        assert!(together.stars.iter().all(|star| star.fwhm.is_some()));
    }

    #[test]
    fn many_detected_stars_each_carry_their_own_fit() {
        // Each row's FWHM is its own star's, 2.3548 σ: a fit handed to
        // another row would read a σ up to 0.9 px off.
        let (arr, stars) = star_grid();
        let r = measure_stars(&arr.view(), 5.0, 5, 4096, Some(65535), 8).unwrap();
        assert_eq!(r.stars.len(), stars.len());
        for got in &r.stars {
            let &(_, _, sigma) = stars
                .iter()
                .find(|&&(x, y, _)| (got.x - x).abs() < 0.5 && (got.y - y).abs() < 0.5)
                .unwrap_or_else(|| panic!("no star at ({}, {})", got.x, got.y));
            let fwhm = got.fwhm.unwrap();
            assert!(
                (fwhm - 2.3548 * sigma).abs() < 0.05,
                "at ({}, {}): fwhm {fwhm} for σ {sigma}",
                got.x,
                got.y
            );
        }
    }

    #[test]
    fn listed_stars_come_back_in_the_order_given_with_the_unmeasured_at_their_places() {
        let arr = two_stars();
        let listed = [
            Listed {
                x: 66.5,
                y: 65.5,
                radius: 3.0,
            },
            Listed {
                x: 48.0,
                y: 15.0,
                radius: 4.5,
            },
            Listed {
                x: 29.5,
                y: 30.5,
                radius: 3.0,
            },
        ];
        let r = measure_listed_stars(&arr.view(), 5.0, 4096, &listed, 8).unwrap();
        assert_eq!(r.stars.len(), 3);
        assert_eq!(r.star_count, 2);
        let (faint, empty, bright) = (&r.stars[0], &r.stars[1], &r.stars[2]);
        assert!(
            (faint.x - 66.0).abs() < 0.2 && (faint.y - 66.0).abs() < 0.2,
            "{faint:?}"
        );
        assert!(
            (bright.x - 30.0).abs() < 0.2 && (bright.y - 30.0).abs() < 0.2,
            "{bright:?}"
        );
        assert!(faint.snr.unwrap() > 3.0 && bright.flux.unwrap() > faint.flux.unwrap());
        assert_eq!((empty.x, empty.y, empty.radius), (48.0, 15.0, 4.5));
        assert!(empty.hfr.is_none() && empty.flux.is_none() && empty.snr.is_none());
        assert!(empty.fwhm.is_none() && empty.eccentricity.is_none());
    }

    #[test]
    fn a_lists_aggregate_is_the_median_over_every_star_measured() {
        let arr = two_stars();
        let listed = [
            Listed {
                x: 30.0,
                y: 30.0,
                radius: 3.0,
            },
            Listed {
                x: 66.0,
                y: 66.0,
                radius: 3.0,
            },
        ];
        let r = measure_listed_stars(&arr.view(), 5.0, 4096, &listed, 8).unwrap();
        let hfrs: Vec<f64> = r.stars.iter().map(|s| s.hfr.unwrap()).collect();
        let mean = f64::midpoint(hfrs[0], hfrs[1]);
        assert!((r.hfr.unwrap() - mean).abs() < 1e-12, "{r:?}");
        assert_eq!(r.median_hfr, r.hfr);
    }

    #[test]
    fn an_empty_list_measures_nothing() {
        let arr = two_stars();
        let r = measure_listed_stars(&arr.view(), 5.0, 4096, &[], 8).unwrap();
        assert_eq!(r.star_count, 0);
        assert!(r.stars.is_empty() && r.hfr.is_none() && r.median_hfr.is_none());
    }

    #[test]
    fn a_detected_star_carries_its_aperture_radius_and_snr() {
        let arr = make_gaussian_with_dither(64, 64, 32.0, 32.0, 2.0, 20_000.0, 1000.0);
        let r = measure_stars(&arr.view(), 5.0, 5, 4096, None, 8).unwrap();
        let s = &r.stars[0];
        assert!(s.radius >= 3.0, "{s:?}");
        let snr = s.snr.unwrap();
        let expected = aperture_snr(s.flux.unwrap(), s.radius, r.background_stddev);
        assert!((snr - expected).abs() < 1e-9, "{snr} vs {expected}");
    }

    #[test]
    fn json_field_names_match_contract() {
        let arr: Array2<u16> = Array2::from_elem((10, 10), 1000);
        let r = measure_stars(&arr.view(), 5.0, 5, 64, None, 8).unwrap();
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("stars").is_some());
        assert!(v.get("star_count").is_some());
        assert!(v.get("median_fwhm").is_some());
        assert!(v.get("median_hfr").is_some());
        assert!(v.get("background_mean").is_some());
        assert!(v.get("background_stddev").is_some());
        assert!(v["median_fwhm"].is_null());
        assert!(v["median_hfr"].is_null());
    }

    #[test]
    fn a_stars_json_fields_match_contract() {
        let arr = two_stars();
        let listed = [
            Listed {
                x: 30.0,
                y: 30.0,
                radius: 3.0,
            },
            Listed {
                x: 48.0,
                y: 15.0,
                radius: 3.0,
            },
        ];
        let r = measure_listed_stars(&arr.view(), 5.0, 4096, &listed, 8).unwrap();
        let v = serde_json::to_value(&r).unwrap();
        for field in [
            "x",
            "y",
            "radius",
            "hfr",
            "fwhm",
            "eccentricity",
            "flux",
            "snr",
        ] {
            assert!(
                v["stars"][0].get(field).is_some(),
                "measured star lacks {field}: {v}"
            );
            assert!(
                v["stars"][1].get(field).is_some(),
                "unmeasured star lacks {field}: {v}"
            );
        }
        assert!(v["stars"][1]["hfr"].is_null() && v["stars"][1]["snr"].is_null());
    }
}
