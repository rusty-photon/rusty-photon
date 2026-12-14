//! The [`Codec`] trait: translation between protocol commands and on-wire frames.
//!
//! A [`Codec`] is the per-service plug that tells [`SharedTransport`] how
//! to turn a typed command into bytes and back. Codecs operate on whole
//! frames — framing (terminator-based for serial, datagram-based for
//! UDP) is the responsibility of the [`crate::FrameTransport`]
//! implementation, not the codec.
//!
//! [`SharedTransport`]: crate::SharedTransport
//!
//! # Stale-frame skipping
//!
//! Some protocols emit unsolicited frames between request/response pairs
//! — `qhy-focuser` is the motivating example: while a focuser move is in
//! progress, the controller pushes position updates that arrive in
//! between foreground commands. A naive read-one-frame-after-write would
//! either misattribute the position update as the response or hang
//! waiting for a frame that already came and went.
//!
//! [`Codec::matches`] is the predicate that lets the connection layer
//! recognise the right response, and [`Codec::max_skip`] bounds how many
//! unsolicited frames the connection will tolerate before giving up.
//! Both have defaults that match the common "every request gets exactly
//! one matching response" case. [`Codec::skip_undecodable`] extends the
//! skip to a frame that fails to decode, for the commands a codec names;
//! by default such a frame is the device's answer and ends the request.

use crate::reply::{Reply, ReplySpec};

/// Translation between typed commands/responses and on-wire frames.
///
/// `Clone` is required because [`crate::SharedTransport`] stamps a fresh
/// codec copy onto every new [`crate::Connection`] (one per open: a
/// lazy 0→1 `acquire`, a cold `start`, each reconnect attempt). Codecs
/// are typically zero-sized types or hold only small `Copy`-able config,
/// so the bound is cheap to satisfy.
pub trait Codec: Send + Sync + Clone + 'static {
    /// The typed command the service-level API speaks in
    /// (e.g. `QhyCommand::GetPosition`, `PpbaCommand::SetPower { .. }`).
    ///
    /// `'static` because an exchange runs on its own task, so that it
    /// finishes even when its caller stops waiting — see
    /// [`crate::Connection::request_timed`].
    type Command: Send + Sync + 'static;

    /// The typed response the service-level API receives. `'static` for
    /// the same reason as [`Self::Command`].
    type Response: Send + 'static;

    /// Codec-level error type for parse / deserialise / validate failures.
    ///
    /// Must be `Error + Send + Sync + 'static` so it can ride inside
    /// [`crate::SessionError::Codec`] and cross task boundaries.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Encode `cmd` into one whole frame's worth of bytes.
    ///
    /// The returned slice is written **verbatim** by the
    /// [`crate::FrameTransport`] — it does not insert, strip, or rewrite
    /// any bytes. The codec is therefore responsible for emitting every
    /// byte the protocol carries on the wire, including a framing
    /// terminator if the chosen transport expects one:
    ///
    /// * For [`crate::SerialFrameTransport`] (terminator-delimited),
    ///   `encode` **must** emit the configured terminator byte
    ///   (e.g. `\r`, `\n`, `}`) at the end of every frame; otherwise
    ///   the peer never sees a complete frame.
    /// * For [`crate::UdpFrameTransport`] (datagram-bounded), no
    ///   terminator is needed — each `send_frame` is one datagram.
    fn encode(&self, cmd: &Self::Command) -> Vec<u8>;

    /// Decode one whole response frame's bytes into a typed response.
    ///
    /// `bytes` is exactly what [`crate::FrameTransport::recv_frame`]
    /// returned — including any in-frame terminator the protocol carries
    /// — or, through the default [`Self::decode_reply`], what a reply of
    /// another shape read.
    ///
    /// # Errors
    ///
    /// Returns the codec's error type when the frame is malformed or
    /// cannot be translated into a typed response.
    fn decode(&self, bytes: &[u8]) -> Result<Self::Response, Self::Error>;

    /// Return `true` iff `resp` is the legitimate response to `cmd`.
    ///
    /// Default: always-true (matches the immediately preceding request).
    /// Override only when the protocol can interleave unsolicited frames
    /// with foreground responses and the request carries a discriminator
    /// the response echoes back. qhy-focuser overrides this to compare
    /// `cmd_id ↔ idx`.
    fn matches(&self, cmd: &Self::Command, resp: &Self::Response) -> bool {
        let _ = (cmd, resp);
        true
    }

    /// Maximum number of non-matching frames the connection will skip
    /// before erroring out of [`crate::Session::request`].
    ///
    /// Default: 0 (any non-matching frame is an immediate error). qhy
    /// overrides to 5 to absorb position updates pushed during a move.
    fn max_skip(&self) -> usize {
        0
    }

    /// Whether the connection discards everything buffered on the input
    /// side ([`crate::FrameTransport::discard_input`]) right before
    /// `cmd`'s frame goes out.
    ///
    /// Default: `true`, for every command. Nothing waiting before a
    /// command goes out can be its reply, since the device has not yet
    /// seen it. On a device that sends nothing unasked, what waits is
    /// what an earlier exchange left on the line: the second of two
    /// frames a garbled reply came as, or a reply that came after its
    /// exchange had failed. The protocols here carry no tag that could
    /// tell it from the next reply, so left there it would answer the
    /// next request, and every reply after it would be one exchange
    /// late, a fault no read timeout ends because a frame is always
    /// waiting. On a device that streams frames on its own (the Gemini
    /// power hub emits its status frame every 3 s once asked), what
    /// waits is a frame that landed *before* the command, which would
    /// otherwise read as its reply and, after a write, show the state
    /// before the write. The discard never waits, so it costs a request
    /// one read that finds nothing.
    ///
    /// A codec overrides it to keep what is waiting for a command that
    /// must read it. What can still precede the real reply is a frame
    /// whose first byte lands after the discard. [`Self::matches`] and
    /// [`Self::max_skip`] skip such a frame only when `matches` can tell
    /// it from the reply; a readback that is the same kind of frame the
    /// stream carries is taken as the reply, and it is the codec's caller
    /// that must look again before believing a readback that does not
    /// show its write. Measured on the hub, a periodic frame that starts
    /// about 65 ms after a set went out can still show the state before
    /// it.
    fn discard_before_send(&self, cmd: &Self::Command) -> bool {
        let _ = cmd;
        true
    }

    /// Whether a frame that fails [`Self::decode`] while `cmd` waits for
    /// its reply is skipped under [`Self::max_skip`], as a frame that does
    /// not match is, rather than ending the request with the codec's
    /// error.
    ///
    /// Default: `false`. A frame that does not decode is taken as the
    /// device's answer, garbled, and the request fails at once instead of
    /// waiting out its timeout for a reply that has already come. A codec
    /// answers `true` for a command whose request is better left to read
    /// on: one that line noise as the port opens can land on, say, whose
    /// timeout its caller follows with a retry, so that a garbled frame
    /// costs it nothing more than silence would. The connection logs each
    /// frame it skips this way in a `debug!` event, with the decode error
    /// and the frame's bytes.
    fn skip_undecodable(&self, cmd: &Self::Command) -> bool {
        let _ = cmd;
        false
    }

    /// The shape of `cmd`'s reply, and what no reply means.
    ///
    /// Default: [`ReplySpec::FRAME`], one frame whose absence is a
    /// failure, which is every reply of a device that answers each
    /// command with one frame. A codec overrides it for a command that
    /// has no reply, a reply of several frames or of a fixed length
    /// with no terminator, a reply whose first byte decides the rest,
    /// or a silence that is an answer
    /// ([§ Reply shapes](../../../docs/crates/rusty-photon-shared-transport.md#reply-shapes)).
    fn reply(&self, cmd: &Self::Command) -> ReplySpec {
        let _ = cmd;
        ReplySpec::FRAME
    }

    /// Decode what came back for `cmd`, silence included.
    ///
    /// Default: [`Self::decode`] of the bytes read, and of none for
    /// [`Reply::Nothing`] and [`Reply::Silent`], which a codec that
    /// declares only [`ReplySpec::FRAME`] never receives. A codec whose
    /// commands have other replies overrides it to say what each
    /// outcome means: a [`Reply::Late`] after a silence is the
    /// protocol's to interpret.
    ///
    /// [`Self::matches`], [`Self::max_skip`] and
    /// [`Self::skip_undecodable`] apply to a [`Reply::Read`] alone; the
    /// other outcomes end the exchange with what this returns.
    ///
    /// # Errors
    ///
    /// Returns the codec's error type when what came back cannot be
    /// translated into a typed response.
    fn decode_reply(
        &self,
        cmd: &Self::Command,
        reply: Reply<'_>,
    ) -> Result<Self::Response, Self::Error> {
        let _ = cmd;
        self.decode(reply.bytes())
    }
}
