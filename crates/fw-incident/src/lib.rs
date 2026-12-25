//! Phase 2 Subsystem 1: Inbound alert parser (PagerDuty, Datadog, OTel),
//! pre-incident snapshot selector, deterministic crash reproducer, and
//! proven-fix PR generator.

pub mod reproducer;
pub mod selector;
pub mod store;
pub mod webhooks;

pub use reproducer::*;
pub use selector::*;
pub use store::*;
pub use webhooks::*;

/// Errors returned by the `fw-incident` webhook verifier/parser, snapshot selector,
/// SQLite WAL store, and deterministic incident reproduction/fix-proof engine.
#[derive(Debug, thiserror::Error)]
pub enum IncidentError {
    #[error("invalid alert webhook payload: {0}")]
    InvalidWebhook(String),

    #[error("invalid RFC3339 timestamp `{timestamp}`: {reason}")]
    InvalidTimestamp { timestamp: String, reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("store mutex poisoned: {0}")]
    LockPoisoned(String),

    #[error("fork subsystem error: {0}")]
    Fork(#[from] fw_fork::ForkError),

    #[error("replay subsystem error: {0}")]
    Replay(#[from] fw_replay::ReplayError),

    #[error("gate subsystem error: {0}")]
    Gate(#[from] fw_gate::GateError),

    #[error("protocol error: {0}")]
    Protocol(#[from] fw_protocol::ProtocolError),
}

impl From<IncidentError> for fw_protocol::ProtocolError {
    fn from(err: IncidentError) -> Self {
        match err {
            IncidentError::Json(e) => fw_protocol::ProtocolError::Serialization(e.to_string()),
            IncidentError::Protocol(p) => p,
            other => fw_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
