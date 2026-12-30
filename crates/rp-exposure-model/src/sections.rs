//! The publication's sky sections: a filter's sky, and the dark levels
//! (docs/crates/rp-exposure-model.md § The document).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::model::ModeKey;
use crate::units::{AirmassTerm, ElectronsPerSecond, Extinction, MoonlightScale};

/// What the sky model holds of one filter of one camera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FilterSky {
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    /// The filter's name; `null` for a train without a filter wheel.
    #[serde(default)]
    pub filter: Option<String>,
    /// The electrons a second one unbinned pixel collects for each
    /// nanoLambert of moonlit sky; `null` when too few moonlit frames fix
    /// it, and the sky is then known with the Moon down only.
    #[serde(default)]
    pub scale_e_per_s_per_nl: Option<MoonlightScale>,
    /// How much the air dims the Moon and scatters of its light.
    pub extinction_mag_per_airmass: Extinction,
    /// How fast the dark sky brightens toward the horizon.
    pub airmass_term: AirmassTerm,
    /// The frames of the filter the fit used.
    pub frames: u32,
    /// Those of them with the Moon above the horizon.
    pub moonlit_frames: u32,
    /// When the fit was made, RFC 3339.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub fitted_at: Timestamp,
}

/// The dark level a filter and mode has over the targets measured: the
/// median of theirs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TypicalDarkLevel {
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    /// The filter's name; `null` for a train without a filter wheel.
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    /// Per output pixel at the mode's binning, at airmass 1.
    pub rate_e_per_s: ElectronsPerSecond,
    /// How many targets it is the median of.
    pub targets: u32,
}

/// The dark level of one target in one filter and mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetDarkLevel {
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    /// The slug the target's frames carry, a mosaic panel's own for a
    /// panel.
    pub target: String,
    /// The filter's name; `null` for a train without a filter wheel.
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    /// Per output pixel at the mode's binning, at airmass 1.
    pub rate_e_per_s: ElectronsPerSecond,
    /// The frames of the target the fit used.
    pub frames: u32,
}

/// How bright the brightest region of one target is, in one filter and
/// mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TargetHighlight {
    /// The camera's ASCOM `UniqueID`.
    pub unique_id: String,
    /// The slug the target's frames carry, a mosaic panel's own for a
    /// panel.
    pub target: String,
    /// The filter's name; `null` for a train without a filter wheel.
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(flatten)]
    pub mode: ModeKey,
    /// What one output pixel at the mode's binning collects of the region,
    /// over the sky around it.
    pub peak_e_per_s: ElectronsPerSecond,
    #[serde(flatten)]
    pub basis: HighlightBasis,
}

/// What a highlight rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "basis", rename_all = "snake_case")]
pub enum HighlightBasis {
    /// The target's own frames.
    Measured {
        /// How many of them.
        frames: u32,
        /// Whether the target clipped in every one, so that it is at least
        /// this bright.
        at_least: bool,
    },
    /// A cautious estimate from the target's catalogue magnitude and size.
    Catalogue,
}

/// A dark level as a reader looks it up, and what it rests on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DarkLevel {
    pub rate: ElectronsPerSecond,
    pub basis: DarkLevelBasis,
}

/// A dark level as a frame's mode takes it, and the mode it was measured
/// in when it is another.
#[derive(Debug, Clone, PartialEq)]
pub struct NearestDarkLevel {
    pub level: DarkLevel,
    pub measured_in: Option<ModeKey>,
}

/// What a dark level rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DarkLevelBasis {
    /// The target's own, from this many of its frames.
    Target { frames: u32 },
    /// The filter's and mode's typical one, over this many targets.
    Typical { targets: u32 },
}
