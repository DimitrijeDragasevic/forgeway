//! Error types for the `fw-control` subsystem.

use fw_protocol::ProtocolError;

/// Errors returned by the control plane queue, envelope signer, webhook handler, and HTTP/SSE server.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("postgres error: {0}")]
    Postgres(#[from] tokio_postgres::Error),

    #[error("lock poisoned: {0}")]
    LockPoisoned(String),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("http server error: {0}")]
    Http(String),

    #[error("state store error: {0}")]
    ForgeMcp(#[from] fw_forge_mcp::ForgeMcpError),

    #[error("cryptographic gate error: {0}")]
    Gate(#[from] fw_gate::GateError),

    #[error("invalid hex encoding: {0}")]
    InvalidHex(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
}

impl From<ControlError> for ProtocolError {
    fn from(err: ControlError) -> Self {
        match err {
            ControlError::Json(e) => ProtocolError::Serialization(e.to_string()),
            ControlError::Protocol(p) => p,
            other => ProtocolError::Operation(other.to_string()),
        }
    }
}
