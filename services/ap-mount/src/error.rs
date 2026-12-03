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
    }
    ascom {
        Self::Parked(_) => INVALID_WHILE_PARKED,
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
