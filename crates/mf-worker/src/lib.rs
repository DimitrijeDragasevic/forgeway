//! Phase 3 Subsystem 3: Outbound-only VPC Cluster Agent daemon verifying
//! Ed25519 `SignedJobEnvelope`s and executing live multi-fork proof & incident
//! reproduction jobs end-to-end.

pub mod client;
pub mod daemon;
pub mod process_guard;

pub use client::*;
pub use daemon::*;
pub use process_guard::*;

/// Errors returned by the outbound VPC cluster worker client, RAII service
/// process launcher, and cryptographically verified job execution daemon.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("invalid worker configuration: {0}")]
    InvalidConfig(String),

    #[error("invalid URI `{uri}`: {reason}")]
    InvalidUri { uri: String, reason: String },

    #[error("HTTP message construction error: {0}")]
    HttpBuild(String),

    #[error("HTTP transport error communicating with `{target}`: {reason}")]
    HttpTransport { target: String, reason: String },

    #[error("unexpected HTTP status {status} from `{endpoint}`: {body}")]
    HttpStatus {
        endpoint: String,
        status: u16,
        body: String,
    },

    #[error("HTTP response body exceeded {max_bytes} byte limit")]
    ResponseTooLarge { max_bytes: usize },

    #[error("failed to spawn service process `{command}`: {reason}")]
    ProcessSpawn { command: String, reason: String },

    #[error("service process `{command}` exited prematurely ({status}) before becoming healthy")]
    ProcessExitedEarly { command: String, status: String },

    #[error(
        "service health probe `{url}` timed out after {timeout_ms}ms (last error: {last_error})"
    )]
    HealthCheckTimeout {
        url: String,
        timeout_ms: u64,
        last_error: String,
    },

    #[error("background task join error: {0}")]
    TaskJoin(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("control-plane error: {0}")]
    Control(#[from] mf_control::ControlError),

    #[error("CoW fork error: {0}")]
    Fork(#[from] mf_fork::ForkError),

    #[error("replay engine error: {0}")]
    Replay(#[from] mf_replay::ReplayError),

    #[error("risk gate / DSSE error: {0}")]
    Gate(#[from] mf_gate::GateError),

    #[error("state store error: {0}")]
    StateStore(#[from] mf_forge_mcp::ForgeMcpError),

    #[error("incident reproduction error: {0}")]
    Incident(#[from] mf_incident::IncidentError),

    #[error("protocol error: {0}")]
    Protocol(#[from] mf_protocol::ProtocolError),
}

impl From<WorkerError> for mf_protocol::ProtocolError {
    fn from(err: WorkerError) -> Self {
        match err {
            WorkerError::InvalidConfig(msg) => mf_protocol::ProtocolError::InvalidConfig(msg),
            WorkerError::Json(e) => mf_protocol::ProtocolError::Serialization(e.to_string()),
            WorkerError::Protocol(p) => p,
            other => mf_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
