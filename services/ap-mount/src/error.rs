//! The service's error and its ASCOM mapping.
//!
//! The transport drivers' common variants and their classification come
//! from [`rusty_photon_driver::driver_error!`]; the controller's own failures
//! are written here. A request that answers while the link reconnects names
//! the reconnect, the retryable error `docs/services/ap-mount.md` § Error
//! behaviour gives it.

use rusty_photon_shared_transport::SessionError;

use crate::codec::GtoError;

rusty_photon_driver::driver_error! {
    /// What a request of the driver's can fail with.
    pub enum ApMountError {
        /// The controller answered, and the answer is not what the command
        /// asks for, or the transport failed under the exchange.
        #[error("{0}")]
        Controller(GtoError),

        /// No reply to this read has arrived on the current conduit yet.
        #[error("the controller's {0} has not been read yet")]
        NotRead(&'static str),

        /// The controller holds no value the read can be made from.
        #[error("{0}")]
        Unavailable(String),

        /// A request a gate refuses, or one the controller refused: the
        /// message names the gate or the reply.
        #[error("{0}")]
        Refused(String),

        /// A request refused because the mount is parked.
        #[error("{0}")]
        Parked(String),

        /// A command the controller may have carried out, whose outcome no
        /// read confirmed: the message says what the driver does about it.
        #[error("{0}")]
        Unconfirmed(String),

        /// A client's connect found the controller unavailable: the start
        /// it ran failed (the link did not open, what answered is not a
        /// controller the driver serves, or the start's stop did not land),
        /// or the transport is reconnecting to a lost one. `source` is the
        /// start's own error, or the reconnect.
        #[error("the controller on {link} is unavailable: {source}")]
        ControllerUnavailable { link: String, source: Box<Self> },
    }
    ascom {
        Self::Parked(_) => INVALID_WHILE_PARKED,
        Self::ControllerUnavailable { .. } => NOT_CONNECTED,
    }
}

impl From<SessionError<GtoError>> for ApMountError {
    fn from(e: SessionError<GtoError>) -> Self {
        match e {
            SessionError::Transport(t) => t.into(),
            other => Self::Controller(GtoError::from(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ascom_alpaca::ASCOMErrorCode;

    #[test]
    fn controller_unavailable_names_the_link_and_the_cause() {
        let err = ApMountError::ControllerUnavailable {
            link: "tcp://192.168.1.50:23".to_owned(),
            source: Box::new(ApMountError::ConnectionFailed(
                "connection refused".to_owned(),
            )),
        };
        assert_eq!(
            err.to_string(),
            "the controller on tcp://192.168.1.50:23 is unavailable: connection failed: \
             connection refused"
        );
    }

    #[test]
    fn controller_unavailable_is_not_connected() {
        let err = ApMountError::ControllerUnavailable {
            link: "serial COM3 at 9600 baud".to_owned(),
            source: Box::new(ApMountError::Timeout("read timed out".to_owned())),
        }
        .to_ascom_error();
        assert_eq!(err.code, ASCOMErrorCode::NOT_CONNECTED);
    }
}
