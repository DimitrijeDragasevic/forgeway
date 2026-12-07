//! Slice 5 integration tests for cross-engine (`OpenTofu` & `Terraform`) AWS, GCP, and
//! Azure root module generation plus the pinned Flux base platform stack (`base-stack.yaml`).

use std::process::Command;

use mf_cloud::{
    flux, generate_cloud_plan, generate_cloud_plan_for_engine, validate_hcl_syntax_balance,
    validate_yaml_manifest, write_cloud_plan, CloudUpOptions,
};
use mf_protocol::{sha256_hex, CloudProvider, IacEngineKind};
use tempfile::tempdir;

fn cloud_opts(provider: CloudProvider, with_k8s: bool, with_flux: bool) -> CloudUpOptions {
    let (project_name, region) = match provider {
        CloudProvider::Aws => ("slice5-aws-app", "us-east-1"),
        CloudProvider::Gcp => ("slice5-gcp-app", "us-central1"),
        CloudProvider::Azure => ("slice5-azure-app", "eastus2"),
    };
    CloudUpOptions {
        provider,
        project_name: project_name.to_string(),
        region: region.to_string(),
        fork_instance_type: None,
        include_managed_k8s: with_k8s,
        include_flux_gitops: with_flux,
        control_plane_url: "https://control.makefast.io".to_string(),
    }
}

fn versions_path(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::Aws => "infra/aws/versions.tf",
        CloudProvider::Gcp => "infra/gcp/versions.tf",
        CloudProvider::Azure => "infra/azure/versions.tf",
    }
}

fn variables_path(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::Aws => "infra/aws/variables.tf",
        CloudProvider::Gcp => "infra/gcp/variables.tf",
        CloudProvider::Azure => "infra/azure/variables.tf",
    }
}

#[test]
fn cross_engine_hcl_includes_encryption_for_opentofu_and_omits_it_for_terraform_across_all_clouds()
{
    let providers = [CloudProvider::Aws, CloudProvider::Gcp, CloudProvider::Azure];

    for provider in providers {
        let opts = cloud_opts(provider, true, true);

        let default_plan = generate_cloud_plan(&opts).expect("default plan should succeed");
        let tofu_plan = generate_cloud_plan_for_engine(&opts, IacEngineKind::OpenTofu)
            .expect("opentofu plan should succeed");
        let tf_plan = generate_cloud_plan_for_engine(&opts, IacEngineKind::Terraform)
            .expect("terraform plan should succeed");

        // Backwards compatibility: `generate_cloud_plan` matches `IacEngineKind::OpenTofu`.
        assert_eq!(default_plan.files.len(), tofu_plan.files.len());
        for (a, b) in default_plan.files.iter().zip(tofu_plan.files.iter()) {
            assert_eq!(a.relative_path, b.relative_path);
            assert_eq!(a.content, b.content);
            assert_eq!(a.sha256, b.sha256);
        }

        // Validate every generated file in both engine plans.
        for plan in [&tofu_plan, &tf_plan] {
            for file in &plan.files {
                assert_eq!(sha256_hex(file.content.as_bytes()), file.sha256);
                if file.relative_path.ends_with(".tf") {
                    validate_hcl_syntax_balance(&file.content).unwrap_or_else(|e| {
                        panic!(
                            "HCL validation failed for {:?} ({}): {e}",
                            provider, file.relative_path
                        )
                    });
                } else if file.relative_path.ends_with(".yaml") {
                    validate_yaml_manifest(&file.content).unwrap_or_else(|e| {
                        panic!(
                            "YAML validation failed for {:?} ({}): {e}",
                            provider, file.relative_path
                        )
                    });
                }
            }
        }

        // OpenTofu versions.tf includes `encryption {` and `state_encryption_passphrase`.
        let tofu_versions = &tofu_plan
            .files
            .iter()
            .find(|f| f.relative_path == versions_path(provider))
            .expect("tofu versions.tf")
            .content;
        assert!(
            tofu_versions.contains("encryption {"),
            "{provider:?} OpenTofu versions.tf must include encryption block"
        );
        assert!(tofu_versions.contains(r#"key_provider "pbkdf2""#));
        assert!(tofu_versions.contains(r#"method "aes_gcm""#));

        let tofu_vars = &tofu_plan
            .files
            .iter()
            .find(|f| f.relative_path == variables_path(provider))
            .expect("tofu variables.tf")
            .content;
        assert!(tofu_vars.contains(r#"variable "state_encryption_passphrase""#));

        // Terraform versions.tf strictly omits OpenTofu-only `encryption {` and unused passphrase var.
        let tf_versions = &tf_plan
            .files
            .iter()
            .find(|f| f.relative_path == versions_path(provider))
            .expect("terraform versions.tf")
            .content;
        assert!(
            !tf_versions.contains("encryption {"),
            "{provider:?} Terraform versions.tf must omit OpenTofu-only encryption block"
        );
        assert!(!tf_versions.contains("key_provider"));
        assert!(!tf_versions.contains("state_encryption_passphrase"));
        assert!(tf_versions.contains(r#"required_version = ">= 1.8.0""#));
        assert!(tf_versions.contains("required_providers {"));

        let tf_vars = &tf_plan
            .files
            .iter()
            .find(|f| f.relative_path == variables_path(provider))
            .expect("terraform variables.tf")
            .content;
        assert!(
            !tf_vars.contains("state_encryption_passphrase"),
            "{provider:?} Terraform variables.tf must omit unused OpenTofu passphrase variable"
        );
    }
}

#[test]
fn base_stack_bundle_is_emitted_only_when_k8s_and_flux_are_both_enabled() {
    for provider in [CloudProvider::Aws, CloudProvider::Gcp, CloudProvider::Azure] {
        // Neither k8s nor flux -> no base-stack.yaml, no flux-oci-sync.yaml
        let minimal = generate_cloud_plan(&cloud_opts(provider, false, false)).unwrap();
        assert!(!minimal
            .files
            .iter()
            .any(|f| f.relative_path == flux::BASE_STACK_REL_PATH));
        assert!(!minimal
            .files
            .iter()
            .any(|f| f.relative_path == flux::FLUX_OCI_SYNC_REL_PATH));

        // k8s only -> no base-stack.yaml
        let k8s_only = generate_cloud_plan(&cloud_opts(provider, true, false)).unwrap();
        assert!(!k8s_only
            .files
            .iter()
            .any(|f| f.relative_path == flux::BASE_STACK_REL_PATH));

        // flux only -> flux-oci-sync.yaml present, no base-stack.yaml
        let flux_only = generate_cloud_plan(&cloud_opts(provider, false, true)).unwrap();
        assert!(flux_only
            .files
            .iter()
            .any(|f| f.relative_path == flux::FLUX_OCI_SYNC_REL_PATH));
        assert!(!flux_only
            .files
            .iter()
            .any(|f| f.relative_path == flux::BASE_STACK_REL_PATH));

        // Both k8s + flux -> both flux-oci-sync.yaml AND base-stack.yaml present!
        let full = generate_cloud_plan_for_engine(
            &cloud_opts(provider, true, true),
            IacEngineKind::Terraform,
        )
        .unwrap();

        let flux_sync = &full
            .files
            .iter()
            .find(|f| f.relative_path == flux::FLUX_OCI_SYNC_REL_PATH)
            .expect("flux-oci-sync.yaml must exist")
            .content;
        validate_yaml_manifest(flux_sync).expect("flux-oci-sync.yaml valid");
        assert!(flux_sync.contains("kind: OCIRepository"));
        assert!(flux_sync.contains("kind: Kustomization"));
        assert!(flux_sync.contains("provider: cosign"));

        let base_stack = &full
            .files
            .iter()
            .find(|f| f.relative_path == flux::BASE_STACK_REL_PATH)
            .expect("base-stack.yaml must exist when k8s && flux are enabled")
            .content;
        validate_yaml_manifest(base_stack).expect("base-stack.yaml valid");

        // Verify Flux source & release kinds
        assert!(base_stack.contains("kind: HelmRepository"));
        assert!(base_stack.contains("kind: OCIRepository"));
        assert!(base_stack.contains("kind: HelmRelease"));
        assert!(base_stack.contains("kind: ClickHouseInstallation"));

        // Cilium MUST only be emitted on AWS EKS (never on GKE Dataplane V2 or AKS Cilium)
        if provider == CloudProvider::Aws {
            assert!(base_stack.contains("name: cilium"));
        } else {
            assert!(
                !base_stack.contains("name: cilium"),
                "{provider:?} base-stack.yaml must NOT install Cilium on top of managed CNI"
            );
        }

        // Verify Altinity ClickHouse Operator replaces broken Bitnami chart and telemetry is wired
        assert!(!base_stack.contains("bitnamicharts/clickhouse"));
        assert!(base_stack.contains("https://helm.altinity.com"));
        assert!(base_stack.contains("chart: altinity-clickhouse-operator"));
        assert!(base_stack.contains("makefast-telemetry-gateway"));
        assert!(base_stack.contains("ClickHouseDatasource"));

        // Verify every required base platform stack component is declared with pinned version/tag
        for component in [
            "envoy-gateway",
            "cert-manager",
            "opentelemetry-collector",
            "clickhouse",
            "perses",
        ] {
            assert!(
                base_stack.contains(&format!("name: {component}")),
                "{provider:?} base-stack.yaml missing component `{component}`"
            );
        }

        // Verify no floating `latest` tag in pinned base stack
        assert!(
            !base_stack.contains("tag: latest") && !base_stack.contains("version: \"*\""),
            "base-stack.yaml must pin explicit versions/tags"
        );
    }
}

fn discover_cached_engine(engine: IacEngineKind) -> Option<std::path::PathBuf> {
    let (env_var, bin_name) = match engine {
        IacEngineKind::OpenTofu => ("MAKEFAST_TEST_TOFU", "tofu"),
        IacEngineKind::Terraform => ("MAKEFAST_TEST_TERRAFORM", "terraform"),
    };
    if let Ok(p) = std::env::var(env_var) {
        let pb = std::path::PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(entries) = std::fs::read_dir("/private/tmp") {
        let mut roots: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("makefast-engines-"))
            })
            .collect();
        roots.sort();
        for root in roots {
            if let Ok(subs) = std::fs::read_dir(&root) {
                let mut subdirs: Vec<_> = subs.flatten().map(|e| e.path()).collect();
                subdirs.sort();
                for sub in subdirs {
                    let cand = sub.join(bin_name);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    None
}

#[test]
fn real_tofu_and_terraform_fmt_check_across_all_clouds() {
    for engine in [IacEngineKind::OpenTofu, IacEngineKind::Terraform] {
        let Some(bin) = discover_cached_engine(engine) else {
            continue;
        };

        for provider in [CloudProvider::Aws, CloudProvider::Gcp, CloudProvider::Azure] {
            let opts = cloud_opts(provider, true, true);
            let plan = generate_cloud_plan_for_engine(&opts, engine)
                .expect("plan generation should succeed");
            let dir = tempdir().expect("tempdir");
            write_cloud_plan(&plan, dir.path(), false).expect("write plan");

            let module_subdir = match provider {
                CloudProvider::Aws => "infra/aws",
                CloudProvider::Gcp => "infra/gcp",
                CloudProvider::Azure => "infra/azure",
            };
            let module_dir = dir.path().join(module_subdir);

            let fmt_out = Command::new(&bin)
                .arg("fmt")
                .arg("-check")
                .arg("-diff")
                .current_dir(&module_dir)
                .output()
                .unwrap_or_else(|e| panic!("failed to run `{} fmt -check`: {e}", bin.display()));
            assert!(
                fmt_out.status.success(),
                "`{} fmt -check` failed for {provider:?} ({engine:?}):\nstdout:\n{}\nstderr:\n{}",
                bin.display(),
                String::from_utf8_lossy(&fmt_out.stdout),
                String::from_utf8_lossy(&fmt_out.stderr),
            );
        }
    }
}

#[test]
fn real_tofu_and_terraform_validate_across_aws_gcp_and_azure() {
    let cache_dir = std::env::temp_dir().join("makefast-tf-plugin-cache");
    let _ = std::fs::create_dir_all(&cache_dir);

    for engine in [IacEngineKind::OpenTofu, IacEngineKind::Terraform] {
        let Some(bin) = discover_cached_engine(engine) else {
            continue;
        };

        for provider in [CloudProvider::Aws, CloudProvider::Gcp, CloudProvider::Azure] {
            let opts = cloud_opts(provider, true, true);
            let plan = generate_cloud_plan_for_engine(&opts, engine)
                .expect("plan generation should succeed");
            let dir = tempdir().expect("tempdir");
            write_cloud_plan(&plan, dir.path(), false).expect("write plan");

            let module_subdir = match provider {
                CloudProvider::Aws => "infra/aws",
                CloudProvider::Gcp => "infra/gcp",
                CloudProvider::Azure => "infra/azure",
            };
            let module_dir = dir.path().join(module_subdir);

            let mut init_cmd = Command::new(&bin);
            init_cmd
                .args(["init", "-backend=false", "-input=false", "-no-color"])
                .current_dir(&module_dir)
                .env("TF_PLUGIN_CACHE_DIR", &cache_dir)
                .env("CHECKPOINT_DISABLE", "1")
                .env("TF_IN_AUTOMATION", "1");
            if engine == IacEngineKind::OpenTofu {
                init_cmd.env(
                    "TF_VAR_state_encryption_passphrase",
                    "test-passphrase-at-least-16-chars",
                );
            }
            let init_out = init_cmd
                .output()
                .unwrap_or_else(|e| panic!("failed to run `{} init`: {e}", bin.display()));
            if !init_out.status.success() {
                let stderr = String::from_utf8_lossy(&init_out.stderr);
                // If offline / registry unreachable in CI, skip gracefully rather than false-failing;
                // otherwise fail loudly on any real HCL / provider constraint error.
                if stderr.contains("no such host")
                    || stderr.contains("connection refused")
                    || stderr.contains("dial tcp")
                {
                    eprintln!(
                        "skipping online validate for {provider:?} ({engine:?}): registry unreachable"
                    );
                    continue;
                }
                panic!(
                    "`{} init -backend=false` failed for {provider:?} ({engine:?}):\nstdout:\n{}\nstderr:\n{}",
                    bin.display(),
                    String::from_utf8_lossy(&init_out.stdout),
                    stderr,
                );
            }

            let mut val_cmd = Command::new(&bin);
            val_cmd
                .args(["validate", "-json", "-no-color"])
                .current_dir(&module_dir)
                .env("CHECKPOINT_DISABLE", "1")
                .env("TF_IN_AUTOMATION", "1");
            if engine == IacEngineKind::OpenTofu {
                val_cmd.env(
                    "TF_VAR_state_encryption_passphrase",
                    "test-passphrase-at-least-16-chars",
                );
            }
            let val_out = val_cmd
                .output()
                .unwrap_or_else(|e| panic!("failed to run `{} validate`: {e}", bin.display()));
            let stdout = String::from_utf8_lossy(&val_out.stdout);
            let stderr = String::from_utf8_lossy(&val_out.stderr);
            assert!(
                val_out.status.success(),
                "`{} validate` failed for {provider:?} ({engine:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
                bin.display(),
            );
            let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
                panic!(
                    "failed to parse validate -json for {provider:?} ({engine:?}): {e}\n{stdout}"
                )
            });
            assert_eq!(
                parsed["valid"].as_bool(),
                Some(true),
                "`{} validate -json` not valid for {provider:?} ({engine:?}): {stdout}",
                bin.display()
            );
            assert_eq!(
                parsed["error_count"].as_u64(),
                Some(0),
                "`{} validate -json` reported errors for {provider:?} ({engine:?}): {stdout}",
                bin.display()
            );
            eprintln!(
                "validated {provider:?} ({engine:?}) with {}: valid={}, errors={}, warnings={}",
                bin.display(),
                parsed["valid"],
                parsed["error_count"],
                parsed["warning_count"]
            );
            if parsed["warning_count"].as_u64().unwrap_or(0) > 0 {
                eprintln!("warnings: {}", parsed["diagnostics"]);
            }
        }
    }
}
