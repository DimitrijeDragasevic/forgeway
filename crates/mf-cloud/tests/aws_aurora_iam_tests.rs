//! Verification tests for AWS Aurora least-privilege IAM OpenTofu generation
//! (`generate_aws_aurora_iam_plan` and `generate_cloud_plan_with_aurora_addon`).

use mf_cloud::{
    generate_aws_aurora_iam_plan, generate_aws_aurora_iam_plan_for_engine,
    generate_cloud_plan_with_aurora_addon, AwsAuroraIamOptions, CloudUpOptions,
};
use mf_protocol::{CloudProvider, IacEngineKind};

#[test]
fn standalone_aurora_iam_plan_generates_least_privilege_oidc_and_fork_scoped_delete() {
    let plan = generate_aws_aurora_iam_plan(&AwsAuroraIamOptions {
        project_name: "billing".to_string(),
        region: "us-east-1".to_string(),
        source_cluster_id: "prod-billing-aurora".to_string(),
        kms_key_arn: Some("arn:aws:kms:us-east-1:123456789012:key/abc-123".to_string()),
    })
    .expect("generate Aurora IAM plan");

    let paths: Vec<&str> = plan
        .files
        .iter()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "infra/aws/aurora_iam.tf",
            "infra/aws/backend.tf",
            "infra/aws/outputs.tf",
            "infra/aws/variables.tf",
            "infra/aws/versions.tf",
        ]
    );

    let iam_tf = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/aurora_iam.tf")
        .unwrap()
        .content;

    assert!(iam_tf.contains("aws_iam_openid_connect_provider"));
    assert!(iam_tf.contains("aws_iam_role\" \"makefast_aurora_cloner\""));
    assert!(iam_tf.contains("rds:RestoreDBClusterToPointInTime"));
    assert!(iam_tf.contains("rds:CreateDBInstance"));
    assert!(iam_tf.contains("rds:DeleteDBCluster"));
    assert!(iam_tf.contains("rds:DeleteDBInstance"));
    assert!(iam_tf.contains("cluster:makefast-fork-*"));
    assert!(iam_tf.contains("db:makefast-fork-*"));
    assert!(iam_tf.contains("\"rds:cluster-tag/ManagedBy\" = \"makefast-aurora-clone\""));
    assert!(iam_tf.contains("\"kms:ViaService\" = \"rds.${var.aws_region}.amazonaws.com\""));

    // Must never grant wildcard delete permissions.
    assert!(!iam_tf.contains("rds:*"));
}

#[test]
fn terraform_engine_aurora_iam_plan_omits_opentofu_encryption_block() {
    let plan = generate_aws_aurora_iam_plan_for_engine(
        &AwsAuroraIamOptions {
            project_name: "billing".to_string(),
            region: "eu-west-1".to_string(),
            source_cluster_id: "prod-eu-aurora".to_string(),
            kms_key_arn: None,
        },
        IacEngineKind::Terraform,
    )
    .expect("generate Terraform-compatible Aurora IAM plan");

    let versions = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/versions.tf")
        .unwrap()
        .content;
    assert!(!versions.contains("encryption {"));
}

#[test]
fn fork_pool_with_aurora_addon_attaches_policy_to_fork_worker_role() {
    let opts = CloudUpOptions {
        provider: CloudProvider::Aws,
        project_name: "shop".to_string(),
        region: "us-west-2".to_string(),
        fork_instance_type: None,
        include_managed_k8s: false,
        include_flux_gitops: false,
        control_plane_url: "https://control.makefast.io".to_string(),
    };
    let plan =
        generate_cloud_plan_with_aurora_addon(&opts, IacEngineKind::OpenTofu, "shop-prod-db")
            .expect("generate fork pool + aurora addon");
    let addon = plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/aws/aurora_iam.tf")
        .expect("aurora_iam.tf present");
    assert!(addon.content.contains("role = aws_iam_role.fork_worker.id"));
    assert!(addon.content.contains("default     = \"shop-prod-db\""));
    assert!(addon.content.contains("cluster:makefast-fork-*"));
}

#[test]
fn invalid_aurora_cluster_id_and_kms_arn_are_rejected() {
    let bad_cluster = generate_aws_aurora_iam_plan(&AwsAuroraIamOptions {
        project_name: "shop".to_string(),
        region: "us-east-1".to_string(),
        source_cluster_id: "BAD_UPPER--ID".to_string(),
        kms_key_arn: None,
    });
    assert!(bad_cluster.is_err());

    let bad_kms = generate_aws_aurora_iam_plan(&AwsAuroraIamOptions {
        project_name: "shop".to_string(),
        region: "us-east-1".to_string(),
        source_cluster_id: "shop-prod".to_string(),
        kms_key_arn: Some("not-a-kms-arn".to_string()),
    });
    assert!(bad_kms.is_err());
}
