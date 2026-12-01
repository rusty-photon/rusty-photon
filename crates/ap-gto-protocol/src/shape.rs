//! The five reply shapes of the command language, named as the shared
//! transport names its reply specs, and what reaches a decoder.

/// The shape of a command's reply, decided by the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReplyShape {
    /// Nothing comes back.
    Nothing,
    /// `n` `#`-terminated frames: one for the reads, two for `:SC`.
    Frames(u8),
    /// `n` bytes with no terminator: the one-character setters.
    Bytes(u8),
    /// A first byte in `alone` is the whole reply; any other begins a frame
    /// to `#` (`:MS#`: `b"0"`).
    FirstDecides { alone: &'static [u8] },
}

/// What no reply means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Silence {
    /// The exchange failed: the transport reports a timeout.
    Failure,
    /// Silence is an answer: always for a [`ReplyShape::Nothing`] command,
    /// and for `:MS#` a goto refused without a reason.
    Answer,
}

/// What arrived for a command, as the transport read it by its shape.
///
/// The bytes hold the terminators, and the two frames of `Frames(2)` back to
/// back. The transport drops the line feed
/// the controller adds over TCP before a reply's first byte, so a decoder
/// sees the same bytes over TCP and serial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Received<'a> {
    Bytes(&'a [u8]),
    Silence,
}

impl<'a> Received<'a> {
    /// The bytes that arrived; none for a silence.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Silence => &[],
        }
    }
}
