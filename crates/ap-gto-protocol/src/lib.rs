#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![deny(unsafe_code)]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::indexing_slicing
    )
)]
//! The command language of Astro-Physics' GTO servo controllers, as a pure
//! library for `ap-mount`.
//!
//! - [`Command`]: the typed command set, an enum of class enums, so no
//!   constructor can make an invalid frame and no raw text reaches the wire.
//!   Each command encodes to its exact bytes ([`Command::encode`]) and parses
//!   back from them ([`Command::from_wire`]).
//! - The classification the service's gates read in place of command text:
//!   [`Command::class`], [`Command::park_effect`],
//!   [`Command::is_stop_class_on`], [`Command::reply_shape`].
//! - [`Command::decode_reply`]: each reply decoded in the context of the
//!   command that asked, positions and times held as exact integers in
//!   each [`Precision`] the wire uses.
//! - The wire newtypes and their named conversions (longitude west-positive,
//!   the UTC offset negated, the pier side as a pointing state, a pulse that
//!   cannot be zero), [`StatusString`], [`ControllerVersion`] and the
//!   [`SupportedController`] gate, [`FeatureMask`], and
//!   [`is_power_up_signature`].
//! - Behind the `fixtures` feature, [`fixtures`]: the controller's replies,
//!   captured and documented, which the crate's tests decode and the
//!   service's simulator answers with.
//!
//! No I/O, no time, no ASCOM types. See
//! [`docs/crates/ap-gto-protocol.md`](../../../docs/crates/ap-gto-protocol.md)
//! and [`docs/references/astro-physics-gto-command-set.md`](../../../docs/references/astro-physics-gto-command-set.md),
//! whose source keys ([CMD], [CP4M], [PIER], [V2M], [FW], G7a) the comments
//! here use.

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

pub mod command;
pub mod error;
pub mod features;
#[cfg(feature = "fixtures")]
pub mod fixtures;
pub mod reply;
pub mod sexagesimal;
pub mod shape;
pub mod signature;
pub mod status;
pub mod units;
pub mod version;

pub use command::{
    Command, CommandClass, KeepAlive, Link, Motion, ParkEffect, ParkState, Pulse, Read, Setting,
    Stop, Sync, Target, Tracking,
};
pub use error::{DecodeError, DecodeErrorKind, EscapedBytes, FromWireError, RangeError};
pub use features::FeatureMask;
pub use reply::{Reading, Reply, SetReply, SlewReply, SyncReply};
pub use sexagesimal::Precision;
pub use shape::{Received, ReplyShape, Silence};
pub use signature::is_power_up_signature;
pub use status::StatusString;
pub use units::{
    Altitude, Azimuth, CalendarDate, ClockTime, DateReading, Declination, GuideDirection,
    HourAngle, Latitude, LocalTime, Longitude, NetworkPort, PemPlayback, PhysicalSide, PierSide,
    PointingState, PulseDuration, RightAscension, SiderealTime, SiteLatitude, SiteLongitude,
    UtcOffset,
};
pub use version::{ChipLetter, ControllerVersion, Generation, SupportedController, Unsupported};
