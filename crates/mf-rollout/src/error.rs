//! Error types for the `mf-rollout` subsystem.

use mf_protocol::ProtocolError;

/// Errors returned by canary SLO evaluation/webhooks, the speculative bisecting
/// merge queue, cross-language TIA, release feedback attribution, and FOCUS 1.2
/// FinOps CSV ingestion.
#[derive(Debug, thiserror::Error)]
pub enum RolloutError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("lock poisoned: {0}")]
    LockPoisoned(String),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("http server error: {0}")]
    Http(String),

    #[error("focus 1.2 csv parse error: {0}")]
    CsvParse(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
}

impl From<RolloutError> for ProtocolError {
    fn from(err: RolloutError) -> Self {
        match err {
            RolloutError::Json(e) => ProtocolError::Serialization(e.to_string()),
            RolloutError::Protocol(p) => p,
            other => ProtocolError::Operation(other.to_string()),
        }
    }
}
