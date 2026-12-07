use thiserror::Error;

/// Shared error type for `oxipod-sys` hardware probes and OS backend adapters.
#[derive(Debug, Error)]
pub enum SysError {
    /// Underlying filesystem or process I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Core IPC or configuration error.
    #[error("core error: {0}")]
    Core(#[from] oxipod_core::CoreError),

    /// Required OS backend or tool is unavailable on this host.
    #[error("backend unavailable: {0}")]
    Unavailable(String),

    /// External backend command or D-Bus call failed.
    #[error("backend command failed: {0}")]
    Backend(String),

    /// Invalid input argument passed to a hardware control.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

/// Convenient result alias using [`SysError`].
pub type Result<T> = std::result::Result<T, SysError>;
