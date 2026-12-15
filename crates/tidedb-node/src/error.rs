use std::borrow::Cow;

use tidedb_storage::StorageError;
use tidedb_types::ValidationError;

/// Why a client request failed. Maps one-to-one onto the API's error codes.
#[derive(Debug, Clone, thiserror::Error)]
pub enum RequestError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    TooLarge(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{what}: {required} replicas required, {answered} answered")]
    InsufficientReplicas {
        what: Cow<'static, str>,
        required: usize,
        answered: usize,
    },
    #[error("{what} timed out: {required} replicas required, {answered} answered in time")]
    Timeout {
        what: Cow<'static, str>,
        required: usize,
        answered: usize,
    },
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Internal(String),
}

impl From<ValidationError> for RequestError {
    fn from(e: ValidationError) -> Self {
        match e {
            ValidationError::EmptyKey => RequestError::Invalid(e.to_string()),
            _ => RequestError::TooLarge(e.to_string()),
        }
    }
}

impl From<StorageError> for RequestError {
    fn from(e: StorageError) -> Self {
        match e {
            StorageError::Invalid(v) => v.into(),
            StorageError::Closed => RequestError::Unavailable("node is shutting down".into()),
            other => RequestError::Internal(format!("storage error: {other}")),
        }
    }
}
