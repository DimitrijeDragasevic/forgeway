use std::path::PathBuf;
use std::process::Command;

use mf_cloud::{
    estimate_aws_spot_monthly_usd, estimate_base_monthly_usd, generate_aws_serverless_stack,
    generate_aws_serverless_stack_for_engine, generate_cloud_plan,
    generate_cloud_plan_for_architecture, render_node_autoscaling_manifest,
    validate_cloudformation_yaml, validate_hcl_with_context, validate_yaml_manifest,
    write_cloud_plan, AwsArchitecture, CloudUpOptions, NodeAutoscalingSpec,
};
use mf_protocol::{sha256_hex, CloudProvider, IacEngineKind};
use proptest::prelude::*;
use tempfile::tempdir;

fn serverless_aws_opts(project_name: &str) -> CloudUpOptions {
    CloudUpOptions {
        provider: CloudProvider::Aws,
        project_name: project_name.to_string(),
        region: "us-east-1".to_string(),
        fork_instance_type: None,
        include_managed_k8s: false,
        include_flux_gitops: false,
        control_plane_url: "https://control.makefast.io".to_string(),
    }
}

fn discover_cached_engine(engine: IacEngineKind) -> Option<PathBuf> {
    let (env_var, bin_name) = match engine {
        IacEngineKind::OpenTofu => ("MAKEFAST_TEST_TOFU", "tofu"),
        IacEngineKind::Terraform => ("MAKEFAST_TEST_TERRAFORM", "terraform"),
    };
    if let Ok(p) = std::env::var(env_var) {
        let pb = PathBuf::from(p.trim());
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
fn aws_serverless_web_stack_emits_production_hardened_hcl_and_cloudformation() {
    let opts = serverless_aws_opts("reassistant");
    let plan = generate_aws_serverless_stack(&opts).expect("serverless stack should succeed");

    assert_eq!(plan.provider, CloudProvider::Aws);
    assert_eq!(plan.project_name, "reassistant");
    assert!(
        (2.0..=4.0).contains(&plan.estimated_base_monthly_usd),
        "serverless web stack should cost ~$2-$4/mo, got ${}",
        plan.estimated_base_monthly_usd
    );

    let paths: Vec<&str> = plan
        .files
        .iter()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "infra/aws/backend.tf",
            "infra/aws/cloudformation-serverless.yaml",
            "infra/aws/outputs.tf",
            "infra/aws/serverless_web.tf",
            "infra/aws/variables.tf",
            "infra/aws/versions.tf",
        ]
    );

    for file in &plan.files {
        assert_eq!(sha256_hex(file.content.as_bytes()), file.sha256);
        if file.relative_path.ends_with(".tf") || file.relative_path.ends_with(".tofu") {
            validate_hcl_with_context(&file.content, &file.relative_path)
                .expect("every HCL file must validate");
        }
    }

    // Verify `.tofu` context validation works cleanly via `validate_hcl_with_context`.
    let web_tf = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/serverless_web.tf")
        .unwrap()
        .content;
    validate_hcl_with_context(web_tf, "infra/aws/serverless_web.tofu")
        .expect(".tofu validation should succeed");

    // 1. ARM64 Lambda container image + RESPONSE_STREAM Function URL + BOTH permissions
    assert!(web_tf.contains(r#"package_type  = "Image""#));
    assert!(web_tf.contains(r#"architectures = ["arm64"]"#));
    assert!(web_tf.contains(r#"memory_size   = var.lambda_memory_size"#));
    assert!(web_tf.contains(r#"invoke_mode        = "RESPONSE_STREAM""#));
    assert!(web_tf.contains(r#"resource "aws_lambda_permission" "allow_function_url""#));
    assert!(web_tf.contains(r#"action                 = "lambda:InvokeFunctionUrl""#));
    assert!(web_tf.contains(r#"resource "aws_lambda_permission" "allow_invoke_via_function_url""#));
    assert!(web_tf.contains(r#"action        = "lambda:InvokeFunction""#));

    // 2. CloudFront PriceClass_100 + http2and3 + S3 OAC + /_next/static/* + /listings/* + x-forwarded-host + us-east-1 ACM
    assert!(web_tf.contains(r#"price_class     = "PriceClass_100""#));
    assert!(web_tf.contains(r#"http_version    = "http2and3""#));
    assert!(web_tf.contains(r#"resource "aws_cloudfront_origin_access_control" "assets""#));
    assert!(web_tf.contains(r#"path_pattern           = "/_next/static/*""#));
    assert!(web_tf.contains(r#"path_pattern           = "/listings/*""#));
    assert!(web_tf.contains(r#"resource "aws_cloudfront_function" "forward_host""#));
    assert!(web_tf.contains("x-forwarded-host"));
    assert!(web_tf.contains(r#"[var.domain_name, "www.${var.domain_name}"]"#));
    assert!(web_tf.contains(r#"provider = aws.us_east_1"#));

    // 3. Private S3 assets bucket (public access block, AES256, versioning, OAC policy)
    assert!(web_tf.contains(r#"resource "aws_s3_bucket_public_access_block" "assets""#));
    assert!(web_tf.contains(r#"block_public_acls       = true"#));
    assert!(web_tf.contains(r#"sse_algorithm = "AES256""#));
    assert!(web_tf.contains(r#"status = "Enabled""#));
    assert!(web_tf.contains(r#"Service = "cloudfront.amazonaws.com""#));

    // 4. Immutable ECR + keep 15 + Lambda pull policy
    assert!(web_tf.contains(r#"image_tag_mutability = "IMMUTABLE""#));
    assert!(web_tf.contains("countNumber = 15"));
    assert!(web_tf.contains(r#"resource "aws_ecr_repository_policy" "lambda_pull""#));
    assert!(web_tf.contains(r#"Service = "lambda.amazonaws.com""#));
    assert!(web_tf.contains(r#""ecr:BatchGetImage""#));
    assert!(web_tf.contains(r#""ecr:GetDownloadUrlForLayer""#));

    // 5. GitHub OIDC with BOTH thumbprints + dual trust (branch + Production env)
    assert!(web_tf.contains("6938fd4d98bab03faadb97b34396831e3780aea1"));
    assert!(web_tf.contains("1c58a3a8518e8759bf075b76b750d4f2df264fcd"));
    assert!(web_tf.contains("repo:${var.github_repository}:ref:refs/heads/${var.github_branch}"));
    assert!(web_tf.contains("repo:${var.github_repository}:environment:Production"));

    // 6. Opt-in toggles in variables.tf default to false + lambda_memory_size defaults to 512
    let vars_tf = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/variables.tf")
        .unwrap()
        .content;
    assert!(vars_tf.contains(r#"variable "lambda_memory_size""#));
    assert!(vars_tf.contains("default     = 512"));
    assert!(vars_tf.contains(r#"variable "enable_fork_pool""#));
    assert!(vars_tf.contains(r#"variable "enable_eks""#));
    assert!(vars_tf.contains(r#"variable "enable_rds""#));
    assert!(vars_tf.contains("default     = false"));

    // 7. Single-file CloudFormation bootstrap template validates cleanly
    let cfn_yaml = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/cloudformation-serverless.yaml")
        .unwrap()
        .content;
    validate_cloudformation_yaml(cfn_yaml).expect("CloudFormation YAML must validate");
    assert!(cfn_yaml.contains(r#"AWSTemplateFormatVersion: "2010-09-09""#));
    assert!(cfn_yaml.contains("Type: AWS::Lambda::Url"));
    assert!(cfn_yaml.contains("InvokeMode: RESPONSE_STREAM"));
    assert!(cfn_yaml.contains("InvokedViaFunctionUrl: true"));
    assert!(cfn_yaml.contains("Type: AWS::IAM::OIDCProvider"));
    assert!(cfn_yaml.contains("6938fd4d98bab03faadb97b34396831e3780aea1"));
    assert!(cfn_yaml.contains("1c58a3a8518e8759bf075b76b750d4f2df264fcd"));
    assert!(cfn_yaml.contains("PriceClass: PriceClass_100"));
    assert!(cfn_yaml.contains("HttpVersion: http2and3"));
}

#[test]
fn aws_fork_pool_supports_graviton_ami_scale_to_zero_and_dual_github_oidc() {
    let opts = serverless_aws_opts("graviton-pool");
    let plan = generate_cloud_plan(&opts).expect("fork pool plan");

    let fork_pool = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/fork_pool.tf")
        .unwrap()
        .content;

    assert!(fork_pool.contains("/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-6.1-x86_64"));
    assert!(fork_pool.contains("/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-6.1-arm64"));
    assert!(fork_pool.contains(r#"can(regex("^[a-z]+[0-9]+g", var.fork_instance_type))"#));
    assert!(fork_pool.contains("image_id      = local.fork_pool_ami_id"));
    assert!(fork_pool.contains("min_size            = 0"));
    assert!(fork_pool.contains("6938fd4d98bab03faadb97b34396831e3780aea1"));
    assert!(fork_pool.contains("1c58a3a8518e8759bf075b76b750d4f2df264fcd"));
    assert!(fork_pool.contains("repo:${var.github_repository}:environment:Production"));
}

#[test]
fn aws_cost_estimator_prices_graviton_serverless_and_eks_system_node_accurately() {
    // Serverless ARM64 Lambda ~$2.68/mo with zero NAT Gateway
    assert!(
        (estimate_base_monthly_usd(CloudProvider::Aws, "lambda-arm64-512m", false) - 2.68).abs()
            < 0.01
    );

    // Graviton SKUs do NOT fall through to $250.39 + $32.85 NAT = $283.24
    let t4g_nano = estimate_base_monthly_usd(CloudProvider::Aws, "t4g.nano", false);
    assert!(
        (t4g_nano - (3.40 + 32.85)).abs() < 0.01,
        "t4g.nano + NAT: {t4g_nano}"
    );
    assert!((estimate_aws_spot_monthly_usd("t4g.nano") - 1.15).abs() < 0.01);

    let t4g_micro = estimate_base_monthly_usd(CloudProvider::Aws, "t4g.micro", false);
    let t4g_small = estimate_base_monthly_usd(CloudProvider::Aws, "t4g.small", false);
    let t4g_medium = estimate_base_monthly_usd(CloudProvider::Aws, "t4g.medium", false);
    assert!(t4g_nano < t4g_micro && t4g_micro < t4g_small && t4g_small < t4g_medium);

    let c7g_med = estimate_base_monthly_usd(CloudProvider::Aws, "c7g.medium", false);
    let c7g_lg = estimate_base_monthly_usd(CloudProvider::Aws, "c7g.large", false);
    let c7g_xl = estimate_base_monthly_usd(CloudProvider::Aws, "c7g.xlarge", false);
    assert!(c7g_med < c7g_lg && c7g_lg < c7g_xl);

    let m7g_lg = estimate_base_monthly_usd(CloudProvider::Aws, "m7g.large", false);
    let m7g_xl = estimate_base_monthly_usd(CloudProvider::Aws, "m7g.xlarge", false);
    assert!(m7g_lg < m7g_xl && m7g_lg < 100.0);

    // EKS adds $73.00 control plane + $70.08 m6i.large system node = $143.08
    let without_k8s = estimate_base_monthly_usd(CloudProvider::Aws, "i4i.xlarge", false);
    let with_k8s = estimate_base_monthly_usd(CloudProvider::Aws, "i4i.xlarge", true);
    assert!(
        ((with_k8s - without_k8s) - 143.08).abs() < 0.01,
        "AWS EKS delta must include m6i.large system node ($143.08), got {}",
        with_k8s - without_k8s
    );
}

#[test]
fn karpenter_autoscaling_emits_graviton_families_for_arm64_only_specs() {
    let arm_general = NodeAutoscalingSpec {
        pool_name: "web-arm".to_string(),
        provider: CloudProvider::Aws,
        min_vcpus: 2,
        max_vcpus: 32,
        architectures: vec!["arm64".to_string()],
        spot_allowed: true,
        local_nvme_required: false,
        consolidate_idle_after_secs: 30,
    };
    let general_file = render_node_autoscaling_manifest(&arm_general).expect("arm64 general");
    validate_yaml_manifest(&general_file.content).expect("valid yaml");
    assert!(general_file.content.contains(r#"values: ["arm64"]"#));
    assert!(general_file
        .content
        .contains(r#"values: ["c7g", "m7g", "r7g", "t4g"]"#));
    assert!(!general_file.content.contains("c7i"));
    assert!(!general_file.content.contains("m7i"));

    let arm_nvme = NodeAutoscalingSpec {
        local_nvme_required: true,
        ..arm_general
    };
    let nvme_file = render_node_autoscaling_manifest(&arm_nvme).expect("arm64 nvme");
    validate_yaml_manifest(&nvme_file.content).expect("valid yaml");
    assert!(nvme_file
        .content
        .contains(r#"values: ["i4g", "c6gd", "m6gd"]"#));
    assert!(!nvme_file.content.contains("i4i"));
}

#[test]
fn real_tofu_and_terraform_fmt_and_validate_aws_serverless_stack() {
    let cache_dir = std::env::temp_dir().join("makefast-tf-plugin-cache");
    let _ = std::fs::create_dir_all(&cache_dir);

    for engine in [IacEngineKind::OpenTofu, IacEngineKind::Terraform] {
        let Some(bin) = discover_cached_engine(engine) else {
            continue;
        };

        let opts = serverless_aws_opts("reassistant-web");
        let plan = generate_aws_serverless_stack_for_engine(&opts, engine)
            .expect("serverless plan generation");
        let dir = tempdir().expect("tempdir");
        write_cloud_plan(&plan, dir.path(), false).expect("write serverless plan");
        let module_dir = dir.path().join("infra/aws");

        // 1. Canonical fmt check
        let fmt_out = Command::new(&bin)
            .args(["fmt", "-check", "-diff"])
            .current_dir(&module_dir)
            .output()
            .expect("run fmt");
        assert!(
            fmt_out.status.success(),
            "`{} fmt -check` failed for AWS Serverless ({engine:?}):\nstdout:\n{}\nstderr:\n{}",
            bin.display(),
            String::from_utf8_lossy(&fmt_out.stdout),
            String::from_utf8_lossy(&fmt_out.stderr),
        );

        // 2. Real provider schema validation via `init -backend=false` + `validate -json`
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
        let init_out = init_cmd.output().expect("run init");
        if !init_out.status.success() {
            let stderr = String::from_utf8_lossy(&init_out.stderr);
            if stderr.contains("no such host")
                || stderr.contains("connection refused")
                || stderr.contains("dial tcp")
            {
                continue;
            }
            panic!(
                "`{} init -backend=false` failed for AWS Serverless ({engine:?}):\n{stderr}",
                bin.display()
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
        let val_out = val_cmd.output().expect("run validate");
        let stdout = String::from_utf8_lossy(&val_out.stdout);
        let stderr = String::from_utf8_lossy(&val_out.stderr);
        assert!(
            val_out.status.success(),
            "`{} validate` failed for AWS Serverless ({engine:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            bin.display()
        );
        let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("parse validate json");
        assert_eq!(parsed["valid"].as_bool(), Some(true), "{stdout}");
        assert_eq!(parsed["error_count"].as_u64(), Some(0), "{stdout}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn prop_serverless_stack_is_deterministic_valid_and_low_cost(
        project_name in "[a-z0-9][a-z0-9-]{0,18}[a-z0-9]",
        use_terraform in any::<bool>(),
    ) {
        let engine = if use_terraform {
            IacEngineKind::Terraform
        } else {
            IacEngineKind::OpenTofu
        };
        let opts = serverless_aws_opts(&project_name);
        let plan_a = generate_cloud_plan_for_architecture(&opts, engine, AwsArchitecture::ServerlessWeb)
            .expect("serverless plan a");
        let plan_b = generate_cloud_plan_for_architecture(&opts, engine, AwsArchitecture::ServerlessWeb)
            .expect("serverless plan b");

        prop_assert_eq!(plan_a.files.len(), plan_b.files.len());
        prop_assert!((2.0..=4.0).contains(&plan_a.estimated_base_monthly_usd));
        for (fa, fb) in plan_a.files.iter().zip(plan_b.files.iter()) {
            prop_assert_eq!(&fa.relative_path, &fb.relative_path);
            prop_assert_eq!(&fa.sha256, &fb.sha256);
            prop_assert_eq!(&fa.content, &fb.content);
        }
    }

    #[test]
    fn prop_aws_spot_is_strictly_cheaper_than_on_demand_for_graviton_skus(
        sku in prop_oneof![
            Just("t4g.nano"),
            Just("t4g.micro"),
            Just("t4g.small"),
            Just("t4g.medium"),
            Just("c7g.medium"),
            Just("c7g.large"),
            Just("c7g.xlarge"),
            Just("m7g.large"),
            Just("m7g.xlarge"),
        ]
    ) {
        let spot = estimate_aws_spot_monthly_usd(sku);
        let on_demand_plus_nat = estimate_base_monthly_usd(CloudProvider::Aws, sku, false);
        let on_demand = on_demand_plus_nat - 32.85;
        prop_assert!(spot > 0.0);
        prop_assert!(spot < on_demand, "spot ({spot}) must be cheaper than on-demand ({on_demand}) for {sku}");
    }
}
