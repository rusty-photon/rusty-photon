//! The plan data model: [`Target`], [`AcquisitionGoal`], and the small
//! value types they're built from. See `docs/crates/rp-targets.md` "Data
//! Model" for the authoritative field-by-field contract.

use std::time::Duration;

use rp_vocabulary::{fold_to_ascii, Binning, IcrsCoord};
use serde::{Deserialize, Serialize};

use crate::error::TargetStoreError;
use crate::mosaic::Mosaic;

/// Immutable, filename-safe identity for a [`Target`].
///
/// Parse-don't-validate (see
/// `docs/skills/development-workflow.md#parse-dont-validate-for-config`):
/// a valid `TargetSlug` is always a safe directory and filename token.
/// The slug is the `{target}` token in every frame's on-disk path, so it
/// must never change once frames exist under it — renames go through
/// `Target::display_name` instead.
///
/// Two constructors, one derivation. [`TargetSlug::from_display_name`] is
/// the **only** way a human-readable name becomes a slug (the name folds
/// to ASCII, apostrophes drop, a `+` before a digit reads `p`, and
/// whitespace and punctuation break words, so `"Pleiades (M45)"` →
/// `pleiades-m45`); [`TargetSlug::new`] parses an
/// already-canonical token and *rejects* whitespace and punctuation
/// rather than silently normalizing them. Keeping the lossy step in
/// exactly one place is deliberate: if both constructors accepted a name
/// and answered differently, a target stored under one spelling would be
/// invisible to a lookup that used the other.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display,
)]
#[serde(transparent)]
pub struct TargetSlug(String);

impl TargetSlug {
    /// Parses an already-canonical slug token: lower-cases `input` and
    /// validates the result is non-empty and entirely `[a-z0-9-]`.
    ///
    /// Whitespace and punctuation are rejected, not stripped — deriving a
    /// slug from a human-readable name is
    /// [`TargetSlug::from_display_name`]'s job, and having only one
    /// function make that choice is what keeps the stored spelling and
    /// the looked-up spelling in agreement. The error names the slug that
    /// derivation gives, when it gives one.
    ///
    /// # Errors
    ///
    /// Returns [`TargetSlugError::Empty`] if `input` is blank,
    /// [`TargetSlugError::Whitespace`] if it contains any whitespace, or
    /// [`TargetSlugError::InvalidChars`] if a character outside
    /// `[a-z0-9-]` remains after lower-casing.
    pub fn new(input: &str) -> Result<Self, TargetSlugError> {
        if input.trim().is_empty() {
            return Err(TargetSlugError::Empty);
        }

        if input.chars().any(char::is_whitespace) {
            return Err(TargetSlugError::Whitespace {
                input: input.to_string(),
                suggestion: suggestion(input),
            });
        }

        let normalized: String = input.chars().flat_map(char::to_lowercase).collect();

        if !normalized
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(TargetSlugError::InvalidChars {
                input: input.to_string(),
                suggestion: suggestion(input),
            });
        }

        Ok(Self(normalized))
    }

    /// Derives a slug from a human-readable display or catalog name.
    /// The name folds to ASCII by [`rp_vocabulary::fold_to_ascii`]
    /// (accents, typographic dashes and quotes, invisible characters),
    /// apostrophes drop, a `+` directly before a digit — a declination's
    /// sign — reads `p`, every run of whitespace or of any other
    /// character outside `[A-Za-z0-9-]` is a word break, and the
    /// lower-cased words join with a single `-`: `"NGC 7000"` →
    /// `ngc-7000`, `"Pleiades (M45)"` → `pleiades-m45`, `"Barnard's
    /// Loop"` → `barnards-loop`, `"Hélix"` → `helix`, `"J2059+4432"` →
    /// `j2059p4432`.
    ///
    /// Idempotent — a valid slug is a single word of `[a-z0-9-]`, so
    /// re-deriving one is a no-op, which is also why a hyphen is kept as
    /// written rather than collapsed or trimmed. This is the single lossy
    /// name→slug step in the system; every caller that starts from a name
    /// uses it.
    ///
    /// # Errors
    ///
    /// Returns [`TargetSlugError::Empty`] if `display_name` is blank, or
    /// [`TargetSlugError::NothingToDerive`] if it leaves nothing to join
    /// — no ASCII letter, digit or hyphen once accents fold and
    /// punctuation drops, as in `"(?)"` or a name in a non-Latin script.
    pub fn from_display_name(display_name: &str) -> Result<Self, TargetSlugError> {
        if display_name.trim().is_empty() {
            return Err(TargetSlugError::Empty);
        }
        let derived = derive(display_name);
        if derived.is_empty() {
            return Err(TargetSlugError::NothingToDerive {
                display_name: display_name.to_string(),
            });
        }
        Self::new(&derived)
    }

    /// The normalized slug string, e.g. `"ngc7000-2"`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The slug of this target's mosaic panel `number` (from 1): the
    /// target's slug, `--p` and the number, `andromeda-m31--p1` (rp.md
    /// § Mosaics). A panel has no row of its own; its slug is its
    /// `{target}` on disk, so each panel's frames are its own.
    #[must_use]
    pub fn panel(&self, number: u16) -> Self {
        Self(format!("{}{PANEL_MARKER}{number}", self.0))
    }

    /// This slug as a mosaic panel's: the target's slug and the panel's
    /// number, or `None` when it is not one [`TargetSlug::panel`] builds
    /// (no `--p` and number at its end, a number of 0 or with a leading
    /// zero, or nothing before the marker).
    #[must_use]
    pub fn as_panel(&self) -> Option<(Self, u16)> {
        let (target, digits) = self.0.rsplit_once(PANEL_MARKER)?;
        if target.is_empty() || digits.starts_with('0') || !is_digits(digits) {
            return None;
        }
        let number: u16 = digits.parse().ok()?;
        Some((Self(target.to_string()), number))
    }

    /// Whether the slug has a panel's shape: it ends in `--p` and digits.
    /// The shape is reserved for panels, so slug allocation never gives
    /// it to a target (rp-targets.md § Identity: the slug).
    #[must_use]
    pub fn is_panel_shaped(&self) -> bool {
        self.0
            .rsplit_once(PANEL_MARKER)
            .is_some_and(|(_, digits)| is_digits(digits))
    }
}

/// What separates a mosaic panel's number from its target's slug.
pub const PANEL_MARKER: &str = "--p";

/// Whether `text` is one or more ASCII digits.
fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// The name→slug derivation behind [`TargetSlug::from_display_name`],
/// also the hint [`TargetSlugError`] gives, so the hint always names the
/// slug the caller would actually get. Empty when `input` leaves nothing
/// to join.
fn derive(input: &str) -> String {
    let folded = fold_to_ascii(input);
    let mut signed = String::with_capacity(folded.len());
    let mut chars = folded.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // An apostrophe joins the letters around it rather than
            // breaking them, so a possessive stays one word:
            // `"Barnard's"` → `barnards`. The fold has already turned
            // every typographic apostrophe into this one.
            '\'' => {}
            // A declination's sign, as in `"J2059+4432"` or `"BD+60"`,
            // keeps north and south apart. A minus cannot do the same:
            // `-` is the slug's own separator, kept as written.
            '+' if chars.peek().is_some_and(char::is_ascii_digit) => signed.push('p'),
            other => signed.push(other),
        }
    }
    signed
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join("-")
}

/// [`derive`], or `None` when it leaves nothing to suggest.
fn suggestion(input: &str) -> Option<String> {
    Some(derive(input)).filter(|derived| !derived.is_empty())
}

/// The ` — use "<slug>"` tail of a [`TargetSlugError`] message, empty when
/// there is no slug to suggest.
fn use_hint(suggestion: Option<&str>) -> String {
    suggestion.map_or_else(String::new, |slug| format!(" — use {slug:?}"))
}

/// Errors constructing a [`TargetSlug`]. Caller-side (rp) validation before
/// [`crate::TargetStore::upsert_target`] is ever called.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TargetSlugError {
    /// `input` was empty, or contained only whitespace.
    #[error("target slug cannot be empty")]
    Empty,
    /// `input` contained whitespace, which a slug token never does. The
    /// error carries the derived form so a caller who passed a display
    /// name by mistake is told the slug to use instead.
    #[error("target slug {input:?} contains whitespace{}", use_hint(.suggestion.as_deref()))]
    Whitespace {
        /// The original input that failed validation.
        input: String,
        /// What [`TargetSlug::from_display_name`] derives from it, or
        /// `None` when it derives nothing.
        suggestion: Option<String>,
    },
    /// `input` contained a character outside `[a-z0-9-]` after
    /// lower-casing. Carries the derived form, as
    /// [`TargetSlugError::Whitespace`] does.
    #[error(
        "target slug {input:?} contains characters outside [a-z0-9-]{}",
        use_hint(.suggestion.as_deref())
    )]
    InvalidChars {
        /// The original, unnormalized input that failed validation.
        input: String,
        /// What [`TargetSlug::from_display_name`] derives from it, or
        /// `None` when it derives nothing.
        suggestion: Option<String>,
    },
    /// `display_name` is not blank, but has no ASCII letter, digit or
    /// hyphen once accents fold and punctuation drops, so there is no
    /// slug to derive from it.
    #[error("display name {display_name:?} has no letter or digit to derive a target slug from")]
    NothingToDerive {
        /// The display name the slug was to be derived from.
        display_name: String,
    },
}

/// Desired frame count for one acquisition sub-spec.
///
/// The `(filter, binning, exposure_duration)` triple and the camera
/// settings the goal names are the quota key from the filename scheme —
/// frame type is always `Light` for goals. A setting the goal leaves
/// unset matches a frame taken at any value of it (see
/// [`AcquisitionGoal::overlaps`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquisitionGoal {
    /// Filter name, e.g. `"Ha"`, `"L"`, `"R"`.
    pub filter: String,
    /// Frame binning ([`rp_vocabulary::Binning`], serialized as its
    /// canonical `"1x1"` string).
    pub binning: Binning,
    /// Per-frame exposure length, encoded as a humantime string on the wire.
    #[serde(with = "humantime_serde")]
    pub exposure_duration: Duration,
    /// Number of good frames desired for this sub-spec.
    pub desired_count: u32,
    /// The camera's readout mode, by its name in the camera's
    /// `ReadoutModes` (`"High Gain Mode 16BIT"`). A row written without
    /// it reads as unset, with no schema-version step, and an unset one
    /// is omitted on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readout_mode: Option<String>,
    /// The camera's `Gain`, as its driver takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain: Option<i32>,
    /// The camera's `Offset`, as its driver takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<i32>,
}

impl AcquisitionGoal {
    /// Whether one frame could count toward both goals: they share the
    /// filter, the binning and the exposure, and each camera setting is
    /// the same in both or unset in at least one. Readout modes compare
    /// in their [filename form](readout_mode_filename_form), the form a
    /// frame's name carries them in.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        fn compatible<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
        }
        self.filter == other.filter
            && self.binning == other.binning
            && self.exposure_duration == other.exposure_duration
            && compatible(
                self.readout_mode
                    .as_deref()
                    .and_then(readout_mode_filename_form),
                other
                    .readout_mode
                    .as_deref()
                    .and_then(readout_mode_filename_form),
            )
            && compatible(self.gain, other.gain)
            && compatible(self.offset, other.offset)
    }
}

/// A readout mode's name as a frame's filename carries it.
///
/// The name is folded to ASCII ([`fold_to_ascii`]) with every character
/// but an ASCII letter or digit removed, so `"High Gain Mode 16BIT"` is
/// `HighGainMode16BIT`. `None` for a name with no letter or digit, which
/// no filename can carry. The one implementation `rp`'s render, its
/// progress scan and [`validate_goals`] share (rp-targets.md §
/// File-naming template).
#[must_use]
pub fn readout_mode_filename_form(name: &str) -> Option<String> {
    let form: String = fold_to_ascii(name)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    (!form.is_empty()).then_some(form)
}

/// Per-target scheduling constraints.
///
/// Each `None` field falls back to the rp-config global default. Storage
/// only: rp's planner gates selection on `min_altitude_degrees` (through
/// `rp-ephemeris`) and honours `avoid_moon`; `meridian_window_hours` is
/// stored and validated, and no selection reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SchedulingConstraints {
    /// Minimum altitude, in degrees, the target must be above to be
    /// eligible for imaging.
    #[serde(default)]
    pub min_altitude_degrees: Option<f64>,
    /// Whether rp's planner holds the target's goals to its per-filter
    /// Moon rules; `Some(false)` opts the target out (rp.md § Moon
    /// Avoidance → A target that opts out). A row written without it
    /// reads as unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avoid_moon: Option<bool>,
    /// Maximum `|hour angle|` from the meridian, in hours, the target may
    /// be imaged at. `None` means no meridian window constraint.
    #[serde(default)]
    pub meridian_window_hours: Option<f64>,
}

/// Per-target grading thresholds.
///
/// rp's progress derivation applies them to the metrics in each frame's
/// sidecar; this crate only stores the overriding values. Each `None` falls
/// back to the rp-config global default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct GradingThresholds {
    /// Maximum half-flux-radius, in pixels, for a frame to grade "good".
    #[serde(default)]
    pub max_hfr_pixels: Option<f64>,
    /// Minimum detected star count for a frame to grade "good".
    #[serde(default)]
    pub min_star_count: Option<u32>,
    /// Maximum star eccentricity for a frame to grade "good".
    #[serde(default)]
    pub max_eccentricity: Option<f64>,
    /// Minimum signal-to-noise ratio for a frame to grade "good".
    #[serde(default)]
    pub min_snr: Option<f64>,
}

/// A planned pointing plus its acquisition goals — one row in the target
/// store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    /// Immutable identity and on-disk/filename token.
    pub slug: TargetSlug,
    /// Operator-facing name; freely editable without breaking identity or
    /// existing on-disk frames.
    pub display_name: String,

    /// J2000/ICRS pointing, validated by construction ([`IcrsCoord`]).
    /// Serialized as a nested `"coord": { "ra_hours",
    /// "dec_degrees" }` object — one canonical coordinate shape across the
    /// on-disk store and the MCP wire (no `#[serde(flatten)]`).
    pub coord: IcrsCoord,

    /// Canonical catalog name this was resolved from, e.g. `"NGC 224"`.
    /// `None` for non-catalog targets (comets, custom framings).
    #[serde(default)]
    pub catalog_ref: Option<String>,
    /// Denormalized from `rp_catalog::ResolvedTarget` at add-time.
    #[serde(default)]
    pub object_type: Option<String>,
    /// Denormalized catalog magnitude, if known.
    #[serde(default)]
    pub magnitude: Option<f64>,
    /// Denormalized catalog angular size in arcminutes, if known.
    #[serde(default)]
    pub size_arcmin: Option<f64>,

    /// Sky position angle to frame this target at, in degrees east of
    /// north (`docs/services/rp.md` § Target Store → Position angle).
    /// `None` ⇒ inherit the imaging train's configured default angle,
    /// then 0.0 north-up — resolved by rp at read time, never written
    /// back. Serde default, so a row stored without the field
    /// deserializes as `None`, with no schema-version step, like the
    /// writer-identity fields.
    #[serde(default)]
    pub position_angle_degrees: Option<f64>,
    /// The target as a mosaic of panels (`docs/services/rp.md`
    /// § Mosaics); `None` is a single frame. Serde default, so a row
    /// stored without the field deserializes as a single frame, with no
    /// schema-version step.
    #[serde(default)]
    pub mosaic: Option<Mosaic>,

    /// Whether the planner may select this target. Bridge-imported targets
    /// land with `active: false` pending operator review.
    pub active: bool,
    /// Desired frame counts per acquisition sub-spec.
    #[serde(default)]
    pub goals: Vec<AcquisitionGoal>,

    /// Per-target scheduling overrides. `None` uses the rp-config global
    /// default in full.
    #[serde(default)]
    pub scheduling: Option<SchedulingConstraints>,
    /// Per-target grading overrides. `None` uses the rp-config global
    /// default in full.
    #[serde(default)]
    pub grading: Option<GradingThresholds>,

    /// Free-form operator/provenance notes.
    #[serde(default)]
    pub notes: Option<String>,
    /// RFC3339 creation timestamp; set by rp at the call boundary (this
    /// crate never reads the clock). Preserved across `upsert_target` of an
    /// existing slug.
    pub created_at: String,
    /// RFC3339 last-update timestamp; set by rp at the call boundary.
    pub updated_at: String,
    /// Writer identity of the surface that created this row —
    /// [`OPERATOR_WRITER`] for the operator MCP tools, an import's
    /// `source.kind` (e.g. `"planetarium-bridge"`) otherwise. Preserved
    /// across `upsert_target` of an existing slug, like `created_at`.
    /// A row stored without this field deserializes as operator-created.
    #[serde(default = "default_writer")]
    pub created_by: String,
    /// Writer identity of the last write, same domain as `created_by`.
    /// `!active && updated_by == "<import kind>"` is the "pending and
    /// unedited since import" predicate rp's import dedup keys on
    /// (`docs/services/rp.md` § Target Store).
    #[serde(default = "default_writer")]
    pub updated_by: String,
}

/// The writer-identity value every operator-surface write stamps.
pub const OPERATOR_WRITER: &str = "operator";

fn default_writer() -> String {
    OPERATOR_WRITER.to_string()
}

/// Last-write attribution for [`crate::TargetStore::set_goals`].
///
/// The store never reads the clock, so rp supplies both stamps at the
/// call boundary, exactly as it does for the [`Target`] fields on
/// `upsert_target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteStamp {
    /// RFC3339 timestamp for `Target::updated_at`.
    pub updated_at: String,
    /// Writer identity for `Target::updated_by`.
    pub updated_by: String,
}

/// Validates a goal set for [`crate::TargetStore::upsert_target`] and
/// [`crate::TargetStore::set_goals`].
///
/// No two goals may [overlap](AcquisitionGoal::overlaps), no goal may
/// have a zero `desired_count` or zero `exposure_duration`, and a goal's
/// readout mode must have a [filename form](readout_mode_filename_form).
///
/// # Errors
///
/// Returns [`TargetStoreError::InvalidGoals`] naming the offending goal.
pub fn validate_goals(goals: &[AcquisitionGoal]) -> Result<(), TargetStoreError> {
    for goal in goals {
        if goal.desired_count == 0 {
            return Err(TargetStoreError::InvalidGoals {
                reason: format!(
                    "goal for filter {:?} at {} has desired_count == 0",
                    goal.filter, goal.binning
                ),
            });
        }
        if goal.exposure_duration.is_zero() {
            return Err(TargetStoreError::InvalidGoals {
                reason: format!(
                    "goal for filter {:?} at {} has a zero exposure_duration",
                    goal.filter, goal.binning
                ),
            });
        }
        if let Some(mode) = &goal.readout_mode {
            if readout_mode_filename_form(mode).is_none() {
                return Err(TargetStoreError::InvalidGoals {
                    reason: format!(
                        "goal for filter {:?} names readout mode {mode:?}, which has no letter or \
                         digit for a frame's name to carry",
                        goal.filter
                    ),
                });
            }
        }
    }

    for (i, a) in goals.iter().enumerate() {
        // `i < len`, so `i + 1` is a valid (possibly empty) tail start.
        for b in goals.get(i.saturating_add(1)..).unwrap_or_default() {
            if a.overlaps(b) {
                return Err(TargetStoreError::InvalidGoals {
                    reason: format!(
                        "overlapping goals: filter {:?}, binning {}, exposure_duration {:?} \
                         appears twice, and no readout mode, gain or offset tells their \
                         frames apart",
                        a.filter, a.binning, a.exposure_duration
                    ),
                });
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_lowercases() {
        let slug = TargetSlug::new("NGC7000").unwrap();
        assert_eq!(slug.as_str(), "ngc7000");
    }

    #[test]
    fn slug_allows_hyphens_and_digits() {
        let slug = TargetSlug::new("ngc7000-2").unwrap();
        assert_eq!(slug.as_str(), "ngc7000-2");
    }

    #[test]
    fn slug_rejects_empty_input() {
        let err = TargetSlug::new("   ").unwrap_err();
        assert_eq!(err, TargetSlugError::Empty);
    }

    #[test]
    fn slug_rejects_whitespace_and_suggests_the_derived_form() {
        let err = TargetSlug::new("NGC 7000").unwrap_err();
        assert_eq!(
            err,
            TargetSlugError::Whitespace {
                input: "NGC 7000".to_string(),
                suggestion: Some("ngc-7000".to_string()),
            }
        );
    }

    /// A caller who passes a display name with punctuation where a slug
    /// belongs is told the slug `add_target` gave that name.
    #[test]
    fn a_display_name_passed_as_a_slug_is_refused_naming_the_derived_slug() {
        let err = TargetSlug::new("Pleiades (M45)").unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"target slug "Pleiades (M45)" contains whitespace — use "pleiades-m45""#
        );
    }

    #[test]
    fn slug_rejects_out_of_charset_characters_and_suggests_the_derived_form() {
        let err = TargetSlug::new("m33!").unwrap_err();
        assert_eq!(
            err,
            TargetSlugError::InvalidChars {
                input: "m33!".to_string(),
                suggestion: Some("m33".to_string()),
            }
        );
        assert_eq!(
            err.to_string(),
            r#"target slug "m33!" contains characters outside [a-z0-9-] — use "m33""#
        );
    }

    #[test]
    fn a_rejected_slug_with_nothing_to_derive_suggests_nothing() {
        let err = TargetSlug::new("(?)").unwrap_err();
        assert_eq!(
            err,
            TargetSlugError::InvalidChars {
                input: "(?)".to_string(),
                suggestion: None,
            }
        );
        assert_eq!(
            err.to_string(),
            r#"target slug "(?)" contains characters outside [a-z0-9-]"#
        );
    }

    #[test]
    fn display_name_derivation_hyphenates_whitespace_runs() {
        assert_eq!(
            TargetSlug::from_display_name("NGC 7000").unwrap().as_str(),
            "ngc-7000"
        );
        assert_eq!(
            TargetSlug::from_display_name("  Comet   Test  ")
                .unwrap()
                .as_str(),
            "comet-test"
        );
    }

    #[test]
    fn punctuation_in_a_display_name_breaks_words_as_whitespace_does() {
        for (name, slug) in [
            ("Pleiades (M45)", "pleiades-m45"),
            ("Andromeda Galaxy (M31)", "andromeda-galaxy-m31"),
            ("NGC 2264 / Cone", "ngc-2264-cone"),
            ("Heart & Soul", "heart-soul"),
            ("M31/M110", "m31-m110"),
        ] {
            assert_eq!(
                TargetSlug::from_display_name(name).unwrap().as_str(),
                slug,
                "{name:?}"
            );
        }
    }

    #[test]
    fn an_apostrophe_keeps_a_possessive_one_word() {
        for (name, slug) in [
            ("Barnard's Loop", "barnards-loop"),
            ("Thor\u{2019}s Helmet", "thors-helmet"),
            ("Thor\u{2032}s Helmet", "thors-helmet"),
            ("Thor\u{02BC}s Helmet", "thors-helmet"),
        ] {
            assert_eq!(
                TargetSlug::from_display_name(name).unwrap().as_str(),
                slug,
                "{name:?}"
            );
        }
    }

    #[test]
    fn an_accented_letter_folds_to_its_base_letter() {
        for (name, slug) in [("Hélix", "helix"), ("Añañuca", "ananuca")] {
            assert_eq!(
                TargetSlug::from_display_name(name).unwrap().as_str(),
                slug,
                "{name:?}"
            );
        }
    }

    /// A `+` before a digit is a declination's sign and reads `p`; a minus
    /// stays the hyphen it is written as. Any other `+` breaks words.
    #[test]
    fn a_plus_before_a_digit_reads_p() {
        for (name, slug) in [
            ("J2059+4432", "j2059p4432"),
            ("J0530-0045", "j0530-0045"),
            ("BD+60 2522", "bdp60-2522"),
            ("M 42 + M 43", "m-42-m-43"),
        ] {
            assert_eq!(
                TargetSlug::from_display_name(name).unwrap().as_str(),
                slug,
                "{name:?}"
            );
        }
    }

    /// The name folds as a FITS card does before the slug is derived, so
    /// an editor's dash and a pasted invisible character derive what the
    /// plain spelling does.
    #[test]
    fn a_typographic_variant_derives_what_its_plain_spelling_does() {
        for (variant, plain) in [
            ("Pleiades \u{2013} M45", "Pleiades - M45"),
            ("J0530\u{2212}0045", "J0530-0045"),
            ("M\u{200B}31", "M31"),
            ("Androm\u{00AD}eda", "Andromeda"),
        ] {
            assert_eq!(
                TargetSlug::from_display_name(variant).unwrap(),
                TargetSlug::from_display_name(plain).unwrap(),
                "{variant:?}"
            );
        }
    }

    /// Canonical decomposition folds an accent off its letter; a letter
    /// with no ASCII decomposition at all is not a letter the slug can
    /// carry, so it breaks words like punctuation does.
    #[test]
    fn a_letter_with_no_ascii_decomposition_breaks_words() {
        assert_eq!(
            TargetSlug::from_display_name("Mjøsa").unwrap().as_str(),
            "mj-sa"
        );
    }

    /// Re-deriving a valid slug must be a no-op, and `a---b` is a valid
    /// slug — so a hyphen is kept as written, never collapsed or trimmed.
    #[test]
    fn a_hyphen_in_a_display_name_is_kept_as_written() {
        for (name, slug) in [
            ("Sh2-155 (Cave)", "sh2-155-cave"),
            ("NGC 2264 - Cone", "ngc-2264---cone"),
        ] {
            assert_eq!(
                TargetSlug::from_display_name(name).unwrap().as_str(),
                slug,
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_blank_display_name_is_empty() {
        assert_eq!(
            TargetSlug::from_display_name(" \t ").unwrap_err(),
            TargetSlugError::Empty
        );
    }

    #[test]
    fn a_display_name_with_nothing_to_derive_is_refused() {
        for name in ["(?)", "天关"] {
            assert_eq!(
                TargetSlug::from_display_name(name).unwrap_err(),
                TargetSlugError::NothingToDerive {
                    display_name: name.to_string()
                }
            );
        }
        assert_eq!(
            TargetSlug::from_display_name("(?)")
                .unwrap_err()
                .to_string(),
            r#"display name "(?)" has no letter or digit to derive a target slug from"#
        );
    }

    /// A doubled space is a typo, not a different target: a run of
    /// whitespace collapses to one hyphen, so the accidental spelling
    /// lands on the same slug — and therefore the same stored row and
    /// the same on-disk directory — as the intended one.
    #[test]
    fn a_doubled_space_derives_the_same_slug_as_a_single_one() {
        let intended = TargetSlug::from_display_name("M 31").unwrap();
        assert_eq!(TargetSlug::from_display_name("M  31").unwrap(), intended);
        assert_eq!(TargetSlug::from_display_name(" M 31 ").unwrap(), intended);
        assert_eq!(TargetSlug::from_display_name("M\t31").unwrap(), intended);
        assert_eq!(intended.as_str(), "m-31");
    }

    /// The property that makes one derivation safe: re-deriving a slug
    /// that already exists cannot move it, so a stored row stays
    /// reachable no matter how many times a name round-trips.
    #[test]
    fn display_name_derivation_is_idempotent() {
        let once = TargetSlug::from_display_name("M 31").unwrap();
        let twice = TargetSlug::from_display_name(once.as_str()).unwrap();
        assert_eq!(once, twice);
        assert_eq!(once.as_str(), "m-31");
    }

    /// The bug this shape exists to prevent: the derivation and the
    /// parser must never disagree about what a name means. `new` refuses
    /// to guess instead of answering differently.
    #[test]
    fn the_parser_never_answers_a_name_differently_than_the_derivation() {
        for name in ["M 31", "Pleiades (M45)"] {
            let derived = TargetSlug::from_display_name(name).unwrap();
            assert!(TargetSlug::new(name).is_err(), "{name:?}");
            assert_eq!(TargetSlug::new(derived.as_str()).unwrap(), derived);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: if cfg!(miri) { 4 } else { 1024 },
            failure_persistence: None,
            ..proptest::prelude::ProptestConfig::default()
        })]

        /// A name of ASCII letters, digits, hyphens and whitespace derives
        /// exactly its lower-cased words joined with `-`.
        #[test]
        fn a_plain_name_derives_its_words_joined_with_hyphens(name in "[A-Za-z0-9 \t-]{0,24}") {
            let words: Vec<String> = name.split_whitespace().map(str::to_lowercase).collect();
            match TargetSlug::from_display_name(&name) {
                Ok(slug) => proptest::prop_assert_eq!(slug.as_str(), words.join("-")),
                Err(err) => {
                    proptest::prop_assert_eq!(err, TargetSlugError::Empty);
                    proptest::prop_assert!(words.is_empty());
                }
            }
        }

        /// Any name either derives a canonical slug that re-derives and
        /// re-parses to itself, or is refused as blank or as having
        /// nothing to derive — never as a malformed slug.
        #[test]
        fn every_derived_slug_is_canonical_and_rederives_to_itself(name in proptest::prelude::any::<String>()) {
            match TargetSlug::from_display_name(&name) {
                Ok(slug) => {
                    proptest::prop_assert!(!slug.as_str().is_empty());
                    proptest::prop_assert!(slug
                        .as_str()
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
                    proptest::prop_assert_eq!(&TargetSlug::from_display_name(slug.as_str()).unwrap(), &slug);
                    proptest::prop_assert_eq!(&TargetSlug::new(slug.as_str()).unwrap(), &slug);
                }
                Err(TargetSlugError::Empty) => proptest::prop_assert!(name.trim().is_empty()),
                Err(TargetSlugError::NothingToDerive { display_name }) => {
                    proptest::prop_assert!(!name.trim().is_empty());
                    proptest::prop_assert_eq!(display_name, name);
                }
                Err(other) => proptest::prop_assert!(false, "{name:?} refused as {other:?}"),
            }
        }

        /// What the parser accepts, the derivation gives too; what it
        /// refuses, it names the slug the derivation gives instead.
        #[test]
        fn the_parser_agrees_with_the_derivation(input in proptest::prelude::any::<String>()) {
            let derived = TargetSlug::from_display_name(&input).ok();
            match TargetSlug::new(&input) {
                Ok(slug) => proptest::prop_assert_eq!(Some(slug), derived),
                Err(TargetSlugError::Empty) => proptest::prop_assert!(derived.is_none()),
                Err(
                    TargetSlugError::Whitespace { suggestion, .. }
                    | TargetSlugError::InvalidChars { suggestion, .. },
                ) => proptest::prop_assert_eq!(
                    suggestion,
                    derived.map(|slug| slug.as_str().to_string())
                ),
                Err(other @ TargetSlugError::NothingToDerive { .. }) => {
                    proptest::prop_assert!(false, "the parser refused {input:?} as {other:?}");
                }
            }
        }
    }

    // `Binning`'s Display/FromStr round-trip is tested in `rp-vocabulary`,
    // where the type lives.

    fn goal(filter: &str, x: u8, y: u8, secs: u64, desired_count: u32) -> AcquisitionGoal {
        AcquisitionGoal {
            filter: filter.to_string(),
            binning: Binning { x, y },
            exposure_duration: Duration::from_secs(secs),
            desired_count,
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    /// An Ha 5m goal in `mode`.
    fn ha_in_mode(mode: &str) -> AcquisitionGoal {
        AcquisitionGoal {
            readout_mode: Some(mode.to_string()),
            ..goal("Ha", 1, 1, 300, 5)
        }
    }

    #[test]
    fn a_readout_mode_name_keeps_only_its_letters_and_digits() {
        assert_eq!(
            readout_mode_filename_form("High Gain Mode 16BIT").as_deref(),
            Some("HighGainMode16BIT")
        );
        assert_eq!(
            readout_mode_filename_form("Bin3*3Mode (hardware)").as_deref(),
            Some("Bin33Modehardware")
        );
        assert_eq!(
            readout_mode_filename_form("Éclair-2").as_deref(),
            Some("Eclair2")
        );
    }

    #[test]
    fn a_readout_mode_name_without_a_letter_or_digit_has_no_filename_form() {
        assert_eq!(readout_mode_filename_form(" - () "), None);
        assert_eq!(readout_mode_filename_form(""), None);
    }

    #[test]
    fn goals_in_two_readout_modes_do_not_overlap() {
        let goals = vec![
            ha_in_mode("PhotoGraphic DSO 16BIT"),
            ha_in_mode("High Gain Mode 16BIT"),
        ];
        validate_goals(&goals).unwrap();
    }

    #[test]
    fn a_goal_naming_no_readout_mode_overlaps_one_naming_a_mode() {
        let goals = vec![goal("Ha", 1, 1, 300, 5), ha_in_mode("High Gain Mode 16BIT")];
        let err = validate_goals(&goals).unwrap_err();
        assert!(
            err.to_string().contains("overlapping goals"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn readout_modes_that_differ_only_in_punctuation_overlap() {
        let goals = vec![ha_in_mode("2CMS-0"), ha_in_mode("2CMS 0")];
        let err = validate_goals(&goals).unwrap_err();
        assert!(matches!(err, TargetStoreError::InvalidGoals { .. }));
    }

    #[test]
    fn goals_at_two_gains_do_not_overlap() {
        let goals = vec![
            AcquisitionGoal {
                gain: Some(0),
                ..goal("Ha", 1, 1, 300, 5)
            },
            AcquisitionGoal {
                gain: Some(56),
                ..goal("Ha", 1, 1, 300, 5)
            },
        ];
        validate_goals(&goals).unwrap();
    }

    #[test]
    fn goals_apart_in_one_setting_and_unset_in_another_do_not_overlap() {
        let goals = vec![
            AcquisitionGoal {
                offset: Some(10),
                ..ha_in_mode("PhotoGraphic DSO 16BIT")
            },
            ha_in_mode("High Gain Mode 16BIT"),
        ];
        validate_goals(&goals).unwrap();
    }

    #[test]
    fn goals_alike_where_both_name_a_setting_and_unset_elsewhere_overlap() {
        let goals = vec![
            AcquisitionGoal {
                gain: Some(30),
                ..ha_in_mode("High Gain Mode 16BIT")
            },
            AcquisitionGoal {
                offset: Some(30),
                ..ha_in_mode("High Gain Mode 16BIT")
            },
        ];
        let err = validate_goals(&goals).unwrap_err();
        assert!(matches!(err, TargetStoreError::InvalidGoals { .. }));
    }

    #[test]
    fn validate_goals_rejects_a_readout_mode_without_a_filename_form() {
        let goals = vec![ha_in_mode("()")];
        let err = validate_goals(&goals).unwrap_err();
        assert!(
            err.to_string().contains("no letter or digit"),
            "unexpected error: {err}"
        );
    }

    // A goal stored without camera settings reads as naming none, with no
    // schema-version step, and a goal naming none writes none of them.
    #[test]
    fn a_goal_without_camera_settings_reads_as_naming_none_and_writes_none() {
        let old_goal = serde_json::json!({
            "filter": "Ha",
            "binning": "1x1",
            "exposure_duration": "5m",
            "desired_count": 5
        });
        let parsed: AcquisitionGoal = serde_json::from_value(old_goal.clone()).unwrap();
        assert_eq!(parsed, goal("Ha", 1, 1, 300, 5));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), old_goal);
    }

    #[test]
    fn a_goal_round_trips_its_camera_settings() {
        let named = AcquisitionGoal {
            gain: Some(30),
            offset: Some(-5),
            ..ha_in_mode("High Gain Mode 16BIT")
        };
        let wire = serde_json::to_value(&named).unwrap();
        assert_eq!(wire["readout_mode"], "High Gain Mode 16BIT");
        assert_eq!(wire["gain"], 30);
        assert_eq!(wire["offset"], -5);
        let back: AcquisitionGoal = serde_json::from_value(wire).unwrap();
        assert_eq!(back, named);
    }

    #[test]
    fn validate_goals_accepts_distinct_keys() {
        let goals = vec![goal("Ha", 1, 1, 300, 20), goal("Ha", 1, 1, 120, 20)];
        validate_goals(&goals).unwrap();
    }

    #[test]
    fn validate_goals_rejects_duplicate_key() {
        let goals = vec![goal("Ha", 1, 1, 300, 20), goal("Ha", 1, 1, 300, 10)];
        let err = validate_goals(&goals).unwrap_err();
        assert!(matches!(err, TargetStoreError::InvalidGoals { .. }));
    }

    #[test]
    fn validate_goals_rejects_zero_desired_count() {
        let goals = vec![goal("Ha", 1, 1, 300, 0)];
        let err = validate_goals(&goals).unwrap_err();
        assert!(matches!(err, TargetStoreError::InvalidGoals { .. }));
    }

    #[test]
    fn validate_goals_rejects_zero_exposure_duration() {
        let goals = vec![goal("Ha", 1, 1, 0, 20)];
        let err = validate_goals(&goals).unwrap_err();
        assert!(matches!(err, TargetStoreError::InvalidGoals { .. }));
    }

    // A row stored without the writer-identity fields must deserialize as
    // operator-owned, with no schema-version step.
    #[test]
    fn a_row_without_writer_identity_deserializes_as_operator_owned() {
        let old_row = serde_json::json!({
            "slug": "m31",
            "display_name": "M 31",
            "coord": { "ra_hours": 0.7123, "dec_degrees": 41.2688 },
            "priority": 0,
            "active": true,
            "created_at": "2026-07-22T00:00:00Z",
            "updated_at": "2026-07-22T00:00:00Z"
        });
        let target: Target = serde_json::from_value(old_row).unwrap();
        assert_eq!(target.created_by, OPERATOR_WRITER);
        assert_eq!(target.updated_by, OPERATOR_WRITER);
    }

    // Likewise a row stored without `position_angle_degrees` must
    // deserialize as `None` (inherit the train default), with no
    // schema-version step.
    #[test]
    fn a_row_without_position_angle_deserializes_as_inheriting() {
        let old_row = serde_json::json!({
            "slug": "m31",
            "display_name": "M 31",
            "coord": { "ra_hours": 0.7123, "dec_degrees": 41.2688 },
            "priority": 0,
            "active": true,
            "created_at": "2026-07-22T00:00:00Z",
            "updated_at": "2026-07-22T00:00:00Z"
        });
        let target: Target = serde_json::from_value(old_row).unwrap();
        assert_eq!(target.position_angle_degrees, None);
    }

    // A row without a `mosaic` key reads as a single frame, with no
    // schema-version step.
    #[test]
    fn a_row_without_a_mosaic_deserializes_as_a_single_frame() {
        let old_row = serde_json::json!({
            "slug": "m31",
            "display_name": "M 31",
            "coord": { "ra_hours": 0.7123, "dec_degrees": 41.2688 },
            "active": true,
            "created_at": "2026-07-22T00:00:00Z",
            "updated_at": "2026-07-22T00:00:00Z"
        });
        let target: Target = serde_json::from_value(old_row).unwrap();
        assert_eq!(target.mosaic, None);
    }

    // A block without `numbers` and `anchor` reads with its cells numbered
    // in order and no anchor panel, and is written back without them.
    #[test]
    fn a_mosaic_block_round_trips_on_its_target() {
        let row = serde_json::json!({
            "slug": "m31",
            "display_name": "M 31",
            "coord": { "ra_hours": 0.7123, "dec_degrees": 41.2688 },
            "mosaic": { "train_id": "main", "columns": 1, "rows": 2, "overlap_percent": 15 },
            "active": true,
            "created_at": "2026-07-22T00:00:00Z",
            "updated_at": "2026-07-22T00:00:00Z"
        });
        let target: Target = serde_json::from_value(row.clone()).unwrap();
        assert_eq!(
            target.mosaic,
            Some(Mosaic {
                train_id: "main".to_string(),
                columns: 1,
                rows: 2,
                overlap_percent: 15,
                numbers: None,
                anchor: None,
            })
        );
        let written = serde_json::to_value(&target).unwrap();
        assert_eq!(written["mosaic"], row["mosaic"]);
    }

    #[test]
    fn a_panel_slug_is_its_targets_slug_marker_and_number() {
        let target = TargetSlug::new("andromeda-m31").unwrap();
        assert_eq!(target.panel(1).as_str(), "andromeda-m31--p1");
        assert_eq!(target.panel(12).as_str(), "andromeda-m31--p12");
    }

    #[test]
    fn a_panel_slug_splits_back_into_its_target_and_number() {
        let target = TargetSlug::new("andromeda-m31").unwrap();
        for number in [1_u16, 9, 64] {
            assert_eq!(
                target.panel(number).as_panel(),
                Some((target.clone(), number))
            );
        }
        let hyphenated = TargetSlug::new("ngc-2264---cone").unwrap();
        let panel = hyphenated.panel(3);
        assert_eq!(panel.as_panel(), Some((hyphenated, 3)));
    }

    #[test]
    fn a_slug_that_is_not_a_panel_splits_into_nothing() {
        for slug in [
            "andromeda-m31",
            "m31--p",
            "m31--px",
            "m31--p0",
            "m31--p01",
            "m31-p1",
            "--p1",
            "m31--p1-2",
            "m31--p99999",
        ] {
            assert_eq!(TargetSlug::new(slug).unwrap().as_panel(), None, "{slug}");
        }
    }

    #[test]
    fn the_panel_shape_is_any_slug_ending_in_the_marker_and_digits() {
        for slug in ["m31--p1", "m31--p01", "m31--p0", "--p1", "a--p--p7"] {
            assert!(TargetSlug::new(slug).unwrap().is_panel_shaped(), "{slug}");
        }
        for slug in ["m31", "m31--p", "m31--p1-2", "m31-p1", "m31--px1"] {
            assert!(!TargetSlug::new(slug).unwrap().is_panel_shaped(), "{slug}");
        }
    }

    /// A display name can derive a panel's shape; the slug keeps the shape
    /// so that slug allocation can see it and suffix it.
    #[test]
    fn a_display_name_can_derive_the_panel_shape() {
        let slug = TargetSlug::from_display_name("M31--p1").unwrap();
        assert_eq!(slug.as_str(), "m31--p1");
        assert!(slug.is_panel_shaped());
    }

    // A stored row may carry a `priority` key, which no field holds: it is
    // ignored on read and gone from the row's next write.
    #[test]
    fn a_row_with_a_priority_key_deserializes_and_writes_without_it() {
        let old_row = serde_json::json!({
            "slug": "m31",
            "display_name": "M 31",
            "coord": { "ra_hours": 0.7123, "dec_degrees": 41.2688 },
            "priority": 3,
            "active": true,
            "created_at": "2026-07-22T00:00:00Z",
            "updated_at": "2026-07-22T00:00:00Z"
        });
        let target: Target = serde_json::from_value(old_row).unwrap();
        let written = serde_json::to_value(&target).unwrap();
        assert_eq!(written.get("priority"), None, "{written}");
    }
}
