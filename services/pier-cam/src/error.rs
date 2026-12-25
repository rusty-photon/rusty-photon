use std::path::PathBuf;

use thiserror::Error;

pub type Result<T> = std::result::Result<T, PierCamError>;

/// Why the service cannot start or stopped serving.
#[derive(Debug, Error)]
pub enum PierCamError {
    #[error("config error: {0}")]
    Config(String),

    /// The data directory cannot be created or written.
    #[error("data_dir {}: {message}", path.display())]
    DataDir { path: PathBuf, message: String },

    /// A client of the camera or of the power box cannot be built.
    #[error("client error: {0}")]
    Client(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("server error: {0}")]
    Server(String),
}
