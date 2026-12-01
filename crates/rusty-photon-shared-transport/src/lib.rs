#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
//! Refcounted multi-client lifecycle scaffolding for duplex transports.
//!
//! Every serial, UDP and TCP Alpaca driver in this workspace talks to
//! its device through this crate. It opens the conduit, shares it between the
//! driver's ASCOM devices and its poll task, puts one exchange on the wire
//! at a time, keeps the device stopped while no client is attached, and
//! recovers a link that drops. What a driver supplies, and why each part
//! is as it is, is in
//! [the crate's design doc](../../../docs/crates/rusty-photon-shared-transport.md).
//!
//! # The shape
//!
//! ```text
//! Service Manager  ───►  Arc<SharedTransport<C>>
//!                              │  acquire()
//!                              ▼
//!                          Session<C>  ──► request(cmd) → C::Response
//!                              │  close().await   ◄── primary teardown
//!                              │  Drop            ◄── detached fallback
//! ```
//!
//! [`SharedTransport`] holds the refcount, the slot, and the open-state
//! lock. [`Session`] is the handle a service hands to its ASCOM device
//! types; one device = one session. A caller that has to date a value
//! the device latched uses [`Session::request_timed`], which also
//! returns when the exchange crossed the host's side of the wire
//! ([`WireTiming`]).
//!
//! A caller stores what its request brought back after its turn on the
//! wire ends, so stores can land out of wire order — a poll's after a
//! write's. A cache that more than one task writes keeps each value with
//! the instant it was read and refuses an older one: [`Stamped`], and
//! under it [`ReadStamp`].
//!
//! There are two lifecycles. In `LazyAcquire` the conduit follows the
//! clients: the first `acquire` opens it and runs the handshake, the
//! last release closes it. In `ServiceLifetime` — what a driver gets
//! by calling [`SharedTransport::start`], which its `ServerBuilder`
//! does before binding — the conduit is opened and handshaken with no
//! sessions at all and stays open until
//! [`shutdown`](SharedTransport::shutdown); an `acquire` is then a
//! refcount bump and a release runs only the last-disconnect hook.
//!
//! A `while_open` task (e.g. a poll loop) can be configured via
//! [`Hooks`] — its lifetime tracks the transport's, not any individual
//! session's, which is why it keeps running across a client
//! disconnect in `ServiceLifetime`.
//!
//! Codec authors implement [`Codec`] to translate between protocol
//! commands and on-wire frames. Splitting the byte stream into frames —
//! reading until a terminator on serial, taking one datagram on UDP — is
//! the [`FrameTransport`] implementation's job; *emitting* any in-frame
//! terminator the protocol carries on the wire (e.g. `\r` for
//! Sky-Watcher, `}` for qhy-focuser's JSON) is the codec's
//! responsibility in [`Codec::encode`].
//! A codec whose device answers some command other than with one frame
//! declares that reply's shape in [`Codec::reply`] ([`ReplySpec`]), and
//! the transport reads that shape instead.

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

pub mod codec;
pub mod connection;
pub mod error;
pub mod read_stamp;
pub mod reply;
pub mod session;
pub mod shared;
pub mod transport;

pub use codec::Codec;
pub use connection::{Connection, WireTiming};
pub use error::{SessionError, TransportError};
pub use read_stamp::{ReadStamp, Stamped};
pub use reply::{Reply, ReplyShape, ReplySpec, Silence};
pub use session::{Hooks, Session, StateAssertion, WhileOpen};
pub use shared::SharedTransport;
pub use transport::{
    open_serial_port, open_tcp_stream, FrameTransport, SerialFrameTransport, TransportFactory,
    UdpFrameTransport,
};

/// Pinned, heap-allocated, Send-able future used by [`Hooks`] closures.
///
/// Equivalent to `futures::future::BoxFuture`, redefined here so the crate
/// has no `futures` dependency.
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
