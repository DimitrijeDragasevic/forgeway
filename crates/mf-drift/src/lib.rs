//! Phase 3 Subsystem 4: Brownfield AWS/GCP cloud discovery, drift detector,
//! `0-diff` OpenTofu `import` HCL codifier, digest-pinned Stack Catalogue, and
//! CEL-subset declarative policy check evaluator.

use mf_protocol::ProtocolError;

pub mod catalogue;
pub mod drift;
pub mod policy;

pub use catalogue::*;
pub use drift::*;
pub use policy::*;

/// Errors returned by the `mf-drift` brownfield discovery, stack catalogue,
/// CEL policy engine, and Wasm extension verification subsystem.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DriftError {
    #[error("invalid cloud inventory JSON: {0}")]
    InvalidInventoryJson(String),

    #[error("invalid OpenTofu/Terraform state JSON: {0}")]
    InvalidStateJson(String),

    #[error("invalid cloud resource snapshot: {0}")]
    InvalidResource(String),

    #[error("stack catalogue audit failed: {0}")]
    CatalogueAuditFailed(String),

    #[error("CEL policy syntax error: {0}")]
    PolicySyntax(String),

    #[error("CEL policy evaluation error: {0}")]
    PolicyEval(String),

    #[error("Wasm extension verification failed for `{extension}`: {reason}")]
    WasmVerificationFailed { extension: String, reason: String },
}

impl From<DriftError> for ProtocolError {
    fn from(err: DriftError) -> Self {
        match err {
            DriftError::InvalidInventoryJson(_) | DriftError::InvalidStateJson(_) => {
                ProtocolError::Serialization(err.to_string())
            }
            DriftError::PolicySyntax(_) => ProtocolError::InvalidConfig(err.to_string()),
            other => ProtocolError::Operation(other.to_string()),
        }
    }
}
