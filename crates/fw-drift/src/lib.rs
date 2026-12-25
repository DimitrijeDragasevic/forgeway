//! Brownfield AWS/GCP/Azure cloud discovery, drift detector, `0-diff` OpenTofu
//! `import` HCL codifier, digest-pinned Stack Catalogue, CEL-subset declarative
//! policy evaluator, and fuel-metered pure-Rust WebAssembly check runtime.

use fw_protocol::ProtocolError;

pub mod catalogue;
pub mod drift;
pub mod live_discovery;
pub mod oci_registry;
pub mod policy;
pub mod wasm_runtime;

pub use catalogue::*;
pub use drift::*;
pub use live_discovery::*;
pub use oci_registry::*;
pub use policy::*;
pub use wasm_runtime::*;

/// Errors returned by the `fw-drift` brownfield discovery, stack catalogue,
/// CEL policy engine, OCI registry client, and Wasm extension runtime subsystem.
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

    #[error("Wasm module decode error: {0}")]
    WasmDecode(String),

    #[error("Wasm runtime trap: {0}")]
    WasmTrap(String),

    #[error("Wasm OCI layout error: {0}")]
    OciLayout(String),

    #[error("OCI registry error: {0}")]
    OciRegistry(String),

    #[error("live cloud discovery error: {0}")]
    LiveDiscovery(String),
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
