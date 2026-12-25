//! Model-Based Testing (MBT) suite for `crates/fw-cloud`.
//!
//! Covers three stateful / reference-model domains on real temp workspaces:
//! 1. `CloudPlanGenerator` Workspace Write, Overwrite, Conflict & Symlink-Confinement State Machine
//! 2. `PlanReader` Secret Redaction, Blast-Radius & Markdown Truncation Oracle
//! 3. Cross-Cloud `NodeAutoscalingSpec` Reference Model (AWS Karpenter, GCP ComputeClass, Azure AKS NAP)

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use fw_cloud::{
    generate_cloud_plan_for_architecture, read_plan_json, render_node_autoscaling_manifest,
    validate_cloudformation_yaml, validate_hcl_with_context, validate_yaml_manifest,
    write_cloud_plan, AwsArchitecture, CloudError, CloudUpOptions, NodeAutoscalingSpec, PlanCounts,
};
use fw_gate::{is_stateful_resource_type, score_plan_json};
use fw_protocol::{sha256_hex, CloudProvider, IacEngineKind, RiskLevel};
use proptest::prelude::*;
use serde_json::{json, Map, Value};

// ============================================================================
// Shared Strategies
// ============================================================================

fn arb_provider() -> impl Strategy<Value = CloudProvider> {
    prop_oneof![
        Just(CloudProvider::Aws),
        Just(CloudProvider::Gcp),
        Just(CloudProvider::Azure),
    ]
}

fn arb_engine() -> impl Strategy<Value = IacEngineKind> {
    prop_oneof![
        Just(IacEngineKind::OpenTofu),
        Just(IacEngineKind::Terraform),
    ]
}

fn arb_aws_arch() -> impl Strategy<Value = AwsArchitecture> {
    prop_oneof![
        Just(AwsArchitecture::ForkPool),
        Just(AwsArchitecture::ServerlessWeb),
        Just(AwsArchitecture::AuroraIam),
    ]
}

fn arb_project_name() -> impl Strategy<Value = String> {
    prop_oneof!["[a-z0-9]{1,8}", "[a-z0-9][a-z0-9-]{0,18}[a-z0-9]"]
}

fn default_region(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::Aws => "us-east-1",
        CloudProvider::Gcp => "us-central1",
        CloudProvider::Azure => "eastus2",
    }
}

fn make_opts(
    provider: CloudProvider,
    project_name: String,
    include_managed_k8s: bool,
    include_flux_gitops: bool,
) -> CloudUpOptions {
    CloudUpOptions {
        provider,
        project_name,
        region: default_region(provider).to_string(),
        fork_instance_type: None,
        include_managed_k8s,
        include_flux_gitops,
        control_plane_url: "https://control.forgeway.io".to_string(),
    }
}

// ============================================================================
// 1. CloudPlanGenerator Workspace Write, Overwrite, Conflict & Symlink-Confinement MBT
// ============================================================================

#[derive(Debug, Clone)]
enum SymlinkEscapeKind {
    /// Replace or place a symlink at a target generated file pointing outside workspace.
    TargetFile { rel_path: &'static str },
    /// Replace an intermediate directory with a symlink pointing outside workspace.
    IntermediateDir { rel_dir: &'static str },
    /// Remove all previously injected symlinks so subsequent steps can test clean recovery.
    CleanupSymlinks,
}

#[derive(Debug, Clone)]
enum WorkspaceAction {
    GenerateStack {
        provider: CloudProvider,
        aws_arch: AwsArchitecture,
        engine: IacEngineKind,
        project_name: String,
        include_managed_k8s: bool,
        include_flux_gitops: bool,
        overwrite: bool,
    },
    UserModifyFile {
        file_selector: usize,
        edit_nonce: u32,
    },
    InjectSymlinkEscape(SymlinkEscapeKind),
    SwitchProviderOrEngine {
        provider: CloudProvider,
        engine: IacEngineKind,
        include_managed_k8s: bool,
        include_flux_gitops: bool,
        overwrite: bool,
    },
    AttemptWriteThroughSymlinkedRoot {
        provider: CloudProvider,
        engine: IacEngineKind,
        nested_subdir: bool,
        overwrite: bool,
    },
    ValidateGeneratedWorkspace,
}

fn arb_symlink_escape() -> impl Strategy<Value = SymlinkEscapeKind> {
    prop_oneof![
        prop_oneof![
            Just("infra/aws/versions.tf"),
            Just("infra/gcp/versions.tf"),
            Just("infra/azure/versions.tf"),
            Just("gitops/flux-oci-sync.yaml"),
            Just("k8s/karpenter-nodepool.yaml"),
        ]
        .prop_map(|rel_path| SymlinkEscapeKind::TargetFile { rel_path }),
        prop_oneof![
            Just("infra/aws"),
            Just("infra/gcp"),
            Just("infra/azure"),
            Just("gitops"),
            Just("k8s"),
        ]
        .prop_map(|rel_dir| SymlinkEscapeKind::IntermediateDir { rel_dir }),
        Just(SymlinkEscapeKind::CleanupSymlinks),
    ]
}

fn arb_workspace_action() -> impl Strategy<Value = WorkspaceAction> {
    prop_oneof![
        4 => (
            arb_provider(),
            arb_aws_arch(),
            arb_engine(),
            arb_project_name(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        )
            .prop_map(
                |(
                    provider,
                    aws_arch,
                    engine,
                    project_name,
                    include_managed_k8s,
                    include_flux_gitops,
                    overwrite,
                )| WorkspaceAction::GenerateStack {
                    provider,
                    aws_arch,
                    engine,
                    project_name,
                    include_managed_k8s,
                    include_flux_gitops,
                    overwrite,
                },
            ),
        2 => (0usize..32, any::<u32>()).prop_map(|(file_selector, edit_nonce)| {
            WorkspaceAction::UserModifyFile {
                file_selector,
                edit_nonce,
            }
        }),
        2 => arb_symlink_escape().prop_map(WorkspaceAction::InjectSymlinkEscape),
        2 => (
            arb_provider(),
            arb_engine(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        )
            .prop_map(
                |(provider, engine, include_managed_k8s, include_flux_gitops, overwrite)| {
                    WorkspaceAction::SwitchProviderOrEngine {
                        provider,
                        engine,
                        include_managed_k8s,
                        include_flux_gitops,
                        overwrite,
                    }
                },
            ),
        2 => (arb_provider(), arb_engine(), any::<bool>(), any::<bool>()).prop_map(
            |(provider, engine, nested_subdir, overwrite)| {
                WorkspaceAction::AttemptWriteThroughSymlinkedRoot {
                    provider,
                    engine,
                    nested_subdir,
                    overwrite,
                }
            },
        ),
        2 => Just(WorkspaceAction::ValidateGeneratedWorkspace),
    ]
}

struct GenerateRequest {
    provider: CloudProvider,
    aws_arch: AwsArchitecture,
    engine: IacEngineKind,
    project_name: String,
    include_managed_k8s: bool,
    include_flux_gitops: bool,
    overwrite: bool,
}

#[derive(Debug, Clone)]
struct OracleFileEntry {
    content: Vec<u8>,
    is_generated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteOutcomeExpectation {
    Ok,
    UnsafePath,
    FileAlreadyExists,
}

/// Independent reference model of the on-disk cloud workspace and external confinement sentinel.
struct CloudWorkspaceOracle {
    workspace_dir: PathBuf,
    outside_dir: PathBuf,
    outside_sentinel_path: PathBuf,
    outside_sentinel_bytes: Vec<u8>,
    /// Ground-truth regular files inside `workspace_dir` keyed by clean POSIX relative path.
    files: BTreeMap<String, OracleFileEntry>,
    /// Active injected file symlinks (POSIX relative path).
    file_symlinks: BTreeSet<String>,
    /// Active injected directory symlinks (POSIX relative dir path).
    dir_symlinks: BTreeSet<String>,
    /// Last active project name (used by `SwitchProviderOrEngine`).
    active_project: String,
}

impl CloudWorkspaceOracle {
    fn new(root: &Path) -> Self {
        let workspace_dir = root.join("workspace");
        let outside_dir = root.join("outside");
        fs::create_dir_all(&workspace_dir).expect("create workspace dir");
        fs::create_dir_all(&outside_dir).expect("create outside dir");
        let outside_sentinel_path = outside_dir.join("sentinel.txt");
        let outside_sentinel_bytes = b"OUTSIDE-SENTINEL-DO-NOT-TOUCH\n".to_vec();
        fs::write(&outside_sentinel_path, &outside_sentinel_bytes).expect("write outside sentinel");

        Self {
            workspace_dir,
            outside_dir,
            outside_sentinel_path,
            outside_sentinel_bytes,
            files: BTreeMap::new(),
            file_symlinks: BTreeSet::new(),
            dir_symlinks: BTreeSet::new(),
            active_project: "mbt-alpha".to_string(),
        }
    }

    /// Independent specification of the exact sorted relative paths that `generate_cloud_plan_for_architecture`
    /// must produce for any `(provider, aws_arch, include_managed_k8s, include_flux_gitops)` tuple.
    fn expected_relative_paths(
        provider: CloudProvider,
        aws_arch: AwsArchitecture,
        include_managed_k8s: bool,
        include_flux_gitops: bool,
    ) -> Vec<String> {
        let mut paths: Vec<&'static str> = match provider {
            CloudProvider::Aws => match aws_arch {
                AwsArchitecture::ServerlessWeb => vec![
                    "infra/aws/backend.tf",
                    "infra/aws/versions.tf",
                    "infra/aws/variables.tf",
                    "infra/aws/serverless_web.tf",
                    "infra/aws/outputs.tf",
                    "infra/aws/cloudformation-serverless.yaml",
                ],
                AwsArchitecture::ForkPool => {
                    let mut v = vec![
                        "infra/aws/backend.tf",
                        "infra/aws/versions.tf",
                        "infra/aws/variables.tf",
                        "infra/aws/fork_pool.tf",
                        "infra/aws/outputs.tf",
                    ];
                    if include_managed_k8s {
                        v.push("infra/aws/eks_karpenter.tf");
                        v.push("k8s/karpenter-nodepool.yaml");
                    }
                    v
                }
                AwsArchitecture::AuroraIam => vec![
                    "infra/aws/backend.tf",
                    "infra/aws/versions.tf",
                    "infra/aws/variables.tf",
                    "infra/aws/aurora_iam.tf",
                    "infra/aws/outputs.tf",
                ],
            },
            CloudProvider::Gcp => {
                let mut v = vec![
                    "infra/gcp/versions.tf",
                    "infra/gcp/variables.tf",
                    "infra/gcp/fork_pool.tf",
                    "infra/gcp/outputs.tf",
                ];
                if include_managed_k8s {
                    v.push("infra/gcp/gke_dataplane_v2.tf");
                    v.push("k8s/compute-class.yaml");
                }
                v
            }
            CloudProvider::Azure => {
                let mut v = vec![
                    "infra/azure/versions.tf",
                    "infra/azure/variables.tf",
                    "infra/azure/network.tf",
                    "infra/azure/oidc_identity.tf",
                    "infra/azure/fork_pool.tf",
                    "infra/azure/outputs.tf",
                ];
                if include_managed_k8s {
                    v.push("infra/azure/aks.tf");
                }
                v
            }
        };

        if include_flux_gitops {
            paths.push("gitops/flux-oci-sync.yaml");
        }
        if include_managed_k8s && include_flux_gitops {
            paths.push("gitops/base-stack.yaml");
        }

        let mut out: Vec<String> = paths.into_iter().map(str::to_string).collect();
        out.sort();
        out
    }

    /// Predicts the exact preflight outcome of `write_cloud_plan` against the oracle state.
    fn predict_write_outcome(
        &self,
        plan_paths: &[String],
        overwrite: bool,
    ) -> WriteOutcomeExpectation {
        for rel in plan_paths {
            let segments: Vec<&str> = rel.split('/').collect();
            // Check intermediate directory prefixes in order.
            let mut prefix = String::new();
            for dir_seg in &segments[..segments.len() - 1] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(dir_seg);
                if self.dir_symlinks.contains(&prefix) || self.file_symlinks.contains(&prefix) {
                    return WriteOutcomeExpectation::UnsafePath;
                }
                if self.files.contains_key(&prefix) {
                    return WriteOutcomeExpectation::UnsafePath;
                }
            }
            // Check target path itself.
            if self.file_symlinks.contains(rel) || self.dir_symlinks.contains(rel) {
                return WriteOutcomeExpectation::UnsafePath;
            }
            // Target path would be an existing directory if any tracked file has `rel/` prefix.
            let as_dir_prefix = format!("{rel}/");
            if self.files.keys().any(|k| k.starts_with(&as_dir_prefix)) {
                return WriteOutcomeExpectation::UnsafePath;
            }
            if !overwrite && self.files.contains_key(rel) {
                return WriteOutcomeExpectation::FileAlreadyExists;
            }
        }
        WriteOutcomeExpectation::Ok
    }

    /// Verifies that nothing outside `workspace_dir` was ever modified or created.
    fn assert_outside_confinement(&self) -> Result<(), TestCaseError> {
        let sentinel_now =
            fs::read(&self.outside_sentinel_path).expect("outside sentinel must still exist");
        prop_assert_eq!(
            &sentinel_now,
            &self.outside_sentinel_bytes,
            "outside sentinel was modified through symlink traversal!"
        );
        let outside_entries: Vec<String> = fs::read_dir(&self.outside_dir)
            .expect("read outside dir")
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        prop_assert_eq!(
            outside_entries,
            vec!["sentinel.txt".to_string()],
            "unexpected files created outside workspace root!"
        );
        Ok(())
    }

    /// Collects all actual regular files currently under `workspace_dir` (never following symlinks).
    fn snapshot_disk_regular_files(&self) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        collect_regular_files_no_follow(&self.workspace_dir, &self.workspace_dir, &mut out);
        out
    }

    /// Asserts disk regular files match the oracle byte-for-byte.
    fn assert_disk_matches_oracle(&self) -> Result<(), TestCaseError> {
        let actual = self.snapshot_disk_regular_files();
        let expected: BTreeMap<String, Vec<u8>> = self
            .files
            .iter()
            .map(|(k, v)| (k.clone(), v.content.clone()))
            .collect();
        prop_assert_eq!(
            actual,
            expected,
            "on-disk regular files diverged from oracle"
        );
        Ok(())
    }

    #[cfg(unix)]
    fn inject_symlink(&mut self, kind: &SymlinkEscapeKind) {
        match kind {
            SymlinkEscapeKind::TargetFile { rel_path } => {
                // Skip if an ancestor dir is already a symlink.
                let segments: Vec<&str> = rel_path.split('/').collect();
                let mut prefix = String::new();
                for dir_seg in &segments[..segments.len() - 1] {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(dir_seg);
                    if self.dir_symlinks.contains(&prefix) {
                        return;
                    }
                }
                let abs = self.workspace_dir.join(rel_path);
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent).expect("create parent for file symlink");
                }
                if let Ok(meta) = fs::symlink_metadata(&abs) {
                    if meta.file_type().is_symlink() || meta.is_file() {
                        fs::remove_file(&abs).expect("remove existing file before symlink");
                    } else if meta.is_dir() {
                        fs::remove_dir_all(&abs).expect("remove dir before symlink");
                    }
                }
                std::os::unix::fs::symlink(&self.outside_sentinel_path, &abs)
                    .expect("create target file symlink");
                self.files.remove(*rel_path);
                self.file_symlinks.insert((*rel_path).to_string());
            }
            SymlinkEscapeKind::IntermediateDir { rel_dir } => {
                let abs = self.workspace_dir.join(rel_dir);
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent).expect("create parent for dir symlink");
                }
                if let Ok(meta) = fs::symlink_metadata(&abs) {
                    if meta.file_type().is_symlink() || meta.is_file() {
                        fs::remove_file(&abs).expect("remove existing symlink/file");
                    } else if meta.is_dir() {
                        fs::remove_dir_all(&abs).expect("remove existing dir before dir symlink");
                    }
                }
                std::os::unix::fs::symlink(&self.outside_dir, &abs)
                    .expect("create intermediate dir symlink");
                // Remove all oracle-tracked files & file symlinks under `rel_dir/`.
                let dir_prefix = format!("{rel_dir}/");
                self.files
                    .retain(|k, _| !k.starts_with(&dir_prefix) && k != rel_dir);
                self.file_symlinks
                    .retain(|k| !k.starts_with(&dir_prefix) && k != rel_dir);
                self.dir_symlinks.insert((*rel_dir).to_string());
            }
            SymlinkEscapeKind::CleanupSymlinks => {
                for rel in std::mem::take(&mut self.file_symlinks) {
                    let abs = self.workspace_dir.join(&rel);
                    if fs::symlink_metadata(&abs).is_ok() {
                        fs::remove_file(&abs).expect("remove file symlink");
                    }
                }
                for rel in std::mem::take(&mut self.dir_symlinks) {
                    let abs = self.workspace_dir.join(&rel);
                    if fs::symlink_metadata(&abs).is_ok() {
                        fs::remove_file(&abs).expect("remove dir symlink");
                    }
                }
            }
        }
    }

    #[cfg(not(unix))]
    fn inject_symlink(&mut self, _kind: &SymlinkEscapeKind) {}

    fn execute_generate(&mut self, req: GenerateRequest) -> Result<(), TestCaseError> {
        let GenerateRequest {
            provider,
            aws_arch,
            engine,
            project_name,
            include_managed_k8s,
            include_flux_gitops,
            overwrite,
        } = req;
        let effective_arch = if provider == CloudProvider::Aws {
            aws_arch
        } else {
            AwsArchitecture::ForkPool
        };
        let opts = make_opts(
            provider,
            project_name.clone(),
            include_managed_k8s,
            include_flux_gitops,
        );

        let plan_a = generate_cloud_plan_for_architecture(&opts, engine, effective_arch)
            .expect("valid CloudUpOptions must generate plan");
        let plan_b = generate_cloud_plan_for_architecture(&opts, engine, effective_arch)
            .expect("second invocation must succeed");

        // 1. Determinism & SHA-256 integrity
        prop_assert_eq!(
            serde_json::to_value(&plan_a.files).expect("serialize plan_a.files"),
            serde_json::to_value(&plan_b.files).expect("serialize plan_b.files"),
            "plan generation must be deterministic"
        );
        for f in &plan_a.files {
            prop_assert_eq!(
                &f.sha256,
                &sha256_hex(f.content.as_bytes()),
                "sha256 mismatch for {}",
                f.relative_path
            );
        }

        // 2. Deterministic sorted file set matches independent oracle
        let actual_paths: Vec<String> = plan_a
            .files
            .iter()
            .map(|f| f.relative_path.clone())
            .collect();
        let expected_paths = Self::expected_relative_paths(
            provider,
            effective_arch,
            include_managed_k8s,
            include_flux_gitops,
        );
        prop_assert_eq!(
            &actual_paths,
            &expected_paths,
            "generated file set did not match oracle"
        );

        // 3. Engine encryption contract
        let versions = plan_a
            .files
            .iter()
            .find(|f| f.relative_path.ends_with("versions.tf"))
            .expect("plan must include versions.tf");
        match engine {
            IacEngineKind::OpenTofu => {
                prop_assert!(
                    versions.content.contains("encryption {"),
                    "OpenTofu versions.tf must contain encryption block"
                );
            }
            IacEngineKind::Terraform => {
                for f in &plan_a.files {
                    prop_assert!(
                        !f.content.contains("encryption {"),
                        "Terraform file `{}` must not contain encryption block",
                        f.relative_path
                    );
                }
            }
        }

        // 4. Predict outcome & execute write_cloud_plan
        let expected_outcome = self.predict_write_outcome(&actual_paths, overwrite);
        let result = write_cloud_plan(&plan_a, &self.workspace_dir, overwrite);

        match (expected_outcome, result) {
            (WriteOutcomeExpectation::Ok, Ok(written_paths)) => {
                prop_assert_eq!(written_paths.len(), plan_a.files.len());
                for (written, gen) in written_paths.iter().zip(plan_a.files.iter()) {
                    prop_assert_eq!(written, &self.workspace_dir.join(&gen.relative_path));
                    self.files.insert(
                        gen.relative_path.clone(),
                        OracleFileEntry {
                            content: gen.content.as_bytes().to_vec(),
                            is_generated: true,
                        },
                    );
                }
                self.active_project = project_name;
            }
            (WriteOutcomeExpectation::UnsafePath, Err(CloudError::UnsafePath { .. })) => {
                // Atomic preflight: no disk mutations allowed!
            }
            (
                WriteOutcomeExpectation::FileAlreadyExists,
                Err(CloudError::FileAlreadyExists { .. }),
            ) => {
                // Atomic preflight: no disk mutations allowed!
            }
            (expected, actual) => {
                prop_assert!(
                    false,
                    "write_cloud_plan outcome mismatch: expected {:?}, got {:?}",
                    expected,
                    actual
                );
            }
        }

        // 5. Verify disk state matches oracle (proves atomic preflight on errors & exact writes on Ok)
        self.assert_disk_matches_oracle()?;
        // 6. Verify symlink confinement outside workspace root
        self.assert_outside_confinement()?;
        Ok(())
    }

    fn execute_action(&mut self, action: WorkspaceAction) -> Result<(), TestCaseError> {
        match action {
            WorkspaceAction::GenerateStack {
                provider,
                aws_arch,
                engine,
                project_name,
                include_managed_k8s,
                include_flux_gitops,
                overwrite,
            } => self.execute_generate(GenerateRequest {
                provider,
                aws_arch,
                engine,
                project_name,
                include_managed_k8s,
                include_flux_gitops,
                overwrite,
            }),
            WorkspaceAction::UserModifyFile {
                file_selector,
                edit_nonce,
            } => {
                if self.files.is_empty() {
                    return Ok(());
                }
                let keys: Vec<String> = self.files.keys().cloned().collect();
                let target_rel = keys[file_selector % keys.len()].clone();
                let custom_bytes = format!("# user-custom-edit-{edit_nonce}\n").into_bytes();
                let abs = self.workspace_dir.join(&target_rel);
                fs::write(&abs, &custom_bytes).expect("user edit file on disk");
                self.files.insert(
                    target_rel,
                    OracleFileEntry {
                        content: custom_bytes,
                        is_generated: false,
                    },
                );
                self.assert_disk_matches_oracle()?;
                self.assert_outside_confinement()
            }
            WorkspaceAction::InjectSymlinkEscape(kind) => {
                self.inject_symlink(&kind);
                self.assert_disk_matches_oracle()?;
                self.assert_outside_confinement()
            }
            WorkspaceAction::SwitchProviderOrEngine {
                provider,
                engine,
                include_managed_k8s,
                include_flux_gitops,
                overwrite,
            } => {
                let proj = self.active_project.clone();
                self.execute_generate(GenerateRequest {
                    provider,
                    aws_arch: AwsArchitecture::ForkPool,
                    engine,
                    project_name: proj,
                    include_managed_k8s,
                    include_flux_gitops,
                    overwrite,
                })
            }
            WorkspaceAction::AttemptWriteThroughSymlinkedRoot {
                provider,
                engine,
                nested_subdir,
                overwrite,
            } => {
                #[cfg(unix)]
                {
                    let root_parent = self.workspace_dir.parent().expect("tempdir root");
                    let link_root = root_parent.join("escape-root-link");
                    if fs::symlink_metadata(&link_root).is_err() {
                        std::os::unix::fs::symlink(&self.outside_dir, &link_root)
                            .expect("create escape root symlink");
                    }
                    let target_out = if nested_subdir {
                        link_root.join("nested-out")
                    } else {
                        link_root
                    };
                    let opts = make_opts(provider, self.active_project.clone(), false, false);
                    let plan = generate_cloud_plan_for_architecture(
                        &opts,
                        engine,
                        AwsArchitecture::ForkPool,
                    )
                    .expect("generate plan");
                    let err = write_cloud_plan(&plan, &target_out, overwrite).unwrap_err();
                    prop_assert!(
                        matches!(err, CloudError::UnsafePath { .. }),
                        "expected UnsafePath for symlinked output root, got {err:?}"
                    );
                }
                #[cfg(not(unix))]
                {
                    let _ = (provider, engine, nested_subdir, overwrite);
                }
                self.assert_disk_matches_oracle()?;
                self.assert_outside_confinement()
            }
            WorkspaceAction::ValidateGeneratedWorkspace => {
                self.assert_disk_matches_oracle()?;
                self.assert_outside_confinement()?;

                for (rel, entry) in &self.files {
                    if !entry.is_generated {
                        continue;
                    }
                    let disk_text = fs::read_to_string(self.workspace_dir.join(rel))
                        .expect("read generated file as UTF-8");
                    if rel.ends_with(".tf") || rel.ends_with(".tofu") {
                        prop_assert!(
                            validate_hcl_with_context(&disk_text, rel).is_ok(),
                            "generated HCL file `{rel}` failed structural validation"
                        );
                    } else if rel.ends_with(".yaml") || rel.ends_with(".yml") {
                        if disk_text
                            .lines()
                            .any(|l| l.trim().starts_with("AWSTemplateFormatVersion:"))
                        {
                            prop_assert!(
                                validate_cloudformation_yaml(&disk_text).is_ok(),
                                "generated CloudFormation YAML `{rel}` failed validation"
                            );
                        } else {
                            prop_assert!(
                                validate_yaml_manifest(&disk_text).is_ok(),
                                "generated Kubernetes/Flux YAML `{rel}` failed validation"
                            );
                        }
                    }
                }
                Ok(())
            }
        }
    }
}

fn collect_regular_files_no_follow(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_regular_files_no_follow(root, &path, out);
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let bytes = fs::read(&path).expect("read regular file");
            out.insert(rel, bytes);
        }
    }
}

// ============================================================================
// 2. PlanReader Secret Redaction, Blast-Radius & Markdown Truncation Oracle
// ============================================================================

#[derive(Debug, Clone, Copy)]
enum SynthActionKind {
    Create,
    Update,
    Replace,
    Delete,
    Read,
    Move,
    Forget,
    NoOp,
}

impl SynthActionKind {
    fn as_actions(self) -> &'static [&'static str] {
        match self {
            Self::Create => &["create"],
            Self::Update => &["update"],
            Self::Replace => &["delete", "create"],
            Self::Delete => &["delete"],
            Self::Read => &["read"],
            Self::Move => &["no-op"],
            Self::Forget => &["forget"],
            Self::NoOp => &["no-op"],
        }
    }

    fn is_destructive(self) -> bool {
        matches!(self, Self::Replace | Self::Delete)
    }
}

#[derive(Debug, Clone)]
enum PlanMutation {
    Resource {
        resource_type: &'static str,
        action: SynthActionKind,
        has_sensitive_attr: bool,
        attr_count: usize,
        has_backtick_value: bool,
    },
    /// Declares a sensitive root variable and copies its secret into an unmarked resource attribute,
    /// an embedded connection string, a `for_each` address key, and an `importing.id`.
    SensitiveVarWithUnmarkedCopies { secret_kind: u8, nonce: u32 },
    /// Adds an update where an attribute transitions from sensitive -> non-sensitive or
    /// non-sensitive -> sensitive; BOTH sides must be redacted to `(sensitive)`.
    OneSidedSensitivityFlip { becomes_sensitive: bool, nonce: u32 },
    /// Adds a sensitive resource inside `planned_values.root_module.child_modules` and leaks
    /// a copy of that secret into a separate unmarked `resource_changes` entry.
    ChildModuleSensitiveLeak { nonce: u32 },
    OutputChange {
        action: SynthActionKind,
        sensitive: bool,
        nonce: u32,
    },
}

fn arb_plan_resource_type() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("aws_instance"),
        Just("aws_s3_bucket"),
        Just("aws_db_instance"),
        Just("aws_iam_role"),
        Just("aws_security_group"),
        Just("google_compute_instance"),
        Just("google_sql_database_instance"),
        Just("azurerm_storage_account"),
        Just("azurerm_network_security_group"),
        Just("terraform_data"),
    ]
}

fn arb_synth_action_kind() -> impl Strategy<Value = SynthActionKind> {
    prop_oneof![
        Just(SynthActionKind::Create),
        Just(SynthActionKind::Update),
        Just(SynthActionKind::Replace),
        Just(SynthActionKind::Delete),
        Just(SynthActionKind::Read),
        Just(SynthActionKind::Move),
        Just(SynthActionKind::Forget),
        Just(SynthActionKind::NoOp),
    ]
}

fn arb_plan_mutation() -> impl Strategy<Value = PlanMutation> {
    prop_oneof![
        5 => (
            arb_plan_resource_type(),
            arb_synth_action_kind(),
            any::<bool>(),
            1usize..=26,
            any::<bool>(),
        )
            .prop_map(
                |(resource_type, action, has_sensitive_attr, attr_count, has_backtick_value)| {
                    PlanMutation::Resource {
                        resource_type,
                        action,
                        has_sensitive_attr,
                        attr_count,
                        has_backtick_value,
                    }
                },
            ),
        3 => (0u8..4, any::<u32>()).prop_map(|(secret_kind, nonce)| {
            PlanMutation::SensitiveVarWithUnmarkedCopies { secret_kind, nonce }
        }),
        2 => (any::<bool>(), any::<u32>()).prop_map(|(becomes_sensitive, nonce)| {
            PlanMutation::OneSidedSensitivityFlip {
                becomes_sensitive,
                nonce,
            }
        }),
        2 => any::<u32>().prop_map(|nonce| PlanMutation::ChildModuleSensitiveLeak { nonce }),
        2 => (
            prop_oneof![
                Just(SynthActionKind::Create),
                Just(SynthActionKind::Update),
                Just(SynthActionKind::Delete),
                Just(SynthActionKind::NoOp),
            ],
            any::<bool>(),
            any::<u32>(),
        )
            .prop_map(|(action, sensitive, nonce)| PlanMutation::OutputChange {
                action,
                sensitive,
                nonce,
            }),
    ]
}

fn synth_secret(kind: u8, nonce: u32) -> String {
    match kind % 4 {
        0 => format!("AKIAIOSFODNN7MBT{:08X}", nonce),
        1 => format!("ghp_ForgewayMbtToken{:08x}Zz", nonce),
        2 => format!("P@ssw0rd-MbtSecret-{:08x}!", nonce),
        _ => format!("sk_live_forgeway_mbt_{:08x}", nonce),
    }
}

/// Independent reference model for `read_plan_json`, `PlanSummary` rendering, and `score_plan_json`.
struct PlanReaderOracle {
    resource_changes: Vec<Value>,
    child_module_resources: Vec<Value>,
    output_changes: Map<String, Value>,
    declared_vars: Map<String, Value>,
    var_values: Map<String, Value>,
    expected_counts: PlanCounts,
    expected_output_changes: usize,
    known_secrets: BTreeSet<String>,
    /// Tracks resources with > 20 changed attributes (for truncation summary verification).
    overflow_attr_resources: usize,
    prev_risk_floor: RiskLevel,
    next_id: usize,
}

impl PlanReaderOracle {
    fn new() -> Self {
        Self {
            resource_changes: Vec::new(),
            child_module_resources: Vec::new(),
            output_changes: Map::new(),
            declared_vars: Map::new(),
            var_values: Map::new(),
            expected_counts: PlanCounts::default(),
            expected_output_changes: 0,
            known_secrets: BTreeSet::new(),
            overflow_attr_resources: 0,
            prev_risk_floor: RiskLevel::Low,
            next_id: 0,
        }
    }

    fn build_plan_json(&self) -> String {
        json!({
            "format_version": "1.2",
            "terraform_version": "1.9.0",
            "planned_values": {
                "root_module": {
                    "child_modules": [
                        {
                            "address": "module.secrets_vault",
                            "resources": self.child_module_resources,
                        }
                    ]
                }
            },
            "configuration": {
                "root_module": {
                    "variables": self.declared_vars,
                }
            },
            "variables": self.var_values,
            "resource_changes": self.resource_changes,
            "output_changes": self.output_changes,
        })
        .to_string()
    }

    fn apply_mutation(&mut self, mutation: PlanMutation) -> Result<(), TestCaseError> {
        let mut added_destructive_or_stateful = false;
        let mut added_stateful_destructive = false;

        match mutation {
            PlanMutation::Resource {
                resource_type,
                action,
                has_sensitive_attr,
                attr_count,
                has_backtick_value,
            } => {
                let idx = self.next_id;
                self.next_id += 1;
                let name = format!("res_{idx}");
                let address = format!("{resource_type}.{name}");

                let mut before_map = Map::new();
                let mut after_map = Map::new();
                let mut before_sens = Map::new();
                let mut after_sens = Map::new();

                for k in 0..attr_count {
                    let key = format!("attr_{k:02}");
                    let val_before = if has_backtick_value && k == 0 {
                        format!("```code-fence-before-{idx}```")
                    } else {
                        format!("before-{idx}-{k}")
                    };
                    let val_after = if has_backtick_value && k == 0 {
                        format!("````code-fence-after-{idx}````")
                    } else {
                        format!("after-{idx}-{k}")
                    };

                    match action {
                        SynthActionKind::Create => {
                            after_map.insert(key, Value::String(val_after));
                        }
                        SynthActionKind::Delete => {
                            before_map.insert(key, Value::String(val_before));
                        }
                        SynthActionKind::NoOp
                        | SynthActionKind::Read
                        | SynthActionKind::Move
                        | SynthActionKind::Forget => {
                            before_map.insert(key.clone(), Value::String(val_before.clone()));
                            after_map.insert(key, Value::String(val_before));
                        }
                        SynthActionKind::Update | SynthActionKind::Replace => {
                            before_map.insert(key.clone(), Value::String(val_before));
                            after_map.insert(key, Value::String(val_after));
                        }
                    }
                }

                let mut effective_changed_attrs = match action {
                    SynthActionKind::Create
                    | SynthActionKind::Update
                    | SynthActionKind::Replace
                    | SynthActionKind::Delete => attr_count,
                    SynthActionKind::Read
                    | SynthActionKind::Move
                    | SynthActionKind::Forget
                    | SynthActionKind::NoOp => 0,
                };

                if has_sensitive_attr {
                    let sec_b = synth_secret(idx as u8, idx as u32 ^ 0xA5A5);
                    let sec_a = synth_secret((idx + 1) as u8, idx as u32 ^ 0x5A5A);
                    match action {
                        SynthActionKind::Create => {
                            after_map
                                .insert("api_secret".to_string(), Value::String(sec_a.clone()));
                            after_sens.insert("api_secret".to_string(), Value::Bool(true));
                            self.known_secrets.insert(sec_a);
                            effective_changed_attrs += 1;
                        }
                        SynthActionKind::Delete => {
                            before_map
                                .insert("api_secret".to_string(), Value::String(sec_b.clone()));
                            before_sens.insert("api_secret".to_string(), Value::Bool(true));
                            self.known_secrets.insert(sec_b);
                            effective_changed_attrs += 1;
                        }
                        SynthActionKind::Update | SynthActionKind::Replace => {
                            before_map
                                .insert("api_secret".to_string(), Value::String(sec_b.clone()));
                            after_map
                                .insert("api_secret".to_string(), Value::String(sec_a.clone()));
                            before_sens.insert("api_secret".to_string(), Value::Bool(true));
                            after_sens.insert("api_secret".to_string(), Value::Bool(true));
                            self.known_secrets.insert(sec_b);
                            self.known_secrets.insert(sec_a);
                            effective_changed_attrs += 1;
                        }
                        SynthActionKind::Read
                        | SynthActionKind::Move
                        | SynthActionKind::Forget
                        | SynthActionKind::NoOp => {
                            before_map
                                .insert("api_secret".to_string(), Value::String(sec_b.clone()));
                            after_map
                                .insert("api_secret".to_string(), Value::String(sec_b.clone()));
                            before_sens.insert("api_secret".to_string(), Value::Bool(true));
                            after_sens.insert("api_secret".to_string(), Value::Bool(true));
                            self.known_secrets.insert(sec_b);
                        }
                    }
                }

                if effective_changed_attrs > 20 {
                    self.overflow_attr_resources += 1;
                }

                let before_val = if matches!(action, SynthActionKind::Create) {
                    Value::Null
                } else {
                    Value::Object(before_map)
                };
                let after_val = if matches!(action, SynthActionKind::Delete) {
                    Value::Null
                } else {
                    Value::Object(after_map)
                };

                let mut rc_obj = json!({
                    "address": address,
                    "type": resource_type,
                    "name": name,
                    "change": {
                        "actions": action.as_actions(),
                        "before": before_val,
                        "after": after_val,
                        "before_sensitive": Value::Object(before_sens),
                        "after_sensitive": Value::Object(after_sens),
                    }
                });
                if matches!(action, SynthActionKind::Move) {
                    rc_obj["previous_address"] =
                        Value::String(format!("{resource_type}.prev_res_{idx}"));
                }
                self.resource_changes.push(rc_obj);

                match action {
                    SynthActionKind::Create => self.expected_counts.create += 1,
                    SynthActionKind::Update => self.expected_counts.update += 1,
                    SynthActionKind::Replace => self.expected_counts.replace += 1,
                    SynthActionKind::Delete => self.expected_counts.delete += 1,
                    SynthActionKind::Read => self.expected_counts.read += 1,
                    SynthActionKind::Move => self.expected_counts.moved += 1,
                    SynthActionKind::Forget => self.expected_counts.forget += 1,
                    SynthActionKind::NoOp => {}
                }

                if action.is_destructive() {
                    added_destructive_or_stateful = true;
                    if is_stateful_resource_type(resource_type) {
                        added_stateful_destructive = true;
                    }
                }
            }
            PlanMutation::SensitiveVarWithUnmarkedCopies { secret_kind, nonce } => {
                let idx = self.next_id;
                self.next_id += 1;
                let var_name = format!("secret_var_{idx}");
                let secret = synth_secret(secret_kind, nonce);
                self.known_secrets.insert(secret.clone());

                self.declared_vars
                    .insert(var_name.clone(), json!({ "sensitive": true }));
                self.var_values
                    .insert(var_name, json!({ "value": secret.clone() }));

                // Copy the secret into an unmarked attribute, an embedded URL, a for_each address key,
                // and an importing.id on an unmarked resource!
                let address = format!("terraform_data.leaked_{idx}[\"{secret}\"]");
                self.resource_changes.push(json!({
                    "address": address,
                    "type": "terraform_data",
                    "name": format!("leaked_{idx}"),
                    "change": {
                        "actions": ["create"],
                        "importing": { "id": secret.clone() },
                        "before": Value::Null,
                        "after": {
                            "raw_copy": secret.clone(),
                            "dsn": format!("postgres://app:{secret}@db.internal:5432/prod"),
                            "note": "plain-value",
                        },
                        "before_sensitive": {},
                        "after_sensitive": {},
                    }
                }));
                self.expected_counts.import += 1;
                self.expected_counts.create += 1;
            }
            PlanMutation::OneSidedSensitivityFlip {
                becomes_sensitive,
                nonce,
            } => {
                let idx = self.next_id;
                self.next_id += 1;
                let sec_before = synth_secret(1, nonce ^ 0x1111);
                let sec_after = synth_secret(2, nonce ^ 0x2222);
                // When either side is marked sensitive, both sides must be redacted.
                self.known_secrets.insert(sec_before.clone());
                self.known_secrets.insert(sec_after.clone());

                let (before_sens, after_sens) = if becomes_sensitive {
                    (json!({}), json!({ "nested": { "token": true } }))
                } else {
                    (json!({ "nested": { "token": true } }), json!({}))
                };

                self.resource_changes.push(json!({
                    "address": format!("terraform_data.flip_{idx}"),
                    "type": "terraform_data",
                    "name": format!("flip_{idx}"),
                    "change": {
                        "actions": ["update"],
                        "before": { "nested": { "token": sec_before } },
                        "after": { "nested": { "token": sec_after } },
                        "before_sensitive": before_sens,
                        "after_sensitive": after_sens,
                    }
                }));
                self.expected_counts.update += 1;
            }
            PlanMutation::ChildModuleSensitiveLeak { nonce } => {
                let idx = self.next_id;
                self.next_id += 1;
                let secret = synth_secret(2, nonce ^ 0xDEAD);
                self.known_secrets.insert(secret.clone());

                // Stored only in `planned_values.root_module.child_modules[*].resources` with `sensitive_values`.
                self.child_module_resources.push(json!({
                    "address": format!("module.secrets_vault.aws_secretsmanager_secret_version.v_{idx}"),
                    "values": {
                        "secret_string": secret.clone(),
                    },
                    "sensitive_values": {
                        "secret_string": true,
                    }
                }));

                // Unmarked resource_changes entry referencing that secret inside a JSON value.
                self.resource_changes.push(json!({
                    "address": format!("terraform_data.echo_{idx}"),
                    "type": "terraform_data",
                    "name": format!("echo_{idx}"),
                    "change": {
                        "actions": ["update"],
                        "before": { "header": "Bearer old-public-val" },
                        "after": { "header": format!("Bearer {secret}") },
                        "before_sensitive": {},
                        "after_sensitive": {},
                    }
                }));
                self.expected_counts.update += 1;
            }
            PlanMutation::OutputChange {
                action,
                sensitive,
                nonce,
            } => {
                let idx = self.next_id;
                self.next_id += 1;
                let out_name = format!("out_{idx}");
                let secret = synth_secret(3, nonce ^ 0xBEEF);
                if sensitive {
                    self.known_secrets.insert(secret.clone());
                }
                let val = if sensitive {
                    secret
                } else {
                    format!("public-out-{idx}")
                };
                self.output_changes.insert(
                    out_name,
                    json!({
                        "actions": action.as_actions(),
                        "before": if matches!(action, SynthActionKind::Create) { Value::Null } else { Value::String(val.clone()) },
                        "after": if matches!(action, SynthActionKind::Delete) { Value::Null } else { Value::String(val) },
                        "before_sensitive": sensitive,
                        "after_sensitive": sensitive,
                    }),
                );
                if !matches!(action, SynthActionKind::NoOp) {
                    self.expected_output_changes += 1;
                }
            }
        }

        // Verify PlanReader + Blast-Radius + Secret Redaction + Markdown Bounds at EVERY step!
        let raw_json = self.build_plan_json();
        let summary = read_plan_json(&raw_json).expect("read_plan_json must succeed");

        // 1. Exact counts & output changes match oracle
        prop_assert_eq!(&summary.counts, &self.expected_counts);
        prop_assert_eq!(summary.outputs.len(), self.expected_output_changes);
        let expected_has_changes =
            !summary.resources.is_empty() || self.expected_output_changes > 0;
        prop_assert_eq!(summary.has_changes(), expected_has_changes);

        // 2. Zero secret leakage across text, Markdown, and serialized PlanSummary JSON
        let rendered_text = summary.render_text();
        let rendered_md = summary.render_markdown();
        let summary_json = serde_json::to_string(&summary).expect("serialize PlanSummary");

        for secret in &self.known_secrets {
            prop_assert!(
                !rendered_text.contains(secret.as_str()),
                "secret `{secret}` leaked in render_text:\n{rendered_text}"
            );
            prop_assert!(
                !rendered_md.contains(secret.as_str()),
                "secret `{secret}` leaked in render_markdown:\n{rendered_md}"
            );
            prop_assert!(
                !summary_json.contains(secret.as_str()),
                "secret `{secret}` leaked in serialized PlanSummary JSON:\n{summary_json}"
            );
        }

        // 3. Per-resource attribute cap invariant
        if self.overflow_attr_resources > 0 {
            prop_assert!(
                rendered_text.contains("more attributes"),
                "expected attribute overflow summary when resource has > 20 attributes"
            );
        }

        // 4. Bounded Markdown & safe code fences
        prop_assert!(
            rendered_md.chars().count() < 65_536,
            "Markdown exceeded GitHub 65,536 char limit: {}",
            rendered_md.chars().count()
        );
        if summary.has_changes() {
            // Verify opening fence line matches closing fence line cleanly.
            let lines: Vec<&str> = rendered_md.lines().collect();
            let open_fence = lines
                .iter()
                .find(|l| l.starts_with("```") && l.ends_with("text"))
                .expect("non-empty Markdown plan must open a fenced text block");
            let fence_ticks = open_fence.trim_end_matches("text");
            prop_assert!(
                lines.last() == Some(&fence_ticks),
                "closing fence `{:?}` did not match opening fence `{fence_ticks}`",
                lines.last()
            );
        }

        // 5. Blast-radius monotonicity & cross-crate count consistency
        let blast = score_plan_json(&raw_json, None).expect("score_plan_json must succeed");
        prop_assert_eq!(summary.counts.create, blast.actions.create);
        prop_assert_eq!(summary.counts.update, blast.actions.update);
        prop_assert_eq!(summary.counts.replace, blast.actions.replace);
        prop_assert_eq!(summary.counts.delete, blast.actions.delete);

        if added_destructive_or_stateful {
            prop_assert!(
                blast.risk_floor >= self.prev_risk_floor,
                "adding destructive resource lowered risk floor from {:?} to {:?}",
                self.prev_risk_floor,
                blast.risk_floor
            );
        }
        if added_stateful_destructive {
            prop_assert!(
                blast.risk_floor >= RiskLevel::High,
                "stateful destructive mutation must be at least High risk, got {:?}",
                blast.risk_floor
            );
        }
        self.prev_risk_floor = self.prev_risk_floor.max(blast.risk_floor);

        Ok(())
    }
}

// ============================================================================
// 3. Cross-Cloud NodeAutoscalingSpec Reference Model
// ============================================================================

fn arb_arch_token() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("amd64".to_string()),
        Just("x86_64".to_string()),
        Just("AMD64".to_string()),
        Just(" arm64 ".to_string()),
        Just("aarch64".to_string()),
        Just("AARCH64".to_string()),
    ]
}

fn arb_valid_autoscaling_spec() -> impl Strategy<Value = NodeAutoscalingSpec> {
    (
        arb_project_name(),
        arb_provider(),
        0u32..=128,
        1u32..=256,
        prop::collection::vec(arb_arch_token(), 1..=4),
        any::<bool>(),
        any::<bool>(),
        1u64..=86_400,
    )
        .prop_map(
            |(
                pool_name,
                provider,
                min_vcpus,
                extra_vcpus,
                architectures,
                spot_allowed,
                local_nvme_required,
                consolidate_idle_after_secs,
            )| {
                let max_vcpus = min_vcpus.saturating_add(extra_vcpus).max(1);
                NodeAutoscalingSpec {
                    pool_name,
                    provider,
                    min_vcpus,
                    max_vcpus,
                    architectures,
                    spot_allowed,
                    local_nvme_required,
                    consolidate_idle_after_secs,
                }
            },
        )
}

/// Independent reference model for `NodeAutoscalingSpec`.
fn oracle_normalize_archs(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let norm = match item.trim().to_ascii_lowercase().as_str() {
            "amd64" | "x86_64" => "amd64",
            "arm64" | "aarch64" => "arm64",
            other => panic!("unexpected invalid arch in valid generator: {other}"),
        };
        if !out.iter().any(|a| a == norm) {
            out.push(norm.to_string());
        }
    }
    out
}

fn verify_autoscaling_against_oracle(spec: &NodeAutoscalingSpec) -> Result<(), TestCaseError> {
    let norm_archs = oracle_normalize_archs(&spec.architectures);
    let file_a = render_node_autoscaling_manifest(spec)
        .expect("valid NodeAutoscalingSpec must render cleanly");
    let file_b = render_node_autoscaling_manifest(spec).expect("second render must succeed");

    // 1. Determinism & SHA-256 & YAML structural validity
    prop_assert_eq!(
        (&file_a.relative_path, &file_a.content, &file_a.sha256),
        (&file_b.relative_path, &file_b.content, &file_b.sha256)
    );
    prop_assert_eq!(&file_a.sha256, &sha256_hex(file_a.content.as_bytes()));
    prop_assert!(
        validate_yaml_manifest(&file_a.content).is_ok(),
        "rendered autoscaling YAML failed validation:\n{}",
        file_a.content
    );

    let expected_rel = match spec.provider {
        CloudProvider::Aws => format!("k8s/autoscaling/{}-aws-karpenter.yaml", spec.pool_name),
        CloudProvider::Gcp => format!("k8s/autoscaling/{}-gcp-nap.yaml", spec.pool_name),
        CloudProvider::Azure => format!("k8s/autoscaling/{}-azure-karpenter.yaml", spec.pool_name),
    };
    prop_assert_eq!(&file_a.relative_path, &expected_rel);

    let content = &file_a.content;
    let docs: Vec<&str> = content.split("\n---").collect();
    let expected_arch_yaml = format!(
        "[{}]",
        norm_archs
            .iter()
            .map(|a| format!("\"{a}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let expected_cap_yaml = if spec.spot_allowed {
        r#"["spot", "on-demand"]"#
    } else {
        r#"["on-demand"]"#
    };
    let expected_mem_gib = (spec.max_vcpus as u64) * 4;
    let name_line = format!("name: {}", spec.pool_name);
    let arch_values_line = format!("values: {expected_arch_yaml}");
    let cap_values_line = format!("values: {expected_cap_yaml}");
    let cpu_line = format!("cpu: \"{}\"", spec.max_vcpus);
    let mem_line = format!("memory: \"{expected_mem_gib}Gi\"");
    let consolidate_line = format!(
        "consolidateAfter: \"{}s\"",
        spec.consolidate_idle_after_secs
    );

    match spec.provider {
        CloudProvider::Aws => {
            let ec2_name_line = format!("name: {}-ec2", spec.pool_name);
            let has_arm64 = norm_archs.iter().any(|a| a == "arm64");
            let has_amd64 = norm_archs.iter().any(|a| a == "amd64");
            let expected_families = match (has_arm64, has_amd64, spec.local_nvme_required) {
                (true, false, true) => r#"["i4g", "c6gd", "m6gd"]"#,
                (true, false, false) => r#"["c7g", "m7g", "r7g", "t4g"]"#,
                (true, true, true) => r#"["i4i", "i4g", "c6id", "c6gd", "m6id", "m6gd"]"#,
                (true, true, false) => r#"["c7i", "c7g", "m7i", "m7g", "r7i", "r7g"]"#,
                (_, _, true) => r#"["i4i", "c6id", "m6id"]"#,
                (_, _, false) => r#"["c7i", "m7i", "r7i"]"#,
            };
            let fam_values_line = format!("values: {expected_families}");

            prop_assert_eq!(
                docs.len(),
                2,
                "AWS Karpenter manifest must have 2 documents"
            );
            prop_assert!(docs[0].contains("apiVersion: karpenter.sh/v1"));
            prop_assert!(docs[0].contains("kind: NodePool"));
            prop_assert!(docs[0].contains(&name_line), "missing {name_line}");
            prop_assert!(
                docs[0].contains(&arch_values_line),
                "missing {arch_values_line}"
            );
            prop_assert!(
                docs[0].contains(&cap_values_line),
                "missing {cap_values_line}"
            );
            prop_assert!(
                docs[0].contains(&fam_values_line),
                "missing {fam_values_line}"
            );
            prop_assert!(docs[0].contains(&cpu_line), "missing {cpu_line}");
            prop_assert!(docs[0].contains(&mem_line), "missing {mem_line}");
            prop_assert!(
                docs[0].contains(&consolidate_line),
                "missing {consolidate_line}"
            );
            if !spec.spot_allowed {
                prop_assert!(!docs[0].contains("\"spot\""), "spot must be absent");
            }

            prop_assert!(docs[1].contains("apiVersion: karpenter.k8s.aws/v1"));
            prop_assert!(docs[1].contains("kind: EC2NodeClass"));
            prop_assert!(docs[1].contains(&ec2_name_line), "missing {ec2_name_line}");
            prop_assert_eq!(
                docs[1].contains("instanceStorePolicy: RAID0"),
                spec.local_nvme_required
            );
            prop_assert!(docs[1].contains("httpTokens: required"));
            prop_assert!(docs[1].contains("httpPutResponseHopLimit: 1"));
        }
        CloudProvider::Gcp => {
            prop_assert_eq!(
                docs.len(),
                1,
                "GCP ComputeClass manifest must have 1 document"
            );
            prop_assert!(content.contains("apiVersion: cloud.google.com/v1"));
            prop_assert!(content.contains("kind: ComputeClass"));
            prop_assert!(content.contains(&name_line), "missing {name_line}");

            let expected_min_cores = spec.min_vcpus.max(1);
            let min_cores_line = format!("minCores: {expected_min_cores}");
            let mut expected_families: Vec<&str> = Vec::new();
            for arch in &norm_archs {
                let fam = match (arch.as_str(), spec.local_nvme_required) {
                    ("arm64", true) => "c4a",
                    ("arm64", false) => "t2a",
                    (_, true) => "c3",
                    (_, false) => "n2",
                };
                if !expected_families.contains(&fam) {
                    expected_families.push(fam);
                }
            }

            let spot_true_count = content.matches("spot: true").count();
            let spot_false_count = content.matches("spot: false").count();
            if spec.spot_allowed {
                prop_assert_eq!(spot_true_count, expected_families.len());
                prop_assert_eq!(spot_false_count, expected_families.len());
                // Spot priority rules must appear strictly before on-demand fallback rules.
                let last_spot = content.rfind("spot: true").unwrap();
                let first_od = content.find("spot: false").unwrap();
                prop_assert!(last_spot < first_od);
            } else {
                prop_assert_eq!(spot_true_count, 0);
                prop_assert_eq!(spot_false_count, expected_families.len());
            }

            let total_rules = spot_true_count + spot_false_count;
            prop_assert_eq!(content.matches(&min_cores_line).count(), total_rules);
            prop_assert_eq!(
                content.matches("localSSDCount: 1").count(),
                if spec.local_nvme_required {
                    total_rules
                } else {
                    0
                }
            );
            for fam in &expected_families {
                let fam_line = format!("machineFamily: {fam}");
                prop_assert!(content.contains(&fam_line), "missing {fam_line}");
            }
        }
        CloudProvider::Azure => {
            let aks_name_line = format!("name: {}-aks", spec.pool_name);
            prop_assert_eq!(
                docs.len(),
                2,
                "Azure AKS NAP manifest must have 2 documents"
            );
            prop_assert!(docs[0].contains("apiVersion: karpenter.azure.com/v1alpha2"));
            prop_assert!(docs[0].contains("kind: AKSNodeClass"));
            prop_assert!(docs[0].contains(&aks_name_line), "missing {aks_name_line}");

            prop_assert!(docs[1].contains("apiVersion: karpenter.sh/v1"));
            prop_assert!(docs[1].contains("kind: NodePool"));
            prop_assert!(docs[1].contains(&name_line), "missing {name_line}");
            prop_assert!(
                docs[1].contains(&arch_values_line),
                "missing {arch_values_line}"
            );
            prop_assert!(
                docs[1].contains(&cap_values_line),
                "missing {cap_values_line}"
            );
            prop_assert!(docs[1].contains(&cpu_line), "missing {cpu_line}");
            prop_assert!(docs[1].contains(&mem_line), "missing {mem_line}");
            prop_assert!(
                docs[1].contains(&consolidate_line),
                "missing {consolidate_line}"
            );
            if !spec.spot_allowed {
                prop_assert!(!docs[1].contains("\"spot\""), "spot must be absent");
            }
            if spec.local_nvme_required {
                prop_assert!(docs[1].contains(r#"values: ["L", "D"]"#));
                prop_assert!(
                    docs[1].contains("karpenter.azure.com/sku-storage-ephemeral-os-maxsize")
                );
            } else {
                prop_assert!(docs[1].contains(r#"values: ["D", "E", "F"]"#));
                prop_assert!(
                    !docs[1].contains("karpenter.azure.com/sku-storage-ephemeral-os-maxsize")
                );
            }
        }
    }

    Ok(())
}

// ============================================================================
// Proptest MBT Suites
// ============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Stateful MBT: executes arbitrary sequences of stack generations, provider/engine switches,
    /// user file edits, symlink escape injections, and structural workspace validations on a real
    /// TempDir, asserting exact equivalence with `CloudWorkspaceOracle`.
    #[test]
    fn mbt_cloud_plan_generator_workspace_state_machine(
        actions in prop::collection::vec(arb_workspace_action(), 4..=12),
    ) {
        let tmp = tempfile::tempdir().expect("create tempdir");
        let mut oracle = CloudWorkspaceOracle::new(tmp.path());

        for action in actions {
            oracle.execute_action(action)?;
        }

        // Final full workspace validation pass.
        oracle.execute_action(WorkspaceAction::ValidateGeneratedWorkspace)?;
    }

    /// Stateful MBT: applies arbitrary sequences of Terraform/OpenTofu plan mutations (creates,
    /// updates, replaces, deletes, reads, no-ops, sensitive variables copied into unmarked fields,
    /// child module secrets, large attribute maps, and output changes), asserting zero secret
    /// leakage, monotonic blast-radius scoring, exact counts, and bounded Markdown against
    /// `PlanReaderOracle`.
    #[test]
    fn mbt_plan_reader_secret_redaction_blast_radius_and_markdown_oracle(
        mutations in prop::collection::vec(arb_plan_mutation(), 2..=12),
    ) {
        let mut oracle = PlanReaderOracle::new();
        for mutation in mutations {
            oracle.apply_mutation(mutation)?;
        }
    }

    /// Stress MBT: generates oversized plans (> 60,000 chars of rendered body) containing embedded
    /// secrets and verifies Markdown truncation stays below GitHub's 65,536-char limit, emits the
    /// cut-short footer, never splits `(sensitive)` mid-token, and leaks zero secrets.
    #[test]
    fn mbt_plan_reader_large_plan_markdown_truncation_and_zero_leakage(
        resource_count in 45usize..=70,
        secret_nonce in any::<u32>(),
    ) {
        let secret = synth_secret(0, secret_nonce);
        let mut resource_changes = Vec::with_capacity(resource_count);

        for i in 0..resource_count {
            let mut after_map = Map::new();
            for k in 0..22 {
                after_map.insert(
                    format!("field_{k:02}"),
                    Value::String(format!("payload-{i:03}-{k:02}-{secret}-padding-data-0123456789")),
                );
            }
            resource_changes.push(json!({
                "address": format!("aws_instance.fleet_{i:03}"),
                "type": "aws_instance",
                "name": format!("fleet_{i:03}"),
                "change": {
                    "actions": ["create"],
                    "before": Value::Null,
                    "after": Value::Object(after_map),
                    "before_sensitive": {},
                    "after_sensitive": {},
                }
            }));
        }

        let raw_json = json!({
            "format_version": "1.2",
            "terraform_version": "1.9.0",
            "planned_values": { "root_module": {} },
            "configuration": {
                "root_module": {
                    "variables": {
                        "fleet_key": { "sensitive": true }
                    }
                }
            },
            "variables": {
                "fleet_key": { "value": secret.clone() }
            },
            "resource_changes": resource_changes,
        })
        .to_string();

        let summary = read_plan_json(&raw_json).expect("read large plan");
        prop_assert_eq!(summary.counts.create, resource_count);

        let md = summary.render_markdown();
        prop_assert!(
            md.chars().count() < 65_536,
            "Markdown exceeded 65,536 chars: {}",
            md.chars().count()
        );
        prop_assert!(
            md.contains("… plan cut short; run `forgeway plan` to see all of it"),
            "expected truncation footer in oversized Markdown plan"
        );
        prop_assert!(
            !md.contains(&secret),
            "secret leaked in truncated Markdown output"
        );
        // Verify truncation never left a broken prefix of `(sensitive)` right before the footer.
        if let Some((before_footer, _)) =
            md.split_once("\n… plan cut short; run `forgeway plan` to see all of it")
        {
            for k in 1.."(sensitive)".len() {
                prop_assert!(
                    !before_footer.ends_with(&"(sensitive)"[..k]),
                    "truncation split `(sensitive)` token at prefix length {k}"
                );
            }
        }
    }

    /// Reference Model MBT: verifies randomized `NodeAutoscalingSpec` inputs across AWS Karpenter,
    /// GCP GKE ComputeClass, and Azure AKS NAP against `verify_autoscaling_against_oracle`, plus
    /// verifies architecture alias / duplicate normalization equivalence.
    #[test]
    fn mbt_cross_cloud_node_autoscaling_reference_model(
        spec in arb_valid_autoscaling_spec(),
    ) {
        verify_autoscaling_against_oracle(&spec)?;

        // Canonicalization equivalence: replacing aliases and adding duplicates must render
        // byte-for-byte identical manifests across all clouds.
        let mut canonical_spec = spec.clone();
        canonical_spec.architectures = oracle_normalize_archs(&spec.architectures);
        let original = render_node_autoscaling_manifest(&spec).expect("render original");
        let canonical = render_node_autoscaling_manifest(&canonical_spec).expect("render canonical");
        prop_assert_eq!(
            (&original.relative_path, &original.content, &original.sha256),
            (&canonical.relative_path, &canonical.content, &canonical.sha256)
        );
    }

    /// Negative Reference Model MBT: verifies invalid `NodeAutoscalingSpec` mutations are always
    /// rejected with `CloudError::InvalidInput` citing the exact offending field.
    #[test]
    fn mbt_node_autoscaling_rejects_invalid_specs(
        base in arb_valid_autoscaling_spec(),
        invalid_case in 0u8..5,
    ) {
        let mut bad = base;
        let expected_field = match invalid_case {
            0 => {
                bad.pool_name = "-bad-pool-".to_string();
                "pool_name"
            }
            1 => {
                bad.min_vcpus = 16;
                bad.max_vcpus = 8;
                "max_vcpus"
            }
            2 => {
                bad.min_vcpus = 0;
                bad.max_vcpus = 0;
                "max_vcpus"
            }
            3 => {
                bad.consolidate_idle_after_secs = 0;
                "consolidate_idle_after_secs"
            }
            _ => {
                bad.architectures = vec!["riscv64".to_string()];
                "architectures"
            }
        };

        let err = render_node_autoscaling_manifest(&bad).unwrap_err();
        match err {
            CloudError::InvalidInput { field, .. } => {
                prop_assert_eq!(field, expected_field);
            }
            other => {
                prop_assert!(false, "expected InvalidInput({expected_field}), got {other:?}");
            }
        }
    }
}
