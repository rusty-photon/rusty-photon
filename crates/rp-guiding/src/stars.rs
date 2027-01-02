//! Guide stars: their selection in one frame, and their measurement in
//! each frame after it. See `docs/services/guider.md` (Star selection and
//! measurement).

use std::collections::VecDeque;

use num_traits::ToPrimitive;
use rp_image_analysis::aperture::{
    aperture_snr, measure_in_apertures, measure_listed, Listed, MeasuredStar,
};
use rp_image_analysis::stars::{detect_with_defects, DetectionParams};
use tracing::debug;

use crate::frame::Frame;

/// The guider's detection (`docs/services/guider.md`, How selection
/// detects): the threshold above the background in standard deviations
/// and the smoothing `rp`'s measuring tools default to, and the smallest
/// component.
const THRESHOLD_SIGMA: f64 = 5.0;
const SMOOTHING_SIGMA: f64 = 1.0;
const MIN_AREA: usize = 5;

/// The largest half-flux disc of a star, in pixels².
const MAX_HALF_FLUX_AREA: usize = 1_000;

/// The usable frames a star's flux reference is the median over, and the
/// frames in a row that fail only the flux test before the reference
/// starts again from them.
const REFERENCE_FRAMES: usize = 10;

/// The usable frames after a star's selection, the one it was selected in
/// among them, whose median flux is its fixed reference.
const FIXED_REFERENCE_FRAMES: usize = 10;

/// The fraction of a star's brightest reference under which its flux
/// fails the flux test, whatever `stars.mass_change`: behind thick cloud
/// an aperture settles on light that is not the star's.
const FLUX_FLOOR: f64 = 0.1;

/// How close to where the other guide stars place it a star must be found
/// to count as that star, whatever its flux, in pixels of the measured
/// frame.
const PLACED_WITHIN_PX: f64 = 2.0;

/// The fewest guide stars found in a frame for each to be placed by the
/// others: two others for each.
const MIN_PLACING_STARS: usize = 3;

/// The star settings of the guider's configuration (`stars.*`) and the
/// calibration distance the edge margin adds. The service validates
/// them when it loads its configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarParams {
    /// The most guide stars kept (`stars.max`).
    pub max: usize,
    /// The fewest usable stars a frame needs (`stars.min`).
    pub min: usize,
    /// How far from where it was last usable a star is looked for
    /// (`stars.search_region_px`).
    pub search_region_px: f64,
    /// The lowest signal-to-noise ratio of a usable star
    /// (`stars.min_snr`).
    pub min_snr: f64,
    /// The largest change of a star's flux from its reference, as a
    /// fraction (`stars.mass_change`).
    pub mass_change: f64,
    /// How far a calibration leg moves the stars
    /// (`calibration.distance_px`).
    pub calibration_distance_px: f64,
}

impl Default for StarParams {
    /// The guider configuration's defaults.
    fn default() -> Self {
        Self {
            max: 8,
            min: 1,
            search_region_px: 15.0,
            min_snr: 3.0,
            mass_change: 0.5,
            calibration_distance_px: 25.0,
        }
    }
}

/// Why no guide star was selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    /// Fewer detections passed the tests than `stars.min`, which a run
    /// could not guide on.
    #[error("the frame has fewer stars to guide on than stars.min")]
    NoStars,
}

/// A position on the sensor, in pixels of the measured frame: the centre
/// of the pixel in row `r` and column `c` lies at `x = c`, `y = r`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Position {
    /// Pixels along a row.
    pub x: f64,
    /// Pixels along a column.
    pub y: f64,
}

/// An offset on the sensor, in pixels of the measured frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Offset {
    /// Pixels along a row.
    pub x: f64,
    /// Pixels along a column.
    pub y: f64,
}

/// A usable star in a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usable {
    /// Its position.
    pub position: Position,
    /// Its position less its position in the frame it was selected in.
    pub offset: Offset,
    /// Its half-flux diameter, in pixels.
    pub hfd: f64,
    /// Its signal-to-noise ratio.
    pub snr: f64,
    /// Its aperture's flux, in the measured frame's units.
    pub flux: f64,
    /// Its fixed reference, which [`FrameMeasurement::relative_flux`] holds
    /// its flux against: the median of its flux over its first ten usable
    /// frames. `None` until it has had them.
    pub fixed_reference: Option<f64>,
}

/// What became of one guide star in a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StarReading {
    /// The star is usable.
    Usable(Usable),
    /// No star settled within the search region.
    NotFound,
    /// The star was found below the lowest signal-to-noise ratio.
    Faint {
        /// Its signal-to-noise ratio.
        snr: f64,
    },
    /// The star was found with its flux too far from its reference, or
    /// under the flux floor.
    FluxChanged {
        /// Its flux.
        flux: f64,
        /// Its reference.
        reference: f64,
    },
}

/// What one frame's measurement found.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameMeasurement {
    /// The median of the usable stars' offsets on each axis; `None` for a
    /// star-lost frame.
    pub offset: Option<Offset>,
    /// Each guide star's reading, in the order they were selected in,
    /// highest signal-to-noise ratio first.
    pub stars: Vec<StarReading>,
    /// How many stars are usable.
    pub usable: usize,
    /// Whether the frame has fewer usable stars than the fewest it needs.
    pub star_lost: bool,
    /// The median half-flux diameter of the usable stars.
    pub median_hfd: Option<f64>,
    /// The median signal-to-noise ratio of the usable stars.
    pub median_snr: Option<f64>,
    /// The median flux of the usable stars.
    pub median_flux: Option<f64>,
    /// The summed flux of the usable stars that have a fixed reference,
    /// over the sum of those references. `None` while no usable star has
    /// one, and for a star-lost frame.
    pub relative_flux: Option<f64>,
}

/// The guide stars of a run, and what each frame has told about them.
#[derive(Debug, Clone)]
pub struct GuideStars {
    params: StarParams,
    stars: Vec<GuideStar>,
    /// The hot pixels selection found, left out of every measurement.
    hot: Vec<(usize, usize)>,
}

impl GuideStars {
    /// Selects up to `params.max` guide stars from `frame`, highest
    /// signal-to-noise ratio first, and measures the frame with them: its
    /// first usable frame.
    ///
    /// # Errors
    ///
    /// [`SelectError::NoStars`] when no detection passes the tests, or
    /// fewer than `params.min`.
    pub fn select(
        frame: &Frame,
        params: StarParams,
    ) -> Result<(Self, FrameMeasurement), SelectError> {
        let view = frame.pixels();
        let background = frame.background();
        // The master dark's defects are hot pixels whatever the light
        // around them, left out of this measurement and of every later one.
        let detection = detect_with_defects(
            &view,
            background,
            &DetectionParams {
                threshold_sigma: THRESHOLD_SIGMA,
                smoothing_sigma: SMOOTHING_SIGMA,
                min_area: MIN_AREA,
                max_area: usize::MAX,
                saturation_level: None,
            },
            frame.defects(),
        );
        let measured =
            measure_in_apertures(&view, &detection, background.mean, MAX_HALF_FLUX_AREA, None);
        let (rows, cols) = view.dim();
        let margin = params.calibration_distance_px + params.search_region_px;
        let mut passed_over = PassedOver::default();
        // A star too sharp to be one never reaches the tests: the aperture
        // measurement keeps none under detection's half-flux floor.
        let mut candidates: Vec<(MeasuredStar, f64)> = measured
            .iter()
            .map(|star| {
                (
                    *star,
                    aperture_snr(star.flux, star.radius, background.stddev),
                )
            })
            .filter(|(star, snr)| {
                let verdict = if holds_full_scale(frame, star, &detection.hot) {
                    Some(&mut passed_over.saturated)
                } else if near_edge(star, margin, rows, cols) {
                    Some(&mut passed_over.edge)
                } else if *snr < params.min_snr {
                    Some(&mut passed_over.faint)
                } else if measured.iter().any(|other| {
                    other.detection != star.detection
                        && distance(other.x, other.y, star.x, star.y) <= params.search_region_px
                }) {
                    Some(&mut passed_over.confused)
                } else {
                    None
                };
                verdict.is_none_or(|count| {
                    *count = count.saturating_add(1);
                    false
                })
            })
            .collect();
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
        candidates.truncate(params.max);
        debug!(
            detections = detection.stars.len(),
            measured = measured.len(),
            selected = candidates.len(),
            min = params.min,
            ?passed_over,
            "guide stars selected"
        );
        if candidates.is_empty() || candidates.len() < params.min {
            return Err(SelectError::NoStars);
        }
        let stars: Vec<GuideStar> = candidates
            .iter()
            .map(|(star, _)| GuideStar::new(star))
            .collect();
        let readings = candidates
            .iter()
            .map(|(star, snr)| {
                StarReading::Usable(Usable {
                    position: Position {
                        x: star.x,
                        y: star.y,
                    },
                    offset: Offset::default(),
                    hfd: 2.0 * star.hfr,
                    snr: *snr,
                    flux: star.flux,
                    fixed_reference: None,
                })
            })
            .collect();
        let guide_stars = Self {
            params,
            stars,
            hot: detection.hot,
        };
        let measurement = summarize(readings, params.min);
        Ok((guide_stars, measurement))
    }

    /// Measures the guide stars in `frame`, each where it was last
    /// usable.
    pub fn measure(&mut self, frame: &Frame) -> FrameMeasurement {
        let params = self.params;
        let sigma = frame.background().stddev;
        let view = frame.pixels();
        // Each star is measured on its own, so that a lost star's aperture,
        // growing as it looks for its star, never takes another star out.
        // The kernel's own threshold is left at zero: the guider judges a
        // star's signal-to-noise ratio itself.
        let mut found: Vec<Option<MeasuredStar>> = self
            .stars
            .iter()
            .map(|star| {
                measure_listed(
                    &view,
                    &[star.last],
                    &self.hot,
                    sigma,
                    MAX_HALF_FLUX_AREA,
                    0.0,
                )
                .into_iter()
                .next()
                .flatten()
                .filter(|measured| star.within_region(measured, &params))
            })
            .collect();
        drop_inside_brighter(&mut found);
        let placed = placed_by_others(&self.stars, &found, sigma, &params);
        let readings: Vec<StarReading> = self
            .stars
            .iter_mut()
            .zip(found)
            .zip(placed)
            .map(|((star, found), placed)| star.read(found, placed, sigma, &params))
            .collect();
        let measurement = summarize(readings, params.min);
        debug!(
            usable = measurement.usable,
            star_lost = measurement.star_lost,
            "guide stars measured"
        );
        measurement
    }

    /// Where each guide star was selected, highest signal-to-noise ratio
    /// first.
    #[must_use]
    pub fn references(&self) -> Vec<Position> {
        self.stars.iter().map(|star| star.reference).collect()
    }

    /// Where each guide star is looked for in the next frame, the centre
    /// of its search region: where it was last usable, highest
    /// signal-to-noise ratio first.
    #[must_use]
    pub fn search_centres(&self) -> Vec<Position> {
        self.stars
            .iter()
            .map(|star| Position {
                x: star.last.x,
                y: star.last.y,
            })
            .collect()
    }
}

/// How many detections selection passed over, by reason.
#[derive(Debug, Default)]
struct PassedOver {
    saturated: usize,
    edge: usize,
    faint: usize,
    confused: usize,
}

/// One guide star and its history.
#[derive(Debug, Clone)]
struct GuideStar {
    /// Where it was selected.
    reference: Position,
    /// Where it was last usable, and the aperture it was measured in.
    last: Listed,
    /// Its flux in its last usable frames, up to [`REFERENCE_FRAMES`].
    fluxes: VecDeque<f64>,
    /// Its flux in the frames in a row that failed only the flux test.
    flux_failures: Vec<f64>,
    /// The highest its reference has been since it was selected, which
    /// the flux floor is a fraction of.
    brightest: f64,
    /// Its flux in its first usable frames, up to
    /// [`FIXED_REFERENCE_FRAMES`], which its fixed reference is taken from.
    first_fluxes: Vec<f64>,
}

impl GuideStar {
    fn new(star: &MeasuredStar) -> Self {
        Self {
            reference: Position {
                x: star.x,
                y: star.y,
            },
            last: Listed {
                x: star.x,
                y: star.y,
                radius: star.radius,
            },
            fluxes: VecDeque::from([star.flux]),
            flux_failures: Vec::new(),
            brightest: star.flux,
            first_fluxes: vec![star.flux],
        }
    }

    /// Judges the star as `found` in a frame whose background's standard
    /// deviation is `sigma`; `placed` when it was found where the other
    /// guide stars place it.
    fn read(
        &mut self,
        found: Option<MeasuredStar>,
        placed: bool,
        sigma: f64,
        params: &StarParams,
    ) -> StarReading {
        let found = found.filter(|star| self.within_region(star, params));
        let Some(star) = found else {
            self.flux_failures.clear();
            return StarReading::NotFound;
        };
        let snr = aperture_snr(star.flux, star.radius, sigma);
        if snr < params.min_snr {
            self.flux_failures.clear();
            return StarReading::Faint { snr };
        }
        let reference = self.reference_flux();
        if !placed && star.flux < FLUX_FLOOR * self.brightest {
            // Too little of the star's light to tell from the sky's: the
            // frame ends the row, so the reference keeps its level from
            // before.
            self.flux_failures.clear();
            return StarReading::FluxChanged {
                flux: star.flux,
                reference,
            };
        }
        if within(star.flux, reference, params.mass_change) {
            self.flux_failures.clear();
            self.join_reference(star.flux);
            return self.usable(&star, snr);
        }
        // Outside the flux band, placed or not, the frame continues the
        // row.
        self.flux_failures.push(star.flux);
        if self.flux_failures.len() >= REFERENCE_FRAMES {
            // A change that lasted: the reference starts again from the
            // frames that showed it, this one among them.
            self.fluxes = self.flux_failures.drain(..).collect();
            let restarted = self.reference_flux();
            self.brightest = self.brightest.max(restarted);
            if within(star.flux, restarted, params.mass_change) {
                return self.usable(&star, snr);
            }
            return if placed {
                self.log_placed(&star, restarted);
                self.usable(&star, snr)
            } else {
                StarReading::FluxChanged {
                    flux: star.flux,
                    reference: restarted,
                }
            };
        }
        if placed {
            self.log_placed(&star, reference);
            self.join_reference(star.flux);
            return self.usable(&star, snr);
        }
        StarReading::FluxChanged {
            flux: star.flux,
            reference,
        }
    }

    /// Logs the star kept usable, found as `found` outside the flux band
    /// of `reference`, where the other stars place it.
    fn log_placed(&self, found: &MeasuredStar, reference: f64) {
        debug!(
            selected_x = self.reference.x,
            selected_y = self.reference.y,
            x = found.x,
            y = found.y,
            flux = found.flux,
            reference,
            "a guide star outside the flux band is usable where the other stars place it"
        );
    }

    /// Adds a usable frame's flux to the star's reference.
    fn join_reference(&mut self, flux: f64) {
        self.fluxes.push_back(flux);
        if self.fluxes.len() > REFERENCE_FRAMES {
            self.fluxes.pop_front();
        }
        self.brightest = self.brightest.max(self.reference_flux());
    }

    /// Whether `star` lies within the search region around where this star
    /// was last usable.
    fn within_region(&self, star: &MeasuredStar, params: &StarParams) -> bool {
        distance(star.x, star.y, self.last.x, self.last.y) <= params.search_region_px
    }

    /// Records `star` as where the star was last usable, and reads it.
    fn usable(&mut self, star: &MeasuredStar, snr: f64) -> StarReading {
        self.last = Listed {
            x: star.x,
            y: star.y,
            radius: star.radius,
        };
        if self.first_fluxes.len() < FIXED_REFERENCE_FRAMES {
            self.first_fluxes.push(star.flux);
        }
        StarReading::Usable(Usable {
            position: Position {
                x: star.x,
                y: star.y,
            },
            offset: Offset {
                x: star.x - self.reference.x,
                y: star.y - self.reference.y,
            },
            hfd: 2.0 * star.hfr,
            snr,
            flux: star.flux,
            fixed_reference: self.fixed_reference(),
        })
    }

    /// The median of the star's flux over its first usable frames, once it
    /// has had [`FIXED_REFERENCE_FRAMES`] of them. Unlike
    /// [`Self::reference_flux`] it never follows a dimming.
    fn fixed_reference(&self) -> Option<f64> {
        (self.first_fluxes.len() >= FIXED_REFERENCE_FRAMES)
            .then(|| median(self.first_fluxes.clone()))
            .flatten()
    }

    /// The median of the flux of the star's last usable frames.
    fn reference_flux(&self) -> f64 {
        median(self.fluxes.iter().copied().collect()).unwrap_or(0.0)
    }
}

/// Leaves out of `found` each star whose centre lies inside the aperture
/// of a brighter one, as the kernel keeps one star per aperture.
fn drop_inside_brighter(found: &mut [Option<MeasuredStar>]) {
    let mut order: Vec<(usize, MeasuredStar)> = found
        .iter()
        .enumerate()
        .filter_map(|(index, star)| star.map(|star| (index, star)))
        .collect();
    order.sort_by(|a, b| b.1.flux.total_cmp(&a.1.flux).then(a.0.cmp(&b.0)));
    let mut kept: Vec<MeasuredStar> = Vec::new();
    for (index, star) in order {
        if kept
            .iter()
            .any(|brighter| distance(star.x, star.y, brighter.x, brighter.y) <= brighter.radius)
        {
            if let Some(slot) = found.get_mut(index) {
                *slot = None;
            }
        } else {
            kept.push(star);
        }
    }
}

/// For each guide star, whether it is found where the other guide stars
/// found in the frame place it: whether its offset from its reference
/// position lies within [`PLACED_WITHIN_PX`] of the median of theirs, the
/// median taken on each axis and the distance measured on the sensor.
/// A star counts as found here when its signal-to-noise ratio reaches
/// `stars.min_snr`, and no star is placed while fewer than
/// [`MIN_PLACING_STARS`] are found.
fn placed_by_others(
    stars: &[GuideStar],
    found: &[Option<MeasuredStar>],
    sigma: f64,
    params: &StarParams,
) -> Vec<bool> {
    let offsets: Vec<Option<(f64, f64)>> = stars
        .iter()
        .zip(found)
        .map(|(star, found)| {
            found
                .filter(|found| aperture_snr(found.flux, found.radius, sigma) >= params.min_snr)
                .map(|found| (found.x - star.reference.x, found.y - star.reference.y))
        })
        .collect();
    if offsets.iter().flatten().count() < MIN_PLACING_STARS {
        return vec![false; stars.len()];
    }
    offsets
        .iter()
        .enumerate()
        .map(|(index, own)| {
            own.is_some_and(|(x, y)| {
                let others: Vec<(f64, f64)> = offsets
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                    .filter_map(|(_, offset)| *offset)
                    .collect();
                let along =
                    |axis: fn(&(f64, f64)) -> f64| median(others.iter().map(axis).collect());
                along(|offset| offset.0)
                    .zip(along(|offset| offset.1))
                    .is_some_and(|(mx, my)| distance(x, y, mx, my) <= PLACED_WITHIN_PX)
            })
        })
        .collect()
}

/// A frame's measurement from its stars' readings.
fn summarize(stars: Vec<StarReading>, min: usize) -> FrameMeasurement {
    let usable: Vec<Usable> = stars
        .iter()
        .filter_map(|reading| match reading {
            StarReading::Usable(usable) => Some(*usable),
            _ => None,
        })
        .collect();
    let star_lost = usable.len() < min;
    let of = |value: fn(&Usable) -> f64| median(usable.iter().map(value).collect());
    let offset = if star_lost {
        None
    } else {
        of(|star| star.offset.x)
            .zip(of(|star| star.offset.y))
            .map(|(x, y)| Offset { x, y })
    };
    FrameMeasurement {
        offset,
        usable: usable.len(),
        star_lost,
        median_hfd: of(|star| star.hfd),
        median_snr: of(|star| star.snr),
        median_flux: of(|star| star.flux),
        relative_flux: (!star_lost).then(|| relative_flux(&usable)).flatten(),
        stars,
    }
}

/// The summed flux of the `usable` stars that have a fixed reference, over
/// the sum of those references; `None` when none has one.
fn relative_flux(usable: &[Usable]) -> Option<f64> {
    let (flux, reference) = usable
        .iter()
        .filter_map(|star| Some((star.flux, star.fixed_reference?)))
        .fold((0.0, 0.0), |(flux, reference), (own, own_reference)| {
            (flux + own, reference + own_reference)
        });
    (reference > 0.0).then_some(flux / reference)
}

/// The median of `values`, the mean of the middle two for an even count;
/// `None` for none.
fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let half = values.len().div_euclid(2);
    let upper = *values.get(half)?;
    if values.len().is_multiple_of(2) {
        let lower = *values.get(half.checked_sub(1)?)?;
        Some(f64::midpoint(lower, upper))
    } else {
        Some(upper)
    }
}

/// Whether `flux` is within `fraction` of `reference`.
fn within(flux: f64, reference: f64, fraction: f64) -> bool {
    (flux - reference).abs() <= fraction * reference
}

/// The distance between two points, in pixels.
fn distance(x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    (x1 - x2).hypot(y1 - y2)
}

/// Whether `star`'s aperture centre is nearer an edge of a frame of
/// `rows` × `cols` than `margin`.
fn near_edge(star: &MeasuredStar, margin: f64, rows: usize, cols: usize) -> bool {
    let last = |len: usize| f64::from(u32::try_from(len).unwrap_or(u32::MAX)) - 1.0;
    star.x < margin
        || star.y < margin
        || star.x > last(cols) - margin
        || star.y > last(rows) - margin
}

/// Whether `star`'s aperture holds a pixel at full scale that is not one
/// of `hot`, detection's hot pixels in row-major order.
fn holds_full_scale(frame: &Frame, star: &MeasuredStar, hot: &[(usize, usize)]) -> bool {
    let (rows, cols) = frame.pixels().dim();
    let span = |centre: f64, len: usize| {
        let first = (centre - star.radius)
            .floor()
            .max(0.0)
            .to_usize()
            .unwrap_or(len);
        let end = ((centre + star.radius).ceil() + 1.0)
            .max(0.0)
            .to_usize()
            .unwrap_or(0)
            .min(len);
        first..end.max(first)
    };
    span(star.y, rows).any(|row| {
        span(star.x, cols).any(|col| {
            let at = |index: usize| f64::from(u32::try_from(index).unwrap_or(u32::MAX));
            frame.at_full_scale(row, col)
                && distance(at(col), at(row), star.x, star.y) <= star.radius
                && hot.binary_search(&(row, col)).is_err()
        })
    })
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::dark::Dark;
    use crate::frame::SensorType;
    use guide_simulator::{
        BayerResponse, CameraConfig, Cloud, GuideDirection, PierSide, Seeing, SimConfig, Simulator,
        SkyConfig, SkyOffset, Star, StarField,
    };
    use std::time::Duration;

    const EXPOSURE: Duration = Duration::from_secs(2);

    fn star(east: f64, north: f64, e_per_s: f64) -> Star {
        Star {
            position: SkyOffset::new(east, north),
            e_per_s,
        }
    }

    /// A 320 × 240 frame at 2″ a pixel, in 3″ seeing with no image motion.
    fn simulator(stars: Vec<Star>, adjust: impl FnOnce(&mut SimConfig)) -> Simulator {
        let mut config = SimConfig {
            seed: 5,
            camera: CameraConfig {
                width: 320,
                height: 240,
                ..CameraConfig::default()
            },
            sky: SkyConfig {
                stars: StarField::Listed(stars),
                seeing: Seeing {
                    fwhm_arcsec: 3.0,
                    common_motion_arcsec: 0.0,
                    star_motion_arcsec: 0.0,
                },
                clouds: Vec::new(),
            },
            ..SimConfig::default()
        };
        adjust(&mut config);
        Simulator::new(config).unwrap()
    }

    fn expose(sim: &mut Simulator) -> (Frame, guide_simulator::Frame) {
        let shot = sim.expose(EXPOSURE);
        let frame = Frame::new(&shot.pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        (frame, shot)
    }

    /// Four bright stars well apart, inside the edge margin.
    fn field() -> Vec<Star> {
        vec![
            star(-100.0, -60.0, 20_000.0),
            star(100.0, 60.0, 80_000.0),
            star(0.0, 0.0, 40_000.0),
            star(-100.0, 60.0, 10_000.0),
        ]
    }

    fn truth_of(shot: &guide_simulator::Frame, index: usize) -> (f64, f64) {
        let star = shot
            .truth
            .stars
            .iter()
            .find(|star| star.index == index)
            .unwrap();
        (star.position.x, star.position.y)
    }

    fn close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{actual} is not within {tolerance} of {expected}"
        );
    }

    #[test]
    fn selection_keeps_the_most_stars_allowed_highest_snr_first() {
        let mut sim = simulator(field(), |_| {});
        let (frame, shot) = expose(&mut sim);
        let params = StarParams {
            max: 3,
            ..StarParams::default()
        };
        let (stars, first) = GuideStars::select(&frame, params).unwrap();
        let references = stars.references();
        assert_eq!(references.len(), 3);
        for (reference, index) in references.iter().zip([1, 2, 0]) {
            let (x, y) = truth_of(&shot, index);
            close(reference.x, x, 0.05);
            close(reference.y, y, 0.05);
        }
        assert_eq!(first.usable, 3);
        assert_eq!(first.offset, Some(Offset::default()));
        assert!(!first.star_lost);
    }

    #[test]
    fn selection_passes_over_a_saturated_star() {
        let mut stars = field();
        stars.push(star(100.0, -60.0, 2_000_000.0));
        let mut sim = simulator(stars, |_| {});
        let (frame, shot) = expose(&mut sim);
        let (selected, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let (x, y) = truth_of(&shot, 4);
        assert_eq!(selected.references().len(), 4);
        assert!(selected
            .references()
            .iter()
            .all(|r| distance(r.x, r.y, x, y) > 5.0));
    }

    #[test]
    fn selection_passes_over_a_star_near_the_edge() {
        // 25 px from the left edge, inside the 40 px margin.
        let mut sim = simulator(
            vec![star(-269.0, 0.0, 80_000.0), star(0.0, 0.0, 20_000.0)],
            |_| {},
        );
        let (frame, shot) = expose(&mut sim);
        let (selected, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let (x, y) = truth_of(&shot, 1);
        assert_eq!(selected.references().len(), 1);
        close(selected.references()[0].x, x, 0.05);
        close(selected.references()[0].y, y, 0.05);
    }

    #[test]
    fn selection_passes_over_both_stars_of_a_close_pair() {
        let mut sim = simulator(
            vec![
                star(60.0, 0.0, 80_000.0),
                star(80.0, 0.0, 60_000.0),
                star(-80.0, 0.0, 20_000.0),
            ],
            |_| {},
        );
        let (frame, shot) = expose(&mut sim);
        let (selected, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let (x, _) = truth_of(&shot, 2);
        assert_eq!(selected.references().len(), 1);
        close(selected.references()[0].x, x, 0.05);
    }

    #[test]
    fn a_frame_without_stars_selects_none() {
        let mut sim = simulator(Vec::new(), |_| {});
        let (frame, _) = expose(&mut sim);
        assert_eq!(
            GuideStars::select(&frame, StarParams::default()).unwrap_err(),
            SelectError::NoStars
        );
    }

    #[test]
    fn a_frame_with_fewer_stars_than_the_fewest_selects_none() {
        let mut sim = simulator(field(), |_| {});
        let (frame, _) = expose(&mut sim);
        let params = StarParams {
            min: 5,
            ..StarParams::default()
        };
        assert_eq!(
            GuideStars::select(&frame, params).unwrap_err(),
            SelectError::NoStars
        );
        let (stars, _) = GuideStars::select(
            &frame,
            StarParams {
                min: 4,
                ..StarParams::default()
            },
        )
        .unwrap();
        assert_eq!(stars.references().len(), 4);
    }

    #[test]
    fn hot_pixels_are_not_guide_stars() {
        let mut sim = simulator(Vec::new(), |config| {
            config.camera.hot_pixels = 30;
            config.camera.hot_pixel_e_per_s = 20_000.0;
        });
        let (frame, _) = expose(&mut sim);
        assert_eq!(
            GuideStars::select(&frame, StarParams::default()).unwrap_err(),
            SelectError::NoStars
        );
    }

    /// A starless frame, as through a cover that is opening, with a patch
    /// of it lit 3σ above the rest and a hot pixel pair inside the patch:
    /// the pair is no guide star, whatever the light around it.
    #[test]
    fn a_hot_pixel_pair_on_a_frame_lit_unevenly_is_not_a_guide_star() {
        let mut sim = simulator(Vec::new(), |_| {});
        let mut pixels = sim.expose(EXPOSURE).pixels;
        let dark = Frame::new(&pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        let lift = (3.0 * dark.background().stddev).round().to_u16().unwrap();
        for ((row, col), value) in pixels.indexed_iter_mut() {
            if (95..145).contains(&row) && (140..190).contains(&col) {
                *value = value.saturating_add(lift);
            }
        }
        pixels[[120, 164]] = 30_000;
        pixels[[121, 164]] = 30_000;
        let frame = Frame::new(&pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        assert_eq!(
            GuideStars::select(&frame, StarParams::default()).unwrap_err(),
            SelectError::NoStars
        );
    }

    /// A master of nothing but `defects`, for a frame of `dim`.
    fn defect_map(dim: (usize, usize), defects: Vec<(usize, usize)>) -> Dark {
        Dark::with_defects(ndarray::Array2::zeros(dim), SensorType::Monochrome, defects)
    }

    /// A warm cluster of 3 × 3 pixels holds a body of nine, as a star's
    /// core does, and a frame alone selects it; the map's pixels are hot
    /// in every frame, so it is no guide star.
    #[test]
    fn a_warm_cluster_the_map_holds_is_not_a_guide_star() {
        let mut sim = simulator(Vec::new(), |_| {});
        let mut pixels = sim.expose(EXPOSURE).pixels;
        let cluster: Vec<(usize, usize)> = (119..122)
            .flat_map(|row| (159..162).map(move |col| (row, col)))
            .collect();
        for &cell in &cluster {
            pixels[cell] = pixels[cell].saturating_add(400);
        }
        let alone = Frame::new(&pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        assert_eq!(
            GuideStars::select(&alone, StarParams::default())
                .unwrap()
                .0
                .references()
                .len(),
            1
        );
        let map = defect_map(pixels.dim(), cluster);
        let frame = Frame::with_dark(&pixels.view(), Some(65_535), &map).unwrap();
        assert_eq!(
            GuideStars::select(&frame, StarParams::default()).unwrap_err(),
            SelectError::NoStars
        );
    }

    /// A starless frame lit unevenly, as through a cover that is opening:
    /// a patch lit from 1σ to 30σ above the rest, its edge beside a hot
    /// pair the map holds. The pair is no guide star at any light.
    #[test]
    fn a_hot_pair_the_map_holds_is_no_guide_star_as_a_cover_opens() {
        let mut sim = simulator(Vec::new(), |_| {});
        let pair = vec![(120, 140), (121, 140)];
        for sigmas in [1_u16, 3, 10, 30] {
            let mut pixels = sim.expose(EXPOSURE).pixels;
            let noise = Frame::new(&pixels.view(), SensorType::Monochrome, Some(65_535))
                .unwrap()
                .background()
                .stddev;
            let lift = (f64::from(sigmas) * noise).round().to_u16().unwrap();
            for ((row, col), value) in pixels.indexed_iter_mut() {
                if (95..145).contains(&row) && (141..190).contains(&col) {
                    *value = value.saturating_add(lift);
                }
            }
            for &cell in &pair {
                pixels[cell] = 30_000;
            }
            let map = defect_map(pixels.dim(), pair.clone());
            let frame = Frame::with_dark(&pixels.view(), Some(65_535), &map).unwrap();
            assert_eq!(
                GuideStars::select(&frame, StarParams::default()).unwrap_err(),
                SelectError::NoStars,
                "lit {sigmas}σ"
            );
        }
    }

    /// A hot pixel two and a half pixels from a guide star's centre, on
    /// the edge of its core, joins the star and pulls its centroid; mapped,
    /// it is left out of the selection and of every later measurement.
    #[test]
    fn a_defect_in_a_guide_star_s_aperture_is_left_out_of_its_measurement() {
        let hot = (120, 162);
        let with_hot = |sim: &mut Simulator| {
            let mut shot = sim.expose(EXPOSURE);
            shot.pixels[hot] = 30_000;
            shot
        };
        let star_x = |stars: &mut GuideStars, frame: &Frame| {
            let measurement = stars.measure(frame);
            let StarReading::Usable(usable) = measurement.stars[1] else {
                panic!("the star is not usable: {measurement:?}");
            };
            usable.position.x
        };
        let mut sim = simulator(field(), |_| {});
        let map = defect_map((240, 320), vec![hot]);
        let first = with_hot(&mut sim);
        let frame = Frame::with_dark(&first.pixels.view(), Some(65_535), &map).unwrap();
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let second = with_hot(&mut sim);
        let frame = Frame::with_dark(&second.pixels.view(), Some(65_535), &map).unwrap();
        close(star_x(&mut stars, &frame), truth_of(&second, 2).0, 0.05);

        let mut sim = simulator(field(), |_| {});
        let first = with_hot(&mut sim);
        let frame = Frame::new(&first.pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let second = with_hot(&mut sim);
        let frame =
            Frame::new(&second.pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        assert!(
            star_x(&mut stars, &frame) - truth_of(&second, 2).0 > 0.1,
            "a hot pixel the map does not hold pulls the star"
        );
    }

    #[test]
    fn the_offset_follows_the_field() {
        let mut sim = simulator(field(), |_| {});
        let (frame, before) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        sim.mount_mut()
            .pulse(GuideDirection::West, Duration::from_secs(1))
            .unwrap();
        sim.advance(Duration::from_secs(1));
        let (frame, after) = expose(&mut sim);
        let measured = stars.measure(&frame);
        let shift_x = after.truth.field_shift.x - before.truth.field_shift.x;
        let shift_y = after.truth.field_shift.y - before.truth.field_shift.y;
        assert!(shift_x > 3.0, "the pulse moved the field {shift_x} px");
        let offset = measured.offset.unwrap();
        close(offset.x, shift_x, 0.03);
        close(offset.y, shift_y, 0.03);
        assert_eq!(measured.usable, 4);
        assert!(measured.median_hfd.unwrap() > 1.0);
    }

    #[test]
    fn each_star_is_looked_for_where_it_was_last_usable() {
        let mut sim = simulator(field(), |_| {});
        let (frame, _) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        assert_eq!(stars.search_centres(), stars.references());
        sim.mount_mut()
            .pulse(GuideDirection::West, Duration::from_secs(1))
            .unwrap();
        sim.advance(Duration::from_secs(1));
        let (frame, _) = expose(&mut sim);
        let measured = stars.measure(&frame);
        let usable: Vec<Position> = measured
            .stars
            .iter()
            .map(|reading| match reading {
                StarReading::Usable(usable) => usable.position,
                other => panic!("a star is not usable: {other:?}"),
            })
            .collect();
        assert_eq!(stars.search_centres(), usable);
        assert_ne!(stars.search_centres(), stars.references());
    }

    #[test]
    fn the_median_of_several_stars_holds_through_seeing() {
        let stars: Vec<Star> = (0..8)
            .map(|i| {
                let i = f64::from(i);
                star(
                    -180.0 + 50.0 * i,
                    if i % 2.0 == 0.0 { -60.0 } else { 60.0 },
                    30_000.0,
                )
            })
            .collect();
        let mut sim = simulator(stars, |config| config.sky.seeing.star_motion_arcsec = 0.6);
        let (frame, first) = expose(&mut sim);
        let (mut guide, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        assert_eq!(guide.references().len(), 8);
        // Each star's seeing moves it by 0.3 px of its own in every frame,
        // so what the guider measures is the median of the stars' true
        // offsets; the mount's shift of the field is near it.
        let positions = |shot: &guide_simulator::Frame| -> Vec<(usize, f64, f64)> {
            shot.truth
                .stars
                .iter()
                .map(|s| (s.index, s.position.x, s.position.y))
                .collect()
        };
        let base = positions(&first);
        for _ in 0..5 {
            let (frame, shot) = expose(&mut sim);
            let measured = guide.measure(&frame);
            assert_eq!(measured.usable, 8);
            let now = positions(&shot);
            let true_x: Vec<f64> = now
                .iter()
                .zip(&base)
                .map(|(n, b)| {
                    assert_eq!(n.0, b.0);
                    n.1 - b.1
                })
                .collect();
            let offset = measured.offset.unwrap();
            close(offset.x, median(true_x).unwrap(), 0.05);
            close(
                offset.x,
                shot.truth.field_shift.x - first.truth.field_shift.x,
                0.6,
            );
        }
    }

    #[test]
    fn stars_moved_beyond_the_search_region_are_lost() {
        let mut sim = simulator(field(), |_| {});
        let (frame, _) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        sim.mount_mut()
            .slew(SkyOffset::new(50.0, 0.0), Duration::ZERO, PierSide::East)
            .unwrap();
        let (frame, _) = expose(&mut sim);
        let measured = stars.measure(&frame);
        assert!(measured.star_lost);
        assert_eq!(measured.offset, None);
        // Where a star was, an aperture finds nothing, or settles on the
        // sky's noise below the lowest signal-to-noise ratio.
        assert!(measured
            .stars
            .iter()
            .all(|reading| matches!(reading, StarReading::NotFound | StarReading::Faint { .. })));
    }

    #[test]
    fn a_thick_cloud_loses_the_stars_and_they_return_after_it() {
        let mut sim = simulator(field(), |config| {
            config.sky.clouds = vec![Cloud {
                start: Duration::from_secs(4),
                duration: Duration::from_secs(4),
                ramp: Duration::ZERO,
                transmission: 0.0,
            }];
        });
        let (frame, _) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let lost: Vec<bool> = (0..4)
            .map(|_| stars.measure(&expose(&mut sim).0).star_lost)
            .collect();
        assert_eq!(lost, [false, true, true, false]);
    }

    /// Two bright stars well apart: too few for each to be placed by the
    /// others, so the flux test judges them.
    fn pair() -> Vec<Star> {
        vec![star(-100.0, -60.0, 20_000.0), star(100.0, 60.0, 80_000.0)]
    }

    #[test]
    fn with_too_few_stars_to_place_a_dimming_that_lasts_fails_the_flux_test_until_the_reference_starts_again(
    ) {
        let mut sim = simulator(pair(), |config| {
            config.sky.clouds = vec![Cloud {
                start: Duration::from_secs(2),
                duration: Duration::from_hours(1),
                ramp: Duration::ZERO,
                transmission: 0.3,
            }];
        });
        let (frame, _) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let usable: Vec<bool> = (0..12)
            .map(|_| {
                matches!(
                    stars.measure(&expose(&mut sim).0).stars[0],
                    StarReading::Usable(_)
                )
            })
            .collect();
        assert_eq!(usable[..9], [false; 9]);
        assert_eq!(usable[9..], [true; 3]);
    }

    #[test]
    fn with_too_few_stars_to_place_a_brief_dimming_keeps_the_reference() {
        let mut sim = simulator(pair(), |config| {
            config.sky.clouds = vec![Cloud {
                start: Duration::from_secs(2),
                duration: Duration::from_secs(6),
                ramp: Duration::ZERO,
                transmission: 0.3,
            }];
        });
        let (frame, _) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let readings: Vec<StarReading> = (0..5)
            .map(|_| stars.measure(&expose(&mut sim).0).stars[0])
            .collect();
        assert!(readings[..3]
            .iter()
            .all(|r| matches!(r, StarReading::FluxChanged { .. })));
        assert!(readings[3..]
            .iter()
            .all(|r| matches!(r, StarReading::Usable(_))));
    }

    #[test]
    fn selection_passes_over_a_star_below_the_lowest_snr() {
        // The 10,000 e/s star's signal-to-noise ratio is about 140, the
        // others' 200 and above.
        let mut sim = simulator(field(), |_| {});
        let (frame, shot) = expose(&mut sim);
        let params = StarParams {
            min_snr: 170.0,
            ..StarParams::default()
        };
        let (selected, first) = GuideStars::select(&frame, params).unwrap();
        let (x, y) = truth_of(&shot, 3);
        assert_eq!(selected.references().len(), 3);
        assert!(selected
            .references()
            .iter()
            .all(|r| distance(r.x, r.y, x, y) > 5.0));
        assert_eq!(first.usable, 3);
    }

    #[test]
    fn a_star_dimmed_below_the_lowest_snr_is_faint() {
        let mut sim = simulator(field(), |config| {
            config.sky.clouds = vec![Cloud {
                start: Duration::from_secs(2),
                duration: Duration::from_hours(1),
                ramp: Duration::ZERO,
                transmission: 0.02,
            }];
        });
        let (frame, _) = expose(&mut sim);
        let params = StarParams {
            min_snr: 60.0,
            ..StarParams::default()
        };
        let (mut stars, first) = GuideStars::select(&frame, params).unwrap();
        assert_eq!(first.usable, 4);
        let measured = stars.measure(&expose(&mut sim).0);
        assert!(measured.star_lost);
        assert!(measured
            .stars
            .iter()
            .all(|r| matches!(r, StarReading::Faint { .. })));
    }

    #[test]
    fn a_hot_pixel_at_full_scale_in_a_star_s_aperture_does_not_saturate_it() {
        let mut pixels = ndarray::Array2::<u16>::from_elem((40, 40), 500);
        pixels[[20, 25]] = 65_535;
        let frame = Frame::new(&pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
        let star = MeasuredStar {
            radius: 6.0,
            ..measured(20.0, 1000.0)
        };
        let star = MeasuredStar { y: 20.0, ..star };
        assert!(holds_full_scale(&frame, &star, &[]));
        assert!(!holds_full_scale(
            &frame,
            &star,
            &[(3, 7), (20, 25), (30, 1)]
        ));
        let far = MeasuredStar { x: 10.0, ..star };
        assert!(!holds_full_scale(&frame, &far, &[]));
    }

    #[test]
    fn an_rggb_frame_is_measured_on_its_summed_cells() {
        let mut sim = simulator(field(), |config| {
            config.camera.width = 640;
            config.camera.height = 480;
            config.camera.pixel_scale_arcsec = 1.0;
            config.camera.sensor = guide_simulator::SensorType::Rggb(BayerResponse {
                red: 0.5,
                green: 1.0,
                blue: 0.4,
            });
        });
        let rggb = |sim: &mut Simulator| {
            let shot = sim.expose(EXPOSURE);
            let frame = Frame::new(&shot.pixels.view(), SensorType::Rggb, Some(65_535)).unwrap();
            (frame, shot)
        };
        let (frame, before) = rggb(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        assert_eq!(stars.references().len(), 4);
        sim.mount_mut()
            .pulse(GuideDirection::West, Duration::from_secs(1))
            .unwrap();
        sim.advance(Duration::from_secs(1));
        let (frame, after) = rggb(&mut sim);
        let offset = stars.measure(&frame).offset.unwrap();
        // A summed pixel spans two of the camera's.
        close(
            offset.x,
            (after.truth.field_shift.x - before.truth.field_shift.x) / 2.0,
            0.05,
        );
    }

    #[test]
    fn a_star_that_vanishes_beside_another_does_not_take_it_out() {
        // A star 20 to 45 px from another, gone from the next frame: its
        // aperture grows as it looks for it, over the star that stays.
        for spacing_arcsec in [40.0, 60.0, 90.0] {
            for seed in 1..=12 {
                let both = vec![
                    star(-spacing_arcsec / 2.0, 0.0, 40_000.0),
                    star(spacing_arcsec / 2.0, 0.0, 40_000.0),
                ];
                let mut sim = simulator(both, |config| config.seed = seed);
                let (frame, _) = expose(&mut sim);
                let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
                assert_eq!(stars.references().len(), 2);
                let mut one =
                    simulator(vec![star(-spacing_arcsec / 2.0, 0.0, 40_000.0)], |config| {
                        config.seed = seed;
                    });
                let measured = stars.measure(&expose(&mut one).0);
                assert_eq!(
                    measured.usable, 1,
                    "{spacing_arcsec}″ apart, seed {seed}: {:?}",
                    measured.stars
                );
                close(measured.offset.unwrap().x, 0.0, 0.05);
            }
        }
    }

    #[test]
    fn two_guide_stars_that_find_one_star_count_it_once() {
        let mut sim = simulator(vec![star(0.0, 0.0, 40_000.0)], |_| {});
        let (frame, shot) = expose(&mut sim);
        let (x, y) = truth_of(&shot, 0);
        let at = |x: f64| MeasuredStar {
            y,
            ..measured(x, 80_000.0)
        };
        let mut stars = GuideStars {
            params: StarParams::default(),
            stars: vec![GuideStar::new(&at(x)), GuideStar::new(&at(x + 4.0))],
            hot: Vec::new(),
        };
        let measured = stars.measure(&frame);
        assert_eq!(measured.usable, 1, "{:?}", measured.stars);
        assert!(matches!(measured.stars[0], StarReading::Usable(_)));
        assert_eq!(measured.stars[1], StarReading::NotFound);
    }

    #[test]
    fn of_two_stars_found_in_one_aperture_the_fainter_is_left_out() {
        let bright = MeasuredStar {
            radius: 6.0,
            ..measured(50.0, 1000.0)
        };
        let mut found = [
            Some(measured(54.0, 400.0)),
            Some(bright),
            Some(measured(70.0, 300.0)),
        ];
        drop_inside_brighter(&mut found);
        assert_eq!(found[0], None);
        assert_eq!(found[1], Some(bright));
        assert_eq!(found[2], Some(measured(70.0, 300.0)));
    }

    fn measured(x: f64, flux: f64) -> MeasuredStar {
        MeasuredStar {
            x,
            y: 50.0,
            hfr: 1.0,
            flux,
            radius: 3.0,
            saturated: false,
            detection: 0,
        }
    }

    #[test]
    fn a_frame_that_is_not_a_flux_failure_ends_the_row() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1000.0));
        for _ in 0..9 {
            assert!(matches!(
                star.read(Some(measured(50.0, 300.0)), false, 1.0, &params),
                StarReading::FluxChanged { .. }
            ));
        }
        assert_eq!(star.read(None, false, 1.0, &params), StarReading::NotFound);
        for _ in 0..9 {
            assert!(matches!(
                star.read(Some(measured(50.0, 300.0)), false, 1.0, &params),
                StarReading::FluxChanged { .. }
            ));
        }
        assert!(matches!(
            star.read(Some(measured(50.0, 300.0)), false, 1.0, &params),
            StarReading::Usable(_)
        ));
    }

    #[test]
    fn a_star_found_outside_its_search_region_is_not_found() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1000.0));
        assert_eq!(
            star.read(Some(measured(66.0, 1000.0)), false, 1.0, &params),
            StarReading::NotFound
        );
        assert!(matches!(
            star.read(Some(measured(64.0, 1000.0)), false, 1.0, &params),
            StarReading::Usable(Usable { offset: Offset { x, .. }, .. }) if x == 14.0
        ));
    }

    #[test]
    fn the_median_takes_the_middle_two_of_an_even_count() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 3.0, 2.0]), Some(2.5));
        assert_eq!(median(Vec::new()), None);
    }

    #[test]
    fn a_frame_with_fewer_usable_stars_than_the_fewest_is_star_lost() {
        let usable = StarReading::Usable(Usable {
            position: Position { x: 1.0, y: 1.0 },
            offset: Offset { x: 0.5, y: -0.5 },
            hfd: 2.0,
            snr: 10.0,
            flux: 100.0,
            fixed_reference: Some(100.0),
        });
        let lost = summarize(vec![usable, StarReading::NotFound], 2);
        assert!(lost.star_lost);
        assert_eq!(lost.offset, None);
        assert_eq!(lost.median_hfd, Some(2.0));
        assert_eq!(lost.relative_flux, None);
        let kept = summarize(vec![usable, StarReading::NotFound], 1);
        assert_eq!(kept.offset, Some(Offset { x: 0.5, y: -0.5 }));
        assert_eq!(kept.relative_flux, Some(1.0));
    }

    /// The fixed reference a reading of a star at 50 px with `flux` gives.
    fn fixed_reference_after(star: &mut GuideStar, flux: f64) -> Option<f64> {
        match star.read(
            Some(measured(50.0, flux)),
            true,
            1.0,
            &StarParams::default(),
        ) {
            StarReading::Usable(usable) => usable.fixed_reference,
            other => panic!("the star is not usable: {other:?}"),
        }
    }

    #[test]
    fn a_star_s_fixed_reference_is_the_median_flux_of_its_first_ten_usable_frames() {
        // 1,000 in the frame it was selected in, then nine more.
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for flux in [
            900.0, 1_100.0, 1_200.0, 1_300.0, 800.0, 700.0, 1_400.0, 950.0,
        ] {
            assert_eq!(fixed_reference_after(&mut star, flux), None, "{flux}");
        }
        // 700 800 900 950 1,000 1,050 1,100 1,200 1,300 1,400
        assert_eq!(fixed_reference_after(&mut star, 1_050.0), Some(1_025.0));
    }

    #[test]
    fn a_star_s_fixed_reference_does_not_follow_a_dimming() {
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for _ in 1..FIXED_REFERENCE_FRAMES {
            fixed_reference_after(&mut star, 1_000.0);
        }
        for _ in 0..30 {
            assert_eq!(fixed_reference_after(&mut star, 600.0), Some(1_000.0));
        }
        assert_eq!(star.reference_flux(), 600.0);
    }

    #[test]
    fn a_frame_a_star_is_not_usable_in_does_not_count_toward_its_fixed_reference() {
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for _ in 0..8 {
            fixed_reference_after(&mut star, 1_000.0);
        }
        let unusable = star.read(
            Some(measured(50.0, 300.0)),
            false,
            1.0,
            &StarParams::default(),
        );
        assert!(
            matches!(unusable, StarReading::FluxChanged { .. }),
            "{unusable:?}"
        );
        assert_eq!(star.fixed_reference(), None);
        assert_eq!(fixed_reference_after(&mut star, 1_000.0), Some(1_000.0));
    }

    fn usable_of(flux: f64, fixed_reference: Option<f64>) -> Usable {
        Usable {
            position: Position::default(),
            offset: Offset::default(),
            hfd: 2.0,
            snr: 10.0,
            flux,
            fixed_reference,
        }
    }

    #[test]
    fn the_relative_flux_is_the_summed_flux_over_the_summed_references() {
        let stars = [
            usable_of(800.0, Some(1_000.0)),
            usable_of(100.0, Some(200.0)),
        ];
        assert_eq!(relative_flux(&stars), Some(0.75));
    }

    #[test]
    fn a_star_without_a_fixed_reference_stays_out_of_both_sums() {
        let stars = [usable_of(800.0, Some(1_000.0)), usable_of(5_000.0, None)];
        assert_eq!(relative_flux(&stars), Some(0.8));
        assert_eq!(relative_flux(&[usable_of(5_000.0, None)]), None);
    }

    #[test]
    fn a_star_that_drops_out_for_a_frame_leaves_the_relative_flux_where_it_was() {
        let bright = StarReading::Usable(usable_of(900.0, Some(1_000.0)));
        let faint = StarReading::Usable(usable_of(90.0, Some(100.0)));
        let both = summarize(vec![bright, faint], 1);
        let one = summarize(vec![StarReading::NotFound, faint], 1);
        assert_eq!(both.relative_flux, Some(0.9));
        assert_eq!(one.relative_flux, Some(0.9));
    }

    #[test]
    fn the_relative_flux_follows_a_cloud_and_a_new_selection_starts_it_again() {
        // The sky dims to 0.7 after the ten frames the references are of.
        let mut sim = simulator(field(), |config| {
            config.sky.clouds = vec![Cloud {
                start: Duration::from_secs(20),
                duration: Duration::from_hours(1),
                ramp: Duration::ZERO,
                transmission: 0.7,
            }];
        });
        let (frame, _) = expose(&mut sim);
        let (mut stars, first) = GuideStars::select(&frame, StarParams::default()).unwrap();
        assert_eq!(first.relative_flux, None);
        for frame in 2..FIXED_REFERENCE_FRAMES {
            let measured = stars.measure(&expose(&mut sim).0);
            assert_eq!(measured.relative_flux, None, "frame {frame}");
        }
        let clear = stars.measure(&expose(&mut sim).0).relative_flux.unwrap();
        close(clear, 1.0, 0.03);
        // Longer than the flux test's reference takes to follow the cloud.
        for _ in 0..30 {
            let clouded = stars.measure(&expose(&mut sim).0).relative_flux.unwrap();
            close(clouded, 0.7, 0.03);
        }
        let (_, again) = GuideStars::select(&expose(&mut sim).0, StarParams::default()).unwrap();
        assert_eq!(again.relative_flux, None);
    }

    #[test]
    fn stars_found_at_their_places_stay_usable_through_a_change_of_brightness() {
        // Dimmed to 0.3 for an hour, then a field selected under 0.3 that
        // clears to full light.
        let clouds = [
            Cloud {
                start: Duration::from_secs(2),
                duration: Duration::from_hours(1),
                ramp: Duration::ZERO,
                transmission: 0.3,
            },
            Cloud {
                start: Duration::ZERO,
                duration: Duration::from_secs(6),
                ramp: Duration::ZERO,
                transmission: 0.3,
            },
        ];
        for cloud in clouds {
            let mut sim = simulator(field(), |config| config.sky.clouds = vec![cloud]);
            let (frame, _) = expose(&mut sim);
            let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
            let usable: Vec<usize> = (0..8)
                .map(|_| stars.measure(&expose(&mut sim).0).usable)
                .collect();
            assert_eq!(usable, [4; 8], "{cloud:?}");
        }
    }

    /// Moves the light of the star at `(x, y)` by `by` px along x within a
    /// 16 px square, its signal above `floor` times `gain`.
    fn move_light(pixels: &mut ndarray::Array2<u16>, (x, y): (f64, f64), by: usize, gain: f64) {
        let (x, y) = (x.round() as usize, y.round() as usize);
        let floor = 520.0;
        let window = pixels
            .slice(ndarray::s![y - 8..y + 8, x - 8..x + 8])
            .mapv(|value| {
                (floor + gain * (f64::from(value) - floor).max(0.0)).min(65_535.0) as u16
            });
        pixels
            .slice_mut(ndarray::s![y - 8..y + 8, x - 8..x + 8])
            .fill(floor as u16);
        pixels
            .slice_mut(ndarray::s![y - 8..y + 8, x - 8 + by..x + 8 + by])
            .assign(&window);
    }

    #[test]
    fn a_star_found_off_its_place_is_judged_by_its_flux() {
        for (gain, usable) in [(3.0, false), (1.0, true)] {
            let mut sim = simulator(field(), |_| {});
            let (frame, _) = expose(&mut sim);
            let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
            let mut shot = sim.expose(EXPOSURE);
            // The second guide star by signal-to-noise ratio is the
            // simulator's third star, at the field's centre.
            let at = truth_of(&shot, 2);
            move_light(&mut shot.pixels, at, 4, gain);
            let frame =
                Frame::new(&shot.pixels.view(), SensorType::Monochrome, Some(65_535)).unwrap();
            let measured = stars.measure(&frame);
            assert_eq!(
                matches!(measured.stars[1], StarReading::Usable(_)),
                usable,
                "gain {gain}: {:?}",
                measured.stars[1]
            );
            if !usable {
                assert!(matches!(measured.stars[1], StarReading::FluxChanged { .. }));
            }
            assert_eq!(measured.usable, if usable { 4 } else { 3 }, "gain {gain}");
        }
    }

    fn at(x: f64, y: f64, flux: f64) -> MeasuredStar {
        MeasuredStar {
            x,
            y,
            ..measured(0.0, flux)
        }
    }

    #[test]
    fn a_star_is_placed_within_two_pixels_of_the_others_median_offset() {
        let params = StarParams::default();
        let stars: Vec<GuideStar> = [10.0, 50.0, 90.0, 130.0]
            .iter()
            .map(|x| GuideStar::new(&at(*x, 10.0, 1_000.0)))
            .collect();
        let shifted = |x: f64, dx: f64| Some(at(x + 1.0 + dx, 11.0, 1_000.0));
        let found = [
            shifted(10.0, 0.0),
            shifted(50.0, 0.0),
            shifted(90.0, 0.0),
            shifted(130.0, 2.0),
        ];
        assert_eq!(
            placed_by_others(&stars, &found, 1.0, &params),
            [true, true, true, true]
        );
        let found = [
            shifted(10.0, 0.0),
            shifted(50.0, 0.0),
            shifted(90.0, 0.0),
            shifted(130.0, 2.01),
        ];
        assert_eq!(
            placed_by_others(&stars, &found, 1.0, &params),
            [true, true, true, false]
        );
        let mut found = found;
        found[3] = Some(at(131.0, 13.01, 1_000.0));
        assert_eq!(
            placed_by_others(&stars, &found, 1.0, &params),
            [true, true, true, false]
        );
        // 1.5 px off on each axis is 2.12 px on the sensor.
        found[3] = Some(at(132.5, 12.5, 1_000.0));
        assert_eq!(
            placed_by_others(&stars, &found, 1.0, &params),
            [true, true, true, false]
        );
    }

    #[test]
    fn two_pairs_of_stars_that_disagree_place_none() {
        let params = StarParams::default();
        let stars: Vec<GuideStar> = [10.0, 50.0, 90.0, 130.0]
            .iter()
            .map(|x| GuideStar::new(&at(*x, 10.0, 1_000.0)))
            .collect();
        let found = [
            Some(at(10.0, 10.0, 1_000.0)),
            Some(at(50.0, 10.0, 1_000.0)),
            Some(at(93.0, 10.0, 1_000.0)),
            Some(at(133.0, 10.0, 1_000.0)),
        ];
        assert_eq!(placed_by_others(&stars, &found, 1.0, &params), [false; 4]);
    }

    #[test]
    fn no_star_is_placed_while_fewer_than_three_are_found_above_the_lowest_snr() {
        let params = StarParams::default();
        let stars: Vec<GuideStar> = [10.0, 50.0, 90.0]
            .iter()
            .map(|x| GuideStar::new(&at(*x, 10.0, 1_000.0)))
            .collect();
        let two = [
            Some(at(10.0, 10.0, 1_000.0)),
            Some(at(50.0, 10.0, 1_000.0)),
            None,
        ];
        assert_eq!(placed_by_others(&stars, &two, 1.0, &params), [false; 3]);
        let one_faint = [
            Some(at(10.0, 10.0, 1_000.0)),
            Some(at(50.0, 10.0, 1_000.0)),
            Some(at(90.0, 10.0, 1.0)),
        ];
        assert_eq!(
            placed_by_others(&stars, &one_faint, 10.0, &params),
            [false; 3]
        );
    }

    #[test]
    fn a_placed_star_s_flux_joins_its_reference() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for _ in 0..6 {
            assert!(matches!(
                star.read(Some(measured(50.0, 3_000.0)), true, 1.0, &params),
                StarReading::Usable(_)
            ));
        }
        assert!(matches!(
            star.read(Some(measured(50.0, 3_000.0)), false, 1.0, &params),
            StarReading::Usable(_)
        ));
        assert!(matches!(
            star.read(Some(measured(50.0, 1_000.0)), false, 1.0, &params),
            StarReading::FluxChanged { .. }
        ));
    }

    #[test]
    fn a_placed_frame_outside_the_flux_band_continues_the_row() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for _ in 0..9 {
            star.read(Some(measured(50.0, 1_000.0)), false, 1.0, &params);
        }
        let readings: Vec<bool> = (1..=10)
            .map(|frame| {
                matches!(
                    star.read(Some(measured(50.0, 300.0)), frame % 3 == 0, 1.0, &params),
                    StarReading::Usable(_)
                )
            })
            .collect();
        assert_eq!(
            readings,
            [false, false, true, false, false, true, false, false, true, true]
        );
        assert!(matches!(
            star.read(Some(measured(50.0, 300.0)), false, 1.0, &params),
            StarReading::Usable(_)
        ));
    }

    #[test]
    fn a_star_under_a_tenth_of_its_brightest_reference_never_starts_its_reference_again() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for frame in 1..=30 {
            assert_eq!(
                star.read(Some(measured(50.0, 99.0)), false, 1.0, &params),
                StarReading::FluxChanged {
                    flux: 99.0,
                    reference: 1_000.0
                },
                "frame {frame}"
            );
        }
    }

    #[test]
    fn a_star_back_from_under_the_floor_is_usable_in_its_first_frame_there() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        for _ in 0..30 {
            star.read(Some(measured(50.0, 50.0)), false, 1.0, &params);
        }
        assert!(matches!(
            star.read(Some(measured(50.0, 900.0)), false, 1.0, &params),
            StarReading::Usable(_)
        ));
    }

    #[test]
    fn a_frame_under_the_floor_ends_the_row() {
        // 300 is outside the band of 1,000 and above its floor; 50 is
        // under the floor.
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        let mut read = |flux: f64| star.read(Some(measured(50.0, flux)), false, 1.0, &params);
        for _ in 0..9 {
            assert!(matches!(read(300.0), StarReading::FluxChanged { .. }));
        }
        assert!(matches!(read(50.0), StarReading::FluxChanged { .. }));
        for _ in 0..9 {
            assert!(matches!(read(300.0), StarReading::FluxChanged { .. }));
        }
        assert!(matches!(read(300.0), StarReading::Usable(_)));
    }

    #[test]
    fn the_floor_stays_with_the_brightest_reference_when_the_reference_follows_a_dimming_down() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        // Each level is within the band of the one before it.
        for flux in [600.0, 350.0, 200.0, 150.0] {
            for _ in 0..REFERENCE_FRAMES {
                assert!(
                    matches!(
                        star.read(Some(measured(50.0, flux)), false, 1.0, &params),
                        StarReading::Usable(_)
                    ),
                    "{flux}"
                );
            }
        }
        assert_eq!(star.reference_flux(), 150.0);
        // 90 is within the band of 150, and under a tenth of 1,000.
        assert_eq!(
            star.read(Some(measured(50.0, 90.0)), false, 1.0, &params),
            StarReading::FluxChanged {
                flux: 90.0,
                reference: 150.0
            }
        );
        assert!(matches!(
            star.read(Some(measured(50.0, 110.0)), false, 1.0, &params),
            StarReading::Usable(_)
        ));
    }

    #[test]
    fn a_star_that_brightens_takes_its_floor_up_with_it() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 100.0));
        let restarted: Vec<bool> = (0..REFERENCE_FRAMES)
            .map(|_| {
                matches!(
                    star.read(Some(measured(50.0, 1_000.0)), false, 1.0, &params),
                    StarReading::Usable(_)
                )
            })
            .collect();
        assert_eq!(restarted[..9], [false; 9]);
        assert!(restarted[9]);
        // 80 is within the band of the flux the star was selected with,
        // and under a tenth of 1,000.
        for frame in 1..=30 {
            assert!(
                matches!(
                    star.read(Some(measured(50.0, 80.0)), false, 1.0, &params),
                    StarReading::FluxChanged { .. }
                ),
                "frame {frame}"
            );
        }
    }

    #[test]
    fn a_star_the_others_place_is_usable_under_the_floor() {
        let params = StarParams::default();
        let mut star = GuideStar::new(&measured(50.0, 1_000.0));
        assert!(matches!(
            star.read(Some(measured(50.0, 50.0)), true, 1.0, &params),
            StarReading::Usable(_)
        ));
    }

    #[test]
    fn with_too_few_stars_to_place_a_thick_cloud_keeps_the_stars_lost_until_it_clears() {
        // A twentieth of the light for 30 s, longer than the frames in a
        // row that start a reference again.
        let mut sim = simulator(pair(), |config| {
            config.sky.clouds = vec![Cloud {
                start: Duration::from_secs(2),
                duration: Duration::from_secs(30),
                ramp: Duration::ZERO,
                transmission: 0.05,
            }];
        });
        let (frame, _) = expose(&mut sim);
        let (mut stars, _) = GuideStars::select(&frame, StarParams::default()).unwrap();
        let measured: Vec<FrameMeasurement> = (0..17)
            .map(|_| stars.measure(&expose(&mut sim).0))
            .collect();
        for (index, frame) in measured.iter().enumerate() {
            let clouded = index < 15;
            assert_eq!(frame.star_lost, clouded, "frame {index}: {:?}", frame.stars);
            if clouded {
                assert!(
                    matches!(frame.stars[0], StarReading::FluxChanged { .. }),
                    "frame {index}: {:?}",
                    frame.stars[0]
                );
            }
        }
    }
}
