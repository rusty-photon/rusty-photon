//! The `night` configuration block (design § Night Schedule → `night`
//! configuration) and its load checks.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::document::{bind_parameters, resolve_workflow_path, Document, OnUnsafe, ParameterType};
use crate::runs::issue_messages;

/// The farthest an offset may move dusk or dawn from civil twilight.
const MAX_OFFSET: jiff::SignedDuration = jiff::SignedDuration::from_hours(6);

/// The parameter of a night's run or end run's document the schedule fills
/// with the date of the night the session belongs to.
pub const NIGHT_PARAMETER: &str = "night";

/// The longest `settle` `rp`'s `power_up` takes.
const MAX_SETTLE: Duration = Duration::from_mins(5);

/// The night schedule: when dusk and dawn fall, the times the power-up
/// and the warm-up get, the runs in order, and the runs of each
/// session's end.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NightConfig {
    /// Dusk, from the evening end of civil twilight.
    #[serde(default)]
    pub dusk_offset: SignedDuration,
    /// Dawn, from the morning end of civil twilight.
    #[serde(default)]
    pub dawn_offset: SignedDuration,
    /// Passed to `power_up`: the time between the outputs going on and
    /// the services restarting.
    #[serde(default = "default_settle", with = "humantime_serde")]
    pub settle: Duration,
    /// How long dawn waits for the coolers to stop, how long an output
    /// whose camera cannot be read stays on after dawn's `start_warmup`,
    /// and how long dusk waits for a cooler left running to stop before
    /// its power-up.
    #[serde(default = "default_warmup_timeout", with = "humantime_serde")]
    pub warmup_timeout: Duration,
    /// How long the night's run stays paused for safety, from its pause,
    /// before the session ends (design § Sessions).
    #[serde(default = "default_secure_after", with = "humantime_serde")]
    pub secure_after: Duration,
    /// The documents the night runs, in order.
    #[serde(default)]
    pub runs: Vec<NightRun>,
    /// The documents each session's end runs, in order, before it warms
    /// the cameras (design § Night Schedule → A night, step 7). Each
    /// declares `on_unsafe: continue`, since the end runs whatever the
    /// weather.
    #[serde(default)]
    pub end_runs: Vec<NightRun>,
    /// How long a session's end waits for its end runs, from the first
    /// one's start, before it stops the one still running, starts none
    /// after it, and goes on.
    #[serde(default = "default_end_runs_timeout", with = "humantime_serde")]
    pub end_runs_timeout: Duration,
}

const fn default_settle() -> Duration {
    Duration::from_secs(30)
}

const fn default_warmup_timeout() -> Duration {
    Duration::from_mins(45)
}

const fn default_secure_after() -> Duration {
    Duration::from_mins(10)
}

const fn default_end_runs_timeout() -> Duration {
    Duration::from_hours(2)
}

/// One run of the night, as a `POST /runs` body names it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NightRun {
    pub workflow: String,
    /// The document's parameters; absent means `{}`.
    #[serde(default)]
    pub params: Option<Value>,
}

/// A duration with a sign: `"-30m"` is thirty minutes earlier, `"1h"`
/// or `"+1h"` an hour later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignedDuration(pub jiff::SignedDuration);

impl SignedDuration {
    /// Parse `[+|-]<humantime duration>`.
    ///
    /// # Errors
    ///
    /// A message naming the text when the duration does not parse or
    /// does not fit a [`jiff::SignedDuration`].
    pub fn parse(text: &str) -> Result<Self, String> {
        let out_of_range = || format!("`{text}` is out of range for a duration");
        let negative = text.starts_with('-');
        let magnitude = text.strip_prefix(['-', '+']).unwrap_or(text);
        let duration = humantime::parse_duration(magnitude)
            .map_err(|e| format!("`{text}` is not a signed duration: {e}"))?;
        let delta = jiff::SignedDuration::try_from(duration).map_err(|_| out_of_range())?;
        if negative {
            delta.checked_neg().map(Self).ok_or_else(out_of_range)
        } else {
            Ok(Self(delta))
        }
    }
}

impl<'de> Deserialize<'de> for SignedDuration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// Check the `night` block as far as `session-runner` can without `rp`.
///
/// Each offset lies within ±6 h, `settle` within what `power_up` takes,
/// and every run's and end run's document resolves in `workflows_dir`,
/// passes the schema layer, and binds its `params`; an end run's
/// declares `on_unsafe: continue`, since one that paused for safety
/// would hold the end of a session the roof ended until the roof opened.
/// The catalog layer runs when the run starts, against the live `rp`.
///
/// # Errors
///
/// A message naming the field at fault.
pub fn check(night: &NightConfig, workflows_dir: &Path) -> Result<(), String> {
    for (field, offset) in [
        ("dusk_offset", night.dusk_offset),
        ("dawn_offset", night.dawn_offset),
    ] {
        if offset.0.abs() > MAX_OFFSET {
            return Err(format!(
                "night.{field} must lie within ±6h of civil twilight"
            ));
        }
    }
    if night.settle > MAX_SETTLE {
        return Err("night.settle must be at most 5m, the longest power_up takes".to_owned());
    }
    // The night's date a run's `night` parameter is given, a placeholder
    // here: the parameter is the schedule's to fill.
    let night_date = "2000-01-01";
    for (index, run) in night.runs.iter().enumerate() {
        check_run(
            &format!("night.runs[{index}]"),
            run,
            workflows_dir,
            night_date,
        )?;
    }
    for (index, run) in night.end_runs.iter().enumerate() {
        let field = format!("night.end_runs[{index}]");
        let document = check_run(&field, run, workflows_dir, night_date)?;
        if document.on_unsafe != OnUnsafe::Continue {
            return Err(format!(
                "{field}.workflow: `{}` must declare on_unsafe: continue, since a session's end runs whatever the weather",
                run.workflow
            ));
        }
    }
    Ok(())
}

/// Check one run named at `field`, and return its document. Its
/// document's `night` parameter, if it declares one, is a string the
/// schedule fills with the night's date: the config may not set it, and
/// the binding takes `night` for it.
fn check_run(
    field: &str,
    run: &NightRun,
    workflows_dir: &Path,
    night: &str,
) -> Result<Document, String> {
    let path = resolve_workflow_path(workflows_dir, &run.workflow)
        .map_err(|e| format!("{field}.workflow: {e}"))?;
    let source = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "{field}.workflow: cannot read `{}` at {}: {e}",
            run.workflow,
            path.display()
        )
    })?;
    let document = Document::parse(&source).map_err(|issues| {
        format!(
            "{field}.workflow: `{}` failed validation: {}",
            run.workflow,
            issue_messages(&issues)
        )
    })?;
    let params = run
        .params
        .clone()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    if !params.is_object() {
        return Err(format!("{field}.params must be a JSON object"));
    }
    let mut params = params;
    if let Some(declared) = document.parameters.get(NIGHT_PARAMETER) {
        if declared.ty != ParameterType::String {
            return Err(format!(
                "{field}.workflow: `{}` declares `night` as other than a string: it is the night's date, which the schedule passes",
                run.workflow
            ));
        }
        if params.get(NIGHT_PARAMETER).is_some() {
            return Err(format!(
                "{field}.params.night is the night's date, which the schedule passes; leave it out"
            ));
        }
        if let Value::Object(map) = &mut params {
            map.insert(NIGHT_PARAMETER.to_owned(), Value::String(night.to_owned()));
        }
    }
    bind_parameters(&document.parameters, Some(&params))
        .map_err(|issues| format!("{field}.params: {}", issue_messages(&issues)))?;
    Ok(document)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    const FLATS: &str = r#"{
        "version": 1,
        "name": "flats",
        "parameters": { "camera_id": { "type": "string", "required": true } },
        "root": { "sequence": [] }
    }"#;

    fn night(json: &str) -> NightConfig {
        serde_json::from_str(json).unwrap()
    }

    /// A document of panel flats, which carries on through an unsafe
    /// spell.
    const PANEL_FLATS: &str = r#"{
        "version": 1,
        "name": "panel-flats",
        "on_unsafe": "continue",
        "parameters": {
            "train_id": { "type": "string", "required": true },
            "night": { "type": "string", "required": true }
        },
        "root": { "sequence": [] }
    }"#;

    fn workflows() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("flats.json"), FLATS).unwrap();
        std::fs::write(dir.path().join("panel_flats.json"), PANEL_FLATS).unwrap();
        dir
    }

    #[test]
    fn an_empty_block_takes_the_defaults() {
        let night = night("{}");
        assert_eq!(
            night.dusk_offset,
            SignedDuration(jiff::SignedDuration::ZERO)
        );
        assert_eq!(
            night.dawn_offset,
            SignedDuration(jiff::SignedDuration::ZERO)
        );
        assert_eq!(night.settle, Duration::from_secs(30));
        assert_eq!(night.warmup_timeout, Duration::from_mins(45));
        assert!(night.runs.is_empty());
        assert!(night.end_runs.is_empty());
        assert_eq!(night.end_runs_timeout, Duration::from_hours(2));
    }

    #[test]
    fn an_offset_reads_with_its_sign() {
        assert_eq!(
            SignedDuration::parse("-30m").unwrap(),
            SignedDuration(jiff::SignedDuration::from_mins(-30))
        );
        assert_eq!(
            SignedDuration::parse("+1h 15m").unwrap(),
            SignedDuration(jiff::SignedDuration::from_mins(75))
        );
        assert_eq!(
            SignedDuration::parse("45s").unwrap(),
            SignedDuration(jiff::SignedDuration::from_secs(45))
        );
        let err = SignedDuration::parse("soon").unwrap_err();
        assert!(err.contains("soon"), "{err}");
        let err = SignedDuration::parse("--30m").unwrap_err();
        assert!(err.contains("--30m"), "{err}");
    }

    #[test]
    fn an_unknown_key_in_the_block_is_refused() {
        let err = serde_json::from_str::<NightConfig>(r#"{ "dusk": "0s" }"#).unwrap_err();
        assert!(err.to_string().contains("dusk"), "{err}");
    }

    #[test]
    fn an_offset_past_six_hours_fails_the_check_naming_the_field() {
        let dir = workflows();
        let err = check(&night(r#"{ "dawn_offset": "-6h 1m" }"#), dir.path()).unwrap_err();
        assert!(err.contains("night.dawn_offset"), "{err}");
        check(&night(r#"{ "dusk_offset": "-6h" }"#), dir.path()).unwrap();
    }

    #[test]
    fn a_settle_past_five_minutes_fails_the_check() {
        let dir = workflows();
        let err = check(&night(r#"{ "settle": "6m" }"#), dir.path()).unwrap_err();
        assert!(err.contains("night.settle"), "{err}");
    }

    #[test]
    fn a_run_whose_document_does_not_resolve_fails_naming_its_index() {
        let dir = workflows();
        let block = night(
            r#"{ "runs": [ { "workflow": "flats", "params": { "camera_id": "main-cam" } },
                           { "workflow": "no_such_document" } ] }"#,
        );
        let err = check(&block, dir.path()).unwrap_err();
        assert!(err.starts_with("night.runs[1].workflow"), "{err}");
    }

    #[test]
    fn a_run_whose_params_do_not_bind_fails_naming_its_params() {
        let dir = workflows();
        let block =
            night(r#"{ "runs": [ { "workflow": "flats", "params": { "camera_id": 7 } } ] }"#);
        let err = check(&block, dir.path()).unwrap_err();
        assert!(err.starts_with("night.runs[0].params"), "{err}");
    }

    #[test]
    fn a_run_whose_document_fails_the_schema_layer_fails_the_check() {
        let dir = workflows();
        std::fs::write(dir.path().join("broken.json"), r#"{ "version": 1 }"#).unwrap();
        let err = check(
            &night(r#"{ "runs": [ { "workflow": "broken" } ] }"#),
            dir.path(),
        )
        .unwrap_err();
        assert!(err.starts_with("night.runs[0].workflow"), "{err}");
    }

    #[test]
    fn a_run_with_good_params_passes() {
        let dir = workflows();
        let block = night(
            r#"{ "dusk_offset": "-30m", "runs": [ { "workflow": "flats", "params": { "camera_id": "main-cam" } } ] }"#,
        );
        check(&block, dir.path()).unwrap();
    }

    #[test]
    fn an_end_run_that_carries_on_through_an_unsafe_spell_passes() {
        let dir = workflows();
        let block = night(
            r#"{ "end_runs": [ { "workflow": "panel_flats", "params": { "train_id": "main" } } ] }"#,
        );
        check(&block, dir.path()).unwrap();
    }

    #[test]
    fn an_end_run_that_pauses_for_safety_fails_naming_its_index() {
        let dir = workflows();
        let block = night(
            r#"{ "end_runs": [ { "workflow": "panel_flats", "params": { "train_id": "main" } },
                               { "workflow": "flats", "params": { "camera_id": "main-cam" } } ] }"#,
        );
        let err = check(&block, dir.path()).unwrap_err();
        assert!(err.starts_with("night.end_runs[1].workflow"), "{err}");
        assert!(err.contains("on_unsafe: continue"), "{err}");
    }

    #[test]
    fn an_end_run_whose_params_do_not_bind_fails_naming_its_params() {
        let dir = workflows();
        let block = night(r#"{ "end_runs": [ { "workflow": "panel_flats", "params": {} } ] }"#);
        let err = check(&block, dir.path()).unwrap_err();
        assert!(err.starts_with("night.end_runs[0].params"), "{err}");
    }

    #[test]
    fn an_end_run_s_night_is_the_schedule_s_to_fill() {
        let dir = workflows();
        let block = night(
            r#"{ "end_runs": [ { "workflow": "panel_flats", "params": { "train_id": "main", "night": "2026-12-20" } } ] }"#,
        );
        let err = check(&block, dir.path()).unwrap_err();
        assert!(err.starts_with("night.end_runs[0].params.night"), "{err}");
    }

    #[test]
    fn an_end_run_whose_night_is_no_string_fails_the_check() {
        let dir = workflows();
        std::fs::write(
            dir.path().join("dated.json"),
            r#"{ "version": 1, "name": "dated", "on_unsafe": "continue",
                 "parameters": { "night": { "type": "integer", "default": 0 } },
                 "root": { "sequence": [] } }"#,
        )
        .unwrap();
        let err = check(
            &night(r#"{ "end_runs": [ { "workflow": "dated" } ] }"#),
            dir.path(),
        )
        .unwrap_err();
        assert!(
            err.contains("declares `night` as other than a string"),
            "{err}"
        );
    }
}
