//! Deterministic OpenTofu & Flux cloud plan orchestrator, SKU cost estimator,
//! and traversal/symlink/overwrite-safe filesystem writer.

use std::fs;
use std::path::{Component, Path, PathBuf};

use mf_protocol::{sha256_hex, CloudGenerationPlan, CloudProvider, GeneratedFile, IacEngineKind};
use serde::{Deserialize, Serialize};

use crate::aws::{render_aws_files_for_engine, DEFAULT_AWS_FORK_INSTANCE_TYPE};
use crate::azure::{render_azure_files_for_engine, DEFAULT_AZURE_FORK_INSTANCE_TYPE};
use crate::flux::{render_base_stack_manifest, render_flux_oci_sync};
use crate::gcp::{render_gcp_files_for_engine, DEFAULT_GCP_FORK_INSTANCE_TYPE};
use crate::validator::{
    validate_control_plane_url, validate_hcl_with_context, validate_instance_type,
    validate_project_name, validate_region, validate_yaml_with_context,
};
use crate::CloudError;

fn default_control_plane_url() -> String {
    "https://control.makefast.io".to_string()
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

/// Estimates monthly baseline infrastructure USD (`730` hrs/month) from the chosen
/// Fork-Pool NVMe SKU, outbound NAT networking, and optional managed K8s control plane.
pub fn estimate_base_monthly_usd(
    provider: CloudProvider,
    instance_sku: &str,
    include_managed_k8s: bool,
) -> f64 {
    let instance_monthly = match provider {
        CloudProvider::Aws => estimate_aws_sku_monthly(instance_sku),
        CloudProvider::Gcp => estimate_gcp_sku_monthly(instance_sku),
        CloudProvider::Azure => estimate_azure_sku_monthly(instance_sku),
    };

    let nat_monthly = match provider {
        CloudProvider::Aws => 32.85,   // AWS NAT Gateway ~$0.045/hr * 730h
        CloudProvider::Gcp => 32.12,   // Cloud NAT ~$0.044/hr * 730h
        CloudProvider::Azure => 32.85, // Azure NAT Gateway Standard ~$0.045/hr * 730h
    };

    // Managed EKS / GKE / AKS Standard control plane ($0.10/hr * 730h = $73.00/mo) + baseline node.
    let k8s_monthly = if include_managed_k8s {
        match provider {
            CloudProvider::Aws => 73.00,
            CloudProvider::Gcp => 170.82, // GKE control plane ($73.00) + e2-standard-4 sys node ($97.82)
            CloudProvider::Azure => 239.44, // AKS Standard tier ($73.00) + Standard_D4ds_v5 sys node ($166.44)
        }
    } else {
        0.0
    };

    let raw = instance_monthly + nat_monthly + k8s_monthly;
    (raw * 100.0).round() / 100.0
}

fn estimate_aws_sku_monthly(sku: &str) -> f64 {
    match sku {
        "i4i.large" => 125.20,
        "i4i.xlarge" => 250.39,
        "i4i.2xlarge" => 500.78,
        "i4i.4xlarge" => 1001.56,
        "i4i.8xlarge" => 2003.12,
        "i3en.large" => 164.98,
        "i3en.xlarge" => 329.96,
        "c6id.large" => 73.58,
        "c6id.xlarge" => 147.17,
        "c6id.2xlarge" => 294.34,
        "m6id.large" => 86.65,
        "m6id.xlarge" => 173.30,
        "m6id.2xlarge" => 346.60,
        other => match other.rsplit('.').next().unwrap_or("") {
            "medium" => 40.00,
            "large" => 110.00,
            "xlarge" => 220.00,
            "2xlarge" => 440.00,
            "4xlarge" => 880.00,
            "8xlarge" => 1760.00,
            _ => 250.39,
        },
    }
}

fn estimate_gcp_sku_monthly(sku: &str) -> f64 {
    match sku {
        "c3-standard-4-lssd" => 188.34,
        "c3-standard-8-lssd" => 376.68,
        "c3-standard-22-lssd" => 1035.87,
        "c3-standard-44-lssd" => 2071.74,
        "c3d-standard-4-lssd" => 169.50,
        "c3d-standard-8-lssd" => 339.01,
        "n2-standard-4" => 141.76,
        "n2-standard-8" => 283.52,
        other => {
            // Parse vCPU count segment (e.g. `*-4` or `*-8-lssd`) if present.
            let vcpus = other
                .split('-')
                .find_map(|seg| seg.parse::<u32>().ok())
                .unwrap_or(4);
            (vcpus as f64) * 47.085
        }
    }
}

fn estimate_azure_sku_monthly(sku: &str) -> f64 {
    match sku {
        "Standard_L8s_v3" => 455.52,
        "Standard_L16s_v3" => 911.04,
        "Standard_L32s_v3" => 1822.08,
        "Standard_L8as_v3" => 405.88,
        "Standard_L16as_v3" => 811.76,
        "Standard_D4ds_v5" => 166.44,
        "Standard_D8ds_v5" => 332.88,
        "Standard_D16ds_v5" => 665.76,
        other => {
            let stripped = other.strip_prefix("Standard_").unwrap_or(other);
            let digits: String = stripped
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let vcpus = digits.parse::<u32>().unwrap_or(8);
            (vcpus as f64) * 56.94
        }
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
/// accepted cleanly by both OpenTofu and Terraform (`product-plan.md §3.2`).
/// When both `include_managed_k8s` and `include_flux_gitops` are enabled, the pinned
/// base platform stack (`gitops/base-stack.yaml`) is included alongside Flux OCI sync.
pub fn generate_cloud_plan_for_engine(
    opts: &CloudUpOptions,
    engine: IacEngineKind,
) -> Result<CloudGenerationPlan, CloudError> {
    opts.validate()?;

    let mut raw_files = match opts.provider {
        CloudProvider::Aws => render_aws_files_for_engine(opts, engine),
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

        if relative_path.ends_with(".tf") {
            validate_hcl_with_context(&content, &relative_path)?;
        } else if relative_path.ends_with(".yaml") || relative_path.ends_with(".yml") {
            validate_yaml_with_context(&content, &relative_path)?;
        }

        let sha256 = sha256_hex(content.as_bytes());
        files.push(GeneratedFile {
            relative_path,
            content,
            sha256,
        });
    }

    let estimated_base_monthly_usd = estimate_base_monthly_usd(
        opts.provider,
        opts.resolved_fork_instance_type(),
        opts.include_managed_k8s,
    );

    Ok(CloudGenerationPlan {
        provider: opts.provider,
        project_name: opts.project_name.clone(),
        region: opts.region.clone(),
        include_managed_k8s: opts.include_managed_k8s,
        include_flux_gitops: opts.include_flux_gitops,
        estimated_base_monthly_usd,
        files,
    })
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

fn validate_output_root(output_dir: &Path) -> Result<(), CloudError> {
    if output_dir.as_os_str().is_empty() {
        return Err(CloudError::UnsafePath {
            path: String::new(),
            reason: "output_dir must not be empty".to_string(),
        });
    }

    // Check `output_dir` itself (if present) or its deepest existing ancestor so we reject
    // symlinked target roots (including dangling symlinks) without tripping over OS-level
    // `/var -> /private/var` system links above `tempdir()` on macOS.
    for ancestor in output_dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CloudError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "target output directory must not be a symlink".to_string(),
                    });
                }
                if !meta.is_dir() {
                    return Err(CloudError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "target output directory path is not a directory".to_string(),
                    });
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(CloudError::Io(e)),
        }
    }

    Ok(())
}

fn ensure_output_root_created(output_dir: &Path) -> Result<(), CloudError> {
    let mut missing: Vec<&Path> = Vec::new();
    for ancestor in output_dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CloudError::UnsafePath {
                        path: ancestor.display().to_string(),
                        reason: "target output directory must not be a symlink".to_string(),
                    });
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing.push(ancestor),
            Err(e) => return Err(CloudError::Io(e)),
        }
    }
    for dir in missing.into_iter().rev() {
        fs::create_dir(dir)?;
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
