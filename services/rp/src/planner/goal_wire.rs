//! Wire-format parsing for [`rp_targets::AcquisitionGoal`].
//!
//! This is the JSON shape `add_target`/`set_goals`/`target_store.default_goals`
//! (config) all share — `binning` as `"AxB"`, the durations as humantime
//! strings (`"5m"`), and the two fields of the goal's form beside them
//! (rp.md § Goal forms). `AcquisitionGoal`'s `Serialize` produces this
//! exact shape, so the output side needs no conversion at all;
//! [`GoalWire`] and its `TryFrom` into `AcquisitionGoal` are the *input*
//! parser for friendlier per-field errors than raw serde's, and a test
//! here locks the two shapes together. Shared by
//! [`crate::mcp::built_in::targets`] (the MCP tool bodies) and
//! [`crate::config::target_store`] (parsing `target_store.default_goals`) so
//! the two stay byte-for-byte consistent.

use std::time::Duration;

use rp_targets::{AcquisitionGoal, Binning, GoalQuota};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The wire shape of one `goals[]` entry, as accepted by `add_target`,
/// `set_goals`, and `target_store.default_goals` in config.
///
/// A goal takes one of two forms and the two fields of it alone: a time
/// goal's `integration` and `fallback_sub`, or a fixed goal's
/// `exposure_duration` and `desired_count`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct GoalWire {
    pub filter: String,
    /// `"AxB"`, e.g. `"1x1"`, `"2x2"`.
    pub binning: String,
    /// A fixed goal's exposure per frame, beside `desired_count`: a
    /// humantime duration string, e.g. `"5m"` (`"300s"` is accepted too;
    /// humantime rolls whole minutes up, so it reads back as `"5m"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure_duration: Option<String>,
    /// A fixed goal's number of good frames, beside `exposure_duration`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desired_count: Option<u32>,
    /// A time goal's good integration in all, beside `fallback_sub`: a
    /// humantime duration string, e.g. `"6h 51m"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<String>,
    /// A time goal's sub length, beside `integration`, which the planner
    /// takes while nothing tells it a better one: a humantime duration
    /// string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_sub: Option<String>,
    /// The camera's readout mode the goal's frames are taken in, by its
    /// name in the camera's `ReadoutModes` (rp.md § Goal camera
    /// settings). Omitted, the goal names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readout_mode: Option<String>,
    /// The camera's `Gain` the goal's frames are taken at, as its driver
    /// takes it. Omitted, the goal names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<i32>,
    /// The camera's `Offset`, as `gain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
}

/// What is wrong with one field of a [`GoalWire`]'s form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalFieldError {
    /// The field, as the goal's JSON names it.
    pub field: &'static str,
    pub msg: String,
}

impl GoalWire {
    /// The goal's form (rp.md § Goal forms).
    ///
    /// # Errors
    ///
    /// Returns every [`GoalFieldError`] found: fields that make neither
    /// form ([`rp_targets::GoalFormError`]), a duration that does not
    /// parse, and a zero.
    pub fn quota(&self) -> Result<GoalQuota, Vec<GoalFieldError>> {
        let mut errors = Vec::new();
        let mut duration = |field: &'static str, text: Option<&String>| -> Option<Duration> {
            text.map(|text| match humantime::parse_duration(text) {
                Ok(length) if length.is_zero() => {
                    errors.push(must_be_above_zero(field));
                    length
                }
                Ok(length) => length,
                Err(e) => {
                    errors.push(GoalFieldError {
                        field,
                        msg: format!("{text:?}: {e}"),
                    });
                    Duration::ZERO
                }
            })
        };
        let exposure_duration = duration("exposure_duration", self.exposure_duration.as_ref());
        let integration = duration("integration", self.integration.as_ref());
        let fallback_sub = duration("fallback_sub", self.fallback_sub.as_ref());
        if self.desired_count == Some(0) {
            errors.push(must_be_above_zero("desired_count"));
        }
        let quota = GoalQuota::from_fields(
            exposure_duration,
            self.desired_count,
            integration,
            fallback_sub,
        );
        match quota {
            Ok(quota) if errors.is_empty() => Ok(quota),
            Ok(_) => Err(errors),
            Err(e) => {
                errors.push(GoalFieldError {
                    field: e.field(),
                    msg: e.to_string(),
                });
                Err(errors)
            }
        }
    }
}

fn must_be_above_zero(field: &'static str) -> GoalFieldError {
    GoalFieldError {
        field,
        msg: "must be greater than zero".to_string(),
    }
}

impl TryFrom<&GoalWire> for AcquisitionGoal {
    /// A human-readable message naming the offending field — friendlier
    /// than raw serde's, which is why the wire deserializes into
    /// [`GoalWire`] first instead of straight into `AcquisitionGoal`.
    type Error = String;

    /// Parses one wire-format goal, rejecting a `binning` that isn't
    /// `"AxB"` (per [`Binning`]'s `FromStr`) or a form
    /// [`GoalWire::quota`] refuses.
    fn try_from(g: &GoalWire) -> Result<Self, Self::Error> {
        Ok(Self {
            filter: g.filter.clone(),
            binning: g.binning.parse::<Binning>().map_err(|e| e.to_string())?,
            quota: g.quota().map_err(|errors| {
                errors
                    .iter()
                    .map(|e| format!("goal {}: {}", e.field, e.msg))
                    .collect::<Vec<_>>()
                    .join("; ")
            })?,
            readout_mode: g.readout_mode.clone(),
            gain: g.gain,
            offset: g.offset,
        })
    }
}

/// The inverse of the `TryFrom` above. Building the [`GoalWire`] struct —
/// rather than a hand-keyed `json!` map — makes the field names
/// compile-checked, and `GoalWire`'s derived `Serialize` produces the
/// JSON. The durations use [`humantime::format_duration`] — the exact
/// encoding `AcquisitionGoal` has in the redb store, so the MCP wire and
/// the store agree (a 300 s sub is `"5m"`, a 32 µs bias is `"32us"`; the
/// file-naming template renders the same string with humantime's
/// inter-unit spaces removed).
impl From<&AcquisitionGoal> for GoalWire {
    fn from(g: &AcquisitionGoal) -> Self {
        let text = |d: Duration| Some(humantime::format_duration(d).to_string());
        let (exposure_duration, desired_count, integration, fallback_sub) = match g.quota {
            GoalQuota::Frames {
                exposure_duration,
                desired_count,
            } => (text(exposure_duration), Some(desired_count), None, None),
            GoalQuota::Integration {
                integration,
                fallback_sub,
            } => (None, None, text(integration), text(fallback_sub)),
        };
        Self {
            filter: g.filter.clone(),
            binning: g.binning.to_string(),
            exposure_duration,
            desired_count,
            integration,
            fallback_sub,
            readout_mode: g.readout_mode.clone(),
            gain: g.gain,
            offset: g.offset,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn wire(filter: &str, binning: &str, exposure_duration: &str, desired_count: u32) -> GoalWire {
        GoalWire {
            filter: filter.to_string(),
            binning: binning.to_string(),
            exposure_duration: Some(exposure_duration.to_string()),
            desired_count: Some(desired_count),
            integration: None,
            fallback_sub: None,
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    #[test]
    fn try_from_wire_round_trips_exposure_duration_through_humantime() {
        // Wire in as `300s`, back out as humantime's `5m` — the same
        // rollup `humantime_serde` applies for the store, so the wire and
        // the store agree. The `Duration` itself round-trips exactly.
        let goal = AcquisitionGoal::try_from(&wire("Ha", "1x1", "300s", 20)).unwrap();
        assert_eq!(goal.binning, Binning { x: 1, y: 1 });
        assert_eq!(
            goal.quota,
            GoalQuota::Frames {
                exposure_duration: Duration::from_mins(5),
                desired_count: 20
            }
        );
        assert_eq!(
            serde_json::to_value(GoalWire::from(&goal)).unwrap(),
            json!({
                "filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20
            })
        );
    }

    #[test]
    fn derived_goal_serde_matches_the_goal_wire_shape() {
        // The MCP output contract is `AcquisitionGoal`'s derived
        // `Serialize` (targets.rs `target_to_json`); the input contract is
        // `GoalWire`. This locks the two shapes together so a field rename
        // or encoding change in either one fails here instead of drifting.
        let goal = AcquisitionGoal::try_from(&wire("Ha", "2x2", "5m", 20)).unwrap();
        assert_eq!(
            serde_json::to_value(&goal).unwrap(),
            serde_json::to_value(GoalWire::from(&goal)).unwrap()
        );
    }

    #[test]
    fn derived_goal_serde_matches_the_goal_wire_shape_with_camera_settings() {
        let named = GoalWire {
            readout_mode: Some("High Gain Mode 16BIT".to_string()),
            gain: Some(30),
            offset: Some(10),
            ..wire("Ha", "1x1", "5m", 5)
        };
        let goal = AcquisitionGoal::try_from(&named).unwrap();
        assert_eq!(goal.readout_mode.as_deref(), Some("High Gain Mode 16BIT"));
        assert_eq!((goal.gain, goal.offset), (Some(30), Some(10)));
        assert_eq!(
            serde_json::to_value(&goal).unwrap(),
            serde_json::to_value(GoalWire::from(&goal)).unwrap()
        );
    }

    #[test]
    fn wire_from_goal_encodes_a_sub_second_bias_exposure() {
        // A sub-second exposure survives the wire rather than rounding to
        // whole seconds.
        let goal = AcquisitionGoal::try_from(&wire("Dark", "1x1", "32us", 50)).unwrap();
        assert_eq!(
            goal.quota,
            GoalQuota::Frames {
                exposure_duration: Duration::from_micros(32),
                desired_count: 50
            }
        );
        assert_eq!(
            GoalWire::from(&goal).exposure_duration.as_deref(),
            Some("32us")
        );
    }

    /// A time goal's wire form.
    fn time_wire(integration: &str, fallback_sub: &str) -> GoalWire {
        GoalWire {
            exposure_duration: None,
            desired_count: None,
            integration: Some(integration.to_string()),
            fallback_sub: Some(fallback_sub.to_string()),
            ..wire("L", "1x1", "1s", 1)
        }
    }

    fn quota_error_fields(goal: &GoalWire) -> Vec<&'static str> {
        goal.quota().unwrap_err().iter().map(|e| e.field).collect()
    }

    #[test]
    fn derived_goal_serde_matches_the_goal_wire_shape_of_a_time_goal() {
        let goal = AcquisitionGoal::try_from(&time_wire("411m", "120s")).unwrap();
        let expected = json!({
            "filter": "L", "binning": "1x1", "integration": "6h 51m", "fallback_sub": "2m"
        });
        assert_eq!(serde_json::to_value(&goal).unwrap(), expected);
        assert_eq!(
            serde_json::to_value(GoalWire::from(&goal)).unwrap(),
            expected
        );
    }

    #[test]
    fn a_fixed_goals_field_beside_a_time_goals_is_the_field_at_fault() {
        let mixed = GoalWire {
            desired_count: Some(5),
            ..time_wire("2h", "2m")
        };
        assert_eq!(quota_error_fields(&mixed), ["desired_count"]);
    }

    #[test]
    fn every_bad_field_of_a_form_is_named() {
        assert_eq!(
            quota_error_fields(&time_wire("a while", "0s")),
            ["integration", "fallback_sub"]
        );
        assert_eq!(
            quota_error_fields(&wire("L", "1x1", "0s", 0)),
            ["exposure_duration", "desired_count"]
        );
    }

    #[test]
    fn a_goal_of_no_form_is_refused_at_its_integration() {
        let formless = GoalWire {
            integration: None,
            fallback_sub: None,
            ..time_wire("2h", "2m")
        };
        assert_eq!(quota_error_fields(&formless), ["integration"]);
    }

    #[test]
    fn try_from_wire_rejects_malformed_binning() {
        let err = AcquisitionGoal::try_from(&wire("Ha", "1", "300s", 20)).unwrap_err();
        assert!(err.contains("binning"), "{err}");
    }

    #[test]
    fn try_from_wire_rejects_malformed_exposure_duration() {
        let err = AcquisitionGoal::try_from(&wire("Ha", "1x1", "not-a-duration", 20)).unwrap_err();
        assert!(err.contains("exposure_duration"), "{err}");
    }
}
