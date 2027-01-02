//! The single home of rp's plan-data validation rules (rp.md § Plan
//! schema and validation).
//!
//! Every rule a plan write enforces lives here exactly once, and both the
//! writers (`add_target`, `set_goals`) and the read-only `validate_plan`
//! tool call these functions. That is the whole point of the module: a
//! surface that pre-flights a payload with `validate_plan` must not then
//! be surprised by `add_target`, in either direction, and the only way to
//! guarantee that is to have one implementation rather than two that
//! agree by convention.
//!
//! Errors are [`FieldError`] — the same `{path, msg}` shape a service's
//! config validation returns — with dotted, indexed paths into the
//! submitted value (`ra_hours`, `goals[1].binning`,
//! `scheduling.min_altitude_degrees`), so a surface renders a plan error
//! next to its field, as a setup page renders a config error.
//!
//! Deliberately **not** here: anything that is a fact about the store
//! rather than about the payload — whether a slug already exists, which
//! suffix a collision would allocate, whether a referenced slug is
//! present. Those need I/O and a moment in time; this module is pure.

use rp_targets::AcquisitionGoal;
use rp_vocabulary::IcrsCoord;
use rusty_photon_config::driver::FieldError;

use crate::config::naming_template::SettingTokens;
use crate::equipment::trains::TrainModel;
use crate::equipment::EquipmentRegistry;
use crate::planner::goal_wire::GoalWire;

use crate::config::target_store::{
    NumberRule, GRADING_CEILING, GRADING_FLOOR, GRADING_THRESHOLD, MERIDIAN_WINDOW, MIN_ALTITUDE,
};

use super::targets::{AddTargetParams, GradingWire, MosaicWire, SchedulingWire};

/// A `{path, msg}` pair, for the many small constructions below.
fn err(path: impl Into<String>, msg: impl Into<String>) -> FieldError {
    FieldError {
        path: path.into(),
        msg: msg.into(),
    }
}

/// What a goal's filter, readout mode, binning and fallback sub are
/// checked against.
///
/// All four are configuration, so no check touches hardware (rp.md
/// § Plan schema and validation). An empty list, or a binning no imaging
/// camera's geometry names, is permissive: a rig with no wheel that names
/// its filters, or no imaging camera with a list or a known largest
/// binning, has nothing to check against; and a fallback sub is held to
/// the cameras' dark exposures once each has some.
#[derive(Debug, Clone, Default)]
pub struct GoalRoster {
    /// The rig's configured filter names: the union of every
    /// `equipment.filter_wheels[].filters`.
    pub filters: Vec<String>,
    /// The imaging trains' cameras' readout modes (rp.md § Camera
    /// Readout Modes).
    pub readout_modes: Vec<String>,
    /// The largest binning the imaging trains' cameras take (rp.md
    /// § Recorded Camera Geometry).
    pub binning: crate::readout_modes::ImagingBinning,
    /// The sub lengths the imaging trains' cameras have darks for (rp.md
    /// § Dark exposures).
    pub dark_exposures: crate::readout_modes::ImagingDarkExposures,
}

impl GoalRoster {
    /// The rig's roster: its wheels' filters, and its imaging cameras'
    /// readout modes and largest binning.
    #[must_use]
    pub fn of(equipment: &EquipmentRegistry, trains: &TrainModel) -> Self {
        Self {
            filters: filter_roster(equipment),
            readout_modes: crate::readout_modes::imaging_readout_modes(equipment, trains),
            binning: crate::readout_modes::ImagingBinning::of(equipment, trains),
            dark_exposures: crate::readout_modes::ImagingDarkExposures::of(equipment, trains),
        }
    }

    /// The error for a goal whose binning is larger than every imaging
    /// camera takes, on either axis; `None` when one takes it, or no
    /// imaging camera's geometry names the axis.
    fn binning_error(&self, binning: rp_vocabulary::Binning) -> Option<String> {
        self.binning.exceeded_by(binning.x, binning.y).then(|| {
            let axis = |max: Option<u8>| max.map_or_else(|| "any".to_string(), |m| m.to_string());
            format!(
                "binning {binning} is larger than the imaging cameras take (up to {}x{})",
                axis(self.binning.max_x),
                axis(self.binning.max_y)
            )
        })
    }

    /// The error for a goal whose `filter` the roster lacks; `None` when it
    /// has it, or names no filter.
    fn filter_error(&self, filter: &str) -> Option<String> {
        (!self.filters.is_empty() && !self.filters.iter().any(|f| f == filter)).then(|| {
            format!(
                "{filter:?} is not in the configured filter roster ({})",
                self.filters.join(", ")
            )
        })
    }

    /// The error for a goal whose `readout_mode` no imaging camera lists;
    /// `None` when one lists it, or none has a list. The comparison is
    /// exact, as `capture`'s is.
    fn readout_mode_error(&self, mode: &str) -> Option<String> {
        (!self.readout_modes.is_empty() && !self.readout_modes.iter().any(|m| m == mode)).then(
            || {
                format!(
                    "{mode:?} is not one of the imaging cameras' readout modes ({})",
                    self.readout_modes.join(", ")
                )
            },
        )
    }
}

/// Validates the `goals[]` payload shared by `add_target` and
/// `set_goals`, returning the parsed goals when every rule passes.
///
/// `roster` is what a goal's filter and readout mode are checked against
/// ([`GoalRoster`]).
///
/// `settings` is which camera-setting tokens `session.file_naming_pattern`
/// carries (rp.md § Goal camera settings): a goal naming a readout mode,
/// a gain or an offset whose token the pattern lacks is refused, since
/// the progress scan could never count its frames.
///
/// Both the per-goal rules (a parseable binning, and one form's two
/// fields, each above zero) and the set-level rule (no two goals overlap)
/// are checked. The
/// set-level pass delegates to [`rp_targets::validate_goals`] — the
/// store's own write-time invariant — rather than restating it, so a
/// rule the store gains but this module does not mirror still surfaces
/// here instead of passing validation and then failing the write.
///
/// # Errors
///
/// Returns every [`FieldError`] found, each at `<path_prefix>[i].<field>`:
/// an unparseable `binning`, a field of the goal's form that is unparseable,
/// zero, missing or the other form's, a `fallback_sub` the imaging cameras
/// have no dark for, a `filter` or `readout_mode` missing from a
/// non-empty roster list, a `binning` larger than the imaging cameras
/// take, or a camera setting the pattern cannot carry.
/// Only when every goal parses cleanly is the store's set-level rule
/// consulted, reported at `path_prefix` itself.
pub fn validate_goals(
    wire: &[GoalWire],
    roster: &GoalRoster,
    settings: SettingTokens,
    path_prefix: &str,
) -> Result<Vec<AcquisitionGoal>, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut parsed = Vec::with_capacity(wire.len());

    for (index, goal) in wire.iter().enumerate() {
        let at = |field: &str| format!("{path_prefix}[{index}].{field}");

        let binning = match goal.binning.parse::<rp_vocabulary::Binning>() {
            Ok(b) => {
                if let Some(msg) = roster.binning_error(b) {
                    errors.push(err(at("binning"), msg));
                }
                Some(b)
            }
            Err(e) => {
                errors.push(err(at("binning"), e.to_string()));
                None
            }
        };

        let quota = match goal.quota() {
            Ok(quota) => {
                if let Some(msg) = roster.dark_exposures.fallback_sub_error(quota) {
                    errors.push(err(at("fallback_sub"), msg));
                }
                Some(quota)
            }
            Err(form_errors) => {
                errors.extend(form_errors.into_iter().map(|e| err(at(e.field), e.msg)));
                None
            }
        };

        if let Some(msg) = roster.filter_error(&goal.filter) {
            errors.push(err(at("filter"), msg));
        }
        if let Some(msg) = goal
            .readout_mode
            .as_deref()
            .and_then(|mode| roster.readout_mode_error(mode))
        {
            errors.push(err(at("readout_mode"), msg));
        }

        for (field, msg) in settings.uncounted(
            goal.readout_mode.is_some(),
            goal.gain.is_some(),
            goal.offset.is_some(),
        ) {
            errors.push(err(at(field), msg));
        }

        if let (Some(binning), Some(quota)) = (binning, quota) {
            parsed.push(AcquisitionGoal {
                filter: goal.filter.clone(),
                binning,
                quota,
                readout_mode: goal.readout_mode.clone(),
                gain: goal.gain,
                offset: goal.offset,
            });
        }
    }

    // The store's invariant, consulted rather than restated. Only
    // meaningful once every goal parsed, and only reported when the
    // per-goal pass found nothing — otherwise it would restate a
    // problem already located at a precise path.
    if errors.is_empty() && parsed.len() == wire.len() {
        if let Err(e) = rp_targets::validate_goals(&parsed) {
            errors.push(err(path_prefix, e.to_string()));
        }
    }

    if errors.is_empty() {
        Ok(parsed)
    } else {
        Err(errors)
    }
}

/// One optical train as a mosaic is checked against.
#[derive(Debug, Clone)]
pub struct MosaicTrain {
    pub id: String,
    /// Whether the train's purpose is imaging.
    pub imaging: bool,
    /// Whether `rp` knows the train's field: its focal length and its
    /// camera's geometry (rp.md § Recorded Camera Geometry).
    pub field_known: bool,
}

/// The rig's optical trains, as a mosaic's `train_id` is checked against
/// them. Configuration, like the goal roster, so no check reads a device.
#[derive(Debug, Clone, Default)]
pub struct MosaicTrains {
    pub trains: Vec<MosaicTrain>,
}

/// Validates a `mosaic` block (rp.md § Mosaics, Writing the block).
///
/// Returns the block when every rule passes: `train_id` names an imaging
/// train whose field `rp` knows, `columns` and `rows` are 1–8 and not
/// both 1, `overlap_percent` is 0–50, `numbers` holds a different number
/// from 1 for each cell, and `anchor` is one of them.
///
/// # Errors
///
/// Every [`FieldError`] found, each at `<path>.<field>`.
pub fn validate_mosaic(
    wire: &MosaicWire,
    trains: &MosaicTrains,
    path: &str,
) -> Result<rp_targets::Mosaic, Vec<FieldError>> {
    let at = |field: &str| format!("{path}.{field}");
    let mut errors = Vec::new();

    match trains.trains.iter().find(|train| train.id == wire.train_id) {
        None => errors.push(err(
            at("train_id"),
            format!(
                "`{}` is not an optical train (equipment.optical_trains[])",
                wire.train_id
            ),
        )),
        Some(train) if !train.imaging => errors.push(err(
            at("train_id"),
            format!(
                "`{}` is a guiding train; a mosaic's panels are frames of an imaging train",
                wire.train_id
            ),
        )),
        Some(train) if !train.field_known => errors.push(err(
            at("train_id"),
            format!(
                "the field of `{}` is not known, so its panels cannot be placed: it needs the \
                 train's focal_length_mm and its camera's geometry, which rp records when the \
                 camera connects",
                wire.train_id
            ),
        )),
        Some(_) => {}
    }

    let side = |value: i64, field: &str, errors: &mut Vec<FieldError>| {
        let side = u8::try_from(value)
            .ok()
            .filter(|v| (1..=rp_targets::MAX_PANELS_PER_SIDE).contains(v));
        if side.is_none() {
            errors.push(err(
                at(field),
                format!(
                    "must be 1 to {}; got {value}",
                    rp_targets::MAX_PANELS_PER_SIDE
                ),
            ));
        }
        side
    };
    let columns = side(wire.columns, "columns", &mut errors);
    let rows = side(wire.rows, "rows", &mut errors);
    let overlap_percent = u8::try_from(wire.overlap_percent)
        .ok()
        .filter(|v| *v <= rp_targets::MAX_OVERLAP_PERCENT);
    if overlap_percent.is_none() {
        errors.push(err(
            at("overlap_percent"),
            format!(
                "must be 0 to {}; got {}",
                rp_targets::MAX_OVERLAP_PERCENT,
                wire.overlap_percent
            ),
        ));
    }

    // A panel's number names its slug, from 1.
    let number = |value: i64, field: &str, errors: &mut Vec<FieldError>| {
        let number = u16::try_from(value).ok().filter(|n| *n > 0);
        if number.is_none() {
            errors.push(err(
                at(field),
                format!("must be 1 to {}; got {value}", u16::MAX),
            ));
        }
        number
    };
    let numbers: Option<Vec<u16>> = wire.numbers.as_ref().map(|numbers| {
        numbers
            .iter()
            .filter_map(|value| number(*value, "numbers", &mut errors))
            .collect()
    });
    let anchor = wire
        .anchor
        .and_then(|value| number(value, "anchor", &mut errors));

    if let (Some(columns), Some(rows), Some(overlap_percent)) = (columns, rows, overlap_percent) {
        let mosaic = rp_targets::Mosaic {
            train_id: wire.train_id.clone(),
            columns,
            rows,
            overlap_percent,
            numbers,
            anchor,
        };
        // The store's own rules, consulted rather than restated: the
        // ranges above are theirs, and so are the single-panel rule and
        // the numbers' and the anchor's. A number out of range is not among
        // `numbers`, so the store's rules on them would say less.
        let numbers_in_range = !errors
            .iter()
            .any(|e| e.path == at("numbers") || e.path == at("anchor"));
        if let Err(e) = mosaic.validate() {
            if numbers_in_range || !matches!(e.field(), "numbers" | "anchor") {
                errors.push(err(at(e.field()), e.to_string()));
            }
        }
        if errors.is_empty() {
            return Ok(mosaic);
        }
    }
    Err(errors)
}

/// The error for each supplied number that breaks its rule, at
/// `path_prefix.<field>`.
fn number_errors(
    path_prefix: &str,
    numbers: &[(&str, Option<f64>, NumberRule)],
) -> Vec<FieldError> {
    numbers
        .iter()
        .filter(|(_, value, rule)| value.is_some_and(|v| !rule.accepts(v)))
        .map(|(field, _, rule)| err(format!("{path_prefix}.{field}"), format!("must be {rule}")))
        .collect()
}

/// Validates the per-target scheduling overrides, by the rules config load
/// applies to `target_store.default_scheduling`.
#[must_use]
pub fn validate_scheduling(wire: &SchedulingWire, path_prefix: &str) -> Vec<FieldError> {
    number_errors(
        path_prefix,
        &[
            (
                "min_altitude_degrees",
                wire.min_altitude_degrees,
                MIN_ALTITUDE,
            ),
            (
                "meridian_window_hours",
                wire.meridian_window_hours,
                MERIDIAN_WINDOW,
            ),
        ],
    )
}

/// Validates the per-target grading overrides, by the rules config load
/// applies to `target_store.default_grading`.
#[must_use]
pub fn validate_grading(wire: &GradingWire, path_prefix: &str) -> Vec<FieldError> {
    number_errors(
        path_prefix,
        &[
            ("max_hfr_pixels", wire.max_hfr_pixels, GRADING_THRESHOLD),
            ("max_eccentricity", wire.max_eccentricity, GRADING_THRESHOLD),
            ("min_snr", wire.min_snr, GRADING_THRESHOLD),
            ("min_transparency", wire.min_transparency, GRADING_FLOOR),
            (
                "max_background_rise",
                wire.max_background_rise,
                GRADING_CEILING,
            ),
            ("max_hfr_ratio", wire.max_hfr_ratio, GRADING_CEILING),
            (
                "min_star_count_ratio",
                wire.min_star_count_ratio,
                GRADING_FLOOR,
            ),
        ],
    )
}

/// Validates a framing angle against the same domain as the per-train
/// config default ([`crate::config::PositionAngleDegrees`]).
#[must_use]
pub fn validate_position_angle(value: Option<f64>, path: &str) -> Vec<FieldError> {
    value.map_or_else(
        Vec::new,
        |v| match crate::config::PositionAngleDegrees::try_new(v) {
            Ok(_) => Vec::new(),
            Err(e) => vec![err(path, e)],
        },
    )
}

/// Validates a coordinate pair through the one validator
/// ([`IcrsCoord::try_new`]), attributing the failure to whichever field
/// the typed error names.
#[must_use]
pub fn validate_coord(ra_hours: f64, dec_degrees: f64) -> Vec<FieldError> {
    match IcrsCoord::try_new(ra_hours, dec_degrees) {
        Ok(_) => Vec::new(),
        Err(e @ rp_vocabulary::CoordError::RaOutOfRange { .. }) => {
            vec![err("ra_hours", e.to_string())]
        }
        Err(e @ rp_vocabulary::CoordError::DecOutOfRange { .. }) => {
            vec![err("dec_degrees", e.to_string())]
        }
    }
}

/// Validates the naming-pattern payload against the same token rules
/// config load applies (`crate::config::naming_template`).
#[must_use]
pub fn validate_naming_patterns(
    file_naming_pattern: Option<&str>,
    directory_pattern: Option<&str>,
) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if let Some(pattern) = file_naming_pattern {
        if let Err(msg) = crate::config::naming_template::validate_pattern(pattern) {
            errors.push(err("file_naming_pattern", msg));
        }
    }
    if let Some(pattern) = directory_pattern {
        if let Err(msg) = crate::config::naming_template::validate_directory_pattern(pattern) {
            errors.push(err("directory_pattern", msg));
        }
    }
    errors
}

/// The rig's configured filter names, the union across every wheel.
/// Empty when no wheels are configured, which the goal rules read as
/// permissive.
#[must_use]
pub fn filter_roster(equipment: &EquipmentRegistry) -> Vec<String> {
    equipment
        .filter_wheels
        .iter()
        .flat_map(|fw| fw.config.filter_names())
        .collect()
}

/// The errors of the config's default goals an `add_target` without
/// `goals` would store, in any form but the import one.
///
/// They still have to satisfy the roster: a rig whose `default_goals` name
/// a filter it no longer has, or a mode or a sub its cameras do not list,
/// would otherwise fail at capture time.
fn default_goal_errors(defaults: &[AcquisitionGoal], roster: &GoalRoster) -> Vec<FieldError> {
    defaults
        .iter()
        .enumerate()
        .flat_map(|(index, goal)| {
            [
                (
                    "filter",
                    "default goal filter",
                    roster.filter_error(&goal.filter),
                ),
                (
                    "readout_mode",
                    "default goal readout mode",
                    goal.readout_mode
                        .as_deref()
                        .and_then(|mode| roster.readout_mode_error(mode)),
                ),
                (
                    "binning",
                    "default goal",
                    roster.binning_error(goal.binning),
                ),
                (
                    "fallback_sub",
                    "default goal fallback sub",
                    roster.dark_exposures.fallback_sub_error(goal.quota),
                ),
            ]
            .into_iter()
            .filter_map(move |(field, what, error)| {
                error.map(|msg| err(format!("goals[{index}].{field}"), format!("{what} {msg}")))
            })
        })
        .collect()
}

/// Validates a whole `add_target` payload — every rule the write applies
/// to the payload itself, in one pass, so a form can be reported on as a
/// whole rather than one field per round trip.
///
/// `defaults` supplies the goals used when the payload omits them
/// (`target_store.default_goals`), matching what the write would store,
/// and held to the roster in every form but the import one;
/// `roster` and `settings` are as for [`validate_goals`].
#[must_use]
pub fn validate_add_target(
    params: &AddTargetParams,
    defaults: &[AcquisitionGoal],
    roster: &GoalRoster,
    settings: SettingTokens,
    trains: &MosaicTrains,
) -> Vec<FieldError> {
    let mut errors = Vec::new();

    // Form selection, mirroring add_target's own dispatch.
    if params.source.is_some() {
        for (present, field) in [
            (params.catalog_ref.is_some(), "catalog_ref"),
            (params.display_name.is_some(), "display_name"),
            (params.active.is_some(), "active"),
            (params.notes.is_some(), "notes"),
            (
                params.position_angle_degrees.is_some(),
                "position_angle_degrees",
            ),
            (params.grading.is_some(), "grading"),
            (params.mosaic.is_some(), "mosaic"),
        ] {
            if present {
                errors.push(err(field, "not accepted with `source` (the import form)"));
            }
        }
        if params.ra_hours.is_none() || params.dec_degrees.is_none() {
            errors.push(err(
                "ra_hours",
                "the import form requires ra_hours and dec_degrees",
            ));
        }
    } else {
        match (&params.catalog_ref, &params.display_name) {
            (Some(_), Some(_)) | (None, None) => errors.push(err(
                "display_name",
                "supply exactly one of catalog_ref or display_name",
            )),
            (None, Some(_)) => {
                if params.ra_hours.is_none() || params.dec_degrees.is_none() {
                    errors.push(err(
                        "ra_hours",
                        "the display_name form requires ra_hours and dec_degrees",
                    ));
                }
            }
            (Some(_), None) => {
                if params.ra_hours.is_some() != params.dec_degrees.is_some() {
                    errors.push(err(
                        "ra_hours",
                        "ra_hours and dec_degrees must both be supplied together",
                    ));
                }
            }
        }
    }

    if let (Some(ra), Some(dec)) = (params.ra_hours, params.dec_degrees) {
        errors.extend(validate_coord(ra, dec));
    }

    errors.extend(validate_position_angle(
        params.position_angle_degrees,
        "position_angle_degrees",
    ));

    if let Some(scheduling) = &params.scheduling {
        errors.extend(validate_scheduling(scheduling, "scheduling"));
    }
    if let Some(grading) = &params.grading {
        errors.extend(validate_grading(grading, "grading"));
    }
    if let (Some(mosaic), None) = (&params.mosaic, &params.source) {
        if let Err(mosaic_errors) = validate_mosaic(mosaic, trains, "mosaic") {
            errors.extend(mosaic_errors);
        }
    }

    match &params.goals {
        Some(goals) => {
            if let Err(goal_errors) = validate_goals(goals, roster, settings, "goals") {
                errors.extend(goal_errors);
            }
        }
        // An import is never lost over a configured default (rp.md
        // § Import form): the client that sent it cannot mend the config,
        // and the target lands paused for the operator to review.
        None if params.source.is_some() => {}
        None => errors.extend(default_goal_errors(defaults, roster)),
    }

    errors
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use rp_targets::GoalQuota;

    use super::*;

    fn goal(filter: &str, binning: &str, exposure: &str, count: u32) -> GoalWire {
        GoalWire {
            filter: filter.to_string(),
            binning: binning.to_string(),
            exposure_duration: Some(exposure.to_string()),
            desired_count: Some(count),
            integration: None,
            fallback_sub: None,
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    fn paths(errors: &[FieldError]) -> Vec<&str> {
        errors.iter().map(|e| e.path.as_str()).collect()
    }

    #[test]
    fn a_well_formed_goal_set_parses() {
        let goals = validate_goals(
            &[goal("Red", "1x1", "2m", 10)],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap();
        assert_eq!(goals.len(), 1);
        assert_eq!(
            goals[0].quota,
            GoalQuota::Frames {
                exposure_duration: std::time::Duration::from_mins(2),
                desired_count: 10
            }
        );
    }

    #[test]
    fn each_malformed_goal_field_reports_its_own_indexed_path() {
        let errors = validate_goals(
            &[
                goal("Red", "1x1", "2m", 10),
                goal("Red", "nope", "not-a-duration", 0),
            ],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        let paths = paths(&errors);
        assert!(paths.contains(&"goals[1].binning"), "{paths:?}");
        assert!(paths.contains(&"goals[1].exposure_duration"), "{paths:?}");
        assert!(paths.contains(&"goals[1].desired_count"), "{paths:?}");
        assert!(
            !paths.iter().any(|p| p.starts_with("goals[0]")),
            "the well-formed goal must not be blamed: {paths:?}"
        );
    }

    /// The set-level rule is the store's, consulted rather than
    /// restated — so a duplicate key cannot pass validation and then
    /// fail the write.
    #[test]
    fn a_duplicate_goal_key_is_caught_by_the_stores_own_invariant() {
        let errors = validate_goals(
            &[goal("Red", "1x1", "2m", 10), goal("Red", "1x1", "2m", 5)],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals"]);
        assert!(errors[0].msg.contains("overlapping"), "{:?}", errors[0]);
    }

    #[test]
    fn an_empty_roster_accepts_any_filter_name() {
        assert!(validate_goals(
            &[goal("Whatever", "1x1", "2m", 1)],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals"
        )
        .is_ok());
    }

    #[test]
    fn a_filter_outside_a_configured_roster_is_reported_against_the_goal() {
        let roster = GoalRoster {
            filters: vec!["Red".to_string(), "Blue".to_string()],
            ..GoalRoster::default()
        };
        let errors = validate_goals(
            &[goal("Sulphur", "1x1", "2m", 1)],
            &roster,
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals[0].filter"]);
    }

    #[test]
    fn a_zero_exposure_is_rejected_before_it_reaches_the_store() {
        let errors = validate_goals(
            &[goal("Red", "1x1", "0s", 1)],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals[0].exposure_duration"]);
    }

    /// The roster of a rig whose imaging cameras bin up to 4 by 2.
    fn up_to_four_by_two() -> GoalRoster {
        GoalRoster {
            binning: crate::readout_modes::ImagingBinning {
                max_x: Some(4),
                max_y: Some(2),
                max_square: Some(2),
            },
            ..GoalRoster::default()
        }
    }

    #[test]
    fn a_binning_larger_than_the_imaging_cameras_take_is_reported_against_the_goal() {
        let errors = validate_goals(
            &[goal("Red", "1x1", "2m", 1), goal("Red", "4x4", "2m", 1)],
            &up_to_four_by_two(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals[1].binning"]);
        assert_eq!(
            errors[0].msg,
            "binning 4x4 is larger than the imaging cameras take (up to 4x2)"
        );
    }

    #[test]
    fn a_binning_within_the_imaging_cameras_largest_parses() {
        let goals = validate_goals(
            &[goal("Red", "4x2", "2m", 1)],
            &up_to_four_by_two(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap();
        assert_eq!(goals[0].binning, rp_vocabulary::Binning { x: 4, y: 2 });
    }

    #[test]
    fn any_binning_parses_while_no_imaging_cameras_largest_is_known() {
        validate_goals(
            &[goal("Red", "8x8", "2m", 1)],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap();
    }

    /// The roster of a rig whose imaging cameras list two readout modes.
    fn two_modes() -> GoalRoster {
        GoalRoster {
            readout_modes: vec!["Normal".to_string(), "High Gain".to_string()],
            ..GoalRoster::default()
        }
    }

    /// A Red 2m goal naming the readout mode `mode`, on a pattern that
    /// carries it.
    fn goal_in_mode(mode: &str) -> GoalWire {
        GoalWire {
            readout_mode: Some(mode.to_string()),
            ..goal("Red", "1x1", "2m", 1)
        }
    }

    const MODE_CARRIED: SettingTokens = SettingTokens {
        readout_mode: true,
        gain: false,
        offset: false,
    };

    #[test]
    fn a_readout_mode_an_imaging_camera_lists_is_accepted() {
        let goals = validate_goals(
            &[goal_in_mode("High Gain")],
            &two_modes(),
            MODE_CARRIED,
            "goals",
        )
        .unwrap();
        assert_eq!(goals[0].readout_mode.as_deref(), Some("High Gain"));
    }

    #[test]
    fn a_readout_mode_no_imaging_camera_lists_is_reported_against_the_goal() {
        let errors = validate_goals(
            &[goal_in_mode("High gain")],
            &two_modes(),
            MODE_CARRIED,
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals[0].readout_mode"]);
        assert_eq!(
            errors[0].msg,
            r#""High gain" is not one of the imaging cameras' readout modes (Normal, High Gain)"#
        );
    }

    #[test]
    fn no_readout_mode_list_accepts_any_mode() {
        assert!(validate_goals(
            &[goal_in_mode("Anything")],
            &GoalRoster::default(),
            MODE_CARRIED,
            "goals"
        )
        .is_ok());
    }

    #[test]
    fn a_default_goal_naming_a_mode_no_imaging_camera_lists_is_refused_at_add() {
        let default = AcquisitionGoal {
            readout_mode: Some("Old Mode".to_string()),
            gain: None,
            offset: None,
            filter: "Red".to_string(),
            binning: rp_vocabulary::Binning { x: 1, y: 1 },
            quota: GoalQuota::Frames {
                exposure_duration: std::time::Duration::from_secs(120),
                desired_count: 1,
            },
        };
        let errors = validate_add_target(
            &params(serde_json::json!({
                "display_name": "Field", "ra_hours": 5.0, "dec_degrees": 10.0
            })),
            &[default],
            &two_modes(),
            MODE_CARRIED,
            &MosaicTrains::default(),
        );
        assert_eq!(paths(&errors), vec!["goals[0].readout_mode"]);
        assert!(
            errors[0].msg.starts_with("default goal readout mode"),
            "{:?}",
            errors[0]
        );
    }

    /// A Red time goal of two hours in subs of `fallback_sub`.
    fn time_goal(fallback_sub: &str) -> GoalWire {
        GoalWire {
            exposure_duration: None,
            desired_count: None,
            integration: Some("2h".to_string()),
            fallback_sub: Some(fallback_sub.to_string()),
            ..goal("Red", "1x1", "1s", 1)
        }
    }

    /// The roster of a rig whose imaging cameras have darks of 30 s and
    /// 2 min between them, each some unless `every` is false.
    fn dark_for_30s_and_2m(every: bool) -> GoalRoster {
        GoalRoster {
            dark_exposures: crate::readout_modes::ImagingDarkExposures {
                listed: vec![
                    std::time::Duration::from_secs(30),
                    std::time::Duration::from_mins(2),
                ],
                every_camera_lists_some: every,
            },
            ..GoalRoster::default()
        }
    }

    #[test]
    fn a_fallback_sub_the_imaging_cameras_have_no_dark_for_is_reported_against_the_goal() {
        let errors = validate_goals(
            &[time_goal("3m")],
            &dark_for_30s_and_2m(true),
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals[0].fallback_sub"]);
        assert_eq!(
            errors[0].msg,
            "3m is not one of the imaging cameras' dark_exposures (30s, 2m)"
        );
    }

    #[test]
    fn a_fallback_sub_with_a_dark_and_any_beside_a_camera_without_a_ladder_parse() {
        for (sub, every) in [("30s", true), ("3m", false)] {
            validate_goals(
                &[time_goal(sub)],
                &dark_for_30s_and_2m(every),
                SettingTokens::default(),
                "goals",
            )
            .unwrap();
        }
    }

    #[test]
    fn a_fixed_goals_exposure_is_held_to_no_dark_exposure() {
        validate_goals(
            &[goal("Red", "1x1", "7s", 40)],
            &dark_for_30s_and_2m(true),
            SettingTokens::default(),
            "goals",
        )
        .unwrap();
    }

    /// The two forms part here: an import is never lost over a configured
    /// default, and a goal of its own is held to every rule.
    #[test]
    fn an_import_is_held_to_its_own_goals_and_not_to_the_defaults() {
        let errors = |goals: Option<serde_json::Value>| {
            let mut payload = serde_json::json!({
                "ra_hours": 5.0, "dec_degrees": 10.0,
                "source": {
                    "kind": "planetarium-bridge",
                    "client": "192.0.2.10:52441",
                    "received_at": "2026-07-30T01:23:45.678Z"
                }
            });
            if let Some(goals) = goals {
                payload["goals"] = goals;
            }
            validate_add_target(
                &params(payload),
                &[AcquisitionGoal::try_from(&time_goal("3m")).unwrap()],
                &dark_for_30s_and_2m(true),
                SettingTokens::default(),
                &MosaicTrains::default(),
            )
            .into_iter()
            .map(|e| e.path)
            .collect::<Vec<_>>()
        };
        assert_eq!(errors(None), Vec::<String>::new());
        assert_eq!(
            errors(Some(serde_json::json!([time_goal("3m")]))),
            ["goals[0].fallback_sub"]
        );
    }

    #[test]
    fn a_default_goal_whose_fallback_sub_has_no_dark_is_refused_at_add() {
        let default = AcquisitionGoal::try_from(&time_goal("3m")).unwrap();
        let errors = validate_add_target(
            &params(serde_json::json!({
                "display_name": "Field", "ra_hours": 5.0, "dec_degrees": 10.0
            })),
            &[default],
            &dark_for_30s_and_2m(true),
            SettingTokens::default(),
            &MosaicTrains::default(),
        );
        assert_eq!(paths(&errors), vec!["goals[0].fallback_sub"]);
    }

    #[test]
    fn two_time_goals_of_the_same_frames_are_refused_as_a_set() {
        let errors = validate_goals(
            &[time_goal("2m"), time_goal("30s")],
            &GoalRoster::default(),
            SettingTokens::default(),
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals"]);
    }

    /// A Red 2m goal naming a readout mode, a gain and an offset.
    fn goal_with_settings() -> GoalWire {
        GoalWire {
            readout_mode: Some("High Gain Mode 16BIT".to_string()),
            gain: Some(30),
            offset: Some(10),
            ..goal("Red", "1x1", "2m", 5)
        }
    }

    #[test]
    fn a_goal_naming_settings_the_pattern_carries_is_accepted_with_them() {
        let carried = SettingTokens {
            readout_mode: true,
            gain: true,
            offset: true,
        };
        let goals = validate_goals(
            &[goal_with_settings()],
            &GoalRoster::default(),
            carried,
            "goals",
        )
        .unwrap();
        assert_eq!(
            goals[0].readout_mode.as_deref(),
            Some("High Gain Mode 16BIT")
        );
        assert_eq!((goals[0].gain, goals[0].offset), (Some(30), Some(10)));
    }

    #[test]
    fn a_setting_the_pattern_cannot_carry_is_reported_against_the_goal() {
        let gain_only = SettingTokens {
            gain: true,
            ..SettingTokens::default()
        };
        let errors = validate_goals(
            &[goal_with_settings()],
            &GoalRoster::default(),
            gain_only,
            "goals",
        )
        .unwrap_err();
        assert_eq!(
            paths(&errors),
            vec!["goals[0].readout_mode", "goals[0].offset"]
        );
        assert!(errors[0].msg.contains("{readout_mode}"), "{:?}", errors[0]);
    }

    #[test]
    fn overlapping_goals_are_caught_by_the_stores_own_invariant() {
        let carried = SettingTokens {
            readout_mode: true,
            gain: true,
            offset: true,
        };
        let errors = validate_goals(
            &[goal("Red", "1x1", "2m", 10), goal_with_settings()],
            &GoalRoster::default(),
            carried,
            "goals",
        )
        .unwrap_err();
        assert_eq!(paths(&errors), vec!["goals"]);
        assert!(errors[0].msg.contains("overlapping"), "{:?}", errors[0]);
    }

    #[test]
    fn coordinate_failures_are_attributed_to_the_field_the_typed_error_names() {
        assert_eq!(paths(&validate_coord(25.0, 0.0)), vec!["ra_hours"]);
        assert_eq!(paths(&validate_coord(5.0, 100.0)), vec!["dec_degrees"]);
        assert_eq!(
            validate_coord(5.0, 10.0),
            Vec::<rusty_photon_config::driver::FieldError>::new()
        );
    }

    #[test]
    fn grading_thresholds_are_range_checked_per_field() {
        let bad = GradingWire {
            max_hfr_pixels: Some(-1.0),
            min_star_count: Some(10),
            max_eccentricity: Some(f64::NAN),
            min_snr: Some(3.0),
            min_transparency: Some(90.0),
            max_background_rise: Some(0.06),
            max_hfr_ratio: Some(1000.0),
            min_star_count_ratio: Some(0.0),
        };
        let errors = validate_grading(&bad, "grading");
        let paths = paths(&errors);
        assert_eq!(
            paths,
            [
                "grading.max_hfr_pixels",
                "grading.max_eccentricity",
                "grading.min_transparency",
                "grading.max_background_rise",
            ]
        );
    }

    #[test]
    fn scheduling_overrides_are_range_checked_per_field() {
        let bad = SchedulingWire {
            min_altitude_degrees: Some(120.0),
            avoid_moon: Some(false),
            meridian_window_hours: Some(20.0),
        };
        let errors = validate_scheduling(&bad, "scheduling");
        let paths = paths(&errors);
        assert!(
            paths.contains(&"scheduling.min_altitude_degrees"),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"scheduling.meridian_window_hours"),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&"scheduling.avoid_moon"),
            "a boolean has no range to blame: {paths:?}"
        );
    }

    #[test]
    fn naming_patterns_are_checked_by_the_same_validators_config_load_uses() {
        let errors = validate_naming_patterns(Some("{target}_{bogus_token}"), None);
        assert_eq!(paths(&errors), vec!["file_naming_pattern"]);
        assert_eq!(
            validate_naming_patterns(None, None),
            Vec::<rusty_photon_config::driver::FieldError>::new()
        );
    }

    /// `validate_add_target` is the whole-payload entry point both
    /// `add_target` and `validate_plan` call, and its form-selection
    /// matrix is the branchiest thing in this module. BDD exercises the
    /// happy paths through the real tools; these pin the rejections
    /// directly, where each branch is one line to state.
    fn params(value: serde_json::Value) -> AddTargetParams {
        serde_json::from_value(value).expect("test payload must deserialize")
    }

    fn add_target_paths(value: serde_json::Value) -> Vec<String> {
        let errors = validate_add_target(
            &params(value),
            &[],
            &GoalRoster::default(),
            SettingTokens::default(),
            &MosaicTrains::default(),
        );
        errors.into_iter().map(|e| e.path).collect()
    }

    #[test]
    fn a_minimal_display_name_payload_validates_clean() {
        assert_eq!(
            add_target_paths(serde_json::json!({
                "display_name": "Field", "ra_hours": 5.0, "dec_degrees": 10.0
            })),
            Vec::<String>::new()
        );
    }

    #[test]
    fn exactly_one_naming_form_is_required() {
        for value in [
            serde_json::json!({"ra_hours": 5.0, "dec_degrees": 10.0}),
            serde_json::json!({
                "catalog_ref": "M 31", "display_name": "Field",
                "ra_hours": 5.0, "dec_degrees": 10.0
            }),
        ] {
            assert_eq!(add_target_paths(value), vec!["display_name".to_string()]);
        }
    }

    #[test]
    fn the_display_name_form_requires_both_coordinates() {
        assert_eq!(
            add_target_paths(serde_json::json!({"display_name": "Field", "ra_hours": 5.0})),
            vec!["ra_hours".to_string()]
        );
    }

    /// A catalog add may omit coordinates entirely (the centroid is
    /// used) but may not supply half of a framing override.
    #[test]
    fn the_catalog_form_takes_coordinates_together_or_not_at_all() {
        assert_eq!(
            add_target_paths(serde_json::json!({"catalog_ref": "M 31"})),
            Vec::<String>::new()
        );
        assert_eq!(
            add_target_paths(serde_json::json!({"catalog_ref": "M 31", "ra_hours": 5.0})),
            vec!["ra_hours".to_string()]
        );
    }

    /// rp names, activates, annotates and frames an import itself, so
    /// every operator-surface field is refused rather than silently
    /// dropped.
    #[test]
    fn the_import_form_refuses_every_operator_field() {
        let source = serde_json::json!({
            "kind": "planetarium-bridge", "client": "192.0.2.10:52441",
            "received_at": "2026-08-01T00:00:00Z"
        });
        for (field, value) in [
            ("catalog_ref", serde_json::json!("M 31")),
            ("display_name", serde_json::json!("Field")),
            ("active", serde_json::json!(true)),
            ("notes", serde_json::json!("hi")),
            ("position_angle_degrees", serde_json::json!(10.0)),
            ("grading", serde_json::json!({"max_hfr_pixels": 3.0})),
            (
                "mosaic",
                serde_json::json!({"train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15}),
            ),
        ] {
            let payload = serde_json::json!({
                "ra_hours": 5.0, "dec_degrees": 10.0, "source": source, field: value
            });
            let paths = add_target_paths(payload);
            assert!(
                paths.iter().any(|path| path == field),
                "import form must refuse {field:?}, got {paths:?}"
            );
        }
    }

    /// rig2-like trains: `main` an imaging train whose field rp knows,
    /// `wide` one whose field it does not, `guide` a guiding train.
    fn rig_trains() -> MosaicTrains {
        let train = |id: &str, imaging: bool, field_known: bool| MosaicTrain {
            id: id.to_string(),
            imaging,
            field_known,
        };
        MosaicTrains {
            trains: vec![
                train("main", true, true),
                train("wide", true, false),
                train("guide", false, true),
            ],
        }
    }

    fn mosaic_wire(train_id: &str, columns: i64, rows: i64, overlap_percent: i64) -> MosaicWire {
        MosaicWire {
            train_id: train_id.to_string(),
            columns,
            rows,
            overlap_percent,
            numbers: None,
            anchor: None,
        }
    }

    fn mosaic_paths(wire: &MosaicWire) -> Vec<String> {
        validate_mosaic(wire, &rig_trains(), "mosaic")
            .unwrap_err()
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    #[test]
    fn a_mosaic_of_an_imaging_train_whose_field_is_known_is_accepted() {
        let mosaic =
            validate_mosaic(&mosaic_wire("main", 3, 2, 15), &rig_trains(), "mosaic").unwrap();
        assert_eq!(
            mosaic,
            rp_targets::Mosaic {
                train_id: "main".to_string(),
                columns: 3,
                rows: 2,
                overlap_percent: 15,
                numbers: None,
                anchor: None,
            }
        );
    }

    #[test]
    fn a_mosaic_names_an_imaging_train_whose_field_rp_knows() {
        for (train, says) in [
            ("nope", "`nope` is not an optical train"),
            ("guide", "is a guiding train"),
            ("wide", "is not known"),
        ] {
            let errors = validate_mosaic(&mosaic_wire(train, 1, 2, 15), &rig_trains(), "mosaic")
                .unwrap_err();
            assert_eq!(paths(&errors), vec!["mosaic.train_id"], "{train}");
            assert!(errors[0].msg.contains(says), "{train}: {}", errors[0].msg);
        }
    }

    #[test]
    fn a_mosaic_out_of_range_is_refused_naming_the_field() {
        for (wire, path) in [
            (mosaic_wire("main", 0, 2, 15), "mosaic.columns"),
            (mosaic_wire("main", 9, 2, 15), "mosaic.columns"),
            (mosaic_wire("main", -1, 2, 15), "mosaic.columns"),
            (mosaic_wire("main", 2, 0, 15), "mosaic.rows"),
            (mosaic_wire("main", 2, 300, 15), "mosaic.rows"),
            (mosaic_wire("main", 2, 2, 51), "mosaic.overlap_percent"),
            (mosaic_wire("main", 2, 2, -1), "mosaic.overlap_percent"),
        ] {
            assert_eq!(mosaic_paths(&wire), vec![path], "{wire:?}");
        }
    }

    #[test]
    fn a_mosaic_takes_a_number_for_each_cell_and_one_of_them_as_its_anchor() {
        let wire = MosaicWire {
            numbers: Some(vec![3, 1, 2]),
            anchor: Some(1),
            ..mosaic_wire("main", 1, 3, 15)
        };
        let mosaic = validate_mosaic(&wire, &rig_trains(), "mosaic").unwrap();
        assert_eq!(mosaic.numbers, Some(vec![3, 1, 2]));
        assert_eq!(mosaic.anchor, Some(1));
    }

    #[test]
    fn numbers_and_an_anchor_that_name_no_panel_are_refused_naming_the_field() {
        for (numbers, anchor, path, says) in [
            (
                vec![1],
                None,
                "mosaic.numbers",
                "each of the grid's 2 cells",
            ),
            (vec![2, 2], None, "mosaic.numbers", "2 is there twice"),
            (
                vec![0, 1],
                None,
                "mosaic.numbers",
                "must be 1 to 65535; got 0",
            ),
            (vec![1, 65_536], None, "mosaic.numbers", "got 65536"),
            (vec![1, 2], Some(3), "mosaic.anchor", "one of the grid's"),
            (vec![1, 2], Some(-1), "mosaic.anchor", "got -1"),
        ] {
            let wire = MosaicWire {
                numbers: Some(numbers),
                anchor,
                ..mosaic_wire("main", 1, 2, 15)
            };
            let errors = validate_mosaic(&wire, &rig_trains(), "mosaic").unwrap_err();
            assert_eq!(paths(&errors), vec![path], "{wire:?}: {errors:?}");
            assert!(errors[0].msg.contains(says), "{wire:?}: {}", errors[0].msg);
        }
    }

    #[test]
    fn a_one_by_one_mosaic_is_refused_as_a_single_frame() {
        let errors =
            validate_mosaic(&mosaic_wire("main", 1, 1, 15), &rig_trains(), "mosaic").unwrap_err();
        assert_eq!(paths(&errors), vec!["mosaic.rows"]);
        assert!(errors[0].msg.contains("single frame"), "{}", errors[0].msg);
    }

    #[test]
    fn every_mosaic_violation_is_reported_in_one_pass() {
        assert_eq!(
            mosaic_paths(&mosaic_wire("guide", 0, 9, 60)),
            vec![
                "mosaic.train_id",
                "mosaic.columns",
                "mosaic.rows",
                "mosaic.overlap_percent"
            ]
        );
    }

    #[test]
    fn add_target_validates_its_mosaic() {
        let errors = validate_add_target(
            &params(serde_json::json!({
                "display_name": "Field", "ra_hours": 5.0, "dec_degrees": 10.0,
                "mosaic": {"train_id": "main", "columns": 1, "rows": 1, "overlap_percent": 15}
            })),
            &[],
            &GoalRoster::default(),
            SettingTokens::default(),
            &rig_trains(),
        );
        assert_eq!(paths(&errors), vec!["mosaic.rows"]);
    }

    #[test]
    fn the_import_form_requires_coordinates() {
        let paths = add_target_paths(serde_json::json!({
            "source": {
                "kind": "planetarium-bridge", "client": "192.0.2.10:52441",
                "received_at": "2026-08-01T00:00:00Z"
            }
        }));
        assert_eq!(paths, vec!["ra_hours".to_string()]);
    }

    /// Payload rules compose: a bad coordinate and a bad angle are both
    /// reported, which is what lets a form be filled in once rather
    /// than one round trip per field.
    #[test]
    fn every_payload_violation_is_reported_in_one_pass() {
        let paths = add_target_paths(serde_json::json!({
            "display_name": "Field", "ra_hours": 25.0, "dec_degrees": 10.0,
            "position_angle_degrees": 400.0
        }));
        assert!(paths.iter().any(|path| path == "ra_hours"), "{paths:?}");
        assert!(
            paths.iter().any(|path| path == "position_angle_degrees"),
            "{paths:?}"
        );
    }

    #[test]
    fn a_position_angle_outside_its_domain_is_reported_at_its_path() {
        assert_eq!(
            validate_position_angle(None, "position_angle_degrees"),
            Vec::<rusty_photon_config::driver::FieldError>::new()
        );
        assert_eq!(
            validate_position_angle(Some(0.0), "position_angle_degrees"),
            Vec::<rusty_photon_config::driver::FieldError>::new()
        );
        let errors = validate_position_angle(Some(400.0), "position_angle_degrees");
        assert_eq!(paths(&errors), vec!["position_angle_degrees"]);
    }
}
