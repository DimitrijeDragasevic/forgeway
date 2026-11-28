//! OpenTofu (`MPL-2.0`) AWS, GCP, and Azure BYOC Fork-Pool, OIDC workload identity,
//! cross-cloud node autoscaling adapter, and Flux OCI GitOps generator.

use mf_protocol::ProtocolError;

pub mod autoscaling;
pub mod aws;
pub mod azure;
pub mod flux;
pub mod gcp;
pub mod generator;
pub mod validator;

pub use autoscaling::{render_node_autoscaling_manifest, NodeAutoscalingSpec};
pub use generator::{
    estimate_base_monthly_usd, generate_cloud_plan, write_cloud_plan, CloudUpOptions,
};
pub use validator::{validate_hcl_syntax_balance, validate_yaml_manifest};

/// Errors produced by the `mf-cloud` OpenTofu & GitOps generation subsystem.
#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    #[error("invalid `{field}` value: {reason}")]
    InvalidInput { field: &'static str, reason: String },

    #[error("unsafe cloud plan path `{path}`: {reason}")]
    UnsafePath { path: String, reason: String },

    #[error("refusing to overwrite existing file `{path}` without overwrite=true")]
    FileAlreadyExists { path: String },

    #[error("HCL validation failed{context}: {reason}")]
    HclValidation { context: String, reason: String },

    #[error("YAML validation failed{context}: {reason}")]
    YamlValidation { context: String, reason: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<CloudError> for ProtocolError {
    fn from(err: CloudError) -> Self {
        match err {
            CloudError::InvalidInput { .. } => ProtocolError::InvalidConfig(err.to_string()),
            other => ProtocolError::Operation(other.to_string()),
        }
    }
}
