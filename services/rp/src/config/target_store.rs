//! The `target_store` config block (`docs/services/rp.md` § Target Store →
//! Configuration).
//!
//! Its fields: `db_path`, `default_goals`, `default_scheduling` (the
//! fallback for a target's own scheduling, whose altitude floor
//! `get_next_target` enforces — rp.md § Target Store), `import`, and
//! `default_grading` — the thresholds the on-disk frame scan judges each
//! frame's sidecar metrics against (rp.md § Progress derivation).
//!
//! Typed on [`crate::config::Config`] as [`TargetStoreConfigWire`] rather
//! than an untyped `Value`. Targets live in the redb store, added via
//! `add_target`, and have no config form: `Config`'s top-level
//! `deny_unknown_fields` rejects a `targets` key, and the typed field an
//! array in place of this object, both loudly at load. The schema the
//! setup page renders from carries the real structure. The wire type
//! stays rp-local (mirroring [`GoalWire`]'s role for goals) so the store
//! leaf keeps its deliberately schemars-free build
//! (`crates/rp-targets/BUILD.bazel`).

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::planner::goal_wire::GoalWire;

/// What a number of a target's plan has to be.
///
/// One rule serves a `target_store` default and the per-target value that
/// overrides it (`plan_validation`), so the two cannot disagree. Displays
/// as the words that follow "must be".
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NumberRule {
    /// Finite and above 0.
    Positive,
    /// Finite and at least 0.
    NonNegative,
    /// From `min` to `max`, both included.
    Within {
        /// The lowest value taken.
        min: f64,
        /// The highest value taken.
        max: f64,
    },
    /// Finite and at least this.
    AtLeast(f64),
}

impl NumberRule {
    /// Whether `value` holds to the rule; NaN and the infinities never do.
    #[must_use]
    pub fn accepts(self, value: f64) -> bool {
        value.is_finite()
            && match self {
                Self::Positive => value > 0.0,
                Self::NonNegative => value >= 0.0,
                Self::Within { min, max } => (min..=max).contains(&value),
                Self::AtLeast(min) => value >= min,
            }
    }
}

impl fmt::Display for NumberRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Positive => f.write_str("a finite positive number"),
            Self::NonNegative => f.write_str("a finite, non-negative number"),
            Self::Within { min, max } => write!(f, "a number in [{min}, {max}]"),
            Self::AtLeast(min) => write!(f, "a finite number of at least {min}"),
        }
    }
}

/// The rule for an absolute grading threshold.
pub const GRADING_THRESHOLD: NumberRule = NumberRule::NonNegative;
/// The rule for a grading threshold a ratio must reach, whose clear frames
/// read 1: 0 rejects no frame, and above 1 it would reject a clear one, as
/// a percentage would.
pub const GRADING_FLOOR: NumberRule = NumberRule::Within { min: 0.0, max: 1.0 };
/// The rule for a grading threshold a ratio must not exceed, whose ordinary
/// frames read 1: below 1 it would reject those. A value no frame reaches,
/// such as 1000, rejects none.
pub const GRADING_CEILING: NumberRule = NumberRule::AtLeast(1.0);
/// The rule for a target's altitude floor, in degrees.
pub const MIN_ALTITUDE: NumberRule = NumberRule::Within {
    min: -90.0,
    max: 90.0,
};
/// The rule for a target's meridian window, in hours.
pub const MERIDIAN_WINDOW: NumberRule = NumberRule::Within {
    min: 0.0,
    max: 12.0,
};

/// Declares the type of one `target_store` number: an `f64` that holds to
/// `$rule`, checked as the config is read.
///
/// Read from any JSON value, so one that is not a number fails with the
/// same message, naming `$key`, as one the rule refuses. Serializes as the
/// inner `f64`. Its schema is a number's, not any value's, and in place, so
/// the setup page draws an input for it, one left unset included.
macro_rules! checked_number {
    ($(#[$doc:meta])* $name:ident, $key:literal, $rule:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(try_from = "Value")]
        #[schemars(inline, try_from = "f64")]
        pub struct $name(f64);

        impl $name {
            /// The number.
            #[must_use]
            pub const fn value(self) -> f64 {
                self.0
            }
        }

        impl TryFrom<Value> for $name {
            type Error = String;

            fn try_from(value: Value) -> Result<Self, Self::Error> {
                value
                    .as_f64()
                    .filter(|number| $rule.accepts(*number))
                    .map(Self)
                    .ok_or_else(|| {
                        format!("target_store.{} must be {}, got {value}", $key, $rule)
                    })
            }
        }
    };
}

checked_number!(
    /// `target_store.import.dedup_arcsec`.
    DedupArcsec,
    "import.dedup_arcsec",
    NumberRule::Positive
);
checked_number!(
    /// `target_store.import.naming_tolerance_arcmin`.
    NamingToleranceArcmin,
    "import.naming_tolerance_arcmin",
    NumberRule::Positive
);
checked_number!(
    /// `target_store.import.star_naming_tolerance_arcmin`.
    StarNamingToleranceArcmin,
    "import.star_naming_tolerance_arcmin",
    NumberRule::Positive
);
checked_number!(
    /// `target_store.default_grading.max_hfr_pixels`.
    DefaultMaxHfrPixels,
    "default_grading.max_hfr_pixels",
    GRADING_THRESHOLD
);
checked_number!(
    /// `target_store.default_grading.max_eccentricity`.
    DefaultMaxEccentricity,
    "default_grading.max_eccentricity",
    GRADING_THRESHOLD
);
checked_number!(
    /// `target_store.default_grading.min_snr`.
    DefaultMinSnr,
    "default_grading.min_snr",
    GRADING_THRESHOLD
);
checked_number!(
    /// `target_store.default_grading.min_transparency`.
    DefaultMinTransparency,
    "default_grading.min_transparency",
    GRADING_FLOOR
);
checked_number!(
    /// `target_store.default_grading.max_background_rise`.
    DefaultMaxBackgroundRise,
    "default_grading.max_background_rise",
    GRADING_CEILING
);
checked_number!(
    /// `target_store.default_grading.max_hfr_ratio`.
    DefaultMaxHfrRatio,
    "default_grading.max_hfr_ratio",
    GRADING_CEILING
);
checked_number!(
    /// `target_store.default_grading.min_star_count_ratio`.
    DefaultMinStarCountRatio,
    "default_grading.min_star_count_ratio",
    GRADING_FLOOR
);
checked_number!(
    /// `target_store.default_scheduling.min_altitude_degrees`.
    DefaultMinAltitudeDegrees,
    "default_scheduling.min_altitude_degrees",
    MIN_ALTITUDE
);
checked_number!(
    /// `target_store.default_scheduling.meridian_window_hours`.
    DefaultMeridianWindowHours,
    "default_scheduling.meridian_window_hours",
    MERIDIAN_WINDOW
);

/// Parsed, validated `target_store` config block feeding the target-store
/// MCP tools (`add_target`'s `default_goals` fallback, the store's on-disk
/// location).
///
/// Produced from [`TargetStoreConfigWire`] by
/// [`parse_target_store_config`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TargetStoreConfig {
    /// Overrides the default `<session.data_directory>/targets.redb`
    /// location.
    pub db_path: Option<String>,
    /// Applied by `add_target` when the caller supplies no `goals[]` —
    /// rp-owned policy, not bridge/UI config.
    pub default_goals: Vec<rp_targets::AcquisitionGoal>,
    /// Fallback scheduling constraints for a target whose own
    /// `scheduling` is `None`. `get_next_target`'s altitude floor reads
    /// `min_altitude_degrees` from here when a store-backed target
    /// carries no per-target override.
    pub default_scheduling: rp_targets::SchedulingConstraints,
    /// Tunables for `add_target`'s `source` import form (rp.md § Target
    /// Store → Import form).
    pub import: ImportConfig,
    /// Fallback grading thresholds a target's `None` `grading` override
    /// fields fall back to (rp.md § Progress derivation). `None` — the
    /// out-of-the-box default — sets none: the four that hold a frame
    /// against others of its kind then take the defaults of
    /// [`crate::planner::grading::EffectiveThresholds`], and the absolute
    /// ones are not judged.
    pub default_grading: Option<rp_targets::GradingThresholds>,
}

impl TargetStoreConfig {
    /// The store's file: `db_path`, or `targets.redb` in the
    /// `data_directory` whose frames it plans.
    #[must_use]
    pub fn store_path(&self, data_directory: &str) -> std::path::PathBuf {
        self.db_path.as_ref().map_or_else(
            || std::path::Path::new(data_directory).join("targets.redb"),
            std::path::PathBuf::from,
        )
    }
}

/// Validated import tunables (`target_store.import`): all three are
/// finite and positive, as [`ImportWire`]'s types read them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImportConfig {
    /// Proximity window, in arcseconds, within which a repeated import
    /// upserts a still-pending, import-owned row instead of creating a
    /// new target. Identity, never naming.
    pub dedup_arcsec: f64,
    /// Deep-sky-class cone radius, in arcminutes, for the add-time
    /// reverse cone-search that names an import. Display only.
    pub naming_tolerance_arcmin: f64,
    /// Star-class cone radius, in arcminutes. A star names an import
    /// only when no deep-sky object is inside its own cone.
    pub star_naming_tolerance_arcmin: f64,
}

impl Default for ImportConfig {
    fn default() -> Self {
        Self {
            dedup_arcsec: 30.0,
            naming_tolerance_arcmin: 10.0,
            star_naming_tolerance_arcmin: 2.0,
        }
    }
}

/// The `target_store` config block as it appears on the wire (config JSON)
/// — the type of [`crate::config::Config::target_store`].
///
/// `db_path` and
/// `default_goals`/`default_scheduling` mirror [`TargetStoreConfig`], but
/// `default_goals` carries the [`GoalWire`] string shape (`binning`
/// `"1x1"`, `exposure_duration` `"5m"`) that the `TryFrom<&GoalWire>`
/// conversion validates, and
/// `default_scheduling` is the schemars-able [`SchedulingWire`] projection.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct TargetStoreConfigWire {
    /// See [`TargetStoreConfig::db_path`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_path: Option<String>,
    /// See [`TargetStoreConfig::default_goals`]; wire shape is [`GoalWire`].
    pub default_goals: Vec<GoalWire>,
    /// See [`TargetStoreConfig::default_scheduling`]; wire shape is
    /// [`SchedulingWire`].
    pub default_scheduling: SchedulingWire,
    /// See [`TargetStoreConfig::import`]; wire shape is [`ImportWire`].
    pub import: ImportWire,
    /// See [`TargetStoreConfig::default_grading`]; wire shape is
    /// [`GradingWire`]. Absent (the default) sets no threshold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_grading: Option<GradingWire>,
}

/// The `target_store.default_grading` block as it appears on the wire.
///
/// Exists for the same reason [`SchedulingWire`] does: the store leaf is
/// deliberately schemars-free. Holds [`rp_targets::GradingThresholds`]'
/// fields, each float in a type that checks it. Of those left `None`, the
/// four that hold a frame against others of its kind take `rp`'s own
/// default, and the others' metrics are not judged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct GradingWire {
    /// Maximum half-flux radius, in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hfr_pixels: Option<DefaultMaxHfrPixels>,
    /// Minimum detected star count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_star_count: Option<u32>,
    /// Maximum PSF eccentricity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_eccentricity: Option<DefaultMaxEccentricity>,
    /// Minimum signal-to-noise ratio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_snr: Option<DefaultMinSnr>,
    /// Minimum transparency: the share of a clear sky's starlight that
    /// reached the frame, from 0 to 1. 0 rejects no frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_transparency: Option<DefaultMinTransparency>,
    /// Maximum background over that of the darker frames around the frame.
    /// A value no frame reaches, such as 1000, rejects none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_background_rise: Option<DefaultMaxBackgroundRise>,
    /// Maximum half-flux radius over the median of the frames around the
    /// frame. A value no frame reaches, such as 1000, rejects none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hfr_ratio: Option<DefaultMaxHfrRatio>,
    /// Minimum star count over the clear count of the frame's kind. 0
    /// rejects no frame.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_star_count_ratio: Option<DefaultMinStarCountRatio>,
}

impl From<GradingWire> for rp_targets::GradingThresholds {
    fn from(w: GradingWire) -> Self {
        Self {
            max_hfr_pixels: w.max_hfr_pixels.map(DefaultMaxHfrPixels::value),
            min_star_count: w.min_star_count,
            max_eccentricity: w.max_eccentricity.map(DefaultMaxEccentricity::value),
            min_snr: w.min_snr.map(DefaultMinSnr::value),
            min_transparency: w.min_transparency.map(DefaultMinTransparency::value),
            max_background_rise: w.max_background_rise.map(DefaultMaxBackgroundRise::value),
            max_hfr_ratio: w.max_hfr_ratio.map(DefaultMaxHfrRatio::value),
            min_star_count_ratio: w.min_star_count_ratio.map(DefaultMinStarCountRatio::value),
        }
    }
}

/// The `target_store.import` block as it appears on the wire — mirrors
/// [`ImportConfig`], each field in a type that checks it.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ImportWire {
    /// See [`ImportConfig::dedup_arcsec`].
    pub dedup_arcsec: DedupArcsec,
    /// See [`ImportConfig::naming_tolerance_arcmin`].
    pub naming_tolerance_arcmin: NamingToleranceArcmin,
    /// See [`ImportConfig::star_naming_tolerance_arcmin`].
    pub star_naming_tolerance_arcmin: StarNamingToleranceArcmin,
}

impl Default for ImportWire {
    fn default() -> Self {
        let d = ImportConfig::default();
        Self {
            dedup_arcsec: DedupArcsec(d.dedup_arcsec),
            naming_tolerance_arcmin: NamingToleranceArcmin(d.naming_tolerance_arcmin),
            star_naming_tolerance_arcmin: StarNamingToleranceArcmin(d.star_naming_tolerance_arcmin),
        }
    }
}

/// JsonSchema-able wire projection of [`rp_targets::SchedulingConstraints`].
///
/// The store leaf is deliberately schemars-free
/// (`crates/rp-targets/BUILD.bazel`), so the config layer owns the
/// schema-bearing shape (the same reason [`GoalWire`] exists for goals).
/// Holds the same fields, each number in a type that checks it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SchedulingWire {
    /// Minimum altitude, in degrees, the target must be above.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_altitude_degrees: Option<DefaultMinAltitudeDegrees>,
    /// `false` opts a target out of the planner's per-filter Moon
    /// rules (rp.md § Moon Avoidance → A target that opts out).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avoid_moon: Option<bool>,
    /// Maximum `|hour angle|` from the meridian, in hours.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meridian_window_hours: Option<DefaultMeridianWindowHours>,
    /// Retired keys: a target has no Moon limit of its own, since the
    /// Moon is judged per filter (rp.md § Moon Avoidance). They are
    /// *accepted by the parser* — never serialized, never in the schema —
    /// so that [`crate::config::validate_config`] can refuse one that
    /// holds a value with a message naming the migration, at load and on
    /// a setup-page save alike, instead of serde's bare "unknown field".
    /// `null`, which rp's setup page writes for an empty number field,
    /// reads as unset.
    #[serde(default, skip_serializing)]
    #[schemars(skip)]
    pub min_moon_separation_degrees: Option<f64>,
    #[serde(default, skip_serializing)]
    #[schemars(skip)]
    pub max_moon_illumination_fraction: Option<f64>,
}

impl From<SchedulingWire> for rp_targets::SchedulingConstraints {
    fn from(w: SchedulingWire) -> Self {
        Self {
            min_altitude_degrees: w.min_altitude_degrees.map(DefaultMinAltitudeDegrees::value),
            avoid_moon: w.avoid_moon,
            meridian_window_hours: w
                .meridian_window_hours
                .map(DefaultMeridianWindowHours::value),
        }
    }
}

/// Validates a [`TargetStoreConfigWire`] into [`TargetStoreConfig`].
///
/// Serde has already checked the block's shape (typed fields,
/// `deny_unknown_fields`) and its numbers' ranges (the fields' types), so
/// the one fallible step is parsing each `default_goals` entry.
///
/// # Errors
///
/// Returns a human-readable message, naming the goal by index and filter,
/// if a `default_goals` entry fails its `TryFrom<&GoalWire>` conversion
/// into [`rp_targets::AcquisitionGoal`].
pub fn parse_target_store_config(
    wire: &TargetStoreConfigWire,
) -> Result<TargetStoreConfig, String> {
    let mut default_goals = Vec::with_capacity(wire.default_goals.len());
    for (index, g) in wire.default_goals.iter().enumerate() {
        default_goals.push(rp_targets::AcquisitionGoal::try_from(g).map_err(|e| {
            format!(
                "target_store.default_goals.{index} (filter {:?}): {e}",
                g.filter
            )
        })?);
    }
    Ok(TargetStoreConfig {
        db_path: wire.db_path.clone(),
        default_goals,
        default_scheduling: wire.default_scheduling.into(),
        import: ImportConfig {
            dedup_arcsec: wire.import.dedup_arcsec.value(),
            naming_tolerance_arcmin: wire.import.naming_tolerance_arcmin.value(),
            star_naming_tolerance_arcmin: wire.import.star_naming_tolerance_arcmin.value(),
        },
        default_grading: wire.default_grading.map(Into::into),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_store_is_in_the_data_directory_unless_db_path_places_it() {
        let mut config = TargetStoreConfig::default();
        assert_eq!(
            config.store_path("data"),
            std::path::Path::new("data").join("targets.redb")
        );
        config.db_path = Some("elsewhere/plan.redb".to_string());
        assert_eq!(
            config.store_path("data"),
            std::path::Path::new("elsewhere/plan.redb")
        );
    }

    #[test]
    fn default_wire_gives_defaults() {
        let config = parse_target_store_config(&TargetStoreConfigWire::default()).unwrap();
        assert_eq!(config, TargetStoreConfig::default());
    }

    #[test]
    fn object_shape_parses_db_path_and_default_goals() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "db_path": "/data/lights/targets.redb",
            "default_goals": [
                {"filter": "L", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20}
            ]
        }))
        .unwrap();
        let config = parse_target_store_config(&wire).unwrap();
        assert_eq!(config.db_path.as_deref(), Some("/data/lights/targets.redb"));
        assert_eq!(config.default_goals.len(), 1);
        assert_eq!(config.default_goals[0].filter, "L");
    }

    #[test]
    fn object_shape_parses_default_scheduling() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "default_scheduling": { "min_altitude_degrees": 25.0 }
        }))
        .unwrap();
        let config = parse_target_store_config(&wire).unwrap();
        assert_eq!(config.default_scheduling.min_altitude_degrees, Some(25.0));
    }

    #[test]
    fn wire_rejects_unknown_field() {
        let err =
            serde_json::from_value::<TargetStoreConfigWire>(serde_json::json!({"bogus": true}))
                .unwrap_err();
        assert!(err.to_string().contains("bogus"), "{err}");
    }

    #[test]
    fn wire_rejects_a_leftover_array_shape() {
        // An array in place of the object — a `targets[]`-style list —
        // must fail loudly at load, not silently yield empty
        // target-store settings.
        let err = serde_json::from_value::<TargetStoreConfigWire>(serde_json::json!([
            {"name": "M31", "ra_hours": 0.7, "dec_degrees": 41.0}
        ]))
        .unwrap_err();
        assert!(
            err.to_string().contains("invalid type"),
            "expected a type-mismatch error, got: {err}"
        );
    }

    #[test]
    fn object_shape_rejects_bad_default_goal() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "default_goals": [{"filter": "L", "binning": "bad", "exposure_duration": "5m", "desired_count": 20}]
        }))
        .unwrap();
        let err = parse_target_store_config(&wire).unwrap_err();
        assert!(err.contains("binning"), "{err}");
    }

    #[test]
    fn a_bad_default_goal_is_named_by_index_and_filter() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "default_goals": [
                {"filter": "Ha", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20},
                {"filter": "L", "binning": "1x1", "integration": "2h"}
            ]
        }))
        .unwrap();
        let err = parse_target_store_config(&wire).unwrap_err();
        assert!(
            err.starts_with(r#"target_store.default_goals.1 (filter "L"): goal fallback_sub: "#),
            "{err}"
        );
    }

    #[test]
    fn import_defaults_are_the_documented_tunables() {
        let config = parse_target_store_config(&TargetStoreConfigWire::default()).unwrap();
        assert_eq!(config.import.dedup_arcsec, 30.0);
        assert_eq!(config.import.naming_tolerance_arcmin, 10.0);
        assert_eq!(config.import.star_naming_tolerance_arcmin, 2.0);
    }

    #[test]
    fn import_block_overrides_parse() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "import": { "dedup_arcsec": 45.0, "star_naming_tolerance_arcmin": 1.0 }
        }))
        .unwrap();
        let config = parse_target_store_config(&wire).unwrap();
        assert_eq!(config.import.dedup_arcsec, 45.0);
        assert_eq!(config.import.naming_tolerance_arcmin, 10.0);
        assert_eq!(config.import.star_naming_tolerance_arcmin, 1.0);
    }

    /// The error of reading a `target_store` whose `block` sets `key` to
    /// `value`.
    fn refusal(block: &str, key: &str, value: &serde_json::Value) -> String {
        serde_json::from_value::<TargetStoreConfigWire>(serde_json::json!({
            block: { key: value }
        }))
        .unwrap_err()
        .to_string()
    }

    /// Reading a `target_store` whose `block` sets `key` to `value`, and
    /// writing it back, keeps the value.
    fn assert_kept(block: &str, key: &str, value: f64) {
        let wire: TargetStoreConfigWire =
            serde_json::from_value(serde_json::json!({ block: { key: value } })).unwrap();
        parse_target_store_config(&wire).unwrap();
        let written = serde_json::to_value(&wire).unwrap();
        assert_eq!(written[block][key], serde_json::json!(value), "{written}");
    }

    #[test]
    fn an_import_tunable_that_is_not_a_positive_number_is_refused_naming_its_key() {
        for key in [
            "dedup_arcsec",
            "naming_tolerance_arcmin",
            "star_naming_tolerance_arcmin",
        ] {
            for value in [
                serde_json::json!(0.0),
                serde_json::json!(-1),
                serde_json::json!("wide"),
                serde_json::json!(null),
            ] {
                assert_eq!(
                    refusal("import", key, &value),
                    format!(
                        "target_store.import.{key} must be a finite positive number, got {value}"
                    )
                );
            }
            assert_kept("import", key, 0.5);
        }
    }

    #[test]
    fn a_default_grading_threshold_that_is_negative_or_no_number_is_refused_naming_its_key() {
        for key in ["max_hfr_pixels", "max_eccentricity", "min_snr"] {
            for value in [serde_json::json!(-0.1), serde_json::json!("sharp")] {
                assert_eq!(
                    refusal("default_grading", key, &value),
                    format!(
                        "target_store.default_grading.{key} must be a finite, non-negative \
                         number, got {value}"
                    )
                );
            }
            assert_kept("default_grading", key, 0.0);
        }
    }

    /// Each ratio takes the value no frame fails, which switches it off, and
    /// refuses one that clear frames fail, as a percentage would be.
    #[test]
    fn a_default_grading_ratio_out_of_its_range_is_refused_naming_its_key() {
        for (key, rule, kept, refused) in [
            (
                "min_transparency",
                "a number in [0, 1]",
                [0.0, 1.0],
                [-0.1, 90.0],
            ),
            (
                "min_star_count_ratio",
                "a number in [0, 1]",
                [0.0, 1.0],
                [-0.1, 25.0],
            ),
            (
                "max_background_rise",
                "a finite number of at least 1",
                [1.0, 1000.0],
                [0.06, -1.0],
            ),
            (
                "max_hfr_ratio",
                "a finite number of at least 1",
                [1.0, 1000.0],
                [0.4, -1.0],
            ),
        ] {
            for value in refused {
                assert_eq!(
                    refusal("default_grading", key, &serde_json::json!(value)),
                    format!(
                        "target_store.default_grading.{key} must be {rule}, got {}",
                        serde_json::json!(value)
                    )
                );
            }
            for value in kept {
                assert_kept("default_grading", key, value);
            }
        }
    }

    #[test]
    fn a_default_scheduling_number_out_of_its_range_is_refused_naming_its_key() {
        for (key, range, edges, outside) in [
            (
                "min_altitude_degrees",
                "[-90, 90]",
                [-90.0, 90.0],
                [-90.5, 90.5],
            ),
            (
                "meridian_window_hours",
                "[0, 12]",
                [0.0, 12.0],
                [-0.5, 12.5],
            ),
        ] {
            for value in [
                serde_json::json!(outside[0]),
                serde_json::json!(outside[1]),
                serde_json::json!("low"),
            ] {
                assert_eq!(
                    refusal("default_scheduling", key, &value),
                    format!(
                        "target_store.default_scheduling.{key} must be a number in {range}, \
                         got {value}"
                    )
                );
            }
            for edge in edges {
                assert_kept("default_scheduling", key, edge);
            }
        }
    }

    #[test]
    fn the_setup_page_draws_each_checked_number_as_a_number_input() {
        use rusty_photon_setup::{FieldKind, FieldModel, FieldSpec};
        let model =
            FieldModel::from_schema(&schemars::schema_for!(TargetStoreConfigWire).to_value());
        let mut numbers: Vec<&str> = model
            .fields()
            .iter()
            .filter(|field| matches!(field.kind(), FieldKind::Num { .. }))
            .map(FieldSpec::name)
            .collect();
        numbers.sort_unstable();
        assert_eq!(
            numbers,
            [
                "default_scheduling.meridian_window_hours",
                "default_scheduling.min_altitude_degrees",
                "import.dedup_arcsec",
                "import.naming_tolerance_arcmin",
                "import.star_naming_tolerance_arcmin",
            ]
        );
    }

    #[test]
    fn a_number_rule_takes_no_non_finite_value() {
        for rule in [
            GRADING_THRESHOLD,
            GRADING_CEILING,
            NumberRule::Positive,
            MIN_ALTITUDE,
        ] {
            for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                assert!(!rule.accepts(value), "{rule:?} took {value}");
            }
        }
    }

    #[test]
    fn a_null_default_scheduling_number_reads_as_unset() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "default_scheduling": { "min_altitude_degrees": null, "meridian_window_hours": null }
        }))
        .unwrap();
        assert_eq!(wire, TargetStoreConfigWire::default());
    }

    #[test]
    fn default_grading_is_absent_out_of_the_box() {
        let config = parse_target_store_config(&TargetStoreConfigWire::default()).unwrap();
        assert_eq!(
            config.default_grading, None,
            "the config sets no threshold out of the box"
        );
    }

    #[test]
    fn default_grading_parses_a_partial_block() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "default_grading": {
                "max_hfr_pixels": null, "min_star_count": 20,
                "min_transparency": 0.8, "max_background_rise": 1000, "max_hfr_ratio": null
            }
        }))
        .unwrap();
        let grading = parse_target_store_config(&wire)
            .unwrap()
            .default_grading
            .unwrap();
        assert_eq!(grading.min_star_count, Some(20));
        assert_eq!(grading.max_hfr_pixels, None, "null reads as unset");
        assert_eq!(grading.min_transparency, Some(0.8));
        assert_eq!(grading.max_background_rise, Some(1000.0));
        assert_eq!(grading.max_hfr_ratio, None);
        assert_eq!(grading.min_star_count_ratio, None);
    }

    #[test]
    fn default_grading_rejects_unknown_field() {
        let err = serde_json::from_value::<TargetStoreConfigWire>(serde_json::json!({
            "default_grading": { "max_fwhm_pixels": 3.0 }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("max_fwhm_pixels"), "{err}");
    }

    #[test]
    fn import_block_rejects_unknown_field() {
        let err = serde_json::from_value::<TargetStoreConfigWire>(serde_json::json!({
            "import": { "dedup_arcmin": 1.0 }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("dedup_arcmin"), "{err}");
    }

    #[test]
    fn wire_round_trips_through_json() {
        let wire: TargetStoreConfigWire = serde_json::from_value(serde_json::json!({
            "db_path": "/data/targets.redb",
            "default_goals": [
                {"filter": "L", "binning": "1x1", "exposure_duration": "5m", "desired_count": 20}
            ],
            "default_scheduling": { "min_altitude_degrees": 20.0 }
        }))
        .unwrap();
        let round_tripped: TargetStoreConfigWire =
            serde_json::from_value(serde_json::to_value(&wire).unwrap()).unwrap();
        assert_eq!(wire, round_tripped);
    }
}
