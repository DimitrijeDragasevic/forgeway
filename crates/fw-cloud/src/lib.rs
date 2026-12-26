//! OpenTofu (`MPL-2.0`) AWS, GCP, and Azure BYOC Fork-Pool, OIDC workload identity,
//! cross-cloud node autoscaling adapter, and Flux OCI GitOps generator.

use fw_protocol::ProtocolError;

pub mod autoscaling;
pub mod aws;
pub mod azure;
pub mod flux;
pub mod gcp;
pub mod generator;
pub mod iac_driver;
pub mod plan_reader;
pub mod validator;

pub use autoscaling::{render_node_autoscaling_manifest, NodeAutoscalingSpec};
pub use aws::{
    render_aws_aurora_iam_files_for_engine, render_aws_serverless_files,
    render_aws_serverless_files_for_engine, render_fork_pool_aurora_addon_tf,
    render_fork_pool_aurora_addon_tf_with_kms, AwsArchitecture, AwsAuroraIamOptions,
    DEFAULT_AWS_FORK_INSTANCE_TYPE, DEFAULT_AWS_SERVERLESS_SKU,
};
pub use generator::{
    generate_aws_aurora_iam_plan, generate_aws_aurora_iam_plan_for_engine,
    generate_aws_serverless_stack, generate_aws_serverless_stack_for_engine, generate_cloud_plan,
    generate_cloud_plan_for_architecture, generate_cloud_plan_for_engine,
    generate_cloud_plan_with_aurora_addon, generate_cloud_plan_with_aurora_addon_with_kms,
    write_cloud_plan, CloudUpOptions,
};
pub use iac_driver::*;
pub use plan_reader::*;
pub use validator::{
    validate_cloudformation_yaml, validate_hcl_syntax_balance, validate_hcl_with_context,
    validate_yaml_manifest,
};

/// Errors produced by the `fw-cloud` OpenTofu & GitOps generation subsystem.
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

    #[error("IaC binary not found: {reason}")]
    IacBinaryNotFound { reason: String },

    #[error("`{path}` is {found}, but the chosen engine is {expected}")]
    IacBinaryMismatch {
        path: String,
        expected: String,
        found: String,
    },

    #[error("unreadable plan JSON: {reason}")]
    PlanJson { reason: String },

    #[error("IaC command `{command}` failed ({}): {stderr}", describe_exit(.exit_code))]
    IacCommandFailed {
        command: String,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error(
        "`{command}` printed {bytes} bytes that are not JSON. A wrapper script around the \
         engine may be adding text to its output"
    )]
    IacOutputNotJson { command: String, bytes: usize },

    #[error("{0}")]
    IacBackendConfig(String),

    #[error("`{command}` was stopped")]
    IacStopped {
        command: String,
        plan_file: StoppedPlanFile,
    },

    #[error(
        "`{command}` did not finish within {timeout} and was stopped. Raise the limit with \
         `--timeout` or `timeout` under [iac] in forgeway.toml"
    )]
    IacCommandTimeout { command: String, timeout: String },

    #[error(".terraform.lock.hcl verification failed: {reason}")]
    LockfileVerification { reason: String },

    #[error("provider archive verification failed: {reason}")]
    ArchiveVerification { reason: String },

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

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

/// How an engine command ended, in words: its exit code, or a signal when it has none.
fn describe_exit(exit_code: &Option<i32>) -> String {
    match exit_code {
        Some(code) => format!("exit code {code}"),
        None => "ended by a signal".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_engine_command_states_its_exit_in_words() {
        let failed = |exit_code| CloudError::IacCommandFailed {
            command: "tofu plan".to_string(),
            exit_code,
            stderr: "Error: boom".to_string(),
        };
        assert_eq!(
            failed(Some(1)).to_string(),
            "IaC command `tofu plan` failed (exit code 1): Error: boom"
        );
        assert_eq!(
            failed(None).to_string(),
            "IaC command `tofu plan` failed (ended by a signal): Error: boom"
        );
    }
}
