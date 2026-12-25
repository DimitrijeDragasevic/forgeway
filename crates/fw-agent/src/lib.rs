//! Phase 3 Subsystem 2 & 5: Network-denied agent sandbox builder & live OS
//! process executor (`Seatbelt` / `bubblewrap` / microVM), base-branch policy &
//! untrusted input quarantine, PR-only tool guard, BYOK Model Gateway with OTel
//! GenAI telemetry, and autonomous Fork-Fix-Prove-PR remediation loop.

pub mod auto_measure;
pub mod autonomous;
pub mod diff_mutator;
pub mod executor;
pub mod gateway;
pub mod git_driver;
pub mod node_probe;
pub mod quarantine;
pub mod sandbox;
pub mod tools;

pub use auto_measure::*;
pub use autonomous::*;
pub use diff_mutator::*;
pub use executor::*;
pub use gateway::*;
pub use git_driver::*;
pub use node_probe::*;
pub use quarantine::*;
pub use sandbox::*;
pub use tools::*;

/// Errors emitted by the Forgeway agent sandbox, live executor, quarantine pipeline,
/// tool guard, BYOK model gateway, and autonomous remediation loop.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("invalid sandbox worktree `{path}`: {reason}")]
    InvalidWorktree { path: String, reason: String },

    #[error("invalid sandbox command: {0}")]
    InvalidSandboxCommand(String),

    #[error("unsupported sandbox runtime: {0}")]
    UnsupportedRuntime(String),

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

    #[error("invalid agent remediation plan: {0}")]
    InvalidRemediationPlan(String),

    #[error(
        "sandboxed verification failed (exit_code={exit_code:?}, timed_out={timed_out}): {stderr}"
    )]
    VerificationFailed {
        exit_code: Option<i32>,
        timed_out: bool,
        stdout: String,
        stderr: String,
    },

    #[error("fork error: {0}")]
    Fork(#[from] fw_fork::ForkError),

    #[error("forge error: {0}")]
    Forge(#[from] fw_forge_mcp::ForgeMcpError),

    #[error("protocol error: {0}")]
    Protocol(#[from] fw_protocol::ProtocolError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl From<AgentError> for fw_protocol::ProtocolError {
    fn from(err: AgentError) -> Self {
        match err {
            AgentError::Protocol(inner) => inner,
            other => fw_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
