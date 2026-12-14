use std::path::PathBuf;

use tidekv_types::ValidationError;

pub type Result<T, E = StorageError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt file {}: {reason}", file.display())]
    Corrupt { file: PathBuf, reason: String },
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("data directory {} is locked by another process", .0.display())]
    Locked(PathBuf),
    #[error("storage engine is closed")]
    Closed,
}

impl StorageError {
    pub(crate) fn corrupt(file: impl Into<PathBuf>, reason: impl Into<String>) -> Self {
        StorageError::Corrupt {
            file: file.into(),
            reason: reason.into(),
        }
    }
}
