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
    Control(#[from] fw_control::ControlError),

    #[error("CoW fork error: {0}")]
    Fork(#[from] fw_fork::ForkError),

    #[error("replay engine error: {0}")]
    Replay(#[from] fw_replay::ReplayError),

    #[error("risk gate / DSSE error: {0}")]
    Gate(#[from] fw_gate::GateError),

    #[error("state store error: {0}")]
    StateStore(#[from] fw_forge_mcp::ForgeMcpError),

    #[error("incident reproduction error: {0}")]
    Incident(#[from] fw_incident::IncidentError),

    #[error("protocol error: {0}")]
    Protocol(#[from] fw_protocol::ProtocolError),
}

impl From<WorkerError> for fw_protocol::ProtocolError {
    fn from(err: WorkerError) -> Self {
        match err {
            WorkerError::InvalidConfig(msg) => fw_protocol::ProtocolError::InvalidConfig(msg),
            WorkerError::Json(e) => fw_protocol::ProtocolError::Serialization(e.to_string()),
            WorkerError::Protocol(p) => p,
            other => fw_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
