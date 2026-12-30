//! The `planner` block of rp's config (rp.md § Decision Logic and
//! § Moon Avoidance).
//!
//! The block takes seven keys and refuses any other, so a misspelled
//! `moon_avoidance` fails the load instead of leaving Moon avoidance off.
//! Each value is checked as it is read: an altitude knob out of
//! [−90, 90] or not a number, an acquisition margin that is not a
//! humantime duration of at most an hour, a meridian hold whose `before`
//! or `after` is not one of at most 2 hours, a mosaic panel's block that is
//! not one of at most 12 hours, a swamp target outside [1, 100], a margin
//! outside [0, 1], a Moon rule out of range or missing a
//! key, a Moon budget below 1, a Moon-down reach outside [0, 90], a haze
//! hold that is not a duration of at most 12 hours, fails the load naming
//! it. That the panel's block is at least the acquisition margin is checked with
//! the whole config (`validate_config`).

use std::collections::BTreeMap;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The `planner` block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlannerConfig {
    /// The planner-wide altitude floor (rp.md § Decision Logic bullet
    /// 1); 20° when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_altitude_degrees: Option<MinAltitudeDegrees>,
    /// The Sun limit (bullet 1); −18°, astronomical twilight, when
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sun_altitude_degrees: Option<MaxSunAltitudeDegrees>,
    /// How long a new target's acquisition takes ahead of its first
    /// frame, added to its window (bullet 1) and kept clear of the
    /// meridian (bullet 5); 5 minutes when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub acquisition_margin: Option<AcquisitionMargin>,
    /// How long a target the caller would acquire waits round its
    /// transit on a mount that changes pier side (bullet 5); from 30
    /// minutes ahead of the transit to 5 minutes past it when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meridian_hold: Option<MeridianHoldConfig>,
    /// The shortest block a mosaic's panel is given in a night (rp.md
    /// § Mosaic Blocks); 30 minutes when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub min_panel_block: Option<MinPanelBlock>,
    /// How far the sky must swamp the read noise in a time goal's sub
    /// (rp.md § The Sub Length).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_length: Option<SubLengthConfig>,
    /// The per-filter Moon rules (rp.md § Moon Avoidance). Unset, no
    /// goal is held back for the Moon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moon_avoidance: Option<MoonAvoidanceConfig>,
}

/// A planner altitude knob's value: a number of degrees in [−90, 90].
/// Read from any JSON value, so a value that is not a number fails with
/// the same message, naming `key`, as one out of range.
fn altitude_knob(key: &str, value: &Value) -> Result<f64, String> {
    match value.as_f64() {
        Some(v) if (-90.0..=90.0).contains(&v) => Ok(v),
        _ => Err(format!(
            "planner.{key} must be a number of degrees in [-90, 90]; got {value}"
        )),
    }
}

/// `planner.min_altitude_degrees`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
pub struct MinAltitudeDegrees(f64);

impl MinAltitudeDegrees {
    /// The floor in degrees.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<Value> for MinAltitudeDegrees {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        altitude_knob("min_altitude_degrees", &value).map(Self)
    }
}

/// `planner.max_sun_altitude_degrees`. 90 turns the Sun limit off, since
/// no Sun altitude exceeds it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
pub struct MaxSunAltitudeDegrees(f64);

impl MaxSunAltitudeDegrees {
    /// The limit in degrees.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<Value> for MaxSunAltitudeDegrees {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        altitude_knob("max_sun_altitude_degrees", &value).map(Self)
    }
}

/// `planner.acquisition_margin`: a humantime duration (`"5m"`, `"300s"`).
///
/// Read from any JSON value, so a value that is not a string fails with
/// the same message, naming the key, as a string that is not a duration.
/// It is at most [`MAX_ACQUISITION_MARGIN`]. `"0s"` leaves the
/// acquisition out of a new target's window, and lets the target be
/// acquired right up to its transit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "String")]
pub struct AcquisitionMargin(Duration);

impl AcquisitionMargin {
    /// The margin as a duration.
    #[must_use]
    pub const fn value(self) -> Duration {
        self.0
    }
}

/// The longest `planner.acquisition_margin`.
///
/// No acquisition takes an hour, so a longer value is a slip (`"5h"` for
/// `"5m"`) that would judge every new target hours ahead and leave the
/// night target-less: it fails the load instead.
pub const MAX_ACQUISITION_MARGIN: Duration = Duration::from_secs(3600);

impl TryFrom<Value> for AcquisitionMargin {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        value
            .as_str()
            .and_then(|text| humantime::parse_duration(text).ok())
            .filter(|margin| *margin <= MAX_ACQUISITION_MARGIN)
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "planner.acquisition_margin must be a duration of at most 1h, such as \"5m\"; got {value}"
                )
            })
    }
}

impl From<AcquisitionMargin> for String {
    fn from(margin: AcquisitionMargin) -> Self {
        humantime::format_duration(margin.0).to_string()
    }
}

/// `planner.meridian_hold`: how long a target the caller would acquire
/// waits round its transit, on a mount that changes pier side, while the
/// current target can go on (rp.md § Decision Logic bullet 5).
///
/// The part of it in which the target would cross the meridian while it
/// is acquired holds with no current target too.
///
/// The block takes `before` and `after` and refuses any other key. A key
/// left out takes its default; both at `"0s"` leave nothing waiting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeridianHoldConfig {
    /// How long ahead of its transit a new target starts to wait;
    /// [`DEFAULT_MERIDIAN_HOLD_BEFORE`] when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub before: Option<MeridianHoldBefore>,
    /// How long past its transit it goes on waiting;
    /// [`DEFAULT_MERIDIAN_HOLD_AFTER`] when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub after: Option<MeridianHoldAfter>,
}

impl MeridianHoldConfig {
    /// How long ahead of its transit a new target starts to wait.
    #[must_use]
    pub fn before(&self) -> Duration {
        self.before
            .map_or(DEFAULT_MERIDIAN_HOLD_BEFORE, |before| before.0)
    }

    /// How long past its transit a new target goes on waiting.
    #[must_use]
    pub fn after(&self) -> Duration {
        self.after
            .map_or(DEFAULT_MERIDIAN_HOLD_AFTER, |after| after.0)
    }
}

/// The default `planner.meridian_hold.before`: half an hour, the width of
/// the transit tie band, which is the planner's own measure of the hour
/// angle that costs a frame nothing.
pub const DEFAULT_MERIDIAN_HOLD_BEFORE: Duration = Duration::from_mins(30);

/// The default `planner.meridian_hold.after`: five minutes, room for a
/// mount whose driver reads a target's crossing later than the planner
/// does (one that precesses catalogue coordinates to the date).
pub const DEFAULT_MERIDIAN_HOLD_AFTER: Duration = Duration::from_mins(5);

/// The longest `planner.meridian_hold.before` or `.after`.
///
/// Two hours ahead covers every handover the tie band makes between
/// targets up to 4.5 h of right ascension apart, so a longer value is a
/// slip (`"5h"` for `"5m"`) that would keep every new target waiting
/// hours round its transit: it fails the load instead.
pub const MAX_MERIDIAN_HOLD: Duration = Duration::from_hours(2);

/// One side of `planner.meridian_hold`, read from any JSON value as
/// [`AcquisitionMargin`] is: a humantime duration of at most
/// [`MAX_MERIDIAN_HOLD`], or an error naming `key`.
fn meridian_hold_span(key: &str, value: &Value) -> Result<Duration, String> {
    value
        .as_str()
        .and_then(|text| humantime::parse_duration(text).ok())
        .filter(|span| *span <= MAX_MERIDIAN_HOLD)
        .ok_or_else(|| {
            format!(
                "planner.meridian_hold.{key} must be a duration of at most 2h, such as \"30m\"; got {value}"
            )
        })
}

/// `planner.meridian_hold.before`: a humantime duration (`"30m"`) of at
/// most [`MAX_MERIDIAN_HOLD`]; `"0s"` keeps no target waiting ahead of
/// its transit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "String")]
pub struct MeridianHoldBefore(Duration);

impl TryFrom<Value> for MeridianHoldBefore {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        meridian_hold_span("before", &value).map(Self)
    }
}

impl From<MeridianHoldBefore> for String {
    fn from(before: MeridianHoldBefore) -> Self {
        humantime::format_duration(before.0).to_string()
    }
}

/// `planner.meridian_hold.after`: a humantime duration (`"5m"`) of at
/// most [`MAX_MERIDIAN_HOLD`]; `"0s"` releases a target the moment it
/// crosses the meridian.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "String")]
pub struct MeridianHoldAfter(Duration);

impl TryFrom<Value> for MeridianHoldAfter {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        meridian_hold_span("after", &value).map(Self)
    }
}

impl From<MeridianHoldAfter> for String {
    fn from(after: MeridianHoldAfter) -> Self {
        humantime::format_duration(after.0).to_string()
    }
}

/// `planner.min_panel_block`: a humantime duration (`"30m"`), the
/// shortest block a mosaic's panel is given in a night (rp.md § Mosaic
/// Blocks).
///
/// Read from any JSON value, as [`AcquisitionMargin`] is. It is at most
/// [`MAX_MIN_PANEL_BLOCK`]; that it is at least the acquisition margin is
/// a rule of the two together, which `validate_config` checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "String")]
pub struct MinPanelBlock(Duration);

impl MinPanelBlock {
    /// The block as a duration.
    #[must_use]
    pub const fn value(self) -> Duration {
        self.0
    }
}

/// The default `planner.min_panel_block`: half an hour, an acquisition
/// and a few frames.
pub const DEFAULT_MIN_PANEL_BLOCK: Duration = Duration::from_mins(30);

/// The longest `planner.min_panel_block`: no night gives a panel more.
pub const MAX_MIN_PANEL_BLOCK: Duration = Duration::from_hours(12);

impl TryFrom<Value> for MinPanelBlock {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        value
            .as_str()
            .and_then(|text| humantime::parse_duration(text).ok())
            .filter(|block| *block <= MAX_MIN_PANEL_BLOCK)
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "planner.min_panel_block must be a duration of at most 12h, such as \"30m\"; got {value}"
                )
            })
    }
}

impl From<MinPanelBlock> for String {
    fn from(block: MinPanelBlock) -> Self {
        humantime::format_duration(block.0).to_string()
    }
}

/// `planner.sub_length`: what the planner chooses a time goal's sub by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubLengthConfig {
    /// The swamp factor, a sub's sky electrons over the read noise
    /// squared, a sub is chosen to reach; 10 when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swamp_target: Option<SwampTarget>,
    /// How far past the target, as a fraction of it, a shorter sub must
    /// reach to replace the one in use; [`DEFAULT_SHORTEN_MARGIN`] when
    /// unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shorten_margin: Option<ShortenMargin>,
}

/// The default `sub_length.shorten_margin`: 20 %.
pub const DEFAULT_SHORTEN_MARGIN: f64 = 0.2;

/// `planner.sub_length.swamp_target`: a number in [1, 100].
///
/// Read from any JSON value, as [`AcquisitionMargin`] is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
pub struct SwampTarget(f64);

impl SwampTarget {
    /// The target as a plain number.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<Value> for SwampTarget {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value.as_f64() {
            Some(v) if (1.0..=100.0).contains(&v) => Ok(Self(v)),
            _ => Err(format!(
                "planner.sub_length.swamp_target must be a number from 1 to 100; got {value}"
            )),
        }
    }
}

/// `planner.sub_length.shorten_margin`: a number in [0, 1].
///
/// Read from any JSON value, as [`AcquisitionMargin`] is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
pub struct ShortenMargin(f64);

impl ShortenMargin {
    /// The margin as a fraction of the target.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<Value> for ShortenMargin {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value.as_f64() {
            Some(v) if (0.0..=1.0).contains(&v) => Ok(Self(v)),
            _ => Err(format!(
                "planner.sub_length.shorten_margin must be a number from 0 to 1; got {value}"
            )),
        }
    }
}

/// `planner.moon_avoidance`: per-filter Moon rules and their default.
///
/// A rule for the filters the table lists, and a `default` for every
/// other filter, an unfiltered goal and a plan-less target judged without
/// a filter (rp.md § Moon Avoidance → Which rule a goal takes).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoonAvoidanceConfig {
    /// The rule for a filter `filters` does not list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<MoonRule>,
    /// Rules by filter name, matched exactly against a goal's filter.
    /// Each key names a slot of a configured filter wheel (checked by
    /// `validate_config`, which sees the wheels).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub filters: BTreeMap<String, MoonRule>,
    /// With the Moon below the horizon, how near the zenith a target
    /// outside the transit tie band competes for the moonless hour
    /// (rp.md § Moon Avoidance → What the planner does with it);
    /// [`DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG`] when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark_sky_zenith_distance_degrees: Option<DarkSkyZenithDistanceDegrees>,
    /// How long a frame that measured haze holds its goal back (rp.md
    /// § Moon Avoidance → Tonight's sky); [`DEFAULT_HAZE_HOLD`] when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub haze_hold: Option<HazeHold>,
}

/// The default `moon_avoidance.haze_hold`: long enough for thin haze to
/// drift off, for one frame in several to look again.
pub const DEFAULT_HAZE_HOLD: Duration = Duration::from_mins(30);

/// The longest `moon_avoidance.haze_hold`: a night.
pub const MAX_HAZE_HOLD: Duration = Duration::from_hours(12);

/// `moon_avoidance.haze_hold`: a humantime duration (`"30m"`) of at most
/// [`MAX_HAZE_HOLD`]; `"0s"` holds nothing for haze.
///
/// Read from any JSON value, as [`AcquisitionMargin`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "String")]
pub struct HazeHold(Duration);

impl TryFrom<Value> for HazeHold {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        value
            .as_str()
            .and_then(|text| humantime::parse_duration(text).ok())
            .filter(|hold| *hold <= MAX_HAZE_HOLD)
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "planner.moon_avoidance.haze_hold must be a duration of at most 12h, such as \"30m\"; got {value}"
                )
            })
    }
}

impl From<HazeHold> for String {
    fn from(hold: HazeHold) -> Self {
        humantime::format_duration(hold.0).to_string()
    }
}

/// The default `moon_avoidance.dark_sky_zenith_distance_degrees`: a
/// target at least 60° up competes for a moonless hour from outside the
/// transit tie band.
pub const DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG: f64 = 30.0;

impl MoonAvoidanceConfig {
    /// How near the zenith, in degrees, a target outside the transit tie
    /// band competes for a moonless hour: the configured value, else
    /// [`DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG`].
    #[must_use]
    pub fn dark_sky_zenith_distance_degrees(&self) -> f64 {
        self.dark_sky_zenith_distance_degrees
            .map_or(DEFAULT_DARK_SKY_ZENITH_DISTANCE_DEG, |d| d.0)
    }

    /// How long a frame that measured haze holds its goal back: the
    /// configured value, else [`DEFAULT_HAZE_HOLD`].
    #[must_use]
    pub fn haze_hold(&self) -> Duration {
        self.haze_hold.map_or(DEFAULT_HAZE_HOLD, |hold| hold.0)
    }

    /// Whether any rule carries a budget, so that the published exposure
    /// model has goals to judge.
    #[must_use]
    pub fn has_a_budget(&self) -> bool {
        self.default
            .iter()
            .chain(self.filters.values())
            .any(|rule| rule.max_time_factor.is_some())
    }

    /// The rule a frame through `filter` takes, and whether it came from
    /// `filters` (`true`) or from `default`. `None` or `""` is the
    /// unfiltered slot, which takes `default`. `None` when no rule
    /// applies.
    #[must_use]
    pub fn rule_for(&self, filter: Option<&str>) -> Option<(&MoonRule, bool)> {
        filter
            .filter(|f| !f.is_empty())
            .and_then(|name| self.filters.get(name))
            .map(|rule| (rule, true))
            .or_else(|| self.default.as_ref().map(|rule| (rule, false)))
    }
}

/// One filter's Moon rule, the Moon-avoidance Lorentzian: it requires
/// `distance_degrees` of separation at full Moon, falling to half that at
/// `width_days` either side of it.
///
/// With `max_time_factor` it is in the model form (rp.md § Moon Avoidance,
/// The model form).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoonRule {
    /// D, the separation required at full Moon. 0 requires none and is
    /// treated as no rule.
    pub distance_degrees: MoonDistanceDegrees,
    /// W, the days either side of full at which the requirement is D/2.
    pub width_days: MoonWidthDays,
    /// The budget: the most a goal may cost in integration time, where the
    /// published exposure model can say what it costs. The rule judges
    /// every goal it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_time_factor: Option<MaxTimeFactor>,
}

impl MoonRule {
    /// Whether the rule requires nothing (`distance_degrees` 0), which
    /// the planner treats as no rule at all.
    #[must_use]
    pub fn is_off(&self) -> bool {
        self.distance_degrees.0 == 0.0
    }

    /// Whether neither the rule nor a budget can hold a goal back.
    #[must_use]
    pub fn holds_nothing(&self) -> bool {
        self.is_off() && self.max_time_factor.is_none()
    }

    /// The separation, in degrees, the rule requires `days_from_full`
    /// days from full Moon: `D / (1 + (t / W)²)`.
    #[must_use]
    pub fn required_separation_degrees(&self, days_from_full: f64) -> f64 {
        let ratio = days_from_full / self.width_days.0;
        self.distance_degrees.0 / ratio.mul_add(ratio, 1.0)
    }
}

/// A Moon rule's `distance_degrees`: a finite number in [0, 180].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct MoonDistanceDegrees(f64);

impl MoonDistanceDegrees {
    /// The separation in degrees.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for MoonDistanceDegrees {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && (0.0..=180.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(format!(
                "moon_avoidance distance_degrees must be a number of degrees in [0, 180]; got {value}"
            ))
        }
    }
}

/// A Moon rule's `max_time_factor`: a finite number of at least 1.
///
/// Moonlight shortens no integration, so a budget below 1 could never be
/// met.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct MaxTimeFactor(f64);

impl MaxTimeFactor {
    /// The budget as a plain number.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for MaxTimeFactor {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value >= 1.0 {
            Ok(Self(value))
        } else {
            Err(format!(
                "moon_avoidance max_time_factor must be a number of at least 1; got {value}"
            ))
        }
    }
}

/// `moon_avoidance.dark_sky_zenith_distance_degrees`: a number in [0, 90].
///
/// 0 keeps the Moon-down ranking inside the transit tie band; 90 lets
/// every target above the horizon compete. Read from any JSON value, so a
/// value that is not a number fails with the same message, naming the
/// key, as one out of range.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Value")]
pub struct DarkSkyZenithDistanceDegrees(f64);

impl DarkSkyZenithDistanceDegrees {
    /// The zenith distance in degrees.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<Value> for DarkSkyZenithDistanceDegrees {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value.as_f64() {
            Some(v) if (0.0..=90.0).contains(&v) => Ok(Self(v)),
            _ => Err(format!(
                "planner.moon_avoidance.dark_sky_zenith_distance_degrees must be a number of degrees in [0, 90]; got {value}"
            )),
        }
    }
}

/// A Moon rule's `width_days`: a finite number above 0.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "f64")]
pub struct MoonWidthDays(f64);

impl MoonWidthDays {
    /// The width in days.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for MoonWidthDays {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if value.is_finite() && value > 0.0 {
            Ok(Self(value))
        } else {
            Err(format!(
                "moon_avoidance width_days must be a number of days above 0; got {value}"
            ))
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn planner(json: &str) -> Result<PlannerConfig, String> {
        serde_json::from_str(json).map_err(|e| e.to_string())
    }

    fn rule(distance: f64, width: f64) -> MoonRule {
        MoonRule {
            distance_degrees: MoonDistanceDegrees::try_from(distance).unwrap(),
            width_days: MoonWidthDays::try_from(width).unwrap(),
            max_time_factor: None,
        }
    }

    #[test]
    fn an_empty_block_sets_nothing() {
        assert_eq!(planner("{}").unwrap(), PlannerConfig::default());
    }

    #[test]
    fn a_null_knob_reads_as_unset() {
        let p = planner(r#"{"max_sun_altitude_degrees": null}"#).unwrap();
        assert_eq!(p.max_sun_altitude_degrees, None);
    }

    #[test]
    fn altitude_knobs_take_their_range_edges() {
        let p =
            planner(r#"{"min_altitude_degrees": -90, "max_sun_altitude_degrees": 90}"#).unwrap();
        assert_eq!(p.min_altitude_degrees.unwrap().value(), -90.0);
        assert_eq!(p.max_sun_altitude_degrees.unwrap().value(), 90.0);
    }

    #[test]
    fn an_altitude_knob_out_of_range_names_its_key() {
        let err = planner(r#"{"max_sun_altitude_degrees": 90.5}"#).unwrap_err();
        assert!(
            err.contains(
                "planner.max_sun_altitude_degrees must be a number of degrees in [-90, 90]"
            ),
            "{err}"
        );
    }

    #[test]
    fn an_altitude_knob_that_is_not_a_number_names_its_key() {
        let err = planner(r#"{"min_altitude_degrees": "low"}"#).unwrap_err();
        assert!(
            err.contains("planner.min_altitude_degrees must be a number of degrees"),
            "{err}"
        );
    }

    #[test]
    fn an_acquisition_margin_reads_a_humantime_duration() {
        let p = planner(r#"{"acquisition_margin": "4m 30s"}"#).unwrap();
        assert_eq!(
            p.acquisition_margin.unwrap().value(),
            Duration::from_secs(270)
        );
    }

    #[test]
    fn an_acquisition_margin_of_an_hour_is_taken() {
        let p = planner(r#"{"acquisition_margin": "1h"}"#).unwrap();
        assert_eq!(
            p.acquisition_margin.unwrap().value(),
            MAX_ACQUISITION_MARGIN
        );
    }

    #[test]
    fn an_acquisition_margin_of_zero_is_taken() {
        let p = planner(r#"{"acquisition_margin": "0s"}"#).unwrap();
        assert_eq!(p.acquisition_margin.unwrap().value(), Duration::ZERO);
    }

    #[test]
    fn an_acquisition_margin_that_is_not_a_duration_of_at_most_an_hour_names_its_key() {
        for bad in [r#""soon""#, r#""-5m""#, "300", r#""1h 1s""#, r#""5h""#] {
            let err = planner(&format!(r#"{{"acquisition_margin": {bad}}}"#)).unwrap_err();
            assert!(
                err.contains(
                    "planner.acquisition_margin must be a duration of at most 1h, such as \"5m\""
                ),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn an_acquisition_margin_writes_back_as_a_humantime_string() {
        let p = planner(r#"{"acquisition_margin": "300s"}"#).unwrap();
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({"acquisition_margin": "5m"})
        );
    }

    #[test]
    fn a_min_panel_block_reads_a_humantime_duration_up_to_12_hours() {
        let p = planner(r#"{"min_panel_block": "45m"}"#).unwrap();
        assert_eq!(p.min_panel_block.unwrap().value(), Duration::from_mins(45));
        let p = planner(r#"{"min_panel_block": "12h"}"#).unwrap();
        assert_eq!(p.min_panel_block.unwrap().value(), MAX_MIN_PANEL_BLOCK);
    }

    #[test]
    fn a_min_panel_block_that_is_not_a_duration_of_at_most_12_hours_names_its_key() {
        for bad in [r#""later""#, r#""12h 1s""#, "1800", r#""-30m""#] {
            let err = planner(&format!(r#"{{"min_panel_block": {bad}}}"#)).unwrap_err();
            assert!(
                err.contains("planner.min_panel_block must be a duration of at most 12h"),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn a_min_panel_block_writes_back_as_a_humantime_string() {
        let p = planner(r#"{"min_panel_block": "1800s"}"#).unwrap();
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({"min_panel_block": "30m"})
        );
    }

    #[test]
    fn a_meridian_hold_left_out_takes_its_defaults() {
        let hold = MeridianHoldConfig::default();
        assert_eq!(hold.before(), Duration::from_mins(30));
        assert_eq!(hold.after(), Duration::from_mins(5));
        assert_eq!(planner("{}").unwrap().meridian_hold, None);
    }

    #[test]
    fn a_meridian_hold_reads_each_side_and_defaults_the_other() {
        let before_only = planner(r#"{"meridian_hold": {"before": "1h"}}"#)
            .unwrap()
            .meridian_hold
            .unwrap();
        assert_eq!(before_only.before(), Duration::from_hours(1));
        assert_eq!(before_only.after(), Duration::from_mins(5));
        let after_only = planner(r#"{"meridian_hold": {"after": "90s"}}"#)
            .unwrap()
            .meridian_hold
            .unwrap();
        assert_eq!(after_only.before(), Duration::from_mins(30));
        assert_eq!(after_only.after(), Duration::from_secs(90));
    }

    #[test]
    fn a_meridian_hold_takes_its_range_edges() {
        let hold = planner(r#"{"meridian_hold": {"before": "0s", "after": "2h"}}"#)
            .unwrap()
            .meridian_hold
            .unwrap();
        assert_eq!(hold.before(), Duration::ZERO);
        assert_eq!(hold.after(), Duration::from_hours(2));
    }

    #[test]
    fn a_meridian_hold_side_that_is_not_a_duration_of_at_most_2_hours_names_its_key() {
        for (side, value) in [
            ("before", r#""soon""#),
            ("before", r#""-5m""#),
            ("before", "30"),
            ("before", r#""2h 1s""#),
            ("after", r#""5h""#),
            ("after", "true"),
        ] {
            let err =
                planner(&format!(r#"{{"meridian_hold": {{"{side}": {value}}}}}"#)).unwrap_err();
            assert!(
                err.contains(&format!(
                    "planner.meridian_hold.{side} must be a duration of at most 2h"
                )),
                "{side} = {value}: {err}"
            );
        }
    }

    #[test]
    fn a_meridian_hold_refuses_an_unknown_key() {
        let err = planner(r#"{"meridian_hold": {"until": "5m"}}"#).unwrap_err();
        assert!(err.contains("unknown field `until`"), "{err}");
    }

    #[test]
    fn a_meridian_hold_writes_back_as_humantime_strings() {
        let p = planner(r#"{"meridian_hold": {"before": "45m", "after": "600s"}}"#).unwrap();
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({"meridian_hold": {"before": "45m", "after": "10m"}})
        );
    }

    #[test]
    fn an_unknown_planner_key_is_refused() {
        let err = planner(r#"{"moon_avoidence": {}}"#).unwrap_err();
        assert!(err.contains("unknown field `moon_avoidence`"), "{err}");
    }

    #[test]
    fn a_moon_rule_needs_both_keys() {
        let err =
            planner(r#"{"moon_avoidance": {"default": {"distance_degrees": 120}}}"#).unwrap_err();
        assert!(err.contains("missing field `width_days`"), "{err}");
    }

    #[test]
    fn a_moon_distance_above_180_is_refused() {
        let err = planner(
            r#"{"moon_avoidance": {"default": {"distance_degrees": 181, "width_days": 14}}}"#,
        )
        .unwrap_err();
        assert!(
            err.contains("distance_degrees must be a number of degrees in [0, 180]"),
            "{err}"
        );
    }

    #[test]
    fn a_moon_width_of_zero_is_refused() {
        let err = planner(
            r#"{"moon_avoidance": {"filters": {"Ha": {"distance_degrees": 60, "width_days": 0}}}}"#,
        )
        .unwrap_err();
        assert!(
            err.contains("width_days must be a number of days above 0"),
            "{err}"
        );
    }

    #[test]
    fn the_moon_down_reach_defaults_to_30_degrees_from_the_zenith() {
        let p = planner(r#"{"moon_avoidance": {}}"#).unwrap();
        assert_eq!(
            p.moon_avoidance.unwrap().dark_sky_zenith_distance_degrees(),
            30.0
        );
    }

    #[test]
    fn the_moon_down_reach_takes_its_range_edges() {
        for degrees in [0.0, 90.0] {
            let p = planner(&format!(
                r#"{{"moon_avoidance": {{"dark_sky_zenith_distance_degrees": {degrees}}}}}"#
            ))
            .unwrap();
            assert_eq!(
                p.moon_avoidance.unwrap().dark_sky_zenith_distance_degrees(),
                degrees
            );
        }
    }

    #[test]
    fn a_moon_down_reach_out_of_range_or_not_a_number_names_its_key() {
        for bad in ["-1", "90.5", r#""high""#] {
            let err = planner(&format!(
                r#"{{"moon_avoidance": {{"dark_sky_zenith_distance_degrees": {bad}}}}}"#
            ))
            .unwrap_err();
            assert!(
                err.contains(
                    "dark_sky_zenith_distance_degrees must be a number of degrees in [0, 90]"
                ),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn the_requirement_is_d_at_full_and_half_d_at_w_days() {
        let r = rule(120.0, 14.0);
        assert_eq!(r.required_separation_degrees(0.0), 120.0);
        assert_eq!(r.required_separation_degrees(14.0), 60.0);
        assert_eq!(r.required_separation_degrees(-14.0), 60.0);
    }

    #[test]
    fn a_quarter_moon_requires_94_degrees_under_the_broadband_rule() {
        let quarter = 29.530_589 / 4.0;
        let required = rule(120.0, 14.0).required_separation_degrees(quarter);
        assert!((required - 93.9).abs() < 0.1, "{required}");
    }

    #[test]
    fn a_zero_distance_rule_is_off() {
        assert!(rule(0.0, 7.0).is_off());
        assert!(!rule(60.0, 7.0).is_off());
    }

    #[test]
    fn a_budget_is_one_or_more_and_stands_beside_a_rule() {
        let default = |rule: &str| {
            planner(&format!(r#"{{"moon_avoidance": {{"default": {rule}}}}}"#))
                .map(|p| p.moon_avoidance.unwrap().default.unwrap())
        };
        let budget = |value: &str| {
            default(&format!(
                r#"{{"distance_degrees": 60, "width_days": 7, "max_time_factor": {value}}}"#
            ))
        };
        assert_eq!(budget("1").unwrap().max_time_factor.unwrap().value(), 1.0);
        assert_eq!(budget("null").unwrap(), rule(60.0, 7.0));
        for below in ["0.999", "0", "-2"] {
            let err = budget(below).unwrap_err();
            assert!(
                err.contains("max_time_factor must be a number of at least 1"),
                "{below}: {err}"
            );
        }
        MaxTimeFactor::try_from(f64::NAN).unwrap_err();
        MaxTimeFactor::try_from(f64::INFINITY).unwrap_err();
        let err = default(r#"{"max_time_factor": 2}"#).unwrap_err();
        assert!(err.contains("missing field `distance_degrees`"), "{err}");
    }

    #[test]
    fn a_haze_hold_is_a_duration_of_at_most_a_night_and_half_an_hour_unset() {
        let hold = |value: &str| {
            planner(&format!(
                r#"{{"moon_avoidance": {{"haze_hold": {value}}}}}"#
            ))
            .map(|p| p.moon_avoidance.unwrap())
        };
        assert_eq!(hold("null").unwrap().haze_hold(), DEFAULT_HAZE_HOLD);
        assert_eq!(hold(r#""0s""#).unwrap().haze_hold(), Duration::ZERO);
        let twelve = hold(r#""12h""#).unwrap();
        assert_eq!(twelve.haze_hold(), MAX_HAZE_HOLD);
        assert_eq!(
            serde_json::to_value(&twelve).unwrap(),
            serde_json::json!({"haze_hold": "12h"})
        );
        for refused in ["30", r#""soon""#, r#""12h 1s""#] {
            let err = hold(refused).unwrap_err();
            assert!(
                err.contains("planner.moon_avoidance.haze_hold must be a duration of at most 12h"),
                "{refused}: {err}"
            );
        }
    }

    #[test]
    fn a_rule_without_a_budget_is_written_back_without_one() {
        assert_eq!(
            serde_json::to_value(rule(60.0, 7.0)).unwrap(),
            serde_json::json!({"distance_degrees": 60.0, "width_days": 7.0})
        );
    }

    #[test]
    fn a_zero_distance_rule_with_a_budget_still_holds_goals_back() {
        let off = rule(0.0, 7.0);
        assert!(off.holds_nothing());
        let budgeted = MoonRule {
            max_time_factor: Some(MaxTimeFactor::try_from(2.0).unwrap()),
            ..off
        };
        assert!(budgeted.is_off() && !budgeted.holds_nothing());
    }

    #[test]
    fn a_listed_filter_takes_its_own_rule() {
        let m = MoonAvoidanceConfig {
            haze_hold: None,
            default: Some(rule(120.0, 14.0)),
            filters: BTreeMap::from([("Ha".to_string(), rule(60.0, 7.0))]),
            dark_sky_zenith_distance_degrees: None,
        };
        let (r, listed) = m.rule_for(Some("Ha")).unwrap();
        assert_eq!(r.distance_degrees.value(), 60.0);
        assert!(listed);
    }

    #[test]
    fn an_unlisted_filter_and_the_unfiltered_slot_take_the_default() {
        let m = MoonAvoidanceConfig {
            haze_hold: None,
            default: Some(rule(120.0, 14.0)),
            filters: BTreeMap::from([("Ha".to_string(), rule(60.0, 7.0))]),
            dark_sky_zenith_distance_degrees: None,
        };
        for filter in [Some("L"), Some(""), None] {
            let (r, listed) = m.rule_for(filter).unwrap();
            assert_eq!(r.distance_degrees.value(), 120.0, "{filter:?}");
            assert!(!listed, "{filter:?}");
        }
    }

    #[test]
    fn filter_names_match_exactly() {
        let m = MoonAvoidanceConfig {
            haze_hold: None,
            default: None,
            filters: BTreeMap::from([("Ha".to_string(), rule(60.0, 7.0))]),
            dark_sky_zenith_distance_degrees: None,
        };
        assert!(m.rule_for(Some("HA")).is_none());
    }

    #[test]
    fn without_a_default_an_unlisted_filter_has_no_rule() {
        let m = MoonAvoidanceConfig {
            haze_hold: None,
            default: None,
            filters: BTreeMap::from([("Ha".to_string(), rule(60.0, 7.0))]),
            dark_sky_zenith_distance_degrees: None,
        };
        assert!(m.rule_for(Some("L")).is_none());
        assert!(m.rule_for(None).is_none());
    }

    #[test]
    fn sub_length_reads_a_target_and_a_margin_in_range() {
        let read = |json| serde_json::from_value::<SubLengthConfig>(json);
        for (target, margin) in [(1.0, 0.0), (100.0, 1.0)] {
            let config =
                read(serde_json::json!({"swamp_target": target, "shorten_margin": margin}))
                    .unwrap();
            assert_eq!(config.swamp_target.unwrap().value(), target);
            assert_eq!(config.shorten_margin.unwrap().value(), margin);
        }
        assert_eq!(
            read(serde_json::json!({})).unwrap(),
            SubLengthConfig::default()
        );
    }

    #[test]
    fn a_sub_length_out_of_range_is_refused_by_name() {
        for (config, says) in [
            (serde_json::json!({"swamp_target": 0.9}), "swamp_target"),
            (serde_json::json!({"swamp_target": 101}), "swamp_target"),
            (serde_json::json!({"swamp_target": "10"}), "swamp_target"),
            (
                serde_json::json!({"shorten_margin": -0.1}),
                "shorten_margin",
            ),
            (serde_json::json!({"shorten_margin": 1.1}), "shorten_margin"),
            (serde_json::json!({"margin": 0.2}), "unknown field"),
        ] {
            let err = serde_json::from_value::<SubLengthConfig>(config).unwrap_err();
            assert!(err.to_string().contains(says), "{err}");
        }
    }
}
