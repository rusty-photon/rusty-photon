//! The focus store (docs/services/focus-model.md § Store).
//!
//! One redb file holding a [`FocusRecord`] per optical train, with the
//! `rp-targets` conventions — a `meta` table carrying `schema_version`,
//! serde-tolerant record values, and a refusal to open a file written
//! by a newer build.
//!
//! The store is pure storage. Which tool writes what, and what a stale
//! record means for a caller, are the workflow's business; this module
//! knows how to hold a record, cap its history and compare it against
//! the train as `rp` reports it now.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

use crate::prediction::Prediction;
use crate::sizing::{SweepSource, DEFAULT_WAVELENGTH_NM};
use crate::sweep::{
    Confirmation, CurvePoint, FailedAttempt, Reference, ShortAttempt, SweepMethod, SweepOutcome,
};

/// The schema version this build writes for a fresh store.
///
/// Additive record changes need no bump (new fields `#[serde(default)]`);
/// a breaking re-shape adds a migration step in [`open_and_init`] and
/// bumps this.
/// The samples one train's history may hold, across every run it
/// keeps. `runs_kept` caps the runs; this caps what they weigh, since
/// a coarse grid measured over several attempts is a hundred samples
/// a run rather than nine.
pub const MAX_STORED_CURVE_POINTS: usize = 100_000;

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

const RECORDS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("focus_records");
const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// How a focus run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    /// The confirmation frame vouched for the fitted vertex.
    Confirmed,
    /// The fit held but the confirmation did not; the focuser sits at
    /// the lowest measured sample.
    Fallback,
    /// Too few samples survived the sparse gate.
    NotEnoughStars,
    /// No minimum inside the sampled range.
    MonotonicCurve,
    /// A fit below the train's `min_fit_r_squared`; the run carries the
    /// R² it was refused on.
    PoorFit,
    /// The caller went away mid-sweep.
    Cancelled,
    /// A primitive failed; `error` carries the text.
    Error,
}

impl RunOutcome {
    /// The name the record and the log carry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Fallback => "fallback",
            Self::NotEnoughStars => "not_enough_stars",
            Self::MonotonicCurve => "monotonic_curve",
            Self::PoorFit => "poor_fit",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }

    /// Whether this run measured a position worth remembering as the
    /// filter's last good focus.
    #[must_use]
    pub const fn is_confirmed(self) -> bool {
        matches!(self, Self::Confirmed)
    }
}

/// The most recent confirmed focus on one filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastGood {
    /// The wheel filter; `None` on a filterless train.
    #[serde(default)]
    pub filter: Option<String>,
    pub position: i32,
    #[serde(default)]
    pub temperature_c: Option<f64>,
    pub hfr: f64,
    /// RFC 3339, UTC.
    pub at: String,
}

/// One focus run, successful or not: the whole measurement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusRun {
    /// RFC 3339, UTC.
    pub at: String,
    #[serde(default)]
    pub filter: Option<String>,
    pub outcome: RunOutcome,
    /// The failure text, for the `error` outcome.
    #[serde(default)]
    pub error: Option<String>,
    /// `short` when the short focus held; `sweep` otherwise, which is
    /// also what a record without the field reads as.
    #[serde(default)]
    pub method: SweepMethod,
    /// The short focus the run tried; `None` when it tried none.
    #[serde(default)]
    pub short: Option<ShortAttempt>,
    #[serde(default)]
    pub position: Option<i32>,
    #[serde(default)]
    pub hfr: Option<f64>,
    #[serde(default)]
    pub best_position: Option<i32>,
    #[serde(default)]
    pub best_hfr: Option<f64>,
    #[serde(default)]
    pub fit_r_squared: Option<f64>,
    #[serde(default)]
    pub samples_used: Option<usize>,
    #[serde(default)]
    pub attempts: Option<u32>,
    #[serde(default)]
    pub wing_slope: Option<f64>,
    #[serde(default)]
    pub temperature_c: Option<f64>,
    pub step_size: i32,
    pub half_width: i32,
    pub sweep_source: SweepSource,
    #[serde(default)]
    pub prediction: Option<Prediction>,
    /// One entry per attempt that failed to fit: why, and what the
    /// sweep did next. Empty when the first fit held, and on a run
    /// recorded before the log existed.
    #[serde(default)]
    pub attempts_log: Vec<FailedAttempt>,
    /// The reference frame of the attempt that ended the run: where it
    /// was taken and how many stars it listed. `None` when that attempt
    /// took none — a run stopped before its first reference frame, or a
    /// retry whose reference frame failed or was cancelled, the earlier
    /// attempts' centres and counts being in `attempts_log` — and on a
    /// run recorded before the star list existed.
    #[serde(default)]
    pub reference: Option<Reference>,
    /// The frame taken at the vertex and its verdict, on every run that
    /// took one — a run that fell back, or was stopped after it, among
    /// them. `None` on a run whose fit never held, one stopped before
    /// the frame, and one recorded before the record kept it.
    #[serde(default)]
    pub confirmation: Option<Confirmation>,
    /// The sweep's samples, exactly as it measured them.
    #[serde(default)]
    pub curve_points: Vec<CurvePoint>,
}

/// A run without its samples: what `get_focus_model` reports for the
/// most recent one, the points themselves being `get_focus_runs`'
/// business (docs/services/focus-model.md § `get_focus_model`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunSummary {
    pub at: String,
    pub filter: Option<String>,
    pub outcome: RunOutcome,
    pub error: Option<String>,
    pub method: SweepMethod,
    pub short: Option<ShortAttempt>,
    pub position: Option<i32>,
    pub hfr: Option<f64>,
    pub best_position: Option<i32>,
    pub best_hfr: Option<f64>,
    pub fit_r_squared: Option<f64>,
    pub samples_used: Option<usize>,
    pub attempts: Option<u32>,
    pub wing_slope: Option<f64>,
    pub temperature_c: Option<f64>,
    pub step_size: i32,
    pub half_width: i32,
    pub sweep_source: SweepSource,
    pub prediction: Option<Prediction>,
    pub attempts_log: Vec<FailedAttempt>,
    pub reference: Option<Reference>,
    pub confirmation: Option<Confirmation>,
    /// How many samples the run measured. The samples are read with
    /// `get_focus_runs`.
    pub curve_points_recorded: usize,
}

impl From<&FocusRun> for RunSummary {
    fn from(run: &FocusRun) -> Self {
        Self {
            at: run.at.clone(),
            filter: run.filter.clone(),
            outcome: run.outcome,
            error: run.error.clone(),
            method: run.method,
            short: run.short.clone(),
            position: run.position,
            hfr: run.hfr,
            best_position: run.best_position,
            best_hfr: run.best_hfr,
            fit_r_squared: run.fit_r_squared,
            samples_used: run.samples_used,
            attempts: run.attempts,
            wing_slope: run.wing_slope,
            temperature_c: run.temperature_c,
            step_size: run.step_size,
            half_width: run.half_width,
            sweep_source: run.sweep_source,
            prediction: run.prediction.clone(),
            attempts_log: run.attempts_log.clone(),
            reference: run.reference.clone(),
            confirmation: run.confirmation.clone(),
            curve_points_recorded: run.curve_points.len(),
        }
    }
}

impl FocusRun {
    /// A run that has everything but its measurement: the shape a
    /// failure is recorded in, and the base a success fills out.
    #[must_use]
    pub const fn new(
        at: String,
        filter: Option<String>,
        outcome: RunOutcome,
        step_size: i32,
        half_width: i32,
        sweep_source: SweepSource,
    ) -> Self {
        Self {
            at,
            filter,
            outcome,
            error: None,
            method: SweepMethod::Sweep,
            short: None,
            position: None,
            hfr: None,
            best_position: None,
            best_hfr: None,
            fit_r_squared: None,
            samples_used: None,
            attempts: None,
            wing_slope: None,
            temperature_c: None,
            step_size,
            half_width,
            sweep_source,
            prediction: None,
            attempts_log: Vec::new(),
            reference: None,
            confirmation: None,
            curve_points: Vec::new(),
        }
    }

    /// Fill in what a completed sweep measured.
    #[must_use]
    pub fn with_outcome(mut self, outcome: &SweepOutcome) -> Self {
        self.outcome = if outcome.confirmed {
            RunOutcome::Confirmed
        } else {
            RunOutcome::Fallback
        };
        self.method = outcome.method();
        self.short.clone_from(&outcome.short);
        self.position = Some(outcome.position);
        self.hfr = Some(outcome.hfr);
        self.best_position = Some(outcome.best_position);
        self.best_hfr = Some(outcome.best_hfr);
        self.fit_r_squared = Some(outcome.fit_r_squared);
        self.samples_used = Some(outcome.samples_used);
        self.attempts = Some(outcome.attempts);
        self.wing_slope = outcome.wing_slope;
        self.attempts_log.clone_from(&outcome.attempts_log);
        self.reference = Some(outcome.reference.clone());
        self.confirmation = Some(outcome.confirmation.clone());
        self.curve_points.clone_from(&outcome.curve_points);
        self
    }

    /// The last good entry this run earns, if any.
    #[must_use]
    pub fn last_good(&self) -> Option<LastGood> {
        if !self.outcome.is_confirmed() {
            return None;
        }
        Some(LastGood {
            filter: self.filter.clone(),
            position: self.position?,
            temperature_c: self.temperature_c,
            hfr: self.hfr?,
            at: self.at.clone(),
        })
    }
}

/// Every optical fact the sweep sizing reads, as `rp` reported it
/// (focus-model.md § Store): the part of a record's identity that says
/// which optics its measurements were taken through.
///
/// Two kinds of `None` live here. For the focal length, the aperture,
/// `microns_per_step` and the pixel size it is an unknown, which is
/// never a change; for the obstruction and a filter's wavelength it
/// stands for the value the sizing reads — no obstruction, 550 nm — and
/// is compared as that value, so stating it outright is no change.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OpticsIdentity {
    #[serde(default)]
    pub focal_length_mm: Option<f64>,
    #[serde(default)]
    pub aperture_mm: Option<f64>,
    /// `None` is a train that configures no obstruction.
    #[serde(default)]
    pub obstruction_mm: Option<f64>,
    #[serde(default)]
    pub microns_per_step: Option<f64>,
    #[serde(default)]
    pub pixel_size_um: Option<f64>,
    /// Filter name → configured wavelength, `None` for a filter whose
    /// entry carries none; empty on a train without a sole wheel.
    #[serde(default)]
    pub filter_wavelengths_nm: BTreeMap<String, Option<f64>>,
}

impl OpticsIdentity {
    /// These facts with what `current` reports taken on: a fact
    /// `current` does not know keeps the value held here, so the
    /// identity only ever fills in, and the two facts whose `None` is a
    /// value follow `current` outright.
    #[must_use]
    pub fn filled_in_from(&self, current: &Self) -> Self {
        Self {
            focal_length_mm: current.focal_length_mm.or(self.focal_length_mm),
            aperture_mm: current.aperture_mm.or(self.aperture_mm),
            obstruction_mm: current.obstruction_mm,
            microns_per_step: current.microns_per_step.or(self.microns_per_step),
            pixel_size_um: current.pixel_size_um.or(self.pixel_size_um),
            filter_wavelengths_nm: current.filter_wavelengths_nm.clone(),
        }
    }

    /// Every fact that differs from `current`, in a fixed order.
    fn stale_fields(&self, current: &Self) -> Vec<StaleField> {
        let mut stale = Vec::new();
        for (field, recorded, now) in [
            (
                "focal_length_mm",
                self.focal_length_mm,
                current.focal_length_mm,
            ),
            ("aperture_mm", self.aperture_mm, current.aperture_mm),
        ] {
            push_known_change(&mut stale, field, recorded, now);
        }
        if !same_value(
            self.obstruction_mm.unwrap_or(0.0),
            current.obstruction_mm.unwrap_or(0.0),
        ) {
            stale.push(StaleField {
                field: "obstruction_mm",
                recorded: fmt_number(self.obstruction_mm),
                current: fmt_number(current.obstruction_mm),
            });
        }
        for (field, recorded, now) in [
            (
                "microns_per_step",
                self.microns_per_step,
                current.microns_per_step,
            ),
            ("pixel_size_um", self.pixel_size_um, current.pixel_size_um),
        ] {
            push_known_change(&mut stale, field, recorded, now);
        }
        // Only the filters both sides hold: one that only one side holds
        // is the filter set's change, named there. A filter without a
        // wavelength is sized at the default, so that is what it is
        // compared as.
        let sized_at = |nm: Option<f64>| nm.unwrap_or(DEFAULT_WAVELENGTH_NM);
        let moved: Vec<(&String, Option<f64>, Option<f64>)> = self
            .filter_wavelengths_nm
            .iter()
            .filter_map(|(filter, recorded)| {
                let now = current.filter_wavelengths_nm.get(filter)?;
                (!same_value(sized_at(*recorded), sized_at(*now)))
                    .then_some((filter, *recorded, *now))
            })
            .collect();
        if !moved.is_empty() {
            let recorded = moved
                .iter()
                .map(|(filter, recorded, _)| format!("{filter} {}", fmt_number(*recorded)))
                .collect::<Vec<_>>();
            let now = moved
                .iter()
                .map(|(filter, _, now)| format!("{filter} {}", fmt_number(*now)))
                .collect::<Vec<_>>();
            stale.push(StaleField {
                field: "filter_wavelengths_nm",
                recorded: recorded.join(", "),
                current: now.join(", "),
            });
        }
        stale
    }
}

/// Push a change of a fact whose `None` is an unknown: compared only
/// when both sides know it.
fn push_known_change(
    stale: &mut Vec<StaleField>,
    field: &'static str,
    recorded: Option<f64>,
    current: Option<f64>,
) {
    if let (Some(recorded), Some(current)) = (recorded, current) {
        if !same_value(recorded, current) {
            stale.push(StaleField {
                field,
                recorded: recorded.to_string(),
                current: current.to_string(),
            });
        }
    }
}

/// Whether two readings are the same value, exactly: an identity is
/// the number `rp` reported, and the stored copy reads back from its
/// JSON as the value it was written from.
fn same_value(a: f64, b: f64) -> bool {
    a.total_cmp(&b).is_eq()
}

fn fmt_number(value: Option<f64>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

/// What `rp` reports for a train right now — the facts a record is
/// judged against.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct TrainFacts {
    pub focuser_id: Option<String>,
    pub camera_id: Option<String>,
    /// The wheel's filter names in position order; `None` without a
    /// sole wheel.
    pub filters: Option<Vec<String>>,
    pub optics: OpticsIdentity,
    /// The focuser the train's config names as its temperature
    /// sensor; `None` for the train's own terminal focuser.
    pub temperature_sensor: Option<String>,
}

/// One train fact a record no longer matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleField {
    pub field: &'static str,
    pub recorded: String,
    pub current: String,
}

impl fmt::Display for StaleField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} changed from {} to {}",
            self.field, self.recorded, self.current
        )
    }
}

fn fmt_optional(value: Option<&String>) -> String {
    value.map_or_else(|| "none".to_owned(), Clone::clone)
}

pub(crate) fn fmt_filters(value: Option<&Vec<String>>) -> String {
    value.map_or_else(|| "none".to_owned(), |names| names.join(", "))
}

/// Whether two wheels hold different filters, order disregarded. A
/// wheel that reports names and one that reports none are different.
pub(crate) fn filter_sets_differ(
    recorded: Option<&Vec<String>>,
    current: Option<&Vec<String>>,
) -> bool {
    match (recorded, current) {
        (None, None) => false,
        (Some(recorded), Some(current)) => {
            let mut recorded: Vec<&String> = recorded.iter().collect();
            let mut current: Vec<&String> = current.iter().collect();
            recorded.sort_unstable();
            current.sort_unstable();
            recorded != current
        }
        _ => true,
    }
}

/// What one optical train's focus model knows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusRecord {
    pub train_id: String,
    // --- the identity the record is only valid at ---
    #[serde(default)]
    pub focuser_id: Option<String>,
    #[serde(default)]
    pub camera_id: Option<String>,
    #[serde(default)]
    pub filters: Option<Vec<String>>,
    /// The optics the measurements were taken through; `None` on a
    /// record written before the store kept them, which is compared on
    /// nothing and fills them in on its next write.
    #[serde(default)]
    pub optics: Option<OpticsIdentity>,
    /// The focuser the train's config named as its temperature sensor
    /// when the readings were taken; `None` for the train's own
    /// terminal focuser, which is also where every reading of a record
    /// written before the store kept this came from.
    #[serde(default)]
    pub temperature_sensor: Option<String>,
    // --- what it learned ---
    #[serde(default)]
    pub reference_filter: Option<String>,
    #[serde(default)]
    pub offsets: BTreeMap<String, i32>,
    #[serde(default)]
    pub temperature_coefficient: Option<f64>,
    #[serde(default)]
    pub coefficient_runs: Option<usize>,
    #[serde(default)]
    pub coefficient_span_c: Option<f64>,
    /// The offsets the coefficient was fitted with: what was
    /// subtracted to put runs from several filters on one scale.
    /// Empty when the fit needed none, every run having come through
    /// one filter.
    #[serde(default)]
    pub coefficient_offsets: BTreeMap<String, i32>,
    /// The cut-off the coefficient was fitted from, RFC 3339 UTC: the
    /// runs recorded before it were left out. `None` when the fit
    /// judged every run the record held.
    #[serde(default)]
    pub coefficient_since: Option<String>,
    /// One entry per filter, the most recent confirmed result on it.
    #[serde(default)]
    pub last_good: Vec<LastGood>,
    /// The most recent runs, newest last.
    #[serde(default)]
    pub runs: Vec<FocusRun>,
    /// RFC 3339, UTC.
    #[serde(default)]
    pub updated_at: String,
}

impl FocusRecord {
    /// A fresh record for a train, carrying the identity it is valid
    /// at and nothing else.
    #[must_use]
    pub fn new(
        train_id: &str,
        focuser_id: Option<&str>,
        camera_id: Option<&str>,
        filters: Option<Vec<String>>,
    ) -> Self {
        Self {
            train_id: train_id.to_owned(),
            focuser_id: focuser_id.map(str::to_owned),
            camera_id: camera_id.map(str::to_owned),
            filters,
            optics: None,
            temperature_sensor: None,
            reference_filter: None,
            offsets: BTreeMap::new(),
            temperature_coefficient: None,
            coefficient_runs: None,
            coefficient_span_c: None,
            coefficient_offsets: BTreeMap::new(),
            coefficient_since: None,
            last_good: Vec::new(),
            runs: Vec::new(),
            updated_at: String::new(),
        }
    }

    /// Bring the record's optics up to date with `current`: a fact it
    /// did not know is taken on, one `current` does not report is
    /// kept. Only for a record that is not stale against `current`; a
    /// record adopting the train takes its optics as they stand.
    pub fn fill_in_optics(&mut self, current: &OpticsIdentity) {
        let held = self.optics.take().unwrap_or_default();
        self.optics = Some(held.filled_in_from(current));
    }

    /// Every train fact that differs from `facts`, in a fixed order.
    /// Empty means the record still describes this train.
    ///
    /// The filters are judged as a set: the same names in another
    /// wheel order are the same optics, and each filter's offset and
    /// last good focus are keyed by name, not by position. The message
    /// keeps the order each side reported. The optics are judged by
    /// [`OpticsIdentity`]'s two kinds of `None`, and a record that holds
    /// none is judged on its devices and filters alone. The temperature
    /// sensor is compared as written: its `None` is the train's own
    /// focuser, not an unknown.
    #[must_use]
    pub fn stale_fields(&self, facts: &TrainFacts) -> Vec<StaleField> {
        let mut stale = Vec::new();
        let mut check = |field: &'static str, differs: bool, recorded: String, current: String| {
            if differs {
                stale.push(StaleField {
                    field,
                    recorded,
                    current,
                });
            }
        };
        check(
            "focuser_id",
            self.focuser_id != facts.focuser_id,
            fmt_optional(self.focuser_id.as_ref()),
            fmt_optional(facts.focuser_id.as_ref()),
        );
        check(
            "camera_id",
            self.camera_id != facts.camera_id,
            fmt_optional(self.camera_id.as_ref()),
            fmt_optional(facts.camera_id.as_ref()),
        );
        check(
            "filters",
            filter_sets_differ(self.filters.as_ref(), facts.filters.as_ref()),
            fmt_filters(self.filters.as_ref()),
            fmt_filters(facts.filters.as_ref()),
        );
        if let Some(optics) = &self.optics {
            stale.extend(optics.stale_fields(&facts.optics));
        }
        if self.temperature_sensor != facts.temperature_sensor {
            stale.push(StaleField {
                field: "temperature_sensor",
                recorded: fmt_optional(self.temperature_sensor.as_ref()),
                current: fmt_optional(facts.temperature_sensor.as_ref()),
            });
        }
        stale
    }

    /// The most recent confirmed focus, whatever its filter.
    #[must_use]
    pub fn most_recent_last_good(&self) -> Option<&LastGood> {
        // `at` is RFC 3339 UTC at second resolution, so the strings
        // sort chronologically.
        self.last_good.iter().max_by(|a, b| a.at.cmp(&b.at))
    }

    /// The last good focus on one filter.
    #[must_use]
    pub fn last_good_for(&self, filter: Option<&str>) -> Option<&LastGood> {
        self.last_good
            .iter()
            .find(|entry| entry.filter.as_deref() == filter)
    }

    /// One filter's offset from the reference; `None` for a filter the
    /// record has no offset for, and for a filterless slot.
    #[must_use]
    pub fn offset_for(&self, filter: Option<&str>) -> Option<i32> {
        self.offsets.get(filter?).copied()
    }

    /// Record a filter's last good focus, replacing its earlier entry.
    pub fn set_last_good(&mut self, entry: LastGood) {
        self.last_good.retain(|held| held.filter != entry.filter);
        self.last_good.push(entry);
    }

    /// Write the reference filter and the offsets, the reference at 0.
    ///
    /// A temperature coefficient fitted with offsets these move is
    /// dropped with them: the fit subtracted the old ones to put its
    /// runs on one scale, so under new ones it describes a scale this
    /// record no longer keeps. The runs it was fitted from stay, so
    /// re-fitting it is one `calibrate_temperature` call.
    pub fn set_offsets(&mut self, reference: Option<&str>, mut offsets: BTreeMap<String, i32>) {
        if let Some(reference) = reference {
            offsets.insert(reference.to_owned(), 0);
        }
        if self.offsets_move_the_coefficient(&offsets) {
            tracing::debug!(
                train_id = %self.train_id,
                "the temperature coefficient was dropped: the offsets it was fitted with moved"
            );
            self.clear_temperature_coefficient();
        }
        self.reference_filter = reference.map(str::to_owned);
        self.offsets = offsets;
    }

    /// Whether `offsets` move one the stored coefficient was fitted
    /// with. A fit that needed none — every run through one filter, or
    /// a train with no wheel — is unaffected by any of them.
    fn offsets_move_the_coefficient(&self, offsets: &BTreeMap<String, i32>) -> bool {
        self.coefficient_offsets
            .iter()
            .any(|(filter, used)| offsets.get(filter) != Some(used))
    }

    /// Write the temperature model: the coefficient, the runs and
    /// span it was fitted over, the offsets it subtracted to put them
    /// on one scale, and the cut-off it was fitted from.
    pub fn set_temperature_coefficient(
        &mut self,
        coefficient: Option<f64>,
        runs: usize,
        span_c: f64,
        offsets_used: BTreeMap<String, i32>,
        since: Option<String>,
    ) {
        self.temperature_coefficient = coefficient;
        self.coefficient_runs = Some(runs);
        self.coefficient_span_c = Some(span_c);
        self.coefficient_offsets = offsets_used;
        self.coefficient_since = since;
    }

    /// Forget the temperature model.
    fn clear_temperature_coefficient(&mut self) {
        self.temperature_coefficient = None;
        self.coefficient_runs = None;
        self.coefficient_span_c = None;
        self.coefficient_offsets.clear();
        self.coefficient_since = None;
    }

    /// Append a run, dropping the oldest once `runs_kept` is reached.
    pub fn push_run(&mut self, run: FocusRun, runs_kept: usize) {
        if let Some(entry) = run.last_good() {
            self.set_last_good(entry);
        }
        self.runs.push(run);
        let keep = runs_kept.max(1);
        if self.runs.len() > keep {
            let excess = self.runs.len().saturating_sub(keep);
            self.runs.drain(..excess);
        }
        self.trim_to_point_cap();
    }

    /// Drop the oldest runs until the samples they hold fit under
    /// [`MAX_STORED_CURVE_POINTS`].
    ///
    /// The run count alone does not bound the file: a coarse grid,
    /// several attempts and a long history multiply, and an
    /// unattended rig would find that out by filling its state
    /// volume. The newest run is always kept whole, however many
    /// points it measured.
    fn trim_to_point_cap(&mut self) {
        let mut held: usize = self
            .runs
            .iter()
            .map(|run| run.curve_points.len())
            .fold(0, usize::saturating_add);
        let mut dropped: usize = 0;
        while held > MAX_STORED_CURVE_POINTS && dropped.saturating_add(1) < self.runs.len() {
            let oldest = self
                .runs
                .get(dropped)
                .map_or(0, |run| run.curve_points.len());
            held = held.saturating_sub(oldest);
            dropped = dropped.saturating_add(1);
        }
        if dropped > 0 {
            tracing::debug!(
                train_id = %self.train_id,
                dropped,
                "the oldest runs were dropped to keep the record under the sample cap"
            );
            self.runs.drain(..dropped);
        }
    }

    /// The runs newest first, at most `limit`, optionally one filter's.
    #[must_use]
    pub fn recent_runs(&self, limit: usize, filter: Option<&str>) -> Vec<&FocusRun> {
        self.runs
            .iter()
            .rev()
            .filter(|run| filter.is_none_or(|name| run.filter.as_deref() == Some(name)))
            .take(limit)
            .collect()
    }

    /// How many runs the record holds, optionally on one filter.
    #[must_use]
    pub fn run_count(&self, filter: Option<&str>) -> usize {
        self.runs
            .iter()
            .filter(|run| filter.is_none_or(|name| run.filter.as_deref() == Some(name)))
            .count()
    }

    /// Forget what a re-homed focuser invalidated: the runs, the last
    /// good positions and the temperature model. The reference and the
    /// offsets stay — they are differences between filters.
    pub fn reset_measurements(&mut self) {
        self.runs.clear();
        self.last_good.clear();
        self.clear_temperature_coefficient();
    }
}

/// Errors from the store. See the `rp-targets` crate design for the
/// redb-generation vs schema-version distinction.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The parent directory of the store file could not be created.
    #[error("failed to create the store directory '{}': {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Failed to open or create the redb file. Never constructed for a
    /// redb-format generation bump — see [`Self::RedbUpgradeRequired`].
    #[error("failed to open the focus store: {0}")]
    Open(redb::DatabaseError),
    #[error("failed to begin transaction: {0}")]
    Txn(#[from] redb::TransactionError),
    #[error("failed to open table: {0}")]
    Table(#[from] redb::TableError),
    #[error("storage error: {0}")]
    Storage(#[from] redb::StorageError),
    #[error("failed to commit transaction: {0}")]
    Commit(#[from] redb::CommitError),
    #[error("failed to encode/decode a focus record: {0}")]
    Encode(#[from] serde_json::Error),
    /// The redb file-format generation on disk is older than this
    /// build's redb understands; run the documented one-time
    /// `redb::Database::upgrade()`.
    #[error(
        "the focus store's file format requires a one-time redb upgrade (see docs/crates/rp-targets.md)"
    )]
    RedbUpgradeRequired,
    /// The on-disk `schema_version` is newer than this build supports.
    #[error("on-disk schema version {found} is newer than this build supports (max {supported})")]
    UnsupportedSchemaVersion { found: u32, supported: u32 },
    /// The blocking task running a redb operation panicked or was
    /// cancelled.
    #[error("focus store blocking task join error: {0}")]
    Join(String),
    /// A `meta` value was not shaped as this module writes it.
    #[error("the focus store's meta table is corrupt: {0}")]
    Corrupt(String),
}

/// The store: one redb file, opened once at startup and shared behind
/// an `Arc`. Every operation runs its transaction on the Tokio blocking
/// pool.
#[derive(Debug, Clone)]
pub struct FocusStore {
    db: Arc<Database>,
    /// Held across the read and the write of an [`update`], so two
    /// calls cannot both load a record and write back over each other.
    ///
    /// [`update`]: FocusStore::update
    write_lock: Arc<tokio::sync::Mutex<()>>,
}

impl FocusStore {
    /// Open (creating if absent) the store at `path`, creating its
    /// parent directory, initializing a fresh file's `schema_version`
    /// or checking an existing one.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::CreateDir`] if the parent directory cannot
    /// be created, [`StoreError::RedbUpgradeRequired`] if the file was
    /// written by an older redb generation,
    /// [`StoreError::UnsupportedSchemaVersion`] if it was written by a
    /// newer build, or the relevant I/O variant otherwise.
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let db = tokio::task::spawn_blocking(move || open_and_init(&path))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))??;
        Ok(Self::holding(db))
    }

    /// A store held in memory, initialized as a fresh file is.
    ///
    /// Every redb commit flushes its file to the disk, so a test that
    /// opens a file pays a flush per write and runs as slowly as the
    /// disk under it answers. A test whose subject is not the file holds
    /// its store here; the store's own tests open the file.
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self {
        let db = Database::builder()
            .create_with_backend(redb::backends::InMemoryBackend::new())
            .unwrap();
        Self::holding(init_schema(db).unwrap())
    }

    fn holding(db: Database) -> Self {
        Self {
            db: Arc::new(db),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The record for `train_id`, if any.
    ///
    /// # Errors
    ///
    /// Returns the redb or decoding variant of [`StoreError`].
    pub async fn get(&self, train_id: &str) -> Result<Option<FocusRecord>, StoreError> {
        let db = Arc::clone(&self.db);
        let train_id = train_id.to_owned();
        tokio::task::spawn_blocking(move || get_sync(&db, &train_id))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))?
    }

    /// Write `record`, overwriting any record for the same train and
    /// stamping `updated_at`.
    ///
    /// # Errors
    ///
    /// Returns the redb or encoding variant of [`StoreError`].
    pub async fn put(&self, mut record: FocusRecord) -> Result<FocusRecord, StoreError> {
        record.updated_at = now_rfc3339();
        let db = Arc::clone(&self.db);
        let stored = record.clone();
        tokio::task::spawn_blocking(move || put_sync(&db, &stored))
            .await
            .map_err(|e| StoreError::Join(e.to_string()))??;
        Ok(record)
    }

    /// Read the train's record, apply `change` to it and write the
    /// result back, all under the store's write lock.
    ///
    /// A focus run loads the record before its sweep and writes minutes
    /// later; between the two another call may have written the same
    /// train. `change` therefore receives the record as it stands at
    /// write time, not the one the caller read, and returns the record
    /// to store alongside whatever it wants reported.
    ///
    /// # Errors
    ///
    /// Returns `change`'s own error, and the redb or encoding variant
    /// of [`StoreError`].
    pub async fn update<T, E, F>(&self, train_id: &str, change: F) -> Result<(FocusRecord, T), E>
    where
        E: From<StoreError>,
        F: FnOnce(Option<FocusRecord>) -> Result<(FocusRecord, T), E> + Send,
    {
        let _guard = self.write_lock.lock().await;
        let held = self.get(train_id).await?;
        let (record, reported) = change(held)?;
        let written = self.put(record).await?;
        Ok((written, reported))
    }
}

/// The stamp every write carries: RFC 3339, UTC, seconds.
#[must_use]
pub fn now_rfc3339() -> String {
    format!("{:.0}", jiff::Timestamp::now())
}

fn open_and_init(path: &Path) -> Result<Database, StoreError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| StoreError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let db = Database::create(path).map_err(|e| match e {
        redb::DatabaseError::UpgradeRequired(_) => StoreError::RedbUpgradeRequired,
        other => StoreError::Open(other),
    })?;
    init_schema(db)
}

/// Give a fresh database its tables and `schema_version`, or check the
/// version of one that has them.
fn init_schema(db: Database) -> Result<Database, StoreError> {
    let write_txn = db.begin_write()?;
    {
        // Touch the records table so a fresh file always has both.
        write_txn.open_table(RECORDS_TABLE)?;

        let mut meta = write_txn.open_table(META_TABLE)?;
        let found = match meta.get(SCHEMA_VERSION_KEY)? {
            None => None,
            Some(bytes) => Some(decode_schema_version(bytes.value())?),
        };
        match found {
            None => {
                meta.insert(
                    SCHEMA_VERSION_KEY,
                    CURRENT_SCHEMA_VERSION.to_le_bytes().as_slice(),
                )?;
            }
            Some(found) if found > CURRENT_SCHEMA_VERSION => {
                return Err(StoreError::UnsupportedSchemaVersion {
                    found,
                    supported: CURRENT_SCHEMA_VERSION,
                });
            }
            Some(found) => {
                // found < CURRENT_SCHEMA_VERSION would run ordered
                // migration steps here; none exist yet.
                if found < CURRENT_SCHEMA_VERSION {
                    meta.insert(
                        SCHEMA_VERSION_KEY,
                        CURRENT_SCHEMA_VERSION.to_le_bytes().as_slice(),
                    )?;
                }
            }
        }
    }
    write_txn.commit()?;
    Ok(db)
}

fn decode_schema_version(bytes: &[u8]) -> Result<u32, StoreError> {
    let array: [u8; 4] = bytes.try_into().map_err(|_| {
        StoreError::Corrupt(format!(
            "schema_version value is {} bytes, expected 4",
            bytes.len()
        ))
    })?;
    Ok(u32::from_le_bytes(array))
}

fn put_sync(db: &Database, record: &FocusRecord) -> Result<(), StoreError> {
    let write_txn = db.begin_write()?;
    {
        let mut table = write_txn.open_table(RECORDS_TABLE)?;
        let bytes = serde_json::to_vec(record)?;
        table.insert(record.train_id.as_str(), bytes.as_slice())?;
    }
    write_txn.commit()?;
    Ok(())
}

fn get_sync(db: &Database, train_id: &str) -> Result<Option<FocusRecord>, StoreError> {
    let read_txn = db.begin_read()?;
    let table = read_txn.open_table(RECORDS_TABLE)?;
    let record = match table.get(train_id)? {
        Some(value) => Some(serde_json::from_slice(value.value())?),
        None => None,
    };
    Ok(record)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    fn facts() -> TrainFacts {
        TrainFacts {
            focuser_id: Some("main-focuser".to_owned()),
            camera_id: Some("main-cam".to_owned()),
            filters: Some(vec!["L".to_owned(), "Ha".to_owned()]),
            optics: optics(),
            temperature_sensor: None,
        }
    }

    /// The reference rig's optics: 500 mm at 100 mm, unobstructed,
    /// 2.5 µm a step, 5.6 µm pixels, Ha at 656 nm and L without a
    /// wavelength.
    fn optics() -> OpticsIdentity {
        OpticsIdentity {
            focal_length_mm: Some(500.0),
            aperture_mm: Some(100.0),
            obstruction_mm: None,
            microns_per_step: Some(2.5),
            pixel_size_um: Some(5.6),
            filter_wavelengths_nm: [("L".to_owned(), None), ("Ha".to_owned(), Some(656.0))].into(),
        }
    }

    fn record_at(optics: OpticsIdentity) -> FocusRecord {
        let mut record = record();
        record.optics = Some(optics);
        record
    }

    fn record() -> FocusRecord {
        FocusRecord::new(
            "main",
            Some("main-focuser"),
            Some("main-cam"),
            Some(vec!["L".to_owned(), "Ha".to_owned()]),
        )
    }

    fn run(at: &str, filter: Option<&str>, outcome: RunOutcome, position: i32) -> FocusRun {
        let mut run = FocusRun::new(
            at.to_owned(),
            filter.map(str::to_owned),
            outcome,
            17,
            68,
            SweepSource::Derived,
        );
        run.position = Some(position);
        run.hfr = Some(1.2);
        run.temperature_c = Some(11.0);
        run
    }

    async fn open_temp() -> (FocusStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = FocusStore::open(dir.path().join("focus-model.redb"))
            .await
            .unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn open_creates_the_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("state").join("focus.redb");
        FocusStore::open(&path).await.unwrap();
        assert!(path.exists());
    }

    #[tokio::test]
    async fn a_train_without_a_record_reads_as_none() {
        let (store, _dir) = open_temp().await;
        assert_eq!(store.get("main").await.unwrap(), None);
    }

    #[test]
    fn the_stamp_is_rfc_3339_in_utc_to_the_second() {
        let stamp = now_rfc3339();
        assert_eq!(stamp.len(), "2026-12-14T04:01:51Z".len(), "{stamp}");
        assert!(stamp.ends_with('Z'), "{stamp}");
        stamp.parse::<jiff::Timestamp>().unwrap();
    }

    #[tokio::test]
    async fn put_then_get_round_trips_and_stamps_the_write() {
        let (store, _dir) = open_temp().await;
        let stored = store.put(record()).await.unwrap();
        assert_ne!(stored.updated_at, "");
        assert_eq!(store.get("main").await.unwrap(), Some(stored));
    }

    #[tokio::test]
    async fn a_second_put_overwrites_the_train() {
        let (store, _dir) = open_temp().await;
        store.put(record()).await.unwrap();
        let mut newer = record();
        newer.set_offsets(Some("L"), [("Ha".to_owned(), 46)].into());
        store.put(newer).await.unwrap();
        let stored = store.get("main").await.unwrap().unwrap();
        assert_eq!(stored.offset_for(Some("Ha")), Some(46));
        assert_eq!(stored.reference_filter.as_deref(), Some("L"));
    }

    #[tokio::test]
    async fn records_of_other_trains_are_untouched() {
        let (store, _dir) = open_temp().await;
        store.put(record()).await.unwrap();
        let mut guide = FocusRecord::new("guide", Some("guide-focuser"), None, None);
        guide.push_run(
            run("2026-09-10T22:00:00Z", None, RunOutcome::Confirmed, 500),
            5,
        );
        store.put(guide).await.unwrap();
        assert_eq!(store.get("main").await.unwrap().unwrap().runs.len(), 0);
        assert_eq!(store.get("guide").await.unwrap().unwrap().runs.len(), 1);
    }

    #[tokio::test]
    async fn reopen_preserves_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("focus.redb");
        {
            let store = FocusStore::open(&path).await.unwrap();
            store.put(record()).await.unwrap();
        }
        let store = FocusStore::open(&path).await.unwrap();
        assert!(store.get("main").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn open_rejects_a_newer_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("focus.redb");
        let db = Database::create(&path).unwrap();
        let write_txn = db.begin_write().unwrap();
        {
            let mut meta = write_txn.open_table(META_TABLE).unwrap();
            meta.insert(
                SCHEMA_VERSION_KEY,
                (CURRENT_SCHEMA_VERSION + 1).to_le_bytes().as_slice(),
            )
            .unwrap();
        }
        write_txn.commit().unwrap();
        drop(db);

        let err = FocusStore::open(&path).await.unwrap_err();
        assert!(
            matches!(err, StoreError::UnsupportedSchemaVersion { found, .. } if found == CURRENT_SCHEMA_VERSION + 1),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_record_written_by_an_older_shape_still_reads() {
        let (store, _dir) = open_temp().await;
        let db = Arc::clone(&store.db);
        tokio::task::spawn_blocking(move || {
            let write_txn = db.begin_write().unwrap();
            {
                let mut table = write_txn.open_table(RECORDS_TABLE).unwrap();
                let legacy = serde_json::json!({
                    "train_id": "main",
                    "focuser_id": "main-focuser",
                    "future_field": true
                });
                table
                    .insert("main", serde_json::to_vec(&legacy).unwrap().as_slice())
                    .unwrap();
            }
            write_txn.commit().unwrap();
        })
        .await
        .unwrap();

        let stored = store.get("main").await.unwrap().unwrap();
        assert_eq!(stored.camera_id, None);
        assert!(stored.runs.is_empty(), "{:?}", stored.runs);
        assert!(stored.offsets.is_empty(), "{:?}", stored.offsets);
    }

    #[test]
    fn a_matching_record_has_no_stale_fields() {
        let stale = record().stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn every_train_fact_is_judged_by_name() {
        let record = record();

        let mut changed = facts();
        changed.camera_id = Some("new-cam".to_owned());
        assert_eq!(
            record.stale_fields(&changed)[0].to_string(),
            "camera_id changed from main-cam to new-cam"
        );

        let mut changed = facts();
        changed.focuser_id = None;
        assert_eq!(
            record.stale_fields(&changed)[0].to_string(),
            "focuser_id changed from main-focuser to none"
        );

        let mut changed = facts();
        changed.filters = Some(vec!["L".to_owned(), "Ha".to_owned(), "OIII".to_owned()]);
        assert_eq!(
            record.stale_fields(&changed)[0].to_string(),
            "filters changed from L, Ha to L, Ha, OIII"
        );
    }

    /// The offsets and the last good focus are keyed by filter name,
    /// so the same filters in another wheel order describe the same
    /// train and must not throw the model away.
    #[test]
    fn reordering_the_same_filters_is_not_stale() {
        let record = record();
        let mut reordered = facts();
        reordered.filters = Some(vec!["Ha".to_owned(), "L".to_owned()]);
        let stale = record.stale_fields(&reordered);
        assert!(stale.is_empty(), "{stale:?}");

        let mut gone = facts();
        gone.filters = None;
        assert_eq!(
            record.stale_fields(&gone)[0].to_string(),
            "filters changed from L, Ha to none"
        );
    }

    /// The sensor's `None` is the train's own focuser, so naming a
    /// stand-in, changing it and removing it are each a change.
    #[test]
    fn the_temperature_sensor_is_compared_as_written() {
        let mut stand_in = facts();
        stand_in.temperature_sensor = Some("oag-focuser".to_owned());
        let stale = record().stale_fields(&stand_in);
        assert_eq!(stale.len(), 1, "{stale:?}");
        assert_eq!(
            stale[0].to_string(),
            "temperature_sensor changed from none to oag-focuser"
        );

        let mut named = record();
        named.temperature_sensor = Some("oag-focuser".to_owned());
        let stale = named.stale_fields(&stand_in);
        assert!(stale.is_empty(), "{stale:?}");

        let mut other = facts();
        other.temperature_sensor = Some("guide-focuser".to_owned());
        assert_eq!(
            named.stale_fields(&other)[0].to_string(),
            "temperature_sensor changed from oag-focuser to guide-focuser"
        );
        assert_eq!(
            named.stale_fields(&facts())[0].to_string(),
            "temperature_sensor changed from oag-focuser to none"
        );
    }

    /// Every reading of a record written before the store kept the
    /// sensor came from the train's own focuser, which is what the
    /// missing field reads as.
    #[test]
    fn a_record_without_a_temperature_sensor_reads_as_the_trains_own_focuser() {
        let mut json = serde_json::to_value(record()).unwrap();
        json.as_object_mut().unwrap().remove("temperature_sensor");
        let old: FocusRecord = serde_json::from_value(json).unwrap();
        assert_eq!(old.temperature_sensor, None);
        let stale = old.stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn a_record_at_the_same_optics_has_no_stale_fields() {
        let stale = record_at(optics()).stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn an_optical_fact_both_sides_know_and_disagree_on_is_stale() {
        let record = record_at(OpticsIdentity {
            aperture_mm: Some(90.0),
            ..optics()
        });
        let stale = record.stale_fields(&facts());
        assert_eq!(stale.len(), 1, "{stale:?}");
        assert_eq!(stale[0].to_string(), "aperture_mm changed from 90 to 100");

        let record = record_at(OpticsIdentity {
            focal_length_mm: Some(530.0),
            microns_per_step: Some(5.0),
            pixel_size_um: Some(3.76),
            ..optics()
        });
        let stale: Vec<String> = record
            .stale_fields(&facts())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            stale,
            [
                "focal_length_mm changed from 530 to 500",
                "microns_per_step changed from 5 to 2.5",
                "pixel_size_um changed from 3.76 to 5.6",
            ]
        );
    }

    /// A camera that has not reported its pixel size, a driver without
    /// `StepSize`: a fact either side does not know is no change, so a
    /// read that failed once cannot reset the record.
    #[test]
    fn an_optical_fact_unknown_on_either_side_is_no_change() {
        let mut unknown_now = facts();
        unknown_now.optics.pixel_size_um = None;
        unknown_now.optics.microns_per_step = None;
        unknown_now.optics.focal_length_mm = None;
        unknown_now.optics.aperture_mm = None;
        let stale = record_at(optics()).stale_fields(&unknown_now);
        assert!(stale.is_empty(), "{stale:?}");

        let unknown_then = record_at(OpticsIdentity {
            focal_length_mm: None,
            aperture_mm: None,
            microns_per_step: None,
            pixel_size_um: None,
            ..optics()
        });
        let stale = unknown_then.stale_fields(&facts());
        assert!(stale.is_empty(), "{stale:?}");
    }

    #[test]
    fn a_record_that_holds_no_optics_is_judged_on_its_devices_alone() {
        let mut other_optics = facts();
        other_optics.optics.aperture_mm = Some(203.0);
        other_optics.optics.obstruction_mm = Some(68.0);
        let stale = record().stale_fields(&other_optics);
        assert!(stale.is_empty(), "{stale:?}");
    }

    /// No obstruction is an unobstructed train and no wavelength is
    /// 550 nm: configuring an obstruction or a wavelength the sizing did
    /// not already assume is a change like any other.
    #[test]
    fn an_omitted_obstruction_or_wavelength_is_compared_as_the_value_it_stands_for() {
        let mut obstructed = facts();
        obstructed.optics.obstruction_mm = Some(68.0);
        assert_eq!(
            record_at(optics()).stale_fields(&obstructed)[0].to_string(),
            "obstruction_mm changed from none to 68"
        );

        let mut tuned = facts();
        tuned
            .optics
            .filter_wavelengths_nm
            .insert("Ha".to_owned(), Some(656.3));
        assert_eq!(
            record_at(optics()).stale_fields(&tuned)[0].to_string(),
            "filter_wavelengths_nm changed from Ha 656 to Ha 656.3"
        );
    }

    /// An obstruction of 0 and a wavelength of 550 nm are what the
    /// sizing assumed without them, so writing either down changes no
    /// number the sweep is sized from and resets nothing.
    #[test]
    fn stating_the_value_the_sizing_assumed_is_no_change() {
        let mut stated = facts();
        stated.optics.obstruction_mm = Some(0.0);
        stated
            .optics
            .filter_wavelengths_nm
            .insert("L".to_owned(), Some(550.0));
        let stale = record_at(optics()).stale_fields(&stated);
        assert!(stale.is_empty(), "{stale:?}");
    }

    /// A filter only one side holds is the filter set's change, and the
    /// wavelengths do not name it a second time.
    #[test]
    fn a_wavelength_only_one_side_holds_is_left_to_the_filter_set() {
        let mut more = facts();
        more.filters = Some(vec!["L".to_owned(), "Ha".to_owned(), "OIII".to_owned()]);
        more.optics
            .filter_wavelengths_nm
            .insert("OIII".to_owned(), Some(500.7));
        let stale: Vec<String> = record_at(optics())
            .stale_fields(&more)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(stale, ["filters changed from L, Ha to L, Ha, OIII"]);
    }

    #[test]
    fn filling_in_takes_on_what_was_unknown_and_keeps_what_is_no_longer_reported() {
        let mut record = record();
        record.fill_in_optics(&optics());
        assert_eq!(record.optics, Some(optics()));

        let mut camera_offline = optics();
        camera_offline.pixel_size_um = None;
        camera_offline.obstruction_mm = Some(0.0);
        record.fill_in_optics(&camera_offline);
        let held = record.optics.unwrap();
        assert_eq!(
            held.pixel_size_um,
            Some(5.6),
            "kept: the camera said nothing"
        );
        assert_eq!(held.obstruction_mm, Some(0.0), "followed: a value");
    }

    #[test]
    fn a_record_with_optics_round_trips_through_its_json() {
        let record = record_at(optics());
        let json = serde_json::to_vec(&record).unwrap();
        let read: FocusRecord = serde_json::from_slice(&json).unwrap();
        assert_eq!(read, record);
    }

    /// The record `update` hands the closure is the one in the store
    /// at write time, not whatever the caller read minutes earlier.
    #[tokio::test]
    async fn update_applies_to_the_record_as_it_stands() {
        let dir = tempfile::tempdir().unwrap();
        let store = FocusStore::open(dir.path().join("focus.redb"))
            .await
            .unwrap();
        let mut first = record();
        first.push_run(
            run("2026-09-10T22:00:00Z", Some("L"), RunOutcome::Confirmed, 1),
            50,
        );
        store.put(first).await.unwrap();

        let (written, reported) = store
            .update("main", |held| {
                let mut record = held.expect("the stored record");
                record.push_run(
                    run("2026-09-10T23:00:00Z", Some("L"), RunOutcome::Confirmed, 2),
                    50,
                );
                Ok::<_, StoreError>((record, "appended"))
            })
            .await
            .unwrap();
        assert_eq!(reported, "appended");
        assert_eq!(written.runs.len(), 2);
        assert_eq!(store.get("main").await.unwrap().unwrap().runs.len(), 2);
    }

    #[tokio::test]
    async fn update_writes_nothing_when_the_change_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let store = FocusStore::open(dir.path().join("focus.redb"))
            .await
            .unwrap();
        let refused: Result<(FocusRecord, ()), StoreError> = store
            .update("main", |held| {
                assert!(held.is_none(), "no record for the train");
                Err(StoreError::Join("no record".to_owned()))
            })
            .await;
        assert!(refused.is_err());
        assert!(store.get("main").await.unwrap().is_none());
    }

    /// The run count alone does not bound the file: a coarse grid over
    /// several attempts is a hundred samples a run, so the oldest runs
    /// go when their samples add up, newest kept whole.
    #[test]
    fn the_history_is_capped_by_its_samples_too() {
        let mut record = record();
        let bulk = MAX_STORED_CURVE_POINTS / 2;
        for i in 0..3 {
            let mut run = run(
                &format!("2026-09-1{i}T22:00:00Z"),
                Some("L"),
                RunOutcome::Fallback,
                29_000 + i,
            );
            run.curve_points = vec![
                CurvePoint {
                    position: 1,
                    hfr: Some(1.0),
                    star_count: 1,
                    document_id: String::new(),
                    rejected: None,
                };
                bulk
            ];
            record.push_run(run, 500);
        }
        assert_eq!(record.runs.len(), 2, "the oldest run's samples went");
        assert_eq!(record.runs[1].position, Some(29_002), "the newest stays");
    }

    #[test]
    fn the_history_is_capped_oldest_first() {
        let mut record = record();
        for i in 0..5 {
            record.push_run(
                run(
                    &format!("2026-09-1{i}T22:00:00Z"),
                    Some("L"),
                    RunOutcome::Fallback,
                    29_000 + i,
                ),
                3,
            );
        }
        assert_eq!(record.runs.len(), 3);
        assert_eq!(record.runs[0].position, Some(29_002));
        assert_eq!(record.runs[2].position, Some(29_004));
    }

    #[test]
    fn only_a_confirmed_run_updates_the_filters_last_good() {
        let mut record = record();
        record.push_run(
            run(
                "2026-09-10T20:00:00Z",
                Some("L"),
                RunOutcome::Fallback,
                29_700,
            ),
            50,
        );
        assert!(record.last_good.is_empty(), "{:?}", record.last_good);

        record.push_run(
            run(
                "2026-09-10T21:00:00Z",
                Some("L"),
                RunOutcome::Confirmed,
                29_766,
            ),
            50,
        );
        assert_eq!(record.last_good_for(Some("L")).unwrap().position, 29_766);

        // The next confirmed run on the same filter replaces it.
        record.push_run(
            run(
                "2026-09-10T22:00:00Z",
                Some("L"),
                RunOutcome::Confirmed,
                29_770,
            ),
            50,
        );
        assert_eq!(record.last_good.len(), 1);
        assert_eq!(record.last_good_for(Some("L")).unwrap().position, 29_770);
    }

    #[test]
    fn each_filter_keeps_its_own_last_good_and_the_newest_anchors() {
        let mut record = record();
        record.push_run(
            run(
                "2026-09-09T22:00:00Z",
                Some("L"),
                RunOutcome::Confirmed,
                29_766,
            ),
            50,
        );
        record.push_run(
            run(
                "2026-09-10T22:00:00Z",
                Some("Ha"),
                RunOutcome::Confirmed,
                29_812,
            ),
            50,
        );
        assert_eq!(record.last_good.len(), 2);
        assert_eq!(record.most_recent_last_good().unwrap().position, 29_812);
        assert_eq!(record.last_good_for(Some("L")).unwrap().position, 29_766);
    }

    #[test]
    fn an_outcomes_log_name_is_its_record_name() {
        for outcome in [
            RunOutcome::Confirmed,
            RunOutcome::Fallback,
            RunOutcome::NotEnoughStars,
            RunOutcome::MonotonicCurve,
            RunOutcome::PoorFit,
            RunOutcome::Cancelled,
            RunOutcome::Error,
        ] {
            assert_eq!(
                serde_json::to_value(outcome).unwrap(),
                serde_json::json!(outcome.as_str())
            );
        }
    }

    #[test]
    fn a_run_recorded_before_the_short_focus_reads_as_a_sweep() {
        let mut json = serde_json::to_value(FocusRun::new(
            "2026-12-01T00:00:00Z".to_owned(),
            None,
            RunOutcome::Confirmed,
            20,
            80,
            SweepSource::Derived,
        ))
        .unwrap();
        let map = json.as_object_mut().unwrap();
        map.remove("method");
        map.remove("short");
        let run: FocusRun = serde_json::from_value(json).unwrap();
        assert_eq!((run.method, run.short), (SweepMethod::Sweep, None));
    }

    #[test]
    fn a_short_runs_account_round_trips_through_its_json() {
        let mut run = FocusRun::new(
            "2026-12-21T02:43:19Z".to_owned(),
            Some("L".to_owned()),
            RunOutcome::Confirmed,
            42,
            166,
            SweepSource::Derived,
        );
        run.method = SweepMethod::Short;
        run.short = Some(ShortAttempt {
            centre: 29_496,
            wing: 100,
            points: Vec::new(),
            vertex: Some(29_494.8),
            slope: Some(4.1),
            focused_hfr: Some(1.0),
            confirmation: None,
            fallback: None,
            grid_centre: None,
        });
        let json = serde_json::to_value(&run).unwrap();
        assert_eq!(json["method"], "short");
        assert_eq!(json["short"]["fallback"], serde_json::Value::Null);
        let back: FocusRun = serde_json::from_value(json).unwrap();
        assert_eq!(back, run);
    }

    #[test]
    fn a_short_account_without_a_grid_centre_reads_as_centred_on_its_start() {
        let mut run = FocusRun::new(
            "2026-12-21T02:43:19Z".to_owned(),
            Some("L".to_owned()),
            RunOutcome::Confirmed,
            42,
            166,
            SweepSource::Derived,
        );
        run.short = Some(ShortAttempt {
            centre: 29_496,
            wing: 100,
            points: Vec::new(),
            vertex: Some(29_380.2),
            slope: Some(4.1),
            focused_hfr: Some(1.0),
            confirmation: None,
            fallback: Some(crate::sweep::ShortFallback::Outside),
            grid_centre: Some(29_380),
        });
        let mut json = serde_json::to_value(&run).unwrap();
        json["short"]
            .as_object_mut()
            .unwrap()
            .remove("grid_centre")
            .unwrap();
        let back: FocusRun = serde_json::from_value(json).unwrap();
        assert_eq!(back.short.unwrap().grid_centre, None);
    }

    #[test]
    fn a_runs_confirmation_round_trips_through_its_json() {
        let mut fallback = run(
            "2026-12-07T01:09:00Z",
            Some("R"),
            RunOutcome::Fallback,
            29_494,
        );
        fallback.confirmation = Some(Confirmation {
            position: 29_491,
            document_id: "doc-c".to_owned(),
            hfr: Some(1.4),
            star_count: 1_812,
            accepted: false,
            rejected: Some(crate::sweep::ConfirmationRejection::Worse),
        });
        let json = serde_json::to_value(&fallback).unwrap();
        assert_eq!(json["confirmation"]["rejected"], "worse");
        let read: FocusRun = serde_json::from_value(json).unwrap();
        assert_eq!(read, fallback);
    }

    #[test]
    fn a_run_recorded_without_a_confirmation_reads_as_none() {
        let mut json = serde_json::to_value(run(
            "2026-11-01T22:00:00Z",
            Some("L"),
            RunOutcome::Confirmed,
            29_766,
        ))
        .unwrap();
        json.as_object_mut().unwrap().remove("confirmation");
        let read: FocusRun = serde_json::from_value(json).unwrap();
        assert_eq!(read.confirmation, None);
    }

    #[test]
    fn a_failed_run_is_kept_with_its_outcome_and_nothing_measured() {
        let mut record = record();
        let mut failed = FocusRun::new(
            "2026-09-10T22:00:00Z".to_owned(),
            Some("L".to_owned()),
            RunOutcome::NotEnoughStars,
            17,
            68,
            SweepSource::Derived,
        );
        failed.error = Some("not enough stars: only 0 of 5".to_owned());
        record.push_run(failed, 50);
        assert_eq!(record.runs[0].outcome, RunOutcome::NotEnoughStars);
        assert_eq!(record.runs[0].position, None);
        assert!(record.last_good.is_empty(), "{:?}", record.last_good);
    }

    #[test]
    fn the_runs_read_back_newest_first_and_filter_by_name() {
        let mut record = record();
        record.push_run(
            run("2026-09-08T22:00:00Z", Some("L"), RunOutcome::Confirmed, 1),
            50,
        );
        record.push_run(
            run("2026-09-09T22:00:00Z", Some("Ha"), RunOutcome::Confirmed, 2),
            50,
        );
        record.push_run(
            run("2026-09-10T22:00:00Z", Some("L"), RunOutcome::Fallback, 3),
            50,
        );

        let newest: Vec<i32> = record
            .recent_runs(2, None)
            .iter()
            .filter_map(|run| run.position)
            .collect();
        assert_eq!(newest, [3, 2]);
        let luminance: Vec<i32> = record
            .recent_runs(10, Some("L"))
            .iter()
            .filter_map(|run| run.position)
            .collect();
        assert_eq!(luminance, [3, 1]);
        assert_eq!(record.run_count(None), 3);
        assert_eq!(record.run_count(Some("Ha")), 1);
    }

    /// A coefficient fitted across filters stands on the offsets it
    /// subtracted: move one and the number describes a scale the
    /// record no longer keeps.
    #[test]
    fn offsets_that_move_under_a_coefficient_drop_it() {
        let mut record = record();
        record.set_offsets(Some("L"), [("Ha".to_owned(), 46)].into());
        record.set_temperature_coefficient(
            Some(-7.4),
            6,
            4.5,
            [("L".to_owned(), 0), ("Ha".to_owned(), 46)].into(),
            Some("2026-09-01T00:00:00Z".to_owned()),
        );

        record.set_offsets(Some("L"), [("Ha".to_owned(), 60)].into());

        assert_eq!(record.temperature_coefficient, None);
        assert_eq!(record.coefficient_runs, None);
        assert_eq!(record.coefficient_span_c, None);
        assert_eq!(record.coefficient_since, None);
        assert!(
            record.coefficient_offsets.is_empty(),
            "{:?}",
            record.coefficient_offsets
        );
        assert_eq!(record.offset_for(Some("Ha")), Some(60));
    }

    #[test]
    fn offsets_rewritten_as_they_were_leave_the_coefficient_alone() {
        let mut record = record();
        record.set_offsets(Some("L"), [("Ha".to_owned(), 46)].into());
        record.set_temperature_coefficient(
            Some(-7.4),
            6,
            4.5,
            [("L".to_owned(), 0), ("Ha".to_owned(), 46)].into(),
            None,
        );

        // The same two, plus one the fit never used.
        record.set_offsets(
            Some("L"),
            [("Ha".to_owned(), 46), ("OIII".to_owned(), 12)].into(),
        );

        assert_eq!(record.temperature_coefficient, Some(-7.4));
        assert_eq!(record.coefficient_runs, Some(6));
    }

    /// A fit whose runs all came through one filter subtracted
    /// nothing, so no offset can move it.
    #[test]
    fn a_coefficient_that_used_no_offset_survives_any_offsets() {
        let mut record = record();
        record.set_temperature_coefficient(Some(-7.4), 6, 4.5, BTreeMap::new(), None);

        record.set_offsets(Some("Ha"), [("L".to_owned(), -46)].into());

        assert_eq!(record.temperature_coefficient, Some(-7.4));
    }

    /// A new reference re-scales every offset, the fit's included.
    #[test]
    fn a_changed_reference_drops_a_coefficient_fitted_on_the_old_one() {
        let mut record = record();
        record.set_offsets(Some("L"), [("Ha".to_owned(), 46)].into());
        record.set_temperature_coefficient(
            Some(-7.4),
            6,
            4.5,
            [("L".to_owned(), 0), ("Ha".to_owned(), 46)].into(),
            None,
        );

        record.set_offsets(Some("Ha"), [("L".to_owned(), -46)].into());

        assert_eq!(record.temperature_coefficient, None);
    }

    #[test]
    fn a_reset_keeps_the_offsets_and_drops_the_measurements() {
        let mut record = record();
        record.set_offsets(Some("L"), [("Ha".to_owned(), 46)].into());
        record.set_temperature_coefficient(Some(-7.4), 6, 4.5, BTreeMap::new(), None);
        record.push_run(
            run(
                "2026-09-10T22:00:00Z",
                Some("L"),
                RunOutcome::Confirmed,
                29_766,
            ),
            50,
        );

        record.reset_measurements();

        assert!(record.runs.is_empty(), "{:?}", record.runs);
        assert!(record.last_good.is_empty(), "{:?}", record.last_good);
        assert_eq!(record.temperature_coefficient, None);
        assert_eq!(record.coefficient_runs, None);
        assert_eq!(record.reference_filter.as_deref(), Some("L"));
        assert_eq!(record.offset_for(Some("Ha")), Some(46));
        assert_eq!(record.offset_for(Some("L")), Some(0), "the reference is 0");
    }

    #[test]
    fn a_filterless_slot_has_no_offset() {
        let mut record = record();
        record.set_offsets(Some("L"), [("Ha".to_owned(), 46)].into());
        assert_eq!(record.offset_for(None), None);
        assert_eq!(record.offset_for(Some("OIII")), None);
    }
}
