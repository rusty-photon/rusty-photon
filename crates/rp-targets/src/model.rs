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

/// What a target is to gather through one filter: an integration, or
/// frames of one exposure ([`GoalQuota`]).
///
/// The filter, the binning, the camera settings the goal names and, for
/// frames, the exposure are the quota key from the filename scheme —
/// frame type is always `Light` for goals. A setting the goal leaves
/// unset matches a frame taken at any value of it (see
/// [`AcquisitionGoal::overlaps`]).
///
/// The JSON is flat: the form's two fields stand beside the others, and
/// one that carries fields of both forms, of neither, or half of one fails
/// to deserialize, naming the field ([`GoalFormError`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "GoalJson", into = "GoalJson")]
pub struct AcquisitionGoal {
    /// Filter name, e.g. `"Ha"`, `"L"`, `"R"`.
    pub filter: String,
    /// Frame binning ([`rp_vocabulary::Binning`], serialized as its
    /// canonical `"1x1"` string).
    pub binning: Binning,
    /// What the goal asks for, and so the form it takes.
    pub quota: GoalQuota,
    /// The camera's readout mode, by its name in the camera's
    /// `ReadoutModes` (`"High Gain Mode 16BIT"`). A row written without
    /// it reads as unset, with no schema-version step, and an unset one
    /// is omitted on the wire.
    pub readout_mode: Option<String>,
    /// The camera's `Gain`, as its driver takes it.
    pub gain: Option<i32>,
    /// The camera's `Offset`, as its driver takes it.
    pub offset: Option<i32>,
}

/// The two forms of a goal (rp.md § Goal forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalQuota {
    /// A fixed goal: a number of good frames of one exposure.
    Frames {
        /// Per-frame exposure length.
        exposure_duration: Duration,
        /// Number of good frames desired.
        desired_count: u32,
    },
    /// A time goal: an integration, in subs of any length.
    Integration {
        /// The summed exposure of good frames desired.
        integration: Duration,
        /// The sub length the planner takes while nothing tells it a
        /// better one.
        fallback_sub: Duration,
    },
}

impl GoalQuota {
    /// The form the given fields make: exactly the two of one form.
    ///
    /// # Errors
    ///
    /// Returns [`GoalFormError`] for fields of both forms, half a form's,
    /// or none, naming the field at fault. A goal that carries a field of
    /// a time goal is read as one.
    pub const fn from_fields(
        exposure_duration: Option<Duration>,
        desired_count: Option<u32>,
        integration: Option<Duration>,
        fallback_sub: Option<Duration>,
    ) -> Result<Self, GoalFormError> {
        match (integration, fallback_sub, exposure_duration, desired_count) {
            (Some(integration), Some(fallback_sub), None, None) => Ok(Self::Integration {
                integration,
                fallback_sub,
            }),
            (None, None, Some(exposure_duration), Some(desired_count)) => Ok(Self::Frames {
                exposure_duration,
                desired_count,
            }),
            (None, None, None, None) => Err(GoalFormError::AsksForNothing),
            (None, None, Some(_), None) => Err(GoalFormError::Missing {
                field: "desired_count",
                beside: "exposure_duration",
            }),
            (None, None, None, Some(_)) => Err(GoalFormError::Missing {
                field: "exposure_duration",
                beside: "desired_count",
            }),
            (_, _, Some(_), _) => Err(GoalFormError::BothForms {
                field: "exposure_duration",
            }),
            (_, _, None, Some(_)) => Err(GoalFormError::BothForms {
                field: "desired_count",
            }),
            (Some(_), None, None, None) => Err(GoalFormError::Missing {
                field: "fallback_sub",
                beside: "integration",
            }),
            (None, Some(_), None, None) => Err(GoalFormError::Missing {
                field: "integration",
                beside: "fallback_sub",
            }),
        }
    }
}

/// Why a goal's fields make neither of its two forms
/// ([`GoalQuota::from_fields`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GoalFormError {
    /// One field of a form without the other.
    #[error("a goal with {beside} takes {field} too")]
    Missing {
        /// The field left out.
        field: &'static str,
        /// The field of the same form the goal carries.
        beside: &'static str,
    },
    /// A fixed goal's field beside a time goal's.
    #[error(
        "a goal with integration or fallback_sub takes no {field}: it asks for an integration, \
         not for frames of one exposure"
    )]
    BothForms {
        /// The fixed goal's field.
        field: &'static str,
    },
    /// No field of either form.
    #[error(
        "a goal asks for an integration (integration and fallback_sub) or for frames of one \
         exposure (exposure_duration and desired_count)"
    )]
    AsksForNothing,
}

impl GoalFormError {
    /// The field at fault, as a goal's JSON names it.
    #[must_use]
    pub const fn field(&self) -> &'static str {
        match self {
            Self::Missing { field, .. } | Self::BothForms { field } => field,
            Self::AsksForNothing => "integration",
        }
    }
}

/// A goal's JSON: both forms' fields flat, each left out when the goal
/// does not carry it.
#[derive(Serialize, Deserialize)]
struct GoalJson {
    filter: String,
    binning: Binning,
    #[serde(
        default,
        with = "humantime_serde::option",
        skip_serializing_if = "Option::is_none"
    )]
    exposure_duration: Option<Duration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    desired_count: Option<u32>,
    #[serde(
        default,
        with = "humantime_serde::option",
        skip_serializing_if = "Option::is_none"
    )]
    integration: Option<Duration>,
    #[serde(
        default,
        with = "humantime_serde::option",
        skip_serializing_if = "Option::is_none"
    )]
    fallback_sub: Option<Duration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    readout_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gain: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offset: Option<i32>,
}

impl TryFrom<GoalJson> for AcquisitionGoal {
    type Error = GoalFormError;

    fn try_from(json: GoalJson) -> Result<Self, Self::Error> {
        Ok(Self {
            filter: json.filter,
            binning: json.binning,
            quota: GoalQuota::from_fields(
                json.exposure_duration,
                json.desired_count,
                json.integration,
                json.fallback_sub,
            )?,
            readout_mode: json.readout_mode,
            gain: json.gain,
            offset: json.offset,
        })
    }
}

impl From<AcquisitionGoal> for GoalJson {
    fn from(goal: AcquisitionGoal) -> Self {
        let (exposure_duration, desired_count, integration, fallback_sub) = match goal.quota {
            GoalQuota::Frames {
                exposure_duration,
                desired_count,
            } => (Some(exposure_duration), Some(desired_count), None, None),
            GoalQuota::Integration {
                integration,
                fallback_sub,
            } => (None, None, Some(integration), Some(fallback_sub)),
        };
        Self {
            filter: goal.filter,
            binning: goal.binning,
            exposure_duration,
            desired_count,
            integration,
            fallback_sub,
            readout_mode: goal.readout_mode,
            gain: goal.gain,
            offset: goal.offset,
        }
    }
}

impl AcquisitionGoal {
    /// Whether the two goals contend for the same frames (rp.md § Goal
    /// forms, "Which goals may stand together").
    ///
    /// They share the filter and the binning, and each camera setting is
    /// the same in both or unset in at least one. Beyond that, two fixed
    /// goals overlap at the same exposure, two time goals always, and a
    /// time goal overlaps a fixed one of its `fallback_sub`: the frames
    /// taken at that sub count for the fixed goal alone, so the time goal
    /// could never progress. Readout modes compare in their [filename
    /// form](readout_mode_filename_form), the form a frame's name carries
    /// them in.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.takes_frames_like(other)
            && match (self.quota, other.quota) {
                (
                    GoalQuota::Frames {
                        exposure_duration: a,
                        ..
                    },
                    GoalQuota::Frames {
                        exposure_duration: b,
                        ..
                    }
                    | GoalQuota::Integration {
                        fallback_sub: b, ..
                    },
                )
                | (
                    GoalQuota::Integration {
                        fallback_sub: a, ..
                    },
                    GoalQuota::Frames {
                        exposure_duration: b,
                        ..
                    },
                ) => a == b,
                (GoalQuota::Integration { .. }, GoalQuota::Integration { .. }) => true,
            }
    }

    /// Whether some frame has the filter, binning and camera settings of
    /// both goals, whatever its exposure.
    #[must_use]
    pub fn takes_frames_like(&self, other: &Self) -> bool {
        fn compatible<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
        }
        self.filter == other.filter
            && self.binning == other.binning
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

    /// The field of the goal's form that asks for nothing, when one is
    /// zero.
    const fn zero_field(&self) -> Option<&'static str> {
        match self.quota {
            GoalQuota::Frames {
                desired_count: 0, ..
            } => Some("desired_count"),
            GoalQuota::Frames {
                exposure_duration, ..
            } if exposure_duration.is_zero() => Some("exposure_duration"),
            GoalQuota::Integration { integration, .. } if integration.is_zero() => {
                Some("integration")
            }
            GoalQuota::Integration { fallback_sub, .. } if fallback_sub.is_zero() => {
                Some("fallback_sub")
            }
            GoalQuota::Frames { .. } | GoalQuota::Integration { .. } => None,
        }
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
/// back to the rp-config global default, and past it the four that hold a
/// frame against others of its kind take a default of rp's own
/// (`docs/services/rp.md` § Progress derivation).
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
    /// Minimum transparency, the share of a clear sky's starlight that
    /// reached the frame, for a frame to grade "good".
    #[serde(default)]
    pub min_transparency: Option<f64>,
    /// Maximum background, over that of the darker frames around the
    /// frame, for it to grade "good".
    #[serde(default)]
    pub max_background_rise: Option<f64>,
    /// Maximum half-flux radius, over the median of the frames around the
    /// frame, for it to grade "good".
    #[serde(default)]
    pub max_hfr_ratio: Option<f64>,
    /// Minimum star count, over the clear count of the frame's kind, for
    /// it to grade "good".
    #[serde(default)]
    pub min_star_count_ratio: Option<f64>,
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
/// have a zero in either field of its form, and a goal's
/// readout mode must have a [filename form](readout_mode_filename_form).
///
/// # Errors
///
/// Returns [`TargetStoreError::InvalidGoals`] naming the offending goal.
pub fn validate_goals(goals: &[AcquisitionGoal]) -> Result<(), TargetStoreError> {
    for goal in goals {
        if let Some(field) = goal.zero_field() {
            return Err(TargetStoreError::InvalidGoals {
                reason: format!(
                    "goal for filter {:?} at {} has a zero {field}",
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
                    reason: overlap_reason(a, b),
                });
            }
        }
    }

    Ok(())
}

/// Why two overlapping goals are refused, by the forms they take.
fn overlap_reason(a: &AcquisitionGoal, b: &AcquisitionGoal) -> String {
    let what = match (a.quota, b.quota) {
        (
            GoalQuota::Frames {
                exposure_duration, ..
            },
            GoalQuota::Frames { .. },
        ) => format!("exposure_duration {exposure_duration:?} appears twice"),
        (GoalQuota::Integration { .. }, GoalQuota::Integration { .. }) => {
            "two goals ask for an integration".to_string()
        }
        (GoalQuota::Integration { fallback_sub, .. }, GoalQuota::Frames { .. })
        | (GoalQuota::Frames { .. }, GoalQuota::Integration { fallback_sub, .. }) => format!(
            "the fallback_sub {fallback_sub:?} of one goal is the exposure_duration of another, \
             whose frames count for that one alone"
        ),
    };
    format!(
        "overlapping goals: filter {:?}, binning {}: {what}, and no readout mode, gain or offset \
         tells their frames apart",
        a.filter, a.binning
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row stored without the ratios' thresholds reads as leaving them
    /// unset.
    #[test]
    fn grading_thresholds_round_trip_and_one_left_out_reads_as_unset() {
        let stored = serde_json::json!({ "max_hfr_pixels": 3.0 });
        let read: GradingThresholds = serde_json::from_value(stored).unwrap();
        assert_eq!(
            read,
            GradingThresholds {
                max_hfr_pixels: Some(3.0),
                ..GradingThresholds::default()
            }
        );
        let set = GradingThresholds {
            min_transparency: Some(0.8),
            max_background_rise: Some(1000.0),
            max_hfr_ratio: Some(1.5),
            min_star_count_ratio: Some(0.0),
            ..read
        };
        let written = serde_json::to_string(&set).unwrap();
        assert_eq!(
            serde_json::from_str::<GradingThresholds>(&written).unwrap(),
            set
        );
    }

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
            quota: GoalQuota::Frames {
                exposure_duration: Duration::from_secs(secs),
                desired_count,
            },
            readout_mode: None,
            gain: None,
            offset: None,
        }
    }

    /// A time goal of `hours` in subs of `sub_secs`.
    fn time_goal(filter: &str, hours: u64, sub_secs: u64) -> AcquisitionGoal {
        AcquisitionGoal {
            quota: GoalQuota::Integration {
                integration: Duration::from_hours(hours),
                fallback_sub: Duration::from_secs(sub_secs),
            },
            ..goal(filter, 1, 1, 1, 1)
        }
    }

    /// The message a goal's JSON fails to deserialize with.
    fn goal_json_error(json: serde_json::Value) -> String {
        serde_json::from_value::<AcquisitionGoal>(json)
            .unwrap_err()
            .to_string()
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

    /// A fixed goal's JSON is the store's shape key for key, so a row
    /// stored before time goals reads unchanged and is written back alike.
    #[test]
    fn a_fixed_goals_json_is_the_stored_shape_key_for_key() {
        let stored = r#"{"filter":"L","binning":"1x1","exposure_duration":"2m","desired_count":60,"readout_mode":"High Gain Mode 16BIT","gain":56,"offset":30}"#;
        let parsed: AcquisitionGoal = serde_json::from_str(stored).unwrap();
        assert_eq!(
            parsed.quota,
            GoalQuota::Frames {
                exposure_duration: Duration::from_mins(2),
                desired_count: 60
            }
        );
        assert_eq!(serde_json::to_string(&parsed).unwrap(), stored);
    }

    #[test]
    fn a_time_goal_round_trips_its_integration_and_fallback_sub() {
        let wire = serde_json::json!({
            "filter": "L",
            "binning": "1x1",
            "integration": "6h 51m",
            "fallback_sub": "2m"
        });
        let parsed: AcquisitionGoal = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(
            parsed.quota,
            GoalQuota::Integration {
                integration: Duration::from_mins(411),
                fallback_sub: Duration::from_mins(2)
            }
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), wire);
    }

    #[test]
    fn a_goal_with_fields_of_both_forms_fails_naming_the_fixed_goals() {
        let err = goal_json_error(serde_json::json!({
            "filter": "L", "binning": "1x1", "integration": "2h", "fallback_sub": "2m",
            "desired_count": 5
        }));
        assert!(err.contains("takes no desired_count"), "{err}");
        let err = goal_json_error(serde_json::json!({
            "filter": "L", "binning": "1x1", "integration": "2h", "exposure_duration": "2m",
            "desired_count": 5
        }));
        assert!(err.contains("takes no exposure_duration"), "{err}");
    }

    #[test]
    fn a_goal_with_half_a_form_fails_naming_the_other_half() {
        for (present, value, missing) in [
            ("integration", serde_json::json!("2h"), "fallback_sub"),
            ("fallback_sub", serde_json::json!("2m"), "integration"),
            (
                "exposure_duration",
                serde_json::json!("2m"),
                "desired_count",
            ),
            ("desired_count", serde_json::json!(5), "exposure_duration"),
        ] {
            let mut json = serde_json::json!({ "filter": "L", "binning": "1x1" });
            json[present] = value;
            let err = goal_json_error(json);
            assert!(err.contains(&format!("takes {missing} too")), "{err}");
        }
    }

    #[test]
    fn a_goal_of_neither_form_fails_naming_both() {
        let err = goal_json_error(serde_json::json!({ "filter": "L", "binning": "1x1" }));
        assert!(
            err.contains("integration") && err.contains("desired_count"),
            "{err}"
        );
    }

    #[test]
    fn two_time_goals_of_the_same_frames_overlap_whatever_their_subs() {
        let err = validate_goals(&[time_goal("L", 2, 120), time_goal("L", 1, 300)]).unwrap_err();
        assert!(err.to_string().contains("overlapping goals"), "{err}");
    }

    #[test]
    fn two_time_goals_apart_in_a_camera_setting_stand_together() {
        let at_gain = |gain| AcquisitionGoal {
            gain: Some(gain),
            ..time_goal("L", 2, 120)
        };
        validate_goals(&[at_gain(0), at_gain(56)]).unwrap();
    }

    #[test]
    fn a_time_goal_and_a_fixed_goal_of_another_exposure_stand_together() {
        validate_goals(&[time_goal("L", 2, 120), goal("L", 1, 1, 10, 40)]).unwrap();
    }

    #[test]
    fn a_time_goal_whose_fallback_sub_a_fixed_goal_takes_overlaps_it() {
        for goals in [
            [time_goal("L", 2, 120), goal("L", 1, 1, 120, 40)],
            [goal("L", 1, 1, 120, 40), time_goal("L", 2, 120)],
        ] {
            let err = validate_goals(&goals).unwrap_err();
            assert!(err.to_string().contains("fallback_sub"), "{err}");
        }
    }

    #[test]
    fn a_time_goal_with_a_zero_field_is_refused_naming_it() {
        let err = validate_goals(&[time_goal("L", 0, 120)]).unwrap_err();
        assert!(err.to_string().contains("zero integration"), "{err}");
        let err = validate_goals(&[time_goal("L", 2, 0)]).unwrap_err();
        assert!(err.to_string().contains("zero fallback_sub"), "{err}");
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
