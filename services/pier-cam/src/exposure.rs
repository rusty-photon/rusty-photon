//! Exposure control (docs/services/pier-cam.md § Exposure control): the
//! next frame's exposure and gain from the frame just taken, a pure
//! function of the frames, the limits and the measured gain step.
//!
//! The mean is held at the target with exposure first, since a longer
//! exposure collects more light where gain only amplifies it, and gain only
//! once exposure is at its longest. What one gain step is worth, `f`, is
//! measured from the frames rather than modelled.

use std::time::Duration;

use crate::config::CaptureConfig;

/// The mean, as a fraction of full scale, at which a frame is taken as
/// saturated: it says nothing about how far over it is.
pub const SATURATED: f64 = 0.9;

/// What a saturated frame is taken as asking for: 8× less.
const SATURATED_RATIO: f64 = 1.0 / 8.0;

/// `f` until one is measured.
pub const DEFAULT_FACTOR: f64 = 2.0;

/// The range `f` is held in.
pub const MIN_FACTOR: f64 = 1.05;
pub const MAX_FACTOR: f64 = 4.0;

/// The exposure deadband: `r` within 10% of 1.
const EXPOSURE_DEADBAND: f64 = 0.1;

/// The most exposure changes in one frame, either way, but for a saturated
/// frame's shortening.
const MAX_EXPOSURE_FACTOR: f64 = 4.0;

/// The most gain steps in one frame, either way.
const MAX_GAIN_STEPS: i32 = 4;

/// A frame's exposure and gain. A camera with no gain range has no gain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub exposure: Duration,
    pub gain: Option<i32>,
}

/// The gain's range and its step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GainLimits {
    pub min: i32,
    pub max: i32,
    pub step: i32,
}

/// The ranges the loop holds exposure and gain in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub exposure_min: Duration,
    pub exposure_max: Duration,
    /// `None` for a camera with no gain range: exposure alone holds the
    /// mean.
    pub gain: Option<GainLimits>,
}

/// `value` held between `low` and `high`; `high` when they cross.
fn within<T: Ord>(value: T, low: T, high: T) -> T {
    value.max(low).min(high)
}

impl Limits {
    /// The configuration's ranges inside the camera's: its exposure range
    /// (`ExposureMin`, `ExposureMax`) and its gain range (`GainMin`,
    /// `GainMax`), `None` when it has none. Returns the limits and a line for
    /// each configured gain bound the camera's range narrowed, or that a
    /// camera without a gain range leaves unused.
    #[must_use]
    pub fn for_camera(
        capture: &CaptureConfig,
        camera_exposure: (Duration, Duration),
        camera_gain: Option<(i32, i32)>,
    ) -> (Self, Vec<String>) {
        let (low, high) = (
            camera_exposure.0.min(camera_exposure.1),
            camera_exposure.0.max(camera_exposure.1),
        );
        let exposure_min = within(capture.exposure_min.get(), low, high);
        let exposure_max = within(capture.longest_exposure(), low, high).max(exposure_min);
        let mut notes = Vec::new();
        let gain = if let Some((first, second)) = camera_gain {
            let (low, high) = (first.min(second), first.max(second));
            let mut bound = |name: &str, configured: Option<i32>, camera: i32| match configured {
                Some(value) if !(low..=high).contains(&value) => {
                    let narrowed = within(value, low, high);
                    notes.push(format!(
                        "capture.{name} {value} lies outside the camera's gain range \
                         {low} to {high}; {narrowed} is used"
                    ));
                    narrowed
                }
                Some(value) => value,
                None => camera,
            };
            let min = bound("gain_min", capture.gain_min, low);
            let max = bound("gain_max", capture.gain_max, high).max(min);
            Some(GainLimits {
                min,
                max,
                step: capture.gain_step.get(),
            })
        } else {
            for (name, configured) in [
                ("gain_min", capture.gain_min),
                ("gain_max", capture.gain_max),
            ] {
                if let Some(value) = configured {
                    notes.push(format!(
                        "capture.{name} {value} is unused: the camera has no gain range"
                    ));
                }
            }
            None
        };
        (
            Self {
                exposure_min,
                exposure_max,
                gain,
            },
            notes,
        )
    }
}

/// What one gain step brightens a frame by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainFactor {
    pub value: f64,
    /// Whether it was measured from the frames, rather than the default.
    pub measured: bool,
}

impl Default for GainFactor {
    fn default() -> Self {
        Self {
            value: DEFAULT_FACTOR,
            measured: false,
        }
    }
}

/// The controller: the target, the limits, `f`, and the frame before.
#[derive(Debug, Clone)]
pub struct Controller {
    target: f64,
    limits: Limits,
    factor: GainFactor,
    /// The last frame's setting and mean.
    previous: Option<(Setting, f64)>,
}

impl Controller {
    /// A controller holding the mean at `target` within `limits`, starting
    /// from the `f` measured before, when one was.
    #[must_use]
    pub fn new(target: f64, limits: Limits, measured: Option<f64>) -> Self {
        let factor = measured
            .filter(|f| f.is_finite())
            .map_or_else(GainFactor::default, |f| GainFactor {
                value: f.clamp(MIN_FACTOR, MAX_FACTOR),
                measured: true,
            });
        Self {
            target,
            limits,
            factor,
            previous: None,
        }
    }

    #[must_use]
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    #[must_use]
    pub const fn factor(&self) -> GainFactor {
        self.factor
    }

    /// The first frame's setting: `saved`, the night's last, held within the limits, or the
    /// shortest exposure at the lowest gain.
    #[must_use]
    pub fn start(&self, saved: Option<Setting>) -> Setting {
        let Limits {
            exposure_min,
            exposure_max,
            gain,
        } = self.limits;
        Setting {
            exposure: saved.map_or(exposure_min, |saved| {
                within(saved.exposure, exposure_min, exposure_max)
            }),
            gain: gain.map(|limits| {
                saved
                    .and_then(|saved| saved.gain)
                    .map_or(limits.min, |gain| within(gain, limits.min, limits.max))
            }),
        }
    }

    /// The next frame's setting after a frame taken at `taken` whose mean
    /// raw pixel is `mean` of full scale. The first rule that applies
    /// decides (docs/services/pier-cam.md § Exposure control).
    pub fn next(&mut self, taken: Setting, mean: f64) -> Setting {
        let mean = if mean.is_finite() { mean.max(0.0) } else { 0.0 };
        self.learn(taken, mean);
        self.previous = Some((taken, mean));
        // Rule 1: a saturated frame asks for 8× less, through rule 4.
        let saturated = mean >= SATURATED;
        let ratio = if saturated {
            SATURATED_RATIO
        } else if mean > 0.0 {
            self.target / mean
        } else {
            f64::INFINITY
        };
        let gain = taken.gain.zip(self.limits.gain);
        if ratio > 1.0 {
            self.brighter(taken, mean, ratio, gain)
        } else if ratio < 1.0 {
            self.darker(taken, ratio, saturated, gain)
        } else {
            taken
        }
    }

    /// Rule 3, with rule 2's deadbands: exposure up to its longest, then
    /// gain.
    fn brighter(
        &self,
        taken: Setting,
        mean: f64,
        ratio: f64,
        gain: Option<(i32, GainLimits)>,
    ) -> Setting {
        if taken.exposure < self.limits.exposure_max {
            if ratio - 1.0 <= EXPOSURE_DEADBAND {
                return taken;
            }
            return Setting {
                exposure: self.scaled(taken.exposure, ratio.min(MAX_EXPOSURE_FACTOR)),
                ..taken
            };
        }
        let Some((current, limits)) = gain.filter(|(current, limits)| *current < limits.max) else {
            return taken;
        };
        if ratio <= self.factor.value.sqrt() {
            return taken;
        }
        // A step whose predicted mean would reach saturation is not taken:
        // the frame is held below the target rather than stepped into
        // rule 1 and back.
        let steps = (1..=self.steps(ratio))
            .rev()
            .find(|steps| mean * self.factor.value.powi(*steps) < SATURATED);
        steps.map_or(taken, |steps| Setting {
            gain: Some(
                current
                    .saturating_add(steps.saturating_mul(limits.step))
                    .min(limits.max),
            ),
            ..taken
        })
    }

    /// Rule 4, with rule 2's deadbands for a frame that is not saturated:
    /// gain down to its lowest, then exposure.
    fn darker(
        &self,
        taken: Setting,
        ratio: f64,
        saturated: bool,
        gain: Option<(i32, GainLimits)>,
    ) -> Setting {
        if let Some((current, limits)) = gain.filter(|(current, limits)| *current > limits.min) {
            if !saturated && ratio >= self.factor.value.sqrt().recip() {
                return taken;
            }
            let steps = self.steps(ratio.recip());
            return Setting {
                gain: Some(
                    current
                        .saturating_sub(steps.saturating_mul(limits.step))
                        .max(limits.min),
                ),
                ..taken
            };
        }
        if !saturated && 1.0 - ratio <= EXPOSURE_DEADBAND {
            return taken;
        }
        // A saturated frame's shortening has no 4× limit.
        let scale = if saturated {
            ratio
        } else {
            ratio.max(MAX_EXPOSURE_FACTOR.recip())
        };
        Setting {
            exposure: self.scaled(taken.exposure, scale),
            ..taken
        }
    }

    /// The gain steps nearest to `ratio` at `f` per step: at least one and
    /// at most [`MAX_GAIN_STEPS`].
    fn steps(&self, ratio: f64) -> i32 {
        let nearest = ratio.log(self.factor.value).round();
        (1..=MAX_GAIN_STEPS)
            .find(|steps| f64::from(*steps) >= nearest)
            .unwrap_or(MAX_GAIN_STEPS)
    }

    /// `exposure` times `scale`, to the whole microsecond, held within the
    /// limits.
    fn scaled(&self, exposure: Duration, scale: f64) -> Duration {
        let scaled = Duration::try_from_secs_f64(exposure.as_secs_f64() * scale)
            .unwrap_or(self.limits.exposure_max);
        within(
            whole_micros(scaled),
            self.limits.exposure_min,
            self.limits.exposure_max,
        )
    }

    /// Learn `f` from a gain-only change between the frame before and
    /// `taken`: the ratio of their means per step, held between
    /// [`MIN_FACTOR`] and [`MAX_FACTOR`]; or, from a frame that saturated
    /// right after gain rose, the least `f` can have been.
    fn learn(&mut self, taken: Setting, mean: f64) {
        let Some((before, before_mean)) = self.previous else {
            return;
        };
        let (Some(gain), Some(before_gain), Some(limits)) =
            (taken.gain, before.gain, self.limits.gain)
        else {
            return;
        };
        if before.exposure != taken.exposure
            || gain == before_gain
            || before_mean <= 0.0
            || before_mean >= SATURATED
        {
            return;
        }
        let steps = f64::from(gain.saturating_sub(before_gain)) / f64::from(limits.step);
        if mean < SATURATED {
            if mean <= 0.0 {
                return;
            }
            let factor = (mean / before_mean).powf(steps.recip());
            if factor.is_finite() {
                self.factor = GainFactor {
                    value: factor.clamp(MIN_FACTOR, MAX_FACTOR),
                    measured: true,
                };
            }
        } else if steps > 0.0 {
            let bound = (SATURATED / before_mean).powf(steps.recip());
            if bound.is_finite() && self.factor.value < bound {
                self.factor = GainFactor {
                    value: bound.clamp(MIN_FACTOR, MAX_FACTOR),
                    measured: true,
                };
            }
        }
    }
}

/// `duration` to the nearest whole microsecond.
fn whole_micros(duration: Duration) -> Duration {
    let rounded = duration.saturating_add(Duration::from_nanos(500));
    Duration::from_micros(u64::try_from(rounded.as_micros()).unwrap_or(u64::MAX))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests;
