//! The fit of the sky model (docs/services/exposure-model.md § The fit).
//!
//! Least squares on the logarithm of each frame's rate under a soft-L1
//! loss, solved by damped Gauss-Newton steps. The parameters are the
//! logarithm of each dark level and of each filter's moonlight scale, the
//! airmass term and the extinction. A frame's rate depends on one dark
//! level alone, so the dark levels are eliminated from the normal
//! equations and what is left is as small as the number of filters.

use rp_exposure_model::{AirmassTerm, Extinction, SkyGeometry, UnitError};
use tracing::debug;

/// The residual, in the logarithm of the rate, where the loss turns from
/// square to linear.
const LOSS_SCALE: f64 = 0.05;

/// The airmass term taken when no frames can fix it.
pub const TYPICAL_AIRMASS_TERM: f64 = 0.37;
/// The extinction taken when no frames can fix it.
pub const TYPICAL_EXTINCTION: f64 = 0.061;

/// The airmasses one target's frames must span to fix the airmass term.
const AIRMASS_SPAN: f64 = 0.3;
/// The Moon's airmasses a filter's frames must span to fix the extinction.
const MOON_AIRMASS_SPAN: f64 = 1.0;
/// The standard error of the airmass term past which the typical one
/// stands: 5 % of the dark sky at airmass 1.5.
const AIRMASS_TERM_ERROR: f64 = 0.1;
/// The standard error of the extinction past which the typical one stands,
/// as a fraction of the lesser of the two.
const EXTINCTION_ERROR: f64 = 1.0 / 3.0;
/// The standard deviation of normal noise, over its median size.
const NORMAL_SPREAD: f64 = 1.4826;
/// Moonlight that tells of its scale, as a fraction of the dark sky.
const TELLING_MOONLIGHT: f64 = 0.2;
/// The moonlit sky that tells of a scale, in nanoLamberts: about a quarter
/// of a dark site's sky. The fraction alone would let the glow near the
/// horizon, read as moonlight, pass for a thin crescent's.
const TELLING_SKY: f64 = 20.0;
/// The frames with telling moonlight a filter's scale needs.
const SCALE_FRAMES: usize = 3;

const AIRMASS_TERM_RANGE: Range = Range {
    least: 0.0,
    most: 5.0,
};
const EXTINCTION_RANGE: Range = Range {
    least: 0.0,
    most: 1.0,
};

/// The most a logarithm moves in one step.
const LONGEST_STEP: f64 = 2.0;
const MAX_STEPS: usize = 500;
/// How often one step is damped ten times harder before the parameters
/// count as the best there are.
const MAX_DAMPINGS: usize = 20;
/// The relative drop of the loss below which the fit has settled.
const SETTLED: f64 = 1e-10;

/// A residual past this, in the logarithm of the rate, is an outlier.
const OUTLIER: f64 = 0.25;

/// One frame as the fit reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// Which dark level it stands on: a target in a filter and mode.
    pub level: usize,
    /// Which filter it was taken through.
    pub filter: usize,
    /// The unbinned pixels in one of its pixels.
    pub pixels: f64,
    /// The background in electrons per second per output pixel.
    pub rate: f64,
    pub geometry: SkyGeometry,
}

/// Why there is no fit.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FitError {
    #[error("the sky fit did not settle in {MAX_STEPS} steps")]
    Unsettled,
    #[error("the sky fit left the range of its units: {0}")]
    Unit(#[from] UnitError),
}

/// A parameter all filters share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shared<T> {
    pub value: T,
    /// Whether the frames fixed it; the typical value stands otherwise.
    pub fitted: bool,
}

/// How far the frames lie from the model, in the logarithm of the rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scatter {
    pub rms: f64,
    /// Of the moonlit frames alone; `None` without any.
    pub moonlit_rms: Option<f64>,
    pub median_abs: f64,
    /// The frames more than 0.25 from it.
    pub outliers: usize,
}

/// The sky that fits the frames.
#[derive(Debug, Clone, PartialEq)]
pub struct Fit {
    /// Each dark level at the zenith, in electrons per second per output
    /// pixel.
    pub levels: Vec<f64>,
    /// Each filter's electrons per second per unbinned pixel and
    /// nanoLambert; `None` for a filter whose frames do not fix it.
    pub scales: Vec<Option<f64>>,
    pub airmass_term: Shared<AirmassTerm>,
    pub extinction: Shared<Extinction>,
    /// The observations the fit used: all but the moonlit ones of a filter
    /// without a scale.
    pub used: Vec<bool>,
    pub scatter: Scatter,
}

/// Fit the sky to `observations` of `levels` dark levels through `filters`
/// filters. Every dark level must have frames with the Moon down.
///
/// Which filters have a scale is settled first, with the extinction at its
/// typical value: a filter whose moonlight is too faint in its frames to
/// fix a scale loses it, with its moonlit frames, and what is left is
/// fitted again. The extinction is fitted last, from there, and that fit
/// is taken only when the frames fix the extinction. A free extinction and
/// the scales trade against each other without end where they do not.
///
/// # Errors
///
/// [`FitError`] when the fit at the typical extinction does not settle.
pub fn fit(observations: &[Observation], levels: usize, filters: usize) -> Result<Fit, FitError> {
    let mut scaled: Vec<bool> = (0..filters)
        .map(|filter| {
            observations
                .iter()
                .any(|o| o.filter == filter && o.geometry.moon().is_some())
        })
        .collect();
    let mut holds_airmass = false;
    loop {
        let used: Vec<bool> = observations
            .iter()
            .map(|o| {
                o.geometry.moon().is_none() || scaled.get(o.filter).copied().unwrap_or_default()
            })
            .collect();
        let frames: Vec<&Observation> = observations
            .iter()
            .zip(&used)
            .filter_map(|(observation, used)| used.then_some(observation))
            .collect();
        let spans_airmass = (0..levels).any(|level| {
            let airmasses = frames
                .iter()
                .filter(|o| o.level == level)
                .map(|o| o.geometry.airmass().get());
            span(airmasses) >= AIRMASS_SPAN
        });
        let start = Parameters::start(&frames, levels, &scaled)?;
        let free = Free {
            airmass_term: spans_airmass && !holds_airmass,
            extinction: false,
        };
        let settled = settle(&frames, start, free)?;
        if free.airmass_term && !is_fixed(&frames, &settled, free)? {
            debug!("fitting the sky again at the typical airmass term");
            holds_airmass = true;
            continue;
        }

        let telling = telling_moon_airmasses(&frames, &settled, filters)?;
        let mut again = false;
        for (is_scaled, moons) in scaled.iter_mut().zip(&telling) {
            if *is_scaled && moons.len() < SCALE_FRAMES {
                *is_scaled = false;
                again = true;
            }
        }
        if again {
            debug!(?scaled, "fitting the sky again with fewer scales");
            // Other frames, so the airmass term is judged afresh.
            holds_airmass = false;
            continue;
        }

        let spans_moon = telling
            .iter()
            .any(|moons| span(moons.iter().copied()) >= MOON_AIRMASS_SPAN);
        let with_extinction = if spans_moon {
            fit_extinction(&frames, &settled, free)
        } else {
            None
        };
        let extinction_fitted = with_extinction.is_some();
        let settled = with_extinction.unwrap_or(settled);
        return Ok(Fit {
            scatter: scatter(&frames, &settled)?,
            levels: settled.ln_levels.iter().map(|ln| ln.exp()).collect(),
            scales: settled
                .ln_scales
                .iter()
                .map(|ln| ln.map(f64::exp))
                .collect(),
            airmass_term: Shared {
                value: AirmassTerm::try_from(settled.airmass_term)?,
                fitted: free.airmass_term,
            },
            extinction: Shared {
                value: Extinction::try_from(settled.extinction)?,
                fitted: extinction_fitted,
            },
            used,
        });
    }
}

/// The fit with the extinction free, from the one at its typical value;
/// `None` when it does not settle or the frames do not fix what is free.
fn fit_extinction(frames: &[&Observation], typical: &Parameters, free: Free) -> Option<Parameters> {
    let free = Free {
        extinction: true,
        ..free
    };
    let fitted = settle(frames, typical.clone(), free)
        .and_then(|settled| Ok(is_fixed(frames, &settled, free)?.then_some(settled)));
    match fitted {
        Ok(Some(settled)) => Some(settled),
        Ok(None) => {
            debug!("the frames do not fix the extinction; the typical one stands");
            None
        }
        Err(e) => {
            debug!(error = %e, "no fit with the extinction free; the typical one stands");
            None
        }
    }
}

/// The shared terms a fit may move. The scales it has are always free.
#[derive(Debug, Clone, Copy)]
struct Free {
    airmass_term: bool,
    extinction: bool,
}

impl Free {
    /// Each parameter in the order of [`SharedParameter`].
    fn parameters(self, at: &Parameters) -> Vec<bool> {
        let scales = at.ln_scales.iter().map(Option::is_some);
        scales.chain([self.airmass_term, self.extinction]).collect()
    }
}

/// Whether the frames fix each shared term that is `free`, by its standard
/// error at the fit `at`.
fn is_fixed(frames: &[&Observation], at: &Parameters, free: Free) -> Result<bool, UnitError> {
    let normal = Normal::of(frames, at, &free.parameters(at))?;
    // The noise of one frame, by its residuals' median, which an outlier
    // does not move. Never less than the loss takes for noise: a few
    // frames can lie closer to their fit than to the sky.
    let noise = (NORMAL_SPREAD * scatter(frames, at)?.median_abs).max(LOSS_SCALE);
    let within = |parameter: usize, most: f64| {
        normal
            .variance(parameter)
            .is_some_and(|variance| noise * variance.sqrt() <= most)
    };
    let filters = at.ln_scales.len();
    let extinction = at.extinction.min(TYPICAL_EXTINCTION) * EXTINCTION_ERROR;
    Ok((!free.airmass_term || within(filters, AIRMASS_TERM_ERROR))
        && (!free.extinction || within(filters.saturating_add(1), extinction)))
}

#[derive(Debug, Clone, PartialEq)]
struct Parameters {
    ln_levels: Vec<f64>,
    ln_scales: Vec<Option<f64>>,
    airmass_term: f64,
    extinction: f64,
}

/// What the model says of one observation, and how it moves with each
/// parameter the observation depends on.
struct Prediction {
    ln_rate: f64,
    /// The dark sky's part of the rate, which is how the logarithm moves
    /// with the logarithm of the dark level.
    dark_part: f64,
    /// Moonlight's part, 0 without any.
    moon_part: f64,
    by_airmass_term: f64,
    by_extinction: f64,
}

impl Parameters {
    /// Where the fit starts: the typical shared terms, each dark level the
    /// median of its moon-down frames, and each scale the median of what
    /// its moonlit frames read above that.
    fn start(frames: &[&Observation], levels: usize, scaled: &[bool]) -> Result<Self, FitError> {
        let brightening =
            |o: &Observation| TYPICAL_AIRMASS_TERM.mul_add(o.geometry.airmass().get() - 1.0, 1.0);
        let ln_levels: Vec<f64> = (0..levels)
            .map(|level| {
                let dark: Vec<f64> = frames
                    .iter()
                    .filter(|o| o.level == level && o.geometry.moon().is_none())
                    .map(|o| (o.rate / brightening(o)).ln())
                    .collect();
                median(dark).unwrap_or_default()
            })
            .collect();
        let extinction = Extinction::try_from(TYPICAL_EXTINCTION)?;
        let mut ln_scales = Vec::with_capacity(scaled.len());
        for (filter, is_scaled) in scaled.iter().enumerate() {
            if !is_scaled {
                ln_scales.push(None);
                continue;
            }
            let mut readings = Vec::new();
            for o in frames.iter().filter(|o| o.filter == filter) {
                let light = o.geometry.moonlight(extinction)?.get() * o.pixels;
                if light > 0.0 {
                    let level = ln_levels.get(o.level).copied().unwrap_or_default();
                    let above = level.exp().mul_add(-brightening(o), o.rate);
                    readings.push((above.max(0.01 * o.rate) / light).ln());
                }
            }
            ln_scales.push(Some(median(readings).unwrap_or_default()));
        }
        Ok(Self {
            ln_levels,
            ln_scales,
            airmass_term: TYPICAL_AIRMASS_TERM,
            extinction: TYPICAL_EXTINCTION,
        })
    }

    fn predict(&self, o: &Observation) -> Result<Prediction, UnitError> {
        /// The step the extinction's slope is measured over.
        const STEP: f64 = 1e-6;
        let level = self
            .ln_levels
            .get(o.level)
            .copied()
            .unwrap_or_default()
            .exp();
        let past_zenith = o.geometry.airmass().get() - 1.0;
        let dark = level * self.airmass_term.mul_add(past_zenith, 1.0);
        let scale = self.ln_scales.get(o.filter).copied().flatten();
        let light = |extinction: f64| -> Result<f64, UnitError> {
            let sky = o.geometry.moonlight(Extinction::try_from(extinction)?)?;
            Ok(scale.map_or(0.0, |ln| ln.exp() * o.pixels * sky.get()))
        };
        let moon = light(self.extinction)?;
        let brighter = light(self.extinction + STEP)?;
        let rate = dark + moon;
        Ok(Prediction {
            ln_rate: rate.ln(),
            dark_part: dark / rate,
            moon_part: moon / rate,
            by_airmass_term: level * past_zenith / rate,
            by_extinction: (brighter - moon) / STEP / rate,
        })
    }

    /// The loss of the frames, half the soft-L1 one in units of the loss
    /// scale squared.
    fn loss(&self, frames: &[&Observation]) -> Result<f64, UnitError> {
        let mut loss = 0.0;
        for o in frames {
            let z = (o.rate.ln() - self.predict(o)?.ln_rate) / LOSS_SCALE;
            loss += z.mul_add(z, 1.0).sqrt() - 1.0;
        }
        Ok(loss)
    }

    /// `self` moved by `step`, the shared terms kept in their ranges.
    fn moved(&self, step: &Step) -> Self {
        let bounded = |step: f64| step.clamp(-LONGEST_STEP, LONGEST_STEP);
        let by_filter = step.shared.iter().copied();
        let ln_scales: Vec<Option<f64>> = self
            .ln_scales
            .iter()
            .zip(by_filter.chain(std::iter::repeat(0.0)))
            .map(|(ln, step)| ln.map(|ln| ln + bounded(step)))
            .collect();
        let term = |offset: usize| {
            step.shared
                .get(self.ln_scales.len().saturating_add(offset))
                .copied()
                .unwrap_or_default()
        };
        Self {
            ln_levels: self
                .ln_levels
                .iter()
                .zip(&step.levels)
                .map(|(ln, step)| ln + bounded(*step))
                .collect(),
            ln_scales,
            airmass_term: AIRMASS_TERM_RANGE.hold(self.airmass_term + term(0)),
            extinction: EXTINCTION_RANGE.hold(self.extinction + term(1)),
        }
    }
}

/// A parameter that is no dark level, by its place in the equations: the
/// filters' scales, the airmass term, the extinction.
enum SharedParameter {
    Scale(usize),
    AirmassTerm,
    Extinction,
}

impl SharedParameter {
    const fn at(place: usize, filters: usize) -> Self {
        if place < filters {
            Self::Scale(place)
        } else if place == filters {
            Self::AirmassTerm
        } else {
            Self::Extinction
        }
    }
}

/// The step of every parameter: the dark levels, and the others in the
/// order of [`SharedParameter`].
struct Step {
    levels: Vec<f64>,
    shared: Vec<f64>,
}

/// The normal equations, the dark levels' part diagonal.
struct Normal {
    level_weight: Vec<f64>,
    level_pull: Vec<f64>,
    /// How each dark level's equation reaches the shared parameters.
    coupling: Vec<Vec<f64>>,
    shared_weight: Vec<Vec<f64>>,
    shared_pull: Vec<f64>,
}

impl Normal {
    /// The equations at `at`, where a parameter that is not `free` stays.
    fn of(frames: &[&Observation], at: &Parameters, free: &[bool]) -> Result<Self, UnitError> {
        let (levels, shared) = (at.ln_levels.len(), free.len());
        let mut normal = Self {
            level_weight: vec![0.0; levels],
            level_pull: vec![0.0; levels],
            coupling: vec![vec![0.0; shared]; levels],
            shared_weight: vec![vec![0.0; shared]; shared],
            shared_pull: vec![0.0; shared],
        };
        for o in frames {
            let predicted = at.predict(o)?;
            let residual = o.rate.ln() - predicted.ln_rate;
            let z = residual / LOSS_SCALE;
            let weight = z.mul_add(z, 1.0).sqrt().recip();
            let filters = at.ln_scales.len();
            let slopes: Vec<f64> = free
                .iter()
                .enumerate()
                .map(|(parameter, free)| {
                    if *free {
                        match SharedParameter::at(parameter, filters) {
                            SharedParameter::Scale(filter) if filter == o.filter => {
                                predicted.moon_part
                            }
                            SharedParameter::Scale(_) => 0.0,
                            SharedParameter::AirmassTerm => predicted.by_airmass_term,
                            SharedParameter::Extinction => predicted.by_extinction,
                        }
                    } else {
                        0.0
                    }
                })
                .collect();
            let dark = predicted.dark_part;
            if let Some(cell) = normal.level_weight.get_mut(o.level) {
                *cell = (weight * dark).mul_add(dark, *cell);
            }
            if let Some(cell) = normal.level_pull.get_mut(o.level) {
                *cell = (weight * dark).mul_add(residual, *cell);
            }
            if let Some(row) = normal.coupling.get_mut(o.level) {
                add(row, &slopes, weight * dark);
            }
            for (row, slope) in normal.shared_weight.iter_mut().zip(&slopes) {
                add(row, &slopes, weight * slope);
            }
            add(&mut normal.shared_pull, &slopes, weight * residual);
        }
        Ok(normal)
    }

    /// The equations of the shared parameters, the dark levels eliminated:
    /// each diagonal grown by `damping`. `None` for a dark level nothing
    /// depends on.
    fn eliminated(&self, damping: f64) -> Option<(Vec<Vec<f64>>, Vec<f64>)> {
        let grown = |weight: f64| damping.mul_add(weight, weight);
        let mut matrix = self.shared_weight.clone();
        for (index, row) in matrix.iter_mut().enumerate() {
            if let Some(cell) = row.get_mut(index) {
                // A parameter nothing depends on stays where it is.
                *cell = if *cell > 0.0 { grown(*cell) } else { 1.0 };
            }
        }
        let mut pull = self.shared_pull.clone();
        for ((weight, level_pull), coupling) in self
            .level_weight
            .iter()
            .zip(&self.level_pull)
            .zip(&self.coupling)
        {
            let weight = grown(*weight);
            if weight <= 0.0 {
                return None;
            }
            for (row, reach) in matrix.iter_mut().zip(coupling) {
                add(row, coupling, -reach / weight);
            }
            add(&mut pull, coupling, -level_pull / weight);
        }
        Some((matrix, pull))
    }

    /// The variance of a shared parameter whose frames each have a noise of
    /// 1. `None` when the frames do not fix it.
    fn variance(&self, parameter: usize) -> Option<f64> {
        let (matrix, mut pull) = self.eliminated(0.0)?;
        pull.fill(0.0);
        *pull.get_mut(parameter)? = 1.0;
        solve(matrix, pull)?.get(parameter).copied()
    }

    /// The step damped by `damping`. `None` when the equations have no
    /// solution.
    fn step(&self, damping: f64) -> Option<Step> {
        let grown = |weight: f64| damping.mul_add(weight, weight);
        let (matrix, pull) = self.eliminated(damping)?;
        let shared = solve(matrix, pull)?;
        let levels = self
            .level_weight
            .iter()
            .zip(&self.level_pull)
            .zip(&self.coupling)
            .map(|((weight, pull), coupling)| (pull - dot(coupling, &shared)) / grown(*weight))
            .collect();
        Some(Step { levels, shared })
    }
}

/// The parameters of the least loss, from `start`.
fn settle(frames: &[&Observation], start: Parameters, free: Free) -> Result<Parameters, FitError> {
    let mut at = start;
    let mut loss = at.loss(frames)?;
    let mut damping = 1e-3;
    let free = free.parameters(&at);
    let filters = at.ln_scales.len();
    for _ in 0..MAX_STEPS {
        // A shared term at the end of its range that the frames push
        // further out is held there, so the others settle around it.
        let open = Normal::of(frames, &at, &free)?;
        let held: Vec<bool> = free
            .iter()
            .enumerate()
            .map(|(parameter, free)| {
                let pull = open.shared_pull.get(parameter).copied().unwrap_or_default();
                *free
                    && match SharedParameter::at(parameter, filters) {
                        SharedParameter::Scale(_) => true,
                        SharedParameter::AirmassTerm => {
                            !AIRMASS_TERM_RANGE.ends(at.airmass_term, pull)
                        }
                        SharedParameter::Extinction => !EXTINCTION_RANGE.ends(at.extinction, pull),
                    }
            })
            .collect();
        let normal = if held == free {
            open
        } else {
            Normal::of(frames, &at, &held)?
        };
        let mut moved = None;
        for _ in 0..MAX_DAMPINGS {
            let next = normal.step(damping).map(|step| at.moved(&step));
            if let Some(next) = next {
                let next_loss = next.loss(frames)?;
                if next_loss <= loss {
                    moved = Some((next, next_loss));
                    break;
                }
            }
            damping *= 10.0;
        }
        // No step in any length lowers the loss: this is its least.
        let Some((next, next_loss)) = moved else {
            return Ok(at);
        };
        let drop = loss - next_loss;
        at = next;
        loss = next_loss;
        damping = (damping / 10.0).max(1e-9);
        if drop <= SETTLED * (loss + SETTLED) {
            return Ok(at);
        }
    }
    Err(FitError::Unsettled)
}

/// For each filter, the Moon's airmass at each frame whose moonlight is a
/// telling part of the dark sky.
fn telling_moon_airmasses(
    frames: &[&Observation],
    at: &Parameters,
    filters: usize,
) -> Result<Vec<Vec<f64>>, UnitError> {
    let mut telling = vec![Vec::new(); filters];
    let extinction = Extinction::try_from(at.extinction)?;
    for o in frames {
        if o.geometry.moonlight(extinction)?.get() < TELLING_SKY {
            continue;
        }
        let predicted = at.predict(o)?;
        if let (Some(moon), Some(airmasses)) = (o.geometry.moon(), telling.get_mut(o.filter)) {
            if predicted.moon_part >= TELLING_MOONLIGHT * predicted.dark_part {
                airmasses.push(moon.airmass.get());
            }
        }
    }
    Ok(telling)
}

fn scatter(frames: &[&Observation], at: &Parameters) -> Result<Scatter, UnitError> {
    let mut residuals = Vec::with_capacity(frames.len());
    let mut moonlit = Vec::new();
    for o in frames {
        let residual = o.rate.ln() - at.predict(o)?.ln_rate;
        residuals.push(residual);
        if o.geometry.moon().is_some() {
            moonlit.push(residual);
        }
    }
    Ok(Scatter {
        rms: rms(&residuals).unwrap_or_default(),
        moonlit_rms: rms(&moonlit),
        outliers: residuals.iter().filter(|r| r.abs() > OUTLIER).count(),
        median_abs: median(residuals.iter().map(|r| r.abs()).collect()).unwrap_or_default(),
    })
}

/// The values a parameter may take.
struct Range {
    least: f64,
    most: f64,
}

impl Range {
    const fn hold(&self, value: f64) -> f64 {
        value.clamp(self.least, self.most)
    }

    /// Whether `value` is at an end of the range and `pull` points out.
    fn ends(&self, value: f64, pull: f64) -> bool {
        (value <= self.least && pull < 0.0) || (value >= self.most && pull > 0.0)
    }
}

/// `row += factor × other`.
fn add(row: &mut [f64], other: &[f64], factor: f64) {
    for (cell, value) in row.iter_mut().zip(other) {
        *cell += factor * value;
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// Solve `matrix × x = pull` for a symmetric positive definite matrix by
/// Gaussian elimination, which needs no pivoting there. `None` for a
/// matrix that is not one.
fn solve(mut matrix: Vec<Vec<f64>>, mut pull: Vec<f64>) -> Option<Vec<f64>> {
    let size = pull.len();
    for column in 0..size {
        let (upper, lower) = matrix.split_at_mut(column.checked_add(1)?);
        let pivot_row = upper.last()?;
        let pivot = pivot_row.get(column).copied()?;
        if !pivot.is_finite() || pivot <= 0.0 {
            return None;
        }
        let pivot_pull = pull.get(column).copied()?;
        for (row, value) in lower.iter_mut().zip(pull.iter_mut().skip(column).skip(1)) {
            let factor = row.get(column).copied()? / pivot;
            add(row, pivot_row, -factor);
            *value = factor.mul_add(-pivot_pull, *value);
        }
    }
    let mut solution = vec![0.0; size];
    for column in (0..size).rev() {
        let row = matrix.get(column)?;
        let known = dot(row, &solution);
        let value = (pull.get(column)? - known) / row.get(column)?;
        *solution.get_mut(column)? = value;
    }
    Some(solution)
}

/// The middle of `values`, the mean of the two middle ones of an even
/// number; `None` of none.
#[must_use]
pub fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    let upper = values.get(middle).copied()?;
    if values.len().is_multiple_of(2) {
        let lower = values.get(middle.checked_sub(1)?).copied()?;
        Some(f64::midpoint(lower, upper))
    } else {
        Some(upper)
    }
}

/// `None` of no values.
fn rms(values: &[f64]) -> Option<f64> {
    let count = f64::from(
        u32::try_from(values.len())
            .ok()
            .filter(|count| *count > 0)?,
    );
    Some((dot(values, values) / count).sqrt())
}

/// The distance from the least to the greatest; 0 of fewer than two.
fn span(values: impl Iterator<Item = f64>) -> f64 {
    let (least, most) = values.fold((f64::INFINITY, f64::NEG_INFINITY), |(least, most), v| {
        (least.min(v), most.max(v))
    });
    (most - least).max(0.0)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use rand::rngs::SmallRng;
    use rand::{RngExt as _, SeedableRng as _};
    use rp_ephemeris::{AltAz, IcrsCoord, MoonInfo};
    use rp_exposure_model::Airmass;

    /// A sky to make frames of.
    struct Sky {
        levels: Vec<(usize, f64)>,
        scales: Vec<f64>,
        airmass_term: f64,
        extinction: f64,
        noise: f64,
        rng: SmallRng,
    }

    impl Sky {
        fn between(&mut self, least: f64, most: f64) -> f64 {
            least + (most - least) * self.rng.random::<f64>()
        }

        fn normal(&mut self) -> f64 {
            let radius = 1.0 - self.rng.random::<f64>();
            let turn = self.rng.random::<f64>() * std::f64::consts::TAU;
            (-2.0 * radius.ln()).sqrt() * turn.cos()
        }

        /// A frame of a dark level, with the Moon at the altitude,
        /// separation and lit fraction given, or 20° down.
        fn frame(&mut self, level: usize, altitude: f64, moon: Option<[f64; 3]>) -> Observation {
            let [moon_altitude, separation, lit] = moon.unwrap_or([-20.0, 60.0, 0.5]);
            let at = |altitude_degrees| AltAz {
                altitude_degrees,
                azimuth_degrees: 0.0,
            };
            let info = MoonInfo {
                coords: IcrsCoord {
                    ra_hours: 0.0,
                    dec_degrees: 0.0,
                },
                alt_az: at(moon_altitude),
                phase_degrees: (1.0 - 2.0 * lit).acos().to_degrees(),
                illumination_fraction: lit,
            };
            let geometry = SkyGeometry::from_positions(at(altitude), &info, separation).unwrap();
            let (filter, dark) = self.levels[level];
            let moonlight = geometry
                .moonlight(Extinction::try_from(self.extinction).unwrap())
                .unwrap()
                .get();
            let airmass: Airmass = geometry.airmass();
            let clean = dark * (1.0 + self.airmass_term * (airmass.get() - 1.0))
                + self.scales[filter] * moonlight;
            Observation {
                level,
                filter,
                pixels: 1.0,
                rate: clean * (self.noise * self.normal()).exp(),
                geometry,
            }
        }

        /// A frame at the geometry the study's rig took its own at: the
        /// target between airmass 1 and 3, the Moon 14 to 100 % lit, 18 to
        /// 96° away and 5 to 70° up.
        fn study_frame(&mut self, level: usize, moonlit: bool) -> Observation {
            let airmass = self.between(1.0, 3.0);
            let altitude = (1.0 / airmass).asin().to_degrees();
            let moon = moonlit.then(|| {
                [
                    self.between(5.0, 70.0),
                    self.between(18.0, 96.0),
                    self.between(0.14, 1.0),
                ]
            });
            self.frame(level, altitude, moon)
        }
    }

    fn assert_near(what: &str, value: f64, truth: f64, tolerance: f64) {
        let off = value / truth - 1.0;
        assert!(
            off.abs() <= tolerance,
            "{what}: {value} is {:.1} % off {truth}",
            off * 100.0
        );
    }

    /// The study's frames in number and geometry: 567, 206 of them moonlit,
    /// over nine dark levels in three filters, with its c, k and 4.5 % of
    /// scatter, and one in 25 half again too bright.
    #[test]
    fn the_studys_sky_is_recovered_from_noisy_frames_with_outliers() {
        for seed in 0..8 {
            let mut sky = Sky {
                levels: vec![
                    (0, 0.017),
                    (0, 0.028),
                    (0, 0.012),
                    (0, 0.020),
                    (1, 0.25),
                    (1, 0.20),
                    (2, 0.22),
                    (2, 0.30),
                    (2, 0.18),
                ],
                scales: vec![6.4e-5, 0.0065, 0.0040],
                airmass_term: 0.37,
                extinction: 0.061,
                noise: 0.045,
                rng: SmallRng::seed_from_u64(seed),
            };
            let mut frames = Vec::new();
            for index in 0..567 {
                let mut frame = sky.study_frame(index % 9, index >= 361);
                if index % 25 == 3 {
                    frame.rate *= 1.5;
                }
                frames.push(frame);
            }
            let fit = fit(&frames, 9, 3).unwrap();
            assert!(fit.airmass_term.fitted && fit.extinction.fitted);
            assert_near("c", fit.airmass_term.value.get(), 0.37, 0.06);
            assert_near("k", fit.extinction.value.get(), 0.061, 0.12);
            for (level, (_, truth)) in fit.levels.iter().zip(&sky.levels) {
                assert_near("b", *level, *truth, 0.03);
            }
            for (scale, truth) in fit.scales.iter().zip(&sky.scales) {
                // The scattering of thin air goes as k, so what the frames
                // fix is the product, and s alone less well.
                let product = scale.unwrap() * fit.extinction.value.get();
                assert_near("s × k", product, truth * 0.061, 0.04);
            }
            assert_eq!(fit.scatter.outliers, 23);
            assert!(fit.used.iter().all(|used| *used));
        }
    }

    /// A sky without noise in one filter, over the dark levels given.
    fn clean_sky(levels: &[f64]) -> Sky {
        Sky {
            levels: levels.iter().map(|level| (0, *level)).collect(),
            scales: vec![0.001],
            airmass_term: 0.5,
            extinction: 0.2,
            noise: 0.0,
            rng: SmallRng::seed_from_u64(1),
        }
    }

    #[test]
    fn frames_of_the_model_itself_give_its_parameters_back() {
        let mut sky = clean_sky(&[0.05, 0.2]);
        let mut frames: Vec<Observation> = (0..40)
            .map(|index| sky.study_frame(index % 2, index >= 20))
            .collect();
        // A binned pixel collects the moonlight of four.
        let lit = frames.last_mut().unwrap();
        let dark = 0.2 * (1.0 + 0.5 * (lit.geometry.airmass().get() - 1.0));
        lit.rate = dark + 4.0 * (lit.rate - dark);
        lit.pixels = 4.0;
        let fit = fit(&frames, 2, 1).unwrap();
        assert_near("b", fit.levels[0], 0.05, 1e-4);
        assert_near("b", fit.levels[1], 0.2, 1e-4);
        assert_near("s", fit.scales[0].unwrap(), 0.001, 1e-3);
        assert_near("c", fit.airmass_term.value.get(), 0.5, 1e-3);
        assert_near("k", fit.extinction.value.get(), 0.2, 1e-3);
        assert!(fit.scatter.rms < 1e-4, "{:?}", fit.scatter);
        assert!(fit.scatter.moonlit_rms.unwrap() < 1e-4);
    }

    #[test]
    fn dark_frames_at_one_airmass_fix_the_dark_level_alone() {
        let mut sky = clean_sky(&[0.05]);
        let frames: Vec<Observation> = (0..3).map(|_| sky.frame(0, 89.9, None)).collect();
        let fit = fit(&frames, 1, 1).unwrap();
        assert_near("b", fit.levels[0], 0.05, 1e-6);
        assert_eq!(fit.scales, [None]);
        assert_eq!(fit.airmass_term.value.get(), TYPICAL_AIRMASS_TERM);
        assert_eq!(fit.extinction.value.get(), TYPICAL_EXTINCTION);
        assert!(!fit.airmass_term.fitted && !fit.extinction.fitted);
        assert_eq!(fit.scatter.moonlit_rms, None);
    }

    /// The study's R frames: a thin crescent low in the west, and a glow
    /// near the horizon that outshines it.
    #[test]
    fn a_crescents_frames_fix_no_scale_and_are_left_out() {
        let mut sky = clean_sky(&[0.05]);
        let mut frames: Vec<Observation> = (0..24)
            .map(|index| sky.frame(0, 40.0 + 2.0 * f64::from(index), None))
            .collect();
        for _ in 0..4 {
            let mut low = sky.frame(0, 20.0, Some([12.0, 40.0, 0.08]));
            low.rate *= 1.8;
            frames.push(low);
        }
        let fit = fit(&frames, 1, 1).unwrap();
        assert_eq!(fit.scales, [None]);
        assert_eq!(fit.used.iter().filter(|used| !**used).count(), 4);
        assert_near("b", fit.levels[0], 0.05, 1e-4);
        assert_near("c", fit.airmass_term.value.get(), 0.5, 1e-3);
    }

    #[test]
    fn a_moon_at_one_airmass_fixes_the_scale_at_the_typical_extinction() {
        let mut sky = clean_sky(&[0.05]);
        sky.extinction = TYPICAL_EXTINCTION;
        sky.airmass_term = TYPICAL_AIRMASS_TERM;
        let mut frames: Vec<Observation> = (0..4)
            .map(|index| sky.frame(0, 40.0 + 12.0 * f64::from(index), None))
            .collect();
        for separation in [40.0, 60.0, 80.0] {
            frames.push(sky.frame(0, 60.0, Some([50.0, separation, 0.9])));
        }
        let fit = fit(&frames, 1, 1).unwrap();
        assert!(!fit.extinction.fitted);
        assert_near("s", fit.scales[0].unwrap(), 0.001, 1e-3);
        // Two moonlit frames are one too few.
        frames.pop();
        let fit = super::fit(&frames, 1, 1).unwrap();
        assert_eq!(fit.scales, [None]);
    }

    /// Frames that brighten toward the zenith ask for a term below 0.
    #[test]
    fn a_shared_term_stops_at_the_end_of_its_range() {
        let mut sky = clean_sky(&[0.05]);
        sky.airmass_term = -0.2;
        let frames: Vec<Observation> = (0..40)
            .map(|index| sky.frame(0, 25.0 + 1.5 * f64::from(index), None))
            .collect();
        let fit = fit(&frames, 1, 1).unwrap();
        assert_eq!(fit.airmass_term.value.get(), 0.0);
        assert!(fit.airmass_term.fitted);
    }

    /// A target of 0.05 e⁻/s at the study's c, k and noise: 30 frames with
    /// the Moon down and `moonlit` with it between the altitudes given.
    fn narrow_moon(seed: u64, moonlit: usize, least: f64, most: f64) -> Vec<Observation> {
        let mut sky = clean_sky(&[0.05]);
        sky.airmass_term = 0.37;
        sky.extinction = 0.061;
        sky.noise = 0.045;
        sky.rng = SmallRng::seed_from_u64(seed);
        (0..moonlit.saturating_add(30))
            .map(|index| {
                let altitude = sky.between(35.0, 85.0);
                let moon = (index >= 30).then(|| {
                    [
                        sky.between(least, most),
                        sky.between(30.0, 96.0),
                        sky.between(0.5, 1.0),
                    ]
                });
                sky.frame(0, altitude, moon)
            })
            .collect()
    }

    /// With the Moon's altitudes this close, the frames say little of the
    /// extinction. The moonlight scale stands all the same, and the
    /// moonlit sky the fit answers is the one that was made.
    #[test]
    fn moonlit_frames_over_a_narrow_range_of_altitudes_always_give_a_scale() {
        let mut worst: f64 = 0.0;
        for (moonlit, least, most) in [
            (30, 35.0, 65.0),
            (4, 35.0, 65.0),
            (10, 35.0, 65.0),
            (30, 25.0, 70.0),
            (10, 25.0, 70.0),
            (4, 25.0, 70.0),
        ] {
            let (mut unsettled, mut unscaled, mut freed) = (0, 0, 0);
            for seed in 0..200 {
                let frames = narrow_moon(seed, moonlit, least, most);
                match fit(&frames, 1, 1) {
                    Err(_) => unsettled += 1,
                    Ok(fit) => match fit.scales[0] {
                        None => unscaled += 1,
                        Some(scale) => {
                            freed += usize::from(fit.extinction.fitted);
                            // The Moon in the middle of the range it was seen in.
                            let seen = narrow_moon(1000, 1, 45.0, 50.0).pop().unwrap();
                            let light = |k| {
                                let k = Extinction::try_from(k).unwrap();
                                seen.geometry.moonlight(k).unwrap().get()
                            };
                            let found = scale * light(fit.extinction.value.get());
                            worst = worst.max((found / (0.001 * light(0.061))).ln().abs());
                        }
                    },
                }
            }
            assert_eq!(
                (unsettled, unscaled, freed),
                (0, 0, 0),
                "{moonlit} moonlit frames, the Moon at {least} to {most}°"
            );
        }
        assert!(worst < 0.15, "the moonlit sky was off by {worst}");
    }

    /// A moonlight that never shows in the frames: the scale falls toward 0
    /// and the filter ends without one.
    #[test]
    fn moonlight_that_adds_nothing_costs_the_scale_and_not_the_fit() {
        for seed in 0..50 {
            let mut frames = narrow_moon(seed, 30, 5.0, 70.0);
            let dark: Vec<f64> = frames.iter().take(30).map(|o| o.rate).collect();
            for (frame, rate) in frames.iter_mut().skip(30).zip(dark) {
                frame.rate = rate;
            }
            let fit = fit(&frames, 1, 1).unwrap();
            assert_eq!(fit.scales, [None], "seed {seed}");
            assert_near("b", fit.levels[0], 0.05, 0.1);
        }
    }

    /// Frames over a third of an airmass fix the airmass term only when
    /// there are enough of them.
    #[test]
    fn the_airmass_term_is_fitted_only_when_the_frames_fix_it() {
        for (count, is_fixed) in [(3, false), (8, false), (200, true)] {
            let mut fitted = 0;
            let (mut lowest, mut highest) = (f64::MAX, 0.0_f64);
            for seed in 0..300 {
                let mut sky = clean_sky(&[0.05]);
                sky.airmass_term = 0.37;
                sky.noise = 0.045;
                sky.rng = SmallRng::seed_from_u64(seed);
                let frames: Vec<Observation> = (0..count)
                    .map(|index| {
                        let airmass = match index {
                            0 => 1.0,
                            1 => 1.35,
                            _ => sky.between(1.0, 1.35),
                        };
                        sky.frame(0, (1.0 / airmass).asin().to_degrees(), None)
                    })
                    .collect();
                let fit = fit(&frames, 1, 1).unwrap();
                fitted += usize::from(fit.airmass_term.fitted);
                lowest = lowest.min(fit.airmass_term.value.get());
                highest = highest.max(fit.airmass_term.value.get());
            }
            assert_eq!(fitted, if is_fixed { 300 } else { 0 }, "{count} frames");
            assert!(lowest > 0.17 && highest < 0.57, "{lowest} to {highest}");
        }
    }

    #[test]
    fn a_median_is_the_middle_or_between_the_two_middle_ones() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(Vec::new()), None);
    }

    #[test]
    fn equations_are_solved_and_a_matrix_that_is_not_positive_is_none() {
        let solution = solve(vec![vec![4.0, 2.0], vec![2.0, 3.0]], vec![10.0, 9.0]).unwrap();
        assert!((solution[0] - 1.5).abs() < 1e-12 && (solution[1] - 2.0).abs() < 1e-12);
        assert_eq!(
            solve(vec![vec![1.0, 1.0], vec![1.0, 1.0]], vec![1.0, 1.0]),
            None
        );
    }
}
