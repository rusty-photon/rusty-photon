//! `ap-gto-protocol`'s commands and reply shapes on the shared transport.
//!
//! Each command's shape is the protocol crate's, mapped onto the
//! transport's reply spec; `:MS#` is the one command whose silence
//! answers, bounded by `transport.goto_silence` and settled for
//! `transport.goto_settle`. The codec asks for the input discard before
//! every command, since the controller sends nothing unasked and anything
//! waiting is a late reply or a stray byte, and writes each command with
//! the controller's buffer-clear `#` ahead of it, so a command a dropped
//! link cut short is never read as the start of the next.

use std::time::Duration;

use ap_gto_protocol::{
    Command, DecodeError, Link, Received, Reply, ReplyShape as Shape, Silence as Quiet,
};
use rusty_photon_shared_transport::{
    Codec, Reply as WireReply, ReplyShape, ReplySpec, SessionError, Silence, TransportError,
};

/// The longest frame read: `:MS#`'s refusal and `:CM#`'s match are 32
/// characters.
pub const MAX_FRAME: usize = 64;

/// What an exchange with the controller, or the handshake, fails with.
#[derive(Debug, thiserror::Error)]
pub enum GtoError {
    /// A reply that does not decode as the command's.
    #[error(transparent)]
    Decode(#[from] DecodeError),
    /// The wire failed under the exchange.
    #[error(transparent)]
    Transport(#[from] TransportError),
    /// Replies read past without one matching.
    #[error("no reply matched after {0} frames")]
    Exhausted(usize),
    /// A reply of the wrong kind for the command, which decoding rules out.
    #[error("{command} answered with a reply of another command")]
    Mismatch { command: &'static str },
    /// The firmware gate's refusal, naming the reply.
    #[error("the controller answered :V# with {reply:?}, which is not served: {reason}")]
    Unsupported { reply: String, reason: String },
    /// A port that still answers in short format after its `:U#`.
    #[error("the controller still answers :GR# in short format ({reply}) after :U#")]
    ShortAfterLongFormat { reply: String },
    /// `decode` without the command that asked, which the codec never does.
    #[error("a reply decoded without its command")]
    NoCommand,
}

impl From<SessionError<Self>> for GtoError {
    fn from(e: SessionError<Self>) -> Self {
        match e {
            SessionError::Transport(t) => Self::Transport(t),
            SessionError::Codec(c) => c,
            SessionError::SkipExhausted(n) => Self::Exhausted(n),
        }
    }
}

/// The codec, carrying the bounds of `:MS#`'s silence.
#[derive(Debug, Clone, Copy)]
pub struct GtoCodec {
    goto_silence: Duration,
    goto_settle: Duration,
}

impl GtoCodec {
    #[must_use]
    pub const fn new(goto_silence: Duration, goto_settle: Duration) -> Self {
        Self {
            goto_silence,
            goto_settle,
        }
    }
}

impl Codec for GtoCodec {
    type Command = Command;
    type Response = Reply;
    type Error = GtoError;

    fn encode(&self, cmd: &Command) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        if !matches!(cmd, Command::Link(Link::ClearBuffer)) {
            out.push(b'#');
        }
        cmd.encode_into(&mut out);
        out
    }

    fn decode(&self, _bytes: &[u8]) -> Result<Reply, GtoError> {
        Err(GtoError::NoCommand)
    }

    fn discard_before_send(&self, _cmd: &Command) -> bool {
        true
    }

    fn reply(&self, cmd: &Command) -> ReplySpec {
        let shape = match cmd.reply_shape() {
            Shape::Nothing => return ReplySpec::Nothing,
            Shape::Frames(n) => ReplyShape::Frames(usize::from(n)),
            Shape::Bytes(n) => ReplyShape::Bytes(usize::from(n)),
            Shape::FirstDecides { alone } => ReplyShape::FirstDecides { alone },
        };
        let silence = match cmd.silence() {
            Quiet::Failure => Silence::Failure,
            Quiet::Answer => Silence::Answer {
                after: self.goto_silence,
                settle: self.goto_settle,
            },
        };
        ReplySpec::Expect { shape, silence }
    }

    fn decode_reply(&self, cmd: &Command, reply: WireReply<'_>) -> Result<Reply, GtoError> {
        let received = match reply {
            WireReply::Read(bytes) | WireReply::Late(bytes) => Received::Bytes(bytes),
            WireReply::Nothing => Received::Bytes(&[]),
            WireReply::Silent => Received::Silence,
        };
        Ok(cmd.decode_reply(received)?)
    }
}

#[cfg(test)]
mod tests {
    use ap_gto_protocol::{Read, SlewReply, Stop};

    use super::*;

    fn codec() -> GtoCodec {
        GtoCodec::new(Duration::from_secs(1), Duration::from_millis(250))
    }

    #[test]
    fn test_codec_writes_the_buffer_clear_ahead_of_a_command() {
        assert_eq!(codec().encode(&Command::Read(Read::Status)), b"#:GOS#");
    }

    #[test]
    fn test_codec_writes_the_buffer_clear_alone_as_itself() {
        assert_eq!(codec().encode(&Command::Link(Link::ClearBuffer)), b"#");
    }

    #[test]
    fn test_codec_a_stop_has_no_reply() {
        assert_eq!(
            codec().reply(&Command::Stop(Stop::Quit)),
            ReplySpec::Nothing
        );
    }

    #[test]
    fn test_codec_a_read_is_one_frame_whose_silence_fails() {
        assert_eq!(
            codec().reply(&Command::Read(Read::Status)),
            ReplySpec::FRAME
        );
    }

    #[test]
    fn test_codec_the_goto_silence_answers_within_the_configured_bounds() {
        assert_eq!(
            codec().reply(&Command::Motion(ap_gto_protocol::Motion::Slew)),
            ReplySpec::Expect {
                shape: ReplyShape::FirstDecides { alone: b"0" },
                silence: Silence::Answer {
                    after: Duration::from_secs(1),
                    settle: Duration::from_millis(250),
                },
            }
        );
    }

    #[test]
    fn test_codec_a_silent_goto_decodes_as_a_refusal_without_a_reason() {
        let reply = codec()
            .decode_reply(
                &Command::Motion(ap_gto_protocol::Motion::Slew),
                WireReply::Silent,
            )
            .unwrap();
        assert_eq!(reply, Reply::Slew(SlewReply::RefusedSilently));
    }

    #[test]
    fn test_codec_a_reply_that_does_not_decode_is_an_error() {
        let err = codec()
            .decode_reply(&Command::Read(Read::Status), WireReply::Read(b"nonsense#"))
            .unwrap_err();
        assert!(matches!(err, GtoError::Decode(_)), "{err}");
    }
}
