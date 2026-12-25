//! Subsystem 1 & 2: IaC plan blast-radius scorer, SQL migration linter,
//! multi-role AI review council, signed change log, asymmetric risk gate,
//! and Ed25519 DSSE / in-toto audit receipts.

use fw_protocol::ProtocolError;

pub mod ai_review;
pub mod changelog;
pub mod dsse;
pub mod iac;
pub mod migration_gov;
pub mod sql_lint;
pub mod verdict;

pub use ai_review::*;
pub use changelog::*;
pub use dsse::*;
pub use iac::*;
pub use migration_gov::*;
pub use sql_lint::*;
pub use verdict::*;

/// Errors returned by the `fw-gate` subsystem.
#[derive(Debug, thiserror::Error)]
pub enum GateError {
    #[error("invalid IaC plan JSON: {0}")]
    InvalidPlanJson(String),

    #[error("invalid SQL migration governance input: {0}")]
    InvalidMigration(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(String),

    #[error("invalid hex encoding: {0}")]
    InvalidHex(String),

    #[error("invalid base64 encoding: {0}")]
    InvalidBase64(String),

    #[error("invalid cryptographic key: {0}")]
    InvalidKey(String),

    #[error("invalid gate input: {0}")]
    InvalidInput(String),

    #[error("AI review council upstream transport error: {0}")]
    UpstreamTransport(String),

    #[error("AI review council upstream HTTP {status}: {body}")]
    UpstreamHttpStatus { status: u16, body: String },
}

impl From<GateError> for ProtocolError {
    fn from(err: GateError) -> Self {
        match err {
            GateError::Json(msg) | GateError::InvalidPlanJson(msg) => {
                ProtocolError::Serialization(msg)
            }
            other => ProtocolError::Operation(other.to_string()),
        }
    }
}
