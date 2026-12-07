use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;

use mf_cloud::{
    aws, flux, gcp, generator, validate_hcl_syntax_balance, validate_yaml_manifest,
    write_cloud_plan, CloudError, CloudUpOptions,
};
use mf_protocol::{sha256_hex, CloudGenerationPlan, CloudProvider, GeneratedFile, ProtocolError};
use tempfile::tempdir;

fn base_aws_opts() -> CloudUpOptions {
    CloudUpOptions {
        provider: CloudProvider::Aws,
        project_name: "checkout-core".to_string(),
        region: "us-east-1".to_string(),
        fork_instance_type: None,
        include_managed_k8s: false,
        include_flux_gitops: false,
        control_plane_url: "https://control.makefast.io".to_string(),
    }
}

fn base_gcp_opts() -> CloudUpOptions {
    CloudUpOptions {
        provider: CloudProvider::Gcp,
        project_name: "payments-ledger".to_string(),
        region: "us-central1".to_string(),
        fork_instance_type: None,
        include_managed_k8s: false,
        include_flux_gitops: false,
        control_plane_url: "https://control.makefast.io".to_string(),
    }
}

#[test]
fn aws_minimal_fork_pool_plan_enforces_encryption_zero_ingress_imdsv2_and_oidc() {
    let opts = base_aws_opts();
    assert_eq!(
        opts.resolved_fork_instance_type(),
        aws::DEFAULT_AWS_FORK_INSTANCE_TYPE
    );

    let plan = generator::generate_cloud_plan(&opts).expect("aws minimal plan should succeed");
    assert_eq!(plan.provider, CloudProvider::Aws);
    assert_eq!(plan.project_name, "checkout-core");
    assert_eq!(plan.region, "us-east-1");
    assert!(!plan.include_managed_k8s);
    assert!(!plan.include_flux_gitops);
    assert!(plan.estimated_base_monthly_usd > 200.0);

    let paths: Vec<&str> = plan
        .files
        .iter()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "infra/aws/backend.tf",
            "infra/aws/fork_pool.tf",
            "infra/aws/outputs.tf",
            "infra/aws/variables.tf",
            "infra/aws/versions.tf",
        ]
    );

    for file in &plan.files {
        assert_eq!(sha256_hex(file.content.as_bytes()), file.sha256);
        if file.relative_path.ends_with(".tf") {
            validate_hcl_syntax_balance(&file.content).expect("every .tf file must validate");
        }
    }

    let versions = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/versions.tf")
        .unwrap()
        .content;
    assert!(versions.contains(r#"required_version = ">= 1.8.0""#));
    assert!(versions.contains(r#"source  = "hashicorp/aws""#));
    assert!(versions.contains("encryption {"));
    assert!(versions.contains(r#"key_provider "pbkdf2""#));
    assert!(versions.contains(r#"method "aes_gcm""#));
    assert!(versions.contains("enforced = true"));

    let vars = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/variables.tf")
        .unwrap()
        .content;
    assert!(vars.contains(r#"default     = "i4i.xlarge""#));
    assert!(vars.contains(r#"default     = "checkout-core""#));
    assert!(!vars.contains(r#"default     = "makefast-org/"#));
    assert!(vars.contains(r#"!startswith(lower(var.github_repository), "makefast-org/")"#));
    assert!(vars.contains(r#"variable "github_branch""#));
    assert!(vars.contains(r#"!strcontains(var.control_plane_url, "@")"#));

    let backend = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/backend.tf")
        .unwrap()
        .content;
    assert!(backend.contains(r#"backend "s3""#));
    assert!(backend.contains("encrypt      = true"));

    let fork_pool = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/fork_pool.tf")
        .unwrap()
        .content;
    // Zero ingress blocks anywhere in AWS module
    assert!(!fork_pool.contains("ingress {"));
    assert!(!fork_pool.contains("aws_vpc_security_group_ingress_rule"));
    assert!(fork_pool.contains("from_port   = 443"));
    assert!(fork_pool.contains("to_port     = 443"));
    assert!(fork_pool.contains("from_port   = 53"));
    assert!(fork_pool.contains("protocol    = \"udp\""));
    assert!(fork_pool.contains("cidr_blocks = [var.vpc_cidr]"));
    // IMDSv2 strictly required & encrypted gp3 root volume
    assert!(fork_pool.contains(r#"http_endpoint               = "enabled""#));
    assert!(fork_pool.contains(r#"http_tokens                 = "required""#));
    assert!(fork_pool.contains("block_device_mappings {"));
    assert!(fork_pool.contains("encrypted   = true"));
    assert!(fork_pool.contains(r#"volume_type = "gp3""#));
    // Scoped IAM ARNs and safe NVMe CoW pool + real `makefast worker` flags + Secrets Manager
    assert!(fork_pool.contains("log-group:/makefast/${var.project_name}:*"));
    assert!(fork_pool.contains("secretsmanager:GetSecretValue"));
    assert!(fork_pool.contains("lsblk -no pkname"));
    assert!(fork_pool.contains("mkfs.xfs"));
    assert!(fork_pool.contains("mkfs.btrfs"));
    assert!(fork_pool.contains("/var/lib/makefast/cow-pool"));
    assert!(fork_pool.contains("makefast worker --control-plane"));
    assert!(fork_pool.contains("--worker-id"));
    assert!(!fork_pool.contains("makefast-agent --dial-out"));
    // GitHub Actions OIDC workload identity scoped to concrete branch (no wildcard)
    assert!(fork_pool.contains(r#"resource "aws_iam_openid_connect_provider" "github_actions""#));
    assert!(fork_pool.contains("sts:AssumeRoleWithWebIdentity"));
    assert!(fork_pool.contains("repo:${var.github_repository}:ref:refs/heads/${var.github_branch}"));
    assert!(!fork_pool.contains("repo:${var.github_repository}:*"));
}

#[test]
fn aws_full_plan_includes_eks_karpenter_bottlerocket_soci_and_flux_oci() {
    let min_plan = generator::generate_cloud_plan(&base_aws_opts()).unwrap();

    let mut full_opts = base_aws_opts();
    full_opts.include_managed_k8s = true;
    full_opts.include_flux_gitops = true;
    let full_plan = generator::generate_cloud_plan(&full_opts).expect("aws full plan");

    assert!(full_plan.estimated_base_monthly_usd > min_plan.estimated_base_monthly_usd);

    let paths: Vec<&str> = full_plan
        .files
        .iter()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            flux::BASE_STACK_REL_PATH,
            flux::FLUX_OCI_SYNC_REL_PATH,
            "infra/aws/backend.tf",
            "infra/aws/eks_karpenter.tf",
            "infra/aws/fork_pool.tf",
            "infra/aws/outputs.tf",
            "infra/aws/variables.tf",
            "infra/aws/versions.tf",
            "k8s/karpenter-nodepool.yaml",
        ]
    );

    let eks_tf = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/eks_karpenter.tf")
        .unwrap()
        .content;
    assert!(eks_tf.contains(r#"resource "aws_eks_cluster" "main""#));
    assert!(eks_tf.contains(r#"resource "aws_route_table_association" "fork_private_secondary""#));
    assert!(eks_tf.contains(r#"resource "aws_eks_node_group" "system""#));
    assert!(eks_tf.contains(r#"resource "aws_eks_access_entry" "karpenter_node""#));
    assert!(eks_tf.contains(r#"resource "aws_kms_key" "eks_secrets""#));
    assert!(eks_tf.contains("encryption_config {"));
    assert!(eks_tf.contains(r#"enabled_cluster_log_types = ["api", "audit", "authenticator"]"#));
    assert!(eks_tf.contains(r#"key         = "karpenter.sh/discovery""#));
    assert!(eks_tf.contains("bottlerocket"));
    assert!(!eks_tf.contains("ingress {"));

    let karpenter_yaml = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == "k8s/karpenter-nodepool.yaml")
        .unwrap()
        .content;
    validate_yaml_manifest(karpenter_yaml).expect("karpenter yaml valid");
    assert!(karpenter_yaml.contains("kind: NodePool"));
    assert!(karpenter_yaml.contains("kind: EC2NodeClass"));
    assert!(karpenter_yaml.contains("bottlerocket@latest"));
    assert!(karpenter_yaml.contains("soci-snapshotter"));

    let flux_yaml = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == "gitops/flux-oci-sync.yaml")
        .unwrap()
        .content;
    validate_yaml_manifest(flux_yaml).expect("flux yaml valid");
    assert!(flux_yaml.contains("kind: OCIRepository"));
    assert!(flux_yaml.contains("provider: cosign"));
    assert!(flux_yaml.contains("kind: Kustomization"));
    assert!(flux_yaml.contains("serviceAccountName: checkout-core-tenant-reconciler"));

    // Larger SKU raises estimated monthly cost
    let mut bigger_opts = full_opts.clone();
    bigger_opts.fork_instance_type = Some("i4i.2xlarge".to_string());
    let bigger_plan = generator::generate_cloud_plan(&bigger_opts).unwrap();
    assert!(bigger_plan.estimated_base_monthly_usd > full_plan.estimated_base_monthly_usd);
}

#[test]
fn gcp_minimal_and_full_plans_enforce_shielded_vm_local_ssd_nat_wif_and_dataplane_v2() {
    let min_opts = base_gcp_opts();
    assert_eq!(
        min_opts.resolved_fork_instance_type(),
        gcp::DEFAULT_GCP_FORK_INSTANCE_TYPE
    );

    let min_plan = generator::generate_cloud_plan(&min_opts).expect("gcp minimal plan");
    let min_paths: Vec<&str> = min_plan
        .files
        .iter()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        min_paths,
        vec![
            "infra/gcp/fork_pool.tf",
            "infra/gcp/outputs.tf",
            "infra/gcp/variables.tf",
            "infra/gcp/versions.tf",
        ]
    );

    let versions = &min_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/gcp/versions.tf")
        .unwrap()
        .content;
    assert!(versions.contains(r#"source  = "hashicorp/google""#));
    assert!(versions.contains("encryption {"));
    assert!(versions.contains(r#"key_provider "pbkdf2""#));
    assert!(versions.contains(r#"method "aes_gcm""#));

    let fork_pool = &min_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/gcp/fork_pool.tf")
        .unwrap()
        .content;
    assert!(fork_pool.contains(r#"resource "google_compute_router_nat" "fork_nat""#));
    assert!(fork_pool.contains(r#"resource "google_compute_firewall" "fork_deny_all_egress""#));
    assert!(fork_pool.contains("priority           = 65534"));
    assert!(fork_pool.contains(r#"resource "google_compute_firewall" "fork_dns_egress""#));
    assert!(fork_pool.contains("create_before_destroy = true"));
    assert!(fork_pool.contains(r#"direction          = "EGRESS""#));
    assert!(!fork_pool.contains(r#"direction = "INGRESS""#));
    assert!(!fork_pool.contains(r#"direction          = "INGRESS""#));
    assert!(!fork_pool.contains("access_config {"));
    assert!(fork_pool.contains(r#"disk_type    = "local-ssd""#));
    assert!(fork_pool.contains(r#"type         = "SCRATCH""#));
    assert!(fork_pool.contains(r#"interface    = "NVME""#));
    assert!(fork_pool.contains("enable_secure_boot          = true"));
    assert!(fork_pool.contains("enable_vtpm                 = true"));
    assert!(fork_pool.contains("mkfs.btrfs"));
    assert!(fork_pool.contains("makefast worker --control-plane"));
    assert!(!fork_pool.contains("makefast-agent --dial-out"));
    assert!(fork_pool.contains(r#"resource "google_service_account" "fork_worker""#));
    assert!(fork_pool.contains("mf-${var.project_name}-wrk"));
    assert!(fork_pool.contains("mf-${var.project_name}-plan"));
    assert!(fork_pool.contains("mf-${var.project_name}-gh-pool"));
    assert!(fork_pool
        .contains(r#"resource "google_project_iam_member" "github_oidc_planner_compute_viewer""#));
    assert!(fork_pool.contains(r#"resource "google_iam_workload_identity_pool" "github_actions""#));
    assert!(fork_pool.contains(
        r#"resource "google_iam_workload_identity_pool_provider" "github_actions_oidc""#
    ));
    assert!(fork_pool.contains("refs/heads/${var.github_branch}"));

    let gcp_vars = &min_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/gcp/variables.tf")
        .unwrap()
        .content;
    assert!(!gcp_vars.contains(r#"default     = "makefast-org/"#));
    assert!(gcp_vars.contains(r#"!startswith(lower(var.github_repository), "makefast-org/")"#));
    assert!(gcp_vars.contains(r#"variable "gke_master_authorized_cidr""#));

    let mut full_opts = min_opts.clone();
    full_opts.include_managed_k8s = true;
    full_opts.include_flux_gitops = true;
    let full_plan = generator::generate_cloud_plan(&full_opts).expect("gcp full plan");
    assert!(full_plan.estimated_base_monthly_usd > min_plan.estimated_base_monthly_usd);

    let gke_tf = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/gcp/gke_dataplane_v2.tf")
        .unwrap()
        .content;
    assert!(gke_tf.contains("DATAPATH_PROVIDER_ADVANCED"));
    assert!(gke_tf.contains(r#"datapath_provider = "ADVANCED_DATAPATH""#));
    assert!(gke_tf.contains("ip_allocation_policy {}"));
    assert!(gke_tf.contains("master_authorized_networks_config {"));
    assert!(gke_tf.contains("cidr_block   = var.gke_master_authorized_cidr"));
    assert!(gke_tf.contains("gcfs_config {"));
    assert!(gke_tf.contains("enabled = true"));

    let compute_class = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == "k8s/compute-class.yaml")
        .unwrap()
        .content;
    validate_yaml_manifest(compute_class).expect("compute class yaml valid");
    assert!(compute_class.contains("kind: ComputeClass"));
    assert!(compute_class.contains("localSSDCount: 1"));
}

#[test]
fn deterministic_reproducibility_across_repeated_runs() {
    let mut opts = base_aws_opts();
    opts.include_managed_k8s = true;
    opts.include_flux_gitops = true;

    let plan_a = generator::generate_cloud_plan(&opts).unwrap();
    let plan_b = generator::generate_cloud_plan(&opts).unwrap();

    assert_eq!(
        plan_a.estimated_base_monthly_usd,
        plan_b.estimated_base_monthly_usd
    );
    assert_eq!(plan_a.files.len(), plan_b.files.len());
    for (fa, fb) in plan_a.files.iter().zip(plan_b.files.iter()) {
        assert_eq!(fa.relative_path, fb.relative_path);
        assert_eq!(fa.sha256, fb.sha256);
        assert_eq!(fa.content, fb.content);
    }
}

#[test]
fn hcl_validator_accepts_comments_heredocs_and_interpolations_and_rejects_malformed_hcl() {
    let tricky_valid = r#"
# Hash comment with unbalanced { [ ( "
// Slash comment with unbalanced } ] ) "
/* Multi-line comment
   with { "unterminated" and <<-EOF
*/
resource "aws_config_map" "valid" {
  expression = "hello \"escaped\" ${join("-", ["a", "b"])} $${literal}"
  script     = <<-EOF
    #!/bin/bash
    echo "${var.name}"
    echo "$${SHELL_VAR}"
  EOF
}
"#;
    validate_hcl_syntax_balance(tricky_valid).expect("valid tricky HCL must pass");

    let invalid_cases = [
        ("", "empty source"),
        ("# comment only\n", "no blocks"),
        ("terraform {}", "empty terraform block"),
        (
            "resource \"aws_vpc\" \"empty\" {\n  # only comment\n}",
            "empty resource block",
        ),
        (
            "resource \"aws_vpc\" {\n  cidr_block = \"10.0.0.0/16\"\n}",
            "missing second resource label",
        ),
        (
            "resource \"aws_vpc\" \"main\" {\n  cidr_block = \"10.0.0.0/16\"\n",
            "unclosed brace",
        ),
        (
            "resource \"aws_vpc\" \"main\" {\n  cidr_block = \"10.0.0.0/16\"\n}}\n",
            "extra closing brace",
        ),
        (
            "variable \"x\" {\n  default = [1, 2)\n}",
            "mismatched bracket/paren",
        ),
        (
            "variable \"x\" {\n  default = \"unterminated\n}",
            "unterminated string newline",
        ),
        (
            "variable \"x\" {\n  default = \"unterminated",
            "unterminated string EOF",
        ),
        (
            "/* unclosed comment\nvariable \"x\" { type = string }",
            "unclosed block comment",
        ),
        (
            "resource \"null_resource\" \"h\" {\n  x = <<-EOF\n  hello\n}",
            "unterminated heredoc",
        ),
        (
            "variable \"x\" {\n  default = \"{{PROJECT_NAME}}\"\n}",
            "mustache placeholder",
        ),
        (
            "variable \"x\" {\n  default = \"__PROJECT_NAME__\"\n}",
            "dunder placeholder",
        ),
        (
            "variable \"x\" {\n  default = \"<PROJECT_NAME>\"\n}",
            "angle placeholder",
        ),
    ];

    for (bad_hcl, label) in invalid_cases {
        assert!(
            validate_hcl_syntax_balance(bad_hcl).is_err(),
            "expected HCL validator to reject case: {label}"
        );
    }
}

#[test]
fn input_validation_blocks_hcl_and_shell_injection_vectors() {
    let bad_project_names = [
        "",
        "-leading-hyphen",
        "trailing-hyphen-",
        "UpperCaseName",
        "spaces not allowed",
        "quote\"break",
        "shell$(whoami)",
        "semi;rm -rf /",
        "../traversal",
        &"a".repeat(49),
    ];

    for bad in bad_project_names {
        let mut opts = base_aws_opts();
        opts.project_name = bad.to_string();
        let err = generator::generate_cloud_plan(&opts).expect_err("unsafe project_name must fail");
        assert!(matches!(
            err,
            CloudError::InvalidInput {
                field: "project_name",
                ..
            }
        ));
        let proto_err: ProtocolError = err.into();
        assert!(proto_err.to_string().contains("project_name"));
    }

    let mut bad_region = base_gcp_opts();
    bad_region.region = "us-central1;whoami".to_string();
    assert!(matches!(
        generator::generate_cloud_plan(&bad_region),
        Err(CloudError::InvalidInput {
            field: "region",
            ..
        })
    ));

    let mut bad_sku = base_aws_opts();
    bad_sku.fork_instance_type = Some("i4i.xlarge\"}\n".to_string());
    assert!(matches!(
        generator::generate_cloud_plan(&bad_sku),
        Err(CloudError::InvalidInput {
            field: "fork_instance_type",
            ..
        })
    ));

    for bad_cp in [
        "https://cp.makefast.io\"; touch /tmp/pwn #",
        "http://control.makefast.io",
        "http://127.0.0.1:8080",
        "https://user@control.makefast.io",
        "https://control.makefast.io\nfoo",
        "https://control.makefast.io'bar",
    ] {
        let mut bad_url = base_aws_opts();
        bad_url.control_plane_url = bad_cp.to_string();
        assert!(
            matches!(
                generator::generate_cloud_plan(&bad_url),
                Err(CloudError::InvalidInput {
                    field: "control_plane_url",
                    ..
                })
            ),
            "expected control_plane_url `{bad_cp}` to be rejected"
        );
    }

    // Explicit loopback opt-in accepts localhost/127.0.0.1/[::1] http:// and still rejects remote http://
    assert!(
        mf_cloud::validator::validate_control_plane_url_with_options("http://127.0.0.1:8080", true)
            .is_ok()
    );
    assert!(
        mf_cloud::validator::validate_control_plane_url_with_options(
            "http://localhost:9000/api",
            true
        )
        .is_ok()
    );
    assert!(
        mf_cloud::validator::validate_control_plane_url_with_options("http://[::1]:8080", true)
            .is_ok()
    );
    assert!(
        mf_cloud::validator::validate_control_plane_url_with_options(
            "http://example.com:8080",
            true
        )
        .is_err()
    );
}

#[test]
fn write_cloud_plan_enforces_overwrite_guard_and_rejects_traversal_and_symlinks() {
    let dir = tempdir().unwrap();
    let out_root = dir.path().join("repo-out");

    let mut opts = base_aws_opts();
    opts.include_managed_k8s = true;
    opts.include_flux_gitops = true;
    let plan = generator::generate_cloud_plan(&opts).unwrap();

    // Initial write succeeds
    let written = write_cloud_plan(&plan, &out_root, false).expect("initial write should succeed");
    assert_eq!(written.len(), plan.files.len());
    for file in &plan.files {
        let on_disk = fs::read_to_string(out_root.join(&file.relative_path)).unwrap();
        assert_eq!(on_disk, file.content);
    }

    // Mutate one file on disk, verify `overwrite = false` refuses to clobber and preserves content
    let sentinel_path = out_root.join("infra/aws/versions.tf");
    fs::write(&sentinel_path, "# user local edit\n").unwrap();
    let err = write_cloud_plan(&plan, &out_root, false)
        .expect_err("overwrite=false must refuse existing files");
    assert!(matches!(err, CloudError::FileAlreadyExists { .. }));
    assert_eq!(
        fs::read_to_string(&sentinel_path).unwrap(),
        "# user local edit\n"
    );

    // `overwrite = true` cleanly restores plan content
    write_cloud_plan(&plan, &out_root, true).expect("overwrite=true should succeed");
    let expected_versions = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/versions.tf")
        .unwrap()
        .content;
    assert_eq!(
        &fs::read_to_string(&sentinel_path).unwrap(),
        expected_versions
    );

    // Reject path traversal and absolute relative_path
    for bad_rel in [
        "/etc/passwd",
        "../escape.tf",
        "infra/../../escape.tf",
        "infra\\aws\\main.tf",
        "./infra/aws/main.tf",
    ] {
        let evil_plan = CloudGenerationPlan {
            provider: CloudProvider::Aws,
            project_name: "safe".to_string(),
            region: "us-east-1".to_string(),
            include_managed_k8s: false,
            include_flux_gitops: false,
            estimated_base_monthly_usd: 100.0,
            files: vec![GeneratedFile {
                relative_path: bad_rel.to_string(),
                content: "# test\n".to_string(),
                sha256: sha256_hex(b"# test\n"),
            }],
        };
        let target_dir = dir.path().join("traversal-check");
        assert!(
            matches!(
                write_cloud_plan(&evil_plan, &target_dir, true),
                Err(CloudError::UnsafePath { .. })
            ),
            "must reject unsafe relative_path: {bad_rel}"
        );
    }

    // Reject symlinked output root, symlinked intermediate dir, and symlinked target file
    #[cfg(unix)]
    {
        let outside = dir.path().join("outside-secret");
        fs::create_dir_all(&outside).unwrap();

        let symlink_root = dir.path().join("symlink-root");
        symlink(&outside, &symlink_root).unwrap();
        assert!(matches!(
            write_cloud_plan(&plan, &symlink_root, true),
            Err(CloudError::UnsafePath { .. })
        ));

        let nested_root = dir.path().join("nested-with-symlink");
        fs::create_dir_all(&nested_root).unwrap();
        symlink(&outside, nested_root.join("infra")).unwrap();
        assert!(matches!(
            write_cloud_plan(&plan, &nested_root, true),
            Err(CloudError::UnsafePath { .. })
        ));

        let file_link_root = dir.path().join("file-symlink-root");
        fs::create_dir_all(file_link_root.join("infra/aws")).unwrap();
        let victim_file = outside.join("victim.txt");
        fs::write(&victim_file, "do-not-touch").unwrap();
        symlink(&victim_file, file_link_root.join("infra/aws/versions.tf")).unwrap();
        assert!(matches!(
            write_cloud_plan(&plan, &file_link_root, true),
            Err(CloudError::UnsafePath { .. })
        ));
        assert_eq!(fs::read_to_string(&victim_file).unwrap(), "do-not-touch");
    }
}
