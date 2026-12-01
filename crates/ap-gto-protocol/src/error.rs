//! The crate's errors: a value out of range, a reply that does not decode,
//! and a frame that is not a command of the set.

use std::fmt::{self, Write as _};

/// The bytes of a reply or a frame as the shared transport's trace shows
/// them.
///
/// Printable ASCII stays as it is, every other byte and `\` becomes `\xNN`,
/// and the text is cut at 256 bytes with a count of the rest. A log line built from it cannot drive
/// a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct EscapedBytes(String);

/// How many bytes an [`EscapedBytes`] shows before it summarises the rest.
const MAX_ESCAPED_BYTES: usize = 256;

impl EscapedBytes {
    /// Escapes `bytes`.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        let mut text = String::new();
        for &b in bytes.iter().take(MAX_ESCAPED_BYTES) {
            if (0x20..=0x7E).contains(&b) && b != b'\\' {
                text.push(char::from(b));
            } else {
                let _ = write!(text, "\\x{b:02x}");
            }
        }
        if bytes.len() > MAX_ESCAPED_BYTES {
            let _ = write!(
                text,
                "…[{} more bytes]",
                bytes.len().saturating_sub(MAX_ESCAPED_BYTES)
            );
        }
        Self(text)
    }

    /// The escaped text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EscapedBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A value a constructor refuses: the quantity, the value as given, and the
/// range it must lie in.
#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum RangeError {
    /// The value lies outside the quantity's range.
    #[error("{quantity} {value} is outside {range}")]
    OutOfRange {
        quantity: &'static str,
        value: String,
        range: &'static str,
    },
}

impl RangeError {
    pub(crate) fn new(
        quantity: &'static str,
        value: impl fmt::Display,
        range: &'static str,
    ) -> Self {
        Self::OutOfRange {
            quantity,
            value: value.to_string(),
            range,
        }
    }

    /// The quantity the value was refused for.
    #[must_use]
    pub const fn quantity(&self) -> &'static str {
        match self {
            Self::OutOfRange { quantity, .. } => quantity,
        }
    }
}

/// A reply that does not decode as the reply of the command that asked:
/// the command's mnemonic, what arrived, and why.
#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
#[error("reply to {command} {reply}: {kind}")]
pub struct DecodeError {
    /// [`Command::mnemonic`](crate::Command::mnemonic) of the command that asked.
    pub command: &'static str,
    /// What arrived, escaped; empty for a silence.
    pub reply: EscapedBytes,
    /// Why it does not decode.
    pub kind: DecodeErrorKind,
}

/// Why a reply does not decode.
#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone, Copy)]
pub enum DecodeErrorKind {
    /// Silence, or no bytes, where the command's reply shape needs bytes.
    #[error("nothing arrived")]
    Empty,
    /// A frame shape with no `#`.
    #[error("no terminating '#'")]
    Unterminated,
    /// Bytes after the last `#` the shape reads, or after a whole
    /// one-byte reply.
    #[error("bytes after the reply")]
    TrailingBytes,
    /// The grammar does not match; the field is named.
    #[error("malformed {0}")]
    Malformed(&'static str),
    /// The grammar matches and the value does not; the field is named.
    #[error("{0} out of range")]
    OutOfRange(&'static str),
    /// The command's reply format is not on record, so the crate has no
    /// decoder for it: the custom rates' reads, `:Rr#` and `:Rd#`.
    #[error("the reply's format is not on record")]
    FormatNotRecorded,
}

/// A frame [`Command::from_wire`](crate::Command::from_wire) does not take.
#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone)]
pub enum FromWireError {
    /// Not a command of the set, by its letters.
    #[error("not a command of the set")]
    NotInCommandSet,
    /// No `#` at the end.
    #[error("no terminating '#'")]
    Unterminated,
    /// A command of the set whose argument does not match its grammar, or a
    /// `#` inside the frame; the field is named.
    #[error("malformed {0}")]
    Malformed(&'static str),
    /// A command of the set whose argument is out of range.
    #[error(transparent)]
    OutOfRange(RangeError),
}

/// Why a field of a reply or a command's argument does not parse.
#[derive(Debug, PartialEq, Eq, Clone)]
pub(crate) enum FieldError {
    Malformed(&'static str),
    OutOfRange(RangeError),
}

impl From<RangeError> for FieldError {
    fn from(err: RangeError) -> Self {
        Self::OutOfRange(err)
    }
}

impl FieldError {
    pub(crate) const fn decode_kind(&self) -> DecodeErrorKind {
        match self {
            Self::Malformed(field) => DecodeErrorKind::Malformed(field),
            Self::OutOfRange(err) => DecodeErrorKind::OutOfRange(err.quantity()),
        }
    }
}

impl From<RangeError> for FromWireError {
    fn from(err: RangeError) -> Self {
        Self::OutOfRange(err)
    }
}

impl From<FieldError> for FromWireError {
    fn from(err: FieldError) -> Self {
        match err {
            FieldError::Malformed(field) => Self::Malformed(field),
            FieldError::OutOfRange(err) => Self::OutOfRange(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_escaped_bytes_passes_printable_ascii() {
        assert_eq!(EscapedBytes::new(b"West#").as_str(), "West#");
    }

    #[test]
    fn test_escaped_bytes_escapes_line_feed_and_backslash() {
        assert_eq!(EscapedBytes::new(b"0\n\\").as_str(), "0\\x0a\\x5c");
    }

    #[test]
    fn test_escaped_bytes_caps_long_input() {
        let escaped = EscapedBytes::new(&[b'a'; 300]);
        assert!(escaped.as_str().ends_with("…[44 more bytes]"));
        assert!(escaped.as_str().starts_with(&"a".repeat(256)));
    }

    #[test]
    fn test_decode_error_display_names_command_reply_and_kind() {
        let err = DecodeError {
            command: ":GD#",
            reply: EscapedBytes::new(b"+89*60:00.0#"),
            kind: DecodeErrorKind::OutOfRange("declination"),
        };
        assert_eq!(
            err.to_string(),
            "reply to :GD# +89*60:00.0#: declination out of range"
        );
    }

    #[test]
    fn test_range_error_display() {
        let err = RangeError::new("pulse duration", 0, "1 to 999 ms");
        assert_eq!(err.to_string(), "pulse duration 0 is outside 1 to 999 ms");
        assert_eq!(err.quantity(), "pulse duration");
    }
}
