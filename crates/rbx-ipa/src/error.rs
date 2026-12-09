use std::path::PathBuf;

/// Errors produced while statically inspecting an IPA or exporting data files.
#[derive(Debug, thiserror::Error)]
pub enum IpaError {
    #[error("I/O error at {path:?}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("ZIP container error for entry {entry:?}: {message}")]
    Zip { entry: String, message: String },

    #[error("unsafe archive path {path:?}: {reason}")]
    UnsafePath { path: String, reason: String },

    #[error("symlink or non-regular entry is not allowed: {0}")]
    Symlink(String),

    #[error("encrypted ZIP entry is not supported: {0}")]
    EncryptedEntry(String),

    #[error("duplicate archive entry after validation: {0}")]
    DuplicateEntry(String),

    #[error("archive exceeds limit {limit}: {actual} (entry {entry:?})")]
    LimitExceeded {
        limit: &'static str,
        actual: String,
        entry: String,
    },

    #[error("suspicious compression ratio for {entry:?}: {ratio}x ({size} -> {compressed} bytes)")]
    CompressionBomb {
        entry: String,
        ratio: u64,
        size: u64,
        compressed: u64,
    },

    #[error("malformed {format} data: {reason}")]
    Malformed {
        format: &'static str,
        reason: String,
    },

    #[error("Info.plist error: {0}")]
    Plist(String),

    #[error("export plan mismatch for {entry:?}: {reason}")]
    PlanMismatch { entry: String, reason: String },

    #[error("destination refused for {path:?}: {reason}")]
    Destination { path: PathBuf, reason: String },
}

impl IpaError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub(crate) fn malformed(format: &'static str, reason: impl Into<String>) -> Self {
        Self::Malformed {
            format,
            reason: reason.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, IpaError>;
