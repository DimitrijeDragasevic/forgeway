//! Phase 3 Subsystem 1 & 5: GitHub Actions workflow parser & complete `${{ }}`
//! expression evaluator, CoW step-snapshot runner, local OIDC/cache stand-in
//! server, SLSA v1.0 provenance attestation generator, and recorded workflow
//! replay + isolation runtime driver.

mod crypto;
pub mod executor;
pub mod expr;
pub mod optimizer;
pub mod reapi_cache;
pub mod runtime;
pub mod slsa;
pub mod standin;
pub mod workflow;

pub use executor::*;
pub use expr::*;
pub use optimizer::*;
pub use reapi_cache::*;
pub use runtime::*;
pub use slsa::*;
pub use standin::*;
pub use workflow::*;

/// Errors returned by the `mf-runner` workflow parser, expression evaluator,
/// local Actions stand-in server, job executor, SLSA provenance verifier, and
/// recorded workflow replay driver.
#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("expression syntax error: {0}")]
    ExpressionSyntax(String),

    #[error("expression evaluation error: {0}")]
    ExpressionEval(String),

    #[error("workflow parse error: {0}")]
    WorkflowParse(String),

    #[error("workflow DAG error: {0}")]
    WorkflowDag(String),

    #[error("unknown workflow job `{0}`")]
    UnknownJob(String),

    #[error("invalid resume step {step} for job `{job_id}` (total steps: {total_steps})")]
    InvalidResumeStep {
        job_id: String,
        step: usize,
        total_steps: usize,
    },

    #[error("missing step snapshot directory `{0}`")]
    MissingSnapshot(String),

    #[error("actions stand-in server error: {0}")]
    StandinServer(String),

    #[error("REAPI build cache error: {0}")]
    ReapiCache(String),

    #[error("invalid isolation runtime specification: {0}")]
    InvalidRuntimeSpec(String),

    #[error("invalid recorded workflow bundle: {0}")]
    InvalidRecordingBundle(String),

    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("invalid hex encoding: {0}")]
    InvalidHex(String),

    #[error("invalid base64 encoding: {0}")]
    InvalidBase64(String),

    #[error("fork/snapshot error: {0}")]
    Fork(#[from] mf_fork::ForkError),

    #[error("gate error: {0}")]
    Gate(#[from] mf_gate::GateError),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl From<RunnerError> for mf_protocol::ProtocolError {
    fn from(err: RunnerError) -> Self {
        match err {
            RunnerError::Json(e) => mf_protocol::ProtocolError::Serialization(e.to_string()),
            other => mf_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
