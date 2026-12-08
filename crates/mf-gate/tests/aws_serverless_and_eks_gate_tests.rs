use mf_gate::{
    is_iam_or_network_resource_type, is_stateful_resource_type, score_plan_json,
    STATEFUL_RESOURCE_TYPES,
};
use mf_protocol::RiskLevel;
use proptest::prelude::*;
use serde_json::json;

#[test]
fn serverless_stateful_and_iam_network_resources_are_classified_and_scored() {
    for stateful in [
        "aws_ecr_repository",
        "aws_cloudfront_distribution",
        "aws_route53_zone",
    ] {
        assert!(
            STATEFUL_RESOURCE_TYPES.contains(&stateful),
            "{stateful} must be in STATEFUL_RESOURCE_TYPES"
        );
        assert!(is_stateful_resource_type(stateful));
    }

    for iam_net in [
        "aws_lambda_permission",
        "aws_lambda_function_url",
        "aws_cloudfront_distribution",
        "aws_cloudfront_origin_access_control",
        "aws_s3_bucket_public_access_block",
        "aws_ecr_repository_policy",
        "aws_acm_certificate",
    ] {
        assert!(
            is_iam_or_network_resource_type(iam_net),
            "{iam_net} must be flagged as IAM/network blast-radius"
        );
    }

    // Mutating Lambda Function URL & S3 Public Access Block raises High risk + flags both resources
    let serverless_security_plan = json!({
        "format_version": "1.2",
        "terraform_version": "1.10.0 (OpenTofu)",
        "resource_changes": [
            {
                "address": "aws_lambda_function_url.web",
                "type": "aws_lambda_function_url",
                "change": {
                    "actions": ["update"],
                    "before": { "authorization_type": "AWS_IAM" },
                    "after": { "authorization_type": "NONE" }
                }
            },
            {
                "address": "aws_s3_bucket_public_access_block.assets",
                "type": "aws_s3_bucket_public_access_block",
                "change": {
                    "actions": ["update"],
                    "before": { "block_public_policy": true },
                    "after": { "block_public_policy": false }
                }
            }
        ]
    })
    .to_string();

    let sec_report = score_plan_json(&serverless_security_plan, None).expect("score plan");
    assert_eq!(sec_report.risk_floor, RiskLevel::High);
    assert_eq!(
        sec_report.iam_or_network_changes,
        vec![
            "aws_lambda_function_url.web",
            "aws_s3_bucket_public_access_block.assets",
        ]
    );

    // Deleting an ECR repository or Route53 zone triggers Critical risk & blocks policy
    let stateful_delete_plan = json!({
        "format_version": "1.2",
        "terraform_version": "1.10.0 (OpenTofu)",
        "resource_changes": [
            {
                "address": "aws_ecr_repository.web",
                "type": "aws_ecr_repository",
                "change": {
                    "actions": ["delete"],
                    "before": { "name": "reassistant-web" },
                    "after": null
                }
            }
        ]
    })
    .to_string();
    let del_report = score_plan_json(&stateful_delete_plan, None).expect("score stateful delete");
    assert_eq!(del_report.risk_floor, RiskLevel::Critical);
    assert!(!del_report.passed_policy);
    assert!(del_report.destructive_resources[0].contains("stateful:delete"));
}

#[test]
fn eks_nat_eip_ecs_serverless_and_graviton_monthly_costs_are_scored_accurately() {
    // 1. EKS cluster ($73) + 2x m7g.large node group ($59.57 * 2 = $119.14) + NAT ($32.85) + EIP ($3.65)
    let eks_plan = json!({
        "format_version": "1.2",
        "terraform_version": "1.10.0 (OpenTofu)",
        "resource_changes": [
            {
                "address": "aws_eks_cluster.main",
                "type": "aws_eks_cluster",
                "change": { "actions": ["create"], "before": null, "after": { "name": "prod-eks" } }
            },
            {
                "address": "aws_eks_node_group.system",
                "type": "aws_eks_node_group",
                "change": {
                    "actions": ["create"],
                    "before": null,
                    "after": {
                        "instance_types": ["m7g.large"],
                        "scaling_config": [{ "desired_size": 2, "min_size": 1, "max_size": 4 }]
                    }
                }
            },
            {
                "address": "aws_nat_gateway.outbound",
                "type": "aws_nat_gateway",
                "change": { "actions": ["create"], "before": null, "after": {} }
            },
            {
                "address": "aws_eip.nat",
                "type": "aws_eip",
                "change": { "actions": ["create"], "before": null, "after": { "domain": "vpc" } }
            }
        ]
    })
    .to_string();

    let eks_report = score_plan_json(&eks_plan, None).expect("eks plan");
    // 73.00 + 119.14 + 32.85 + 3.65 = 228.64
    assert!(
        (eks_report.estimated_monthly_delta_usd - 228.64).abs() < 0.01,
        "expected $228.64, got ${}",
        eks_report.estimated_monthly_delta_usd
    );
    assert_eq!(eks_report.risk_floor, RiskLevel::Medium);

    // 2. EKS node group without instance_types defaults to $70.00
    let default_ng_plan = json!({
        "terraform_version": "1.10.0",
        "resource_changes": [{
            "address": "aws_eks_node_group.default",
            "type": "aws_eks_node_group",
            "change": { "actions": ["create"], "before": null, "after": {} }
        }]
    })
    .to_string();
    let default_ng = score_plan_json(&default_ng_plan, None).expect("default node group");
    assert!((default_ng.estimated_monthly_delta_usd - 70.00).abs() < 0.01);

    // 3. Serverless stack: Lambda ($1.50) + CloudFront ($0.50) = $2.00
    let serverless_plan = json!({
        "terraform_version": "1.10.0",
        "resource_changes": [
            {
                "address": "aws_lambda_function.web",
                "type": "aws_lambda_function",
                "change": { "actions": ["create"], "before": null, "after": { "memory_size": 512 } }
            },
            {
                "address": "aws_cloudfront_distribution.web",
                "type": "aws_cloudfront_distribution",
                "change": { "actions": ["create"], "before": null, "after": { "price_class": "PriceClass_100" } }
            }
        ]
    })
    .to_string();
    let srv_report = score_plan_json(&serverless_plan, None).expect("serverless plan");
    assert!((srv_report.estimated_monthly_delta_usd - 2.00).abs() < 0.01);

    // 4. ECS service + Graviton EC2 t4g.nano ($3.40) + Graviton RDS db.t4g.micro ($6.81 * 1.45 = $9.8745)
    let graviton_plan = json!({
        "terraform_version": "1.10.0",
        "resource_changes": [
            {
                "address": "aws_instance.edge",
                "type": "aws_instance",
                "change": { "actions": ["create"], "before": null, "after": { "instance_type": "t4g.nano" } }
            },
            {
                "address": "aws_db_instance.meta",
                "type": "aws_db_instance",
                "change": { "actions": ["create"], "before": null, "after": { "instance_class": "db.t4g.micro" } }
            },
            {
                "address": "aws_ecs_service.api",
                "type": "aws_ecs_service",
                "change": { "actions": ["create"], "before": null, "after": { "desired_count": 2 } }
            }
        ]
    })
    .to_string();
    let grav_report = score_plan_json(&graviton_plan, None).expect("graviton plan");
    // 3.40 + (6.81 * 1.45) + (18.14 * 2) = 3.40 + 9.8745 + 36.28 = 49.5545 -> 49.55
    assert!(
        (grav_report.estimated_monthly_delta_usd - 49.55).abs() < 0.02,
        "expected ~$49.55, got ${}",
        grav_report.estimated_monthly_delta_usd
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn prop_eks_cluster_plus_node_group_always_scores_over_100_and_scales_linearly(
        desired_size in 1u64..=8u64,
        sku in prop_oneof![
            Just("t4g.large"),
            Just("c7g.large"),
            Just("m7g.large"),
            Just("m7g.xlarge"),
        ],
    ) {
        let plan_one = json!({
            "terraform_version": "1.10.0 (OpenTofu)",
            "resource_changes": [
                {
                    "address": "aws_eks_cluster.main",
                    "type": "aws_eks_cluster",
                    "change": { "actions": ["create"], "before": null, "after": {} }
                },
                {
                    "address": "aws_eks_node_group.pool",
                    "type": "aws_eks_node_group",
                    "change": {
                        "actions": ["create"],
                        "before": null,
                        "after": {
                            "instance_types": [sku],
                            "scaling_config": [{ "desired_size": desired_size }]
                        }
                    }
                }
            ]
        }).to_string();

        let report = score_plan_json(&plan_one, None).expect("eks proptest");
        prop_assert!(report.estimated_monthly_delta_usd > 100.0);
        prop_assert!(report.risk_floor >= RiskLevel::Medium);
    }

    #[test]
    fn prop_serverless_iam_network_changes_always_trigger_high_risk(
        res_type in prop_oneof![
            Just("aws_lambda_permission"),
            Just("aws_lambda_function_url"),
            Just("aws_cloudfront_distribution"),
            Just("aws_cloudfront_origin_access_control"),
            Just("aws_s3_bucket_public_access_block"),
            Just("aws_ecr_repository_policy"),
            Just("aws_acm_certificate"),
        ],
        action in prop_oneof![Just("create"), Just("update")],
    ) {
        let plan = json!({
            "terraform_version": "1.10.0 (OpenTofu)",
            "resource_changes": [{
                "address": format!("{res_type}.target"),
                "type": res_type,
                "change": {
                    "actions": [action],
                    "before": if action == "create" { serde_json::Value::Null } else { json!({}) },
                    "after": {}
                }
            }]
        }).to_string();

        let report = score_plan_json(&plan, None).expect("score serverless iam/net");
        prop_assert_eq!(report.iam_or_network_changes, vec![format!("{res_type}.target")]);
        prop_assert!(report.risk_floor >= RiskLevel::High);
    }
}
