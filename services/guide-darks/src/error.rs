use thiserror::Error;

pub type Result<T> = std::result::Result<T, GuideDarksError>;

#[derive(Debug, Error)]
pub enum GuideDarksError {
    #[error("config error: {0}")]
    Config(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// A call to `rp` failed: the request could not be sent, `rp`
    /// answered a tool error or an HTTP error, or the reply was not the
    /// expected shape.
    #[error("{0}")]
    Rp(String),

    /// `rp` refused a tool for safety (JSON-RPC error `-32010`): the gate
    /// is closed. Distinct from [`Self::Rp`] so the cleanup can report a
    /// refused `open_cover` as the warning it is
    /// (docs/services/guide-darks.md § Cleanup and cancellation).
    #[error("rp refused the call for safety: {0}")]
    SafetyRefused(String),

    /// `rp` refused a call because the caller's train lease, which the
    /// build runs under, is no longer held: the build ends, and taking
    /// the lease again is the caller's
    /// (docs/services/guide-darks.md § The train lease).
    #[error("{0}")]
    CallersLeaseEnded(String),

    /// A call to the guider failed: unreachable, an error envelope, or an
    /// answer that was not the expected shape.
    #[error("{0}")]
    Guider(String),

    /// The caller cancelled the build. The in-flight `rp` call was told
    /// (`notifications/cancelled`); cleanup ran before this surfaced.
    #[error("cancelled: {0}")]
    Cancelled(String),

    /// A request the build refuses, or a step of it that cannot go on.
    #[error("{0}")]
    Workflow(String),

    #[error("server error: {0}")]
    Server(String),
}

impl GuideDarksError {
    /// The text a tool error carries back to the caller.
    #[must_use]
    pub fn tool_message(&self) -> String {
        self.to_string()
    }
}
