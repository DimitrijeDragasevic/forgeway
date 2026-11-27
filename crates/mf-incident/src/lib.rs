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

/// Errors returned by the `mf-incident` webhook verifier/parser, snapshot selector,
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
    Fork(#[from] mf_fork::ForkError),

    #[error("replay subsystem error: {0}")]
    Replay(#[from] mf_replay::ReplayError),

    #[error("gate subsystem error: {0}")]
    Gate(#[from] mf_gate::GateError),

    #[error("protocol error: {0}")]
    Protocol(#[from] mf_protocol::ProtocolError),
}

impl From<IncidentError> for mf_protocol::ProtocolError {
    fn from(err: IncidentError) -> Self {
        match err {
            IncidentError::Json(e) => mf_protocol::ProtocolError::Serialization(e.to_string()),
            IncidentError::Protocol(p) => p,
            other => mf_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
