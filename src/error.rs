use std::path::PathBuf;

use thiserror::Error;

use crate::diagnostics::{Diagnostic, EXIT_DIRTY_CHILD, EXIT_FAILURE};

/// Structured error type returned by Totem library operations.
#[derive(Debug, Error)]
pub enum TotemError {
    #[error("configuration file not found: {0}")]
    ConfigNotFound(PathBuf),

    #[error("failed to read configuration file {path}: {source}")]
    ConfigIo {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse configuration file {path}: {source}")]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("invalid configuration: {0}")]
    ConfigValidation(String),

    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to deserialize Roblox binary file {path}: {message}")]
    Deserialize { path: PathBuf, message: String },

    #[error("failed to serialize Roblox binary file {path}: {message}")]
    Serialize { path: PathBuf, message: String },

    #[error("validation failed with {count} error(s)")]
    Validation {
        count: usize,
        diagnostics: Vec<Diagnostic>,
    },

    #[error("dirty child protection triggered on {count} prefab(s)")]
    DirtyChild {
        count: usize,
        diagnostics: Vec<Diagnostic>,
    },

    #[error("instance not found: {0}")]
    NotFound(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

impl TotemError {
    /// Deterministic process exit code corresponding to this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            TotemError::DirtyChild { .. } => EXIT_DIRTY_CHILD,
            _ => EXIT_FAILURE,
        }
    }
}
