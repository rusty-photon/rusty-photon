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

//! `rp-frame-grading`: what each light frame of a night measures against
//! the frames taken with it (docs/crates/rp-frame-grading.md).
//!
//! [`grade`] takes the [`Frame`]s of a train and answers a [`Grade`] for
//! each frame of the nights asked for: its transparency by the guide
//! stars' flux, its HFR against the frames around it, its star count
//! against the best night of its kind, its background against the darker
//! frames around it, and what it is worth in a stack. It gives no verdict:
//! `rp` judges the figures against each target's thresholds.
//!
//! The crate does no I/O and keeps no clock.

mod background;
mod frame;
mod grade;
mod settings;
mod sharpness;
mod stars;
mod stats;
mod transparency;

pub use background::{rises as background_rises, BackgroundSample, LEAST_BACKGROUND_ADU};
pub use frame::{Frame, GuideFlux, Solution};
pub use grade::{grade, Grade, Graded};
pub use settings::{Extinction, FieldStep, SettingError, Settings};
pub use transparency::NoTransparency;
