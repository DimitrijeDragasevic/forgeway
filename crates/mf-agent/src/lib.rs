//! Phase 3 Subsystem 2: Network-denied agent sandbox builder (`Seatbelt` /
//! `bubblewrap` / microVM), base-branch policy & untrusted input quarantine,
//! PR-only tool guard, and BYOK Model Gateway with OTel GenAI telemetry.

pub mod gateway;
pub mod quarantine;
pub mod sandbox;
pub mod tools;

pub use gateway::*;
pub use quarantine::*;
pub use sandbox::*;
pub use tools::*;

/// Errors emitted by the Makefast agent sandbox, quarantine pipeline, tool guard,
/// and BYOK model gateway.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("invalid sandbox worktree `{path}`: {reason}")]
    InvalidWorktree { path: String, reason: String },

    #[error("invalid sandbox command: {0}")]
    InvalidSandboxCommand(String),

    #[error("invalid or untrusted base policy: {0}")]
    InvalidBasePolicy(String),

    #[error("forbidden write boundary: {0}")]
    ForbiddenWriteBoundary(String),

    #[error("unauthorized agent tool `{tool}`: {reason}")]
    UnauthorizedTool { tool: String, reason: String },

    #[error("invalid model gateway configuration: {0}")]
    InvalidGatewayConfig(String),

    #[error("model gateway transport error: {0}")]
    GatewayTransport(String),

    #[error("model gateway response exceeded {limit_bytes} byte limit")]
    ResponseTooLarge { limit_bytes: usize },

    #[error("model gateway upstream HTTP {status}: {body}")]
    GatewayHttpStatus { status: u16, body: String },

    #[error("invalid model provider payload ({provider}): {reason}")]
    InvalidProviderPayload { provider: String, reason: String },

    #[error("protocol error: {0}")]
    Protocol(#[from] mf_protocol::ProtocolError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl From<AgentError> for mf_protocol::ProtocolError {
    fn from(err: AgentError) -> Self {
        match err {
            AgentError::Protocol(inner) => inner,
            other => mf_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
