//! What a command's reply looks like on the wire, and what came back.
//!
//! A [`Codec`](crate::Codec) declares, per command, the [`ReplySpec`]
//! of its reply; the [`FrameTransport`](crate::FrameTransport) reads a
//! reply of that shape and says which [`Reply`] it was; the codec
//! decodes it. Every command of a device that answers with one frame
//! has [`ReplySpec::FRAME`], the default, and reads exactly as
//! [`FrameTransport::recv_frame`](crate::FrameTransport::recv_frame)
//! does. The design, and how the GTO command language maps onto it, is
//! in [§ Reply shapes](../../../docs/crates/rusty-photon-shared-transport.md#reply-shapes).

use std::time::Duration;

/// What a command's reply is: nothing, or a reply of a shape with a
/// rule for what no reply means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplySpec {
    /// The device sends nothing back; the exchange ends when the frame
    /// has been handed to the OS. A driver that must know such a
    /// command landed reads the state back.
    Nothing,
    /// A reply of `shape`, with `silence` saying what no reply means.
    Expect {
        /// How the reply is read.
        shape: ReplyShape,
        /// What no first byte within the bound means.
        silence: Silence,
    },
}

impl ReplySpec {
    /// One frame, whose absence is a failure: the default, and every
    /// reply of a device that answers each command with one frame.
    pub const FRAME: Self = Self::Expect {
        shape: ReplyShape::Frames(1),
        silence: Silence::Failure,
    };
}

impl Default for ReplySpec {
    fn default() -> Self {
        Self::FRAME
    }
}

/// How a reply is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyShape {
    /// `n` frames in a row, read as one reply: up to the terminator `n`
    /// times on a stream, `n` datagrams on UDP. Read back to back,
    /// terminators included.
    Frames(usize),
    /// Exactly `n` bytes with no terminator.
    Bytes(usize),
    /// The first byte decides the rest: a byte listed in `alone` is the
    /// whole reply, and any other begins a frame that runs to the
    /// terminator.
    FirstDecides {
        /// The bytes that are a whole reply on their own.
        alone: &'static [u8],
    },
}

/// What no reply means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silence {
    /// No reply within the transport's read timeout is
    /// [`TransportError::Timeout`](crate::TransportError::Timeout), a
    /// wire failure.
    Failure,
    /// No first byte within `after` is the device's answer. The
    /// exchange then holds the line until no byte has arrived for
    /// `settle`, and answers [`Reply::Late`] with whatever came
    /// meanwhile, or [`Reply::Silent`]
    /// ([§ Silence and late replies](../../../docs/crates/rusty-photon-shared-transport.md#silence-and-late-replies)).
    Answer {
        /// How long the first byte is awaited.
        after: Duration,
        /// How long the line must stay quiet before the exchange ends.
        settle: Duration,
    },
}

/// What came back for one command, as
/// [`FrameTransport::recv_reply`](crate::FrameTransport::recv_reply)
/// read it and [`Codec::decode_reply`](crate::Codec::decode_reply)
/// receives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply<'a> {
    /// What the shape read, terminators included; the `n` frames of
    /// [`ReplyShape::Frames`] back to back.
    Read(&'a [u8]),
    /// The command has no reply ([`ReplySpec::Nothing`]).
    Nothing,
    /// A silence that answers: no byte within `after`, and none during
    /// the settle.
    Silent,
    /// Bytes that arrived during the settle after a silence, filler
    /// dropped from their start.
    Late(&'a [u8]),
}

impl<'a> Reply<'a> {
    /// The bytes that came back: those of [`Self::Read`] and
    /// [`Self::Late`], and none otherwise.
    #[must_use]
    pub const fn bytes(&self) -> &'a [u8] {
        match self {
            Self::Read(bytes) | Self::Late(bytes) => bytes,
            Self::Nothing | Self::Silent => &[],
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_default_spec_is_one_frame_whose_absence_is_a_failure() {
        assert_eq!(
            ReplySpec::default(),
            ReplySpec::Expect {
                shape: ReplyShape::Frames(1),
                silence: Silence::Failure,
            }
        );
    }

    #[test]
    fn only_read_and_late_carry_bytes() {
        assert_eq!(Reply::Read(b"1#").bytes(), b"1#");
        assert_eq!(Reply::Late(b"0").bytes(), b"0");
        assert_eq!(Reply::Nothing.bytes(), b"");
        assert_eq!(Reply::Silent.bytes(), b"");
    }
}
