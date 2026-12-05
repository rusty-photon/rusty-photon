use thiserror::Error;

pub type Result<T> = std::result::Result<T, PolarAlignError>;

#[derive(Debug, Error)]
pub enum PolarAlignError {
    #[error("config error: {0}")]
    Config(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("MCP tool call failed: {0}")]
    ToolCall(String),

    #[error("geometry error: {0}")]
    Geometry(String),

    #[error("ephemeris error: {0}")]
    Ephemeris(String),

    #[error("workflow error: {0}")]
    Workflow(String),

    /// The run's train lease ended for good: an operator released it, or
    /// `rp` refused to grant it again. The run ends at once
    /// (docs/services/polar-align.md § The train lease).
    #[error("the run's train lease ended: {0}")]
    LeaseEnded(String),

    #[error("server error: {0}")]
    Server(String),
}
