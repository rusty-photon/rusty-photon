use thiserror::Error;

use crate::store::StoreError;

pub type Result<T> = std::result::Result<T, ExposureModelError>;

#[derive(Debug, Error)]
pub enum ExposureModelError {
    #[error("config error: {0}")]
    Config(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A call to `rp` failed: no connection could be made to begin with,
    /// `rp` answered a tool error or an HTTP error, or the reply was not
    /// the expected shape.
    #[error("{0}")]
    Rp(String),

    /// `rp`'s target store has no row of the slug a call named.
    #[error("{0}")]
    UnknownTarget(String),

    /// `rp` did not answer: it is down, or the connection was lost, and it
    /// stayed so for as long as the run waits
    /// (docs/services/exposure-model.md § When `rp` goes away).
    #[error("{0}")]
    Unreachable(String),

    /// `rp` refused a tool for safety (JSON-RPC error `-32010`): the gate
    /// is closed.
    #[error("rp refused the call for safety: {0}")]
    SafetyRefused(String),

    /// The train lease the run works under is no longer held, and the run
    /// cannot take it again: it is the caller's, an operator released it,
    /// or `rp` did not grant the run's own again
    /// (docs/services/exposure-model.md § The train lease).
    #[error("{0}")]
    LeaseEnded(String),

    /// The caller, or the service's stop, cancelled the run. The in-flight `rp` call was told
    /// (`notifications/cancelled`); cleanup ran before this surfaced.
    #[error("cancelled: {0}")]
    Cancelled(String),

    /// A request the run refuses, or a binning whose frames cannot be
    /// measured.
    #[error("{0}")]
    Workflow(String),

    #[error("server error: {0}")]
    Server(String),

    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

impl ExposureModelError {
    /// Whether the run ends here, rather than the binning alone.
    #[must_use]
    pub const fn ends_run(&self) -> bool {
        matches!(
            self,
            Self::Cancelled(_) | Self::LeaseEnded(_) | Self::Unreachable(_) | Self::Store(_)
        )
    }
}
