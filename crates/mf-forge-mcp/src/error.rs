use mf_gate::GateError;
use mf_protocol::ProtocolError;

/// Error type for `mf-forge-mcp` operations across SQLite state persistence,
/// GitHub/GitLab live REST adapters, Slack ChatOps, and MCP stdio/HTTP transports.
#[derive(Debug, thiserror::Error)]
pub enum ForgeMcpError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("state store lock poisoned: {0}")]
    LockPoisoned(String),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("http error: {0}")]
    Http(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("gate error: {0}")]
    Gate(#[from] GateError),

    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
}
