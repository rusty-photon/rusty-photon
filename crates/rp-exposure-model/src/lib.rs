#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![deny(unsafe_code)]
// Curated test-scope allow list — documented in the root Cargo.toml [workspace.lints] block.
#![cfg_attr(
    test,
    allow(
        clippy::needless_pass_by_ref_mut,
        clippy::needless_pass_by_value,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        clippy::used_underscore_binding,
        clippy::significant_drop_tightening,
        clippy::significant_drop_in_scrutinee,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::cast_possible_wrap,
        clippy::suboptimal_flops,
        clippy::too_many_lines,
        clippy::option_if_let_else,
        clippy::match_same_arms,
        clippy::float_cmp,
        clippy::similar_names,
        clippy::struct_excessive_bools,
    )
)]

//! `rp-exposure-model`: what a frame collects, as the exposure-model
//! provider publishes it and `rp` stores it
//! (docs/crates/rp-exposure-model.md).
//!
//! [`ExposureModel`] is the whole publication, one section per kind of
//! parameter: [`CameraMode`] is one camera at one readout mode, gain,
//! offset and binning, [`FilterSky`] the sky model of one filter, and
//! [`TargetDarkLevel`] and [`TypicalDarkLevel`] the dark sky it stands on.
//! The figures are in units each valid by construction, so a document that
//! parses holds no negative noise and no zero gain.
//!
//! [`SkyGeometry`] places a target and the Moon at a time, and
//! [`FilterSky::rate`] says what a pixel collects of the sky there.

mod model;
mod sections;
mod sky;
mod units;

pub use model::{CameraMode, ExposureModel, ModeKey, ModelError};
pub use sections::{DarkLevel, DarkLevelBasis, FilterSky, TargetDarkLevel, TypicalDarkLevel};
pub use sky::{MoonAbove, SkyError, SkyGeometry, SkyRate};
pub use units::{
    Adu, Airmass, AirmassTerm, Electrons, ElectronsPerAdu, ElectronsPerSecond, Extinction,
    MoonlightScale, NanoLamberts, UnitError,
};
