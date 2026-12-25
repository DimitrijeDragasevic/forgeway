use fw_gate::{
    is_iam_or_network_resource_type, is_stateful_resource_type, score_plan_json,
    STATEFUL_RESOURCE_TYPES,
};
use fw_protocol::RiskLevel;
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
fn eks_nat_eip_ecs_serverless_and_rds_blast_radius_actions_and_risk_floors_are_scored() {
    // 1. Pure compute/networking create plan (EKS cluster + node group + NAT + EIP) -> Low risk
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
    assert_eq!(eks_report.engine, "opentofu");
    assert_eq!(eks_report.actions.create, 4);
    assert_eq!(eks_report.risk_floor, RiskLevel::Low);
    assert!(eks_report.passed_policy);

    // 2. Updating EKS node group scaling raises risk floor to Medium
    let update_ng_plan = json!({
        "terraform_version": "1.10.0",
        "resource_changes": [{
            "address": "aws_eks_node_group.default",
            "type": "aws_eks_node_group",
            "change": {
                "actions": ["update"],
                "before": { "desired_size": 2 },
                "after": { "desired_size": 4 }
            }
        }]
    })
    .to_string();
    let update_ng = score_plan_json(&update_ng_plan, None).expect("updated node group");
    assert_eq!(update_ng.actions.update, 1);
    assert_eq!(update_ng.risk_floor, RiskLevel::Medium);
    assert!(update_ng.passed_policy);

    // 3. Serverless stack: Lambda + CloudFront (CloudFront is IAM/edge network boundary -> High)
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
    assert_eq!(srv_report.actions.create, 2);
    assert_eq!(
        srv_report.iam_or_network_changes,
        vec!["aws_cloudfront_distribution.web"]
    );
    assert_eq!(srv_report.risk_floor, RiskLevel::High);
    assert!(srv_report.passed_policy);

    // 4. Replacing stateless EC2 raises High, while replacing stateful RDS raises Critical & fails policy
    let stateless_replace_plan = json!({
        "terraform_version": "1.10.0",
        "resource_changes": [{
            "address": "aws_instance.edge",
            "type": "aws_instance",
            "change": {
                "actions": ["delete", "create"],
                "before": { "instance_type": "t4g.nano" },
                "after": { "instance_type": "t4g.micro" }
            }
        }]
    })
    .to_string();
    let stateless_rep =
        score_plan_json(&stateless_replace_plan, None).expect("stateless replace plan");
    assert_eq!(stateless_rep.actions.replace, 1);
    assert_eq!(stateless_rep.risk_floor, RiskLevel::High);
    assert!(stateless_rep.passed_policy);

    let stateful_replace_plan = json!({
        "terraform_version": "1.10.0",
        "resource_changes": [{
            "address": "aws_db_instance.meta",
            "type": "aws_db_instance",
            "change": {
                "actions": ["delete", "create"],
                "before": { "instance_class": "db.t4g.micro" },
                "after": { "instance_class": "db.t4g.small" }
            }
        }]
    })
    .to_string();
    let stateful_rep =
        score_plan_json(&stateful_replace_plan, None).expect("stateful replace plan");
    assert_eq!(stateful_rep.actions.replace, 1);
    assert_eq!(stateful_rep.risk_floor, RiskLevel::Critical);
    assert!(!stateful_rep.passed_policy);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn prop_eks_and_compute_blast_radius_action_counts_and_risk_hierarchy(
        creates in 0usize..=4usize,
        updates in 0usize..=4usize,
        stateless_deletes in 0usize..=2usize,
        stateful_delete in any::<bool>(),
    ) {
        let mut changes = Vec::new();
        for i in 0..creates {
            changes.push(json!({
                "address": format!("aws_eks_node_group.create_{i}"),
                "type": "aws_eks_node_group",
                "change": { "actions": ["create"], "before": null, "after": {} }
            }));
        }
        for i in 0..updates {
            changes.push(json!({
                "address": format!("aws_eks_node_group.update_{i}"),
                "type": "aws_eks_node_group",
                "change": { "actions": ["update"], "before": {}, "after": {} }
            }));
        }
        for i in 0..stateless_deletes {
            changes.push(json!({
                "address": format!("aws_instance.del_{i}"),
                "type": "aws_instance",
                "change": { "actions": ["delete"], "before": {}, "after": null }
            }));
        }
        if stateful_delete {
            changes.push(json!({
                "address": "aws_rds_cluster.primary",
                "type": "aws_rds_cluster",
                "change": { "actions": ["delete"], "before": {}, "after": null }
            }));
        }

        let plan = json!({
            "terraform_version": "1.10.0 (OpenTofu)",
            "resource_changes": changes
        }).to_string();

        let report = score_plan_json(&plan, None).expect("eks blast-radius proptest");
        prop_assert_eq!(report.actions.create, creates);
        prop_assert_eq!(report.actions.update, updates);
        prop_assert_eq!(report.actions.delete, stateless_deletes + usize::from(stateful_delete));

        let expected_risk = if stateful_delete {
            RiskLevel::Critical
        } else if stateless_deletes > 0 {
            RiskLevel::High
        } else if updates > 0 {
            RiskLevel::Medium
        } else {
            RiskLevel::Low
        };
        prop_assert_eq!(report.risk_floor, expected_risk);
        prop_assert_eq!(report.passed_policy, !stateful_delete);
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
