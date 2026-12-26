//! Deterministic OpenTofu & Flux cloud plan orchestrator and
//! traversal/symlink/overwrite-safe filesystem writer.

use std::fs;
use std::path::{Component, Path, PathBuf};

use fw_protocol::{sha256_hex, CloudGenerationPlan, CloudProvider, GeneratedFile, IacEngineKind};
use serde::{Deserialize, Serialize};

use crate::aws::{
    render_aws_aurora_iam_files_for_engine, render_aws_files_for_engine,
    render_aws_serverless_files_for_engine, AwsArchitecture, AwsAuroraIamOptions,
    DEFAULT_AWS_FORK_INSTANCE_TYPE,
};
use crate::azure::{render_azure_files_for_engine, DEFAULT_AZURE_FORK_INSTANCE_TYPE};
use crate::flux::{render_base_stack_manifest, render_flux_oci_sync};
use crate::gcp::{render_gcp_files_for_engine, DEFAULT_GCP_FORK_INSTANCE_TYPE};
use crate::validator::{
    is_cloudformation_template, validate_aws_kms_arn, validate_cloudformation_yaml_with_context,
    validate_control_plane_url, validate_hcl_with_context, validate_instance_type,
    validate_project_name, validate_region, validate_yaml_with_context,
};
use crate::CloudError;

fn default_control_plane_url() -> String {
    "https://control.forgeway.io".to_string()
}

/// Options driving `generate_cloud_plan` for AWS and GCP BYOC Fork-Pool generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudUpOptions {
    pub provider: CloudProvider,
    pub project_name: String,
    pub region: String,
    #[serde(default)]
    pub fork_instance_type: Option<String>,
    #[serde(default)]
    pub include_managed_k8s: bool,
    #[serde(default)]
    pub include_flux_gitops: bool,
    #[serde(default = "default_control_plane_url")]
    pub control_plane_url: String,
}

impl CloudUpOptions {
    /// Returns the effective fork VM SKU, falling back to `i4i.xlarge` on AWS,
    /// `c3-standard-4-lssd` on GCP, and `Standard_L8s_v3` on Azure.
    pub fn resolved_fork_instance_type(&self) -> &str {
        match self.fork_instance_type.as_deref() {
            Some(sku) => sku,
            None => match self.provider {
                CloudProvider::Aws => DEFAULT_AWS_FORK_INSTANCE_TYPE,
                CloudProvider::Gcp => DEFAULT_GCP_FORK_INSTANCE_TYPE,
                CloudProvider::Azure => DEFAULT_AZURE_FORK_INSTANCE_TYPE,
            },
        }
    }

    pub fn validate(&self) -> Result<(), CloudError> {
        validate_project_name(&self.project_name)?;
        validate_region(&self.region)?;
        if let Some(sku) = &self.fork_instance_type {
            validate_instance_type(sku)?;
        }
        validate_control_plane_url(&self.control_plane_url)?;
        Ok(())
    }
}

/// Generates a deterministic, validated `CloudGenerationPlan` for AWS, GCP, or Azure
/// targeting OpenTofu (`IacEngineKind::OpenTofu`). Automatically runs
/// `validate_hcl_syntax_balance` on every `.tf` file and `validate_yaml_manifest` on
/// every `.yaml` / `.yml` file before returning.
pub fn generate_cloud_plan(opts: &CloudUpOptions) -> Result<CloudGenerationPlan, CloudError> {
    generate_cloud_plan_for_engine(opts, IacEngineKind::OpenTofu)
}

/// Generates a deterministic, validated `CloudGenerationPlan` for AWS, GCP, or Azure
/// targeting `engine` (`IacEngineKind::OpenTofu` or `IacEngineKind::Terraform`).
///
/// When `engine == IacEngineKind::Terraform`, OpenTofu-only `encryption { ... }` blocks
/// are omitted from `versions.tf` so generated root modules stay inside the HCL subset
/// accepted cleanly by both OpenTofu and Terraform.
/// When both `include_managed_k8s` and `include_flux_gitops` are enabled, the pinned
/// base platform stack (`gitops/base-stack.yaml`) is included alongside Flux OCI sync.
pub fn generate_cloud_plan_for_engine(
    opts: &CloudUpOptions,
    engine: IacEngineKind,
) -> Result<CloudGenerationPlan, CloudError> {
    generate_cloud_plan_for_architecture(opts, engine, AwsArchitecture::ForkPool)
}

/// Generates a validated AWS Serverless Web stack (ARM64 Lambda container +
/// `RESPONSE_STREAM` Function URL, CloudFront `PriceClass_100` + S3 OAC, immutable ECR,
/// GitHub OIDC with both thumbprints, and single-file CloudFormation bootstrap) targeting OpenTofu.
pub fn generate_aws_serverless_stack(
    opts: &CloudUpOptions,
) -> Result<CloudGenerationPlan, CloudError> {
    generate_aws_serverless_stack_for_engine(opts, IacEngineKind::OpenTofu)
}

/// Generates a validated AWS Serverless Web stack targeting `engine` (`OpenTofu` or `Terraform`).
pub fn generate_aws_serverless_stack_for_engine(
    opts: &CloudUpOptions,
    engine: IacEngineKind,
) -> Result<CloudGenerationPlan, CloudError> {
    if opts.provider != CloudProvider::Aws {
        return Err(CloudError::InvalidInput {
            field: "provider",
            reason: "AWS serverless stack generation requires CloudProvider::Aws".to_string(),
        });
    }
    generate_cloud_plan_for_architecture(opts, engine, AwsArchitecture::ServerlessWeb)
}

/// Generates a deterministic, validated `CloudGenerationPlan` selecting `AwsArchitecture`
/// (`ServerlessWeb` vs `ForkPool`) when `opts.provider == CloudProvider::Aws`.
pub fn generate_cloud_plan_for_architecture(
    opts: &CloudUpOptions,
    engine: IacEngineKind,
    aws_arch: AwsArchitecture,
) -> Result<CloudGenerationPlan, CloudError> {
    opts.validate()?;

    let mut raw_files = match opts.provider {
        CloudProvider::Aws => match aws_arch {
            AwsArchitecture::ServerlessWeb => render_aws_serverless_files_for_engine(opts, engine),
            AwsArchitecture::ForkPool => render_aws_files_for_engine(opts, engine),
            AwsArchitecture::AuroraIam => render_aws_aurora_iam_files_for_engine(
                &AwsAuroraIamOptions {
                    project_name: opts.project_name.clone(),
                    region: opts.region.clone(),
                    source_cluster_id: format!("{}-aurora", opts.project_name),
                    kms_key_arn: None,
                },
                engine,
            ),
        },
        CloudProvider::Gcp => render_gcp_files_for_engine(opts, engine),
        CloudProvider::Azure => render_azure_files_for_engine(opts, engine),
    };

    if opts.include_flux_gitops {
        raw_files.push(render_flux_oci_sync(opts));
    }

    if opts.include_managed_k8s && opts.include_flux_gitops {
        raw_files.push(render_base_stack_manifest(opts));
    }

    raw_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut files = Vec::with_capacity(raw_files.len());
    for (relative_path, content) in raw_files {
        validate_relative_path(&relative_path)?;

        if relative_path.ends_with(".tf") || relative_path.ends_with(".tofu") {
            validate_hcl_with_context(&content, &relative_path)?;
        } else if relative_path.ends_with(".yaml") || relative_path.ends_with(".yml") {
            if is_cloudformation_template(&content) {
                validate_cloudformation_yaml_with_context(&content, &relative_path)?;
            } else {
                validate_yaml_with_context(&content, &relative_path)?;
            }
        }

        let sha256 = sha256_hex(content.as_bytes());
        files.push(GeneratedFile {
            relative_path,
            content,
            sha256,
        });
    }

    Ok(CloudGenerationPlan {
        provider: opts.provider,
        project_name: opts.project_name.clone(),
        region: opts.region.clone(),
        include_managed_k8s: opts.include_managed_k8s,
        include_flux_gitops: opts.include_flux_gitops,
        files,
    })
}

fn validate_aurora_cluster_id(cluster_id: &str) -> Result<(), CloudError> {
    let trimmed = cluster_id.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 63
        && trimmed
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase())
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !trimmed.ends_with('-')
        && !trimmed.contains("--");
    if !valid {
        return Err(CloudError::InvalidInput {
            field: "source_cluster_id",
            reason: format!(
                "`{cluster_id}` must be a valid RDS Aurora cluster ID (lowercase letters, digits, single hyphens, 1-63 chars)"
            ),
        });
    }
    Ok(())
}

/// Generates a minimal, standalone least-privilege AWS IAM OpenTofu plan for GitHub OIDC +
/// Aurora Copy-on-Write fast cloning (no EC2 fork pool created).
pub fn generate_aws_aurora_iam_plan(
    opts: &AwsAuroraIamOptions,
) -> Result<CloudGenerationPlan, CloudError> {
    generate_aws_aurora_iam_plan_for_engine(opts, IacEngineKind::OpenTofu)
}

/// Generates a minimal, standalone least-privilege AWS IAM plan targeting `engine`.
pub fn generate_aws_aurora_iam_plan_for_engine(
    opts: &AwsAuroraIamOptions,
    engine: IacEngineKind,
) -> Result<CloudGenerationPlan, CloudError> {
    validate_project_name(&opts.project_name)?;
    validate_region(&opts.region)?;
    validate_aurora_cluster_id(&opts.source_cluster_id)?;
    if let Some(ref kms) = opts.kms_key_arn {
        let k = kms.trim();
        if !k.is_empty() {
            validate_aws_kms_arn(k)?;
        }
    }

    let mut raw_files = render_aws_aurora_iam_files_for_engine(opts, engine);
    raw_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut files = Vec::with_capacity(raw_files.len());
    for (relative_path, content) in raw_files {
        validate_relative_path(&relative_path)?;
        if relative_path.ends_with(".tf") || relative_path.ends_with(".tofu") {
            validate_hcl_with_context(&content, &relative_path)?;
        }
        let sha256 = sha256_hex(content.as_bytes());
        files.push(GeneratedFile {
            relative_path,
            content,
            sha256,
        });
    }

    Ok(CloudGenerationPlan {
        provider: CloudProvider::Aws,
        project_name: opts.project_name.clone(),
        region: opts.region.clone(),
        include_managed_k8s: false,
        include_flux_gitops: false,
        files,
    })
}

/// Generates a full AWS BYOC Fork-Pool plan and attaches the least-privilege Aurora
/// Copy-on-Write fast-clone IAM policy (`infra/aws/aurora_iam.tf`) to `aws_iam_role.fork_worker`.
pub fn generate_cloud_plan_with_aurora_addon(
    opts: &CloudUpOptions,
    engine: IacEngineKind,
    aurora_source_cluster_id: &str,
) -> Result<CloudGenerationPlan, CloudError> {
    generate_cloud_plan_with_aurora_addon_with_kms(opts, engine, aurora_source_cluster_id, None)
}

/// Same as [`generate_cloud_plan_with_aurora_addon`], optionally scoping a KMS key ARN
/// for encrypted Aurora cluster clones.
pub fn generate_cloud_plan_with_aurora_addon_with_kms(
    opts: &CloudUpOptions,
    engine: IacEngineKind,
    aurora_source_cluster_id: &str,
    kms_key_arn: Option<&str>,
) -> Result<CloudGenerationPlan, CloudError> {
    if opts.provider != CloudProvider::Aws {
        return Err(CloudError::InvalidInput {
            field: "provider",
            reason: "Aurora IAM add-on requires CloudProvider::Aws".to_string(),
        });
    }
    validate_aurora_cluster_id(aurora_source_cluster_id)?;
    if let Some(arn) = kms_key_arn.map(str::trim).filter(|s| !s.is_empty()) {
        validate_aws_kms_arn(arn)?;
    }
    let mut plan = generate_cloud_plan_for_engine(opts, engine)?;
    let relative_path = "infra/aws/aurora_iam.tf".to_string();
    let content = crate::aws::render_fork_pool_aurora_addon_tf_with_kms(
        aurora_source_cluster_id.trim(),
        kms_key_arn,
    );
    validate_relative_path(&relative_path)?;
    validate_hcl_with_context(&content, &relative_path)?;
    let sha256 = sha256_hex(content.as_bytes());
    plan.files.push(GeneratedFile {
        relative_path,
        content,
        sha256,
    });
    plan.files
        .sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(plan)
}

/// Writes every `GeneratedFile` in `plan` into `output_dir`, enforcing:
/// - strict relative path validation (rejecting empty paths, absolute paths, backslashes, `.` or `..`),
/// - symlink rejection on `output_dir`, intermediate target directories, and target files,
/// - atomic preflight refusal to clobber existing files unless `overwrite == true`.
pub fn write_cloud_plan(
    plan: &CloudGenerationPlan,
    output_dir: &Path,
    overwrite: bool,
) -> Result<Vec<PathBuf>, CloudError> {
    validate_output_root(output_dir)?;

    // Phase 1: Preflight check every path, intermediate directory, and overwrite guard
    // BEFORE creating or mutating any files on disk.
    let mut resolved_targets: Vec<(Vec<String>, PathBuf, &str)> =
        Vec::with_capacity(plan.files.len());

    for file in &plan.files {
        let segments = validate_relative_path(&file.relative_path)?;
        let mut cursor = output_dir.to_path_buf();

        for dir_seg in &segments[..segments.len() - 1] {
            cursor.push(dir_seg);
            if let Ok(meta) = fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    return Err(CloudError::UnsafePath {
                        path: cursor.display().to_string(),
                        reason: "refusing to traverse symlinked target directory".to_string(),
                    });
                }
                if !meta.is_dir() {
                    return Err(CloudError::UnsafePath {
                        path: cursor.display().to_string(),
                        reason: "intermediate path exists and is not a directory".to_string(),
                    });
                }
            }
        }

        let target_path = cursor.join(&segments[segments.len() - 1]);
        if let Ok(meta) = fs::symlink_metadata(&target_path) {
            if meta.file_type().is_symlink() {
                return Err(CloudError::UnsafePath {
                    path: target_path.display().to_string(),
                    reason: "refusing to write through symlinked target file".to_string(),
                });
            }
            if meta.is_dir() {
                return Err(CloudError::UnsafePath {
                    path: target_path.display().to_string(),
                    reason: "target path is an existing directory".to_string(),
                });
            }
            if !overwrite {
                return Err(CloudError::FileAlreadyExists {
                    path: target_path.display().to_string(),
                });
            }
        }

        resolved_targets.push((segments, target_path, file.content.as_str()));
    }

    // Phase 2: Create non-symlink directories step-by-step and write all files cleanly.
    ensure_output_root_created(output_dir)?;

    let mut written_paths = Vec::with_capacity(resolved_targets.len());
    for (segments, target_path, content) in resolved_targets {
        let mut cursor = output_dir.to_path_buf();
        for dir_seg in &segments[..segments.len() - 1] {
            cursor.push(dir_seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(CloudError::UnsafePath {
                            path: cursor.display().to_string(),
                            reason: "refusing to traverse symlinked target directory".to_string(),
                        });
                    }
                    if !meta.is_dir() {
                        return Err(CloudError::UnsafePath {
                            path: cursor.display().to_string(),
                            reason: "intermediate path exists and is not a directory".to_string(),
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&cursor)?;
                }
                Err(e) => return Err(CloudError::Io(e)),
            }
        }

        fs::write(&target_path, content.as_bytes())?;
        written_paths.push(target_path);
    }

    Ok(written_paths)
}

#[cfg(target_os = "macos")]
fn is_macos_system_root_symlink(path: &Path) -> bool {
    let expected = match path.to_str() {
        Some("/var") => "private/var",
        Some("/tmp") => "private/tmp",
        Some("/etc") => "private/etc",
        _ => return false,
    };
    fs::read_link(path).is_ok_and(|target| target == Path::new(expected))
}

#[cfg(not(target_os = "macos"))]
fn is_macos_system_root_symlink(_path: &Path) -> bool {
    false
}

/// Walks `output_dir` component-by-component from root down to the leaf so symlinked
/// parent directories are always caught and rejected (without tripping over macOS
/// system root symlinks `/var -> private/var`, `/tmp -> private/tmp`, `/etc -> private/etc`).
fn walk_output_root_components(output_dir: &Path) -> Result<Vec<PathBuf>, CloudError> {
    if output_dir.as_os_str().is_empty() {
        return Err(CloudError::UnsafePath {
            path: String::new(),
            reason: "output_dir must not be empty".to_string(),
        });
    }

    let abs_target = if output_dir.is_absolute() {
        output_dir.to_path_buf()
    } else {
        std::env::current_dir()?.join(output_dir)
    };

    let mut cursor = PathBuf::new();
    let mut missing: Vec<PathBuf> = Vec::new();

    for comp in abs_target.components() {
        match comp {
            Component::Prefix(p) => cursor.push(p.as_os_str()),
            Component::RootDir => cursor.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !missing.is_empty() {
                    return Err(CloudError::UnsafePath {
                        path: output_dir.display().to_string(),
                        reason:
                            "target output directory traverses `..` through a non-existent path"
                                .to_string(),
                    });
                }
                cursor.pop();
            }
            Component::Normal(seg) => {
                cursor.push(seg);
                if !missing.is_empty() {
                    missing.push(cursor.clone());
                    continue;
                }
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            if is_macos_system_root_symlink(&cursor) {
                                continue;
                            }
                            return Err(CloudError::UnsafePath {
                                path: cursor.display().to_string(),
                                reason: "target output directory must not be or traverse a symlink"
                                    .to_string(),
                            });
                        }
                        if !meta.is_dir() {
                            return Err(CloudError::UnsafePath {
                                path: cursor.display().to_string(),
                                reason: "target output directory path is not a directory"
                                    .to_string(),
                            });
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        missing.push(cursor.clone());
                    }
                    Err(e) => return Err(CloudError::Io(e)),
                }
            }
        }
    }

    Ok(missing)
}

fn validate_output_root(output_dir: &Path) -> Result<(), CloudError> {
    let _ = walk_output_root_components(output_dir)?;
    Ok(())
}

fn ensure_output_root_created(output_dir: &Path) -> Result<(), CloudError> {
    let missing = walk_output_root_components(output_dir)?;
    for dir in missing {
        fs::create_dir(&dir)?;
    }
    Ok(())
}

fn validate_relative_path(rel: &str) -> Result<Vec<String>, CloudError> {
    if rel.is_empty() || rel.ends_with('/') || rel.contains('\\') || rel.contains('\0') {
        return Err(CloudError::UnsafePath {
            path: rel.to_string(),
            reason: "relative_path must be a clean POSIX relative file path".to_string(),
        });
    }

    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(CloudError::UnsafePath {
            path: rel.to_string(),
            reason: "absolute relative_path is forbidden".to_string(),
        });
    }

    let mut segments = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(os) => {
                let Some(seg) = os.to_str() else {
                    return Err(CloudError::UnsafePath {
                        path: rel.to_string(),
                        reason: "non-UTF-8 path segment".to_string(),
                    });
                };
                if seg.is_empty() || seg == "." || seg == ".." {
                    return Err(CloudError::UnsafePath {
                        path: rel.to_string(),
                        reason: "dot or parent traversal segment is forbidden".to_string(),
                    });
                }
                segments.push(seg.to_string());
            }
            Component::ParentDir => {
                return Err(CloudError::UnsafePath {
                    path: rel.to_string(),
                    reason: "`..` directory traversal is forbidden".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {
                return Err(CloudError::UnsafePath {
                    path: rel.to_string(),
                    reason: "non-normal path component is forbidden".to_string(),
                });
            }
        }
    }

    if segments.is_empty() {
        return Err(CloudError::UnsafePath {
            path: rel.to_string(),
            reason: "relative_path has zero segments".to_string(),
        });
    }

    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn write_cloud_plan_rejects_symlinked_ancestor_even_with_existing_child_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        let existing_child = outside.join("child");
        fs::create_dir_all(&existing_child).unwrap();
        let symlink_parent = tmp.path().join("link-parent");
        std::os::unix::fs::symlink(&outside, &symlink_parent).unwrap();

        let opts = CloudUpOptions {
            provider: CloudProvider::Aws,
            project_name: "symtest".to_string(),
            region: "us-east-1".to_string(),
            fork_instance_type: None,
            include_managed_k8s: false,
            include_flux_gitops: false,
            control_plane_url: "https://control.forgeway.io".to_string(),
        };
        let plan = generate_cloud_plan(&opts).unwrap();

        for bad_out in [
            symlink_parent.join("child"),
            symlink_parent.join("child").join("nested-out"),
        ] {
            let err = write_cloud_plan(&plan, &bad_out, true).unwrap_err();
            assert!(matches!(err, CloudError::UnsafePath { .. }), "{err:?}");
        }
        assert!(
            fs::read_dir(&existing_child).unwrap().next().is_none(),
            "outside directory must remain untouched"
        );
    }

    #[test]
    fn aurora_addon_with_kms_emits_kms_policy_and_rejects_invalid_arn() {
        let opts = CloudUpOptions {
            provider: CloudProvider::Aws,
            project_name: "kmstest".to_string(),
            region: "us-east-1".to_string(),
            fork_instance_type: None,
            include_managed_k8s: false,
            include_flux_gitops: false,
            control_plane_url: "https://control.forgeway.io".to_string(),
        };
        let kms_arn = "arn:aws:kms:us-east-1:123456789012:key/1234abcd-12ab-34cd-56ef-1234567890ab";
        let plan = generate_cloud_plan_with_aurora_addon_with_kms(
            &opts,
            IacEngineKind::OpenTofu,
            "prod-orders",
            Some(kms_arn),
        )
        .unwrap();
        let addon = plan
            .files
            .iter()
            .find(|f| f.relative_path == "infra/aws/aurora_iam.tf")
            .expect("aurora_iam.tf generated");
        assert!(addon.content.contains("UseAuroraCloneKmsKey"));
        assert!(addon.content.contains(kms_arn));
        assert!(addon.content.contains("kms:ViaService"));

        for bad_arn in [
            "not-an-arn\"; resource \"evil\" {}",
            "arn:aws:kms:us-east-1:123456789012:key/${file(\"/etc/passwd\")}",
            "arn:aws:kms:*",
        ] {
            let err = generate_cloud_plan_with_aurora_addon_with_kms(
                &opts,
                IacEngineKind::OpenTofu,
                "prod-orders",
                Some(bad_arn),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("invalid AWS KMS key ARN"),
                "bad ARN `{bad_arn}` produced unexpected error: {err}"
            );
        }
    }
}
