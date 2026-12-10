use std::fs;

use mf_cloud::{
    azure, flux, generator, render_node_autoscaling_manifest, validate_hcl_syntax_balance,
    validate_yaml_manifest, write_cloud_plan, CloudError, CloudUpOptions, NodeAutoscalingSpec,
};
use mf_protocol::{sha256_hex, CloudProvider};
use tempfile::tempdir;

fn base_azure_opts() -> CloudUpOptions {
    CloudUpOptions {
        provider: CloudProvider::Azure,
        project_name: "ledger-core".to_string(),
        region: "eastus2".to_string(),
        fork_instance_type: None,
        include_managed_k8s: false,
        include_flux_gitops: false,
        control_plane_url: "https://control.makefast.io".to_string(),
    }
}

#[test]
fn azure_minimal_plan_generates_validated_opentofu_nvme_vmss_oidc_and_zero_inbound_nsg() {
    let opts = base_azure_opts();
    assert_eq!(
        opts.resolved_fork_instance_type(),
        azure::DEFAULT_AZURE_FORK_INSTANCE_TYPE
    );
    assert_eq!(opts.resolved_fork_instance_type(), "Standard_L8s_v3");

    let plan = generator::generate_cloud_plan(&opts).expect("azure minimal plan must succeed");
    assert_eq!(plan.provider, CloudProvider::Azure);
    assert_eq!(plan.project_name, "ledger-core");
    assert_eq!(plan.region, "eastus2");
    assert!(!plan.include_managed_k8s);
    assert!(!plan.include_flux_gitops);

    let paths: Vec<&str> = plan
        .files
        .iter()
        .map(|f| f.relative_path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![
            "infra/azure/fork_pool.tf",
            "infra/azure/network.tf",
            "infra/azure/oidc_identity.tf",
            "infra/azure/outputs.tf",
            "infra/azure/variables.tf",
            "infra/azure/versions.tf",
        ]
    );

    for file in &plan.files {
        assert_eq!(sha256_hex(file.content.as_bytes()), file.sha256);
        validate_hcl_syntax_balance(&file.content).expect("every .tf file must validate");
    }

    let versions = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/versions.tf")
        .unwrap()
        .content;
    assert!(versions.contains(r#"source  = "hashicorp/azurerm""#));
    assert!(versions.contains(r#"version = "~> 4.0""#));
    assert!(versions.contains("encryption {"));
    assert!(versions.contains("enforced = true"));

    let network = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/network.tf")
        .unwrap()
        .content;
    assert!(network.contains(r#"resource "azurerm_resource_group" "fork_pool""#));
    assert!(network.contains(r#"resource "azurerm_virtual_network" "fork_vnet""#));
    assert!(network.contains(r#"resource "azurerm_public_ip" "fork_nat_pip""#));
    assert!(network.contains(r#"resource "azurerm_nat_gateway" "fork_outbound""#));
    assert!(
        network.contains(r#"resource "azurerm_network_security_group" "fork_pool_egress_only""#)
    );
    // Ensure zero external/Internet inbound allow rules exist anywhere in network.tf:
    // only intra-VNet (`VirtualNetwork`) and `AzureLoadBalancer` probes may be allowed,
    // followed by explicit `DenyAllInbound` at priority 4096 and `DenyAllOutbound` at priority 4096.
    for block in network.split("security_rule {").skip(1) {
        if block.contains(r#"direction                  = "Inbound""#)
            && block.contains(r#"access                     = "Allow""#)
        {
            assert!(
                block.contains(r#"source_address_prefix      = "VirtualNetwork""#)
                    || block.contains(r#"source_address_prefix      = "AzureLoadBalancer""#),
                "Inbound NSG Allow rule must only permit VirtualNetwork or AzureLoadBalancer:\n{block}"
            );
        }
    }
    assert!(network.contains(r#"name                       = "DenyAllInbound""#));
    assert!(network.contains(r#"name                       = "DenyAllOutbound""#));
    assert!(network.contains("priority                   = 4096"));
    assert!(network.contains(r#"name                         = "AllowAzureDnsOutbound""#));
    assert!(network.contains(r#"name                       = "AllowAzureCloudOutbound""#));
    assert!(network.contains("ManagedBy = local.managed_by"));

    let vars = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/variables.tf")
        .unwrap()
        .content;
    assert!(!vars.contains(r#"default     = "makefast-org/"#));
    assert!(vars.contains(r#"!startswith(lower(var.github_repository), "makefast-org/")"#));
    assert!(!vars.contains(r#"default     = "00000000-0000-0000-0000-000000000000""#));
    assert!(vars.contains(r#"variable "ssh_public_key""#));
    assert!(vars.contains(r#"variable "github_branch""#));
    assert!(vars.contains(r#"!strcontains(var.control_plane_url, "@")"#));

    let oidc = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/oidc_identity.tf")
        .unwrap()
        .content;
    assert!(oidc.contains(r#"resource "azurerm_user_assigned_identity" "github_oidc_planner""#));
    assert!(
        oidc.contains(r#"resource "azurerm_federated_identity_credential" "github_actions_oidc""#)
    );
    assert!(oidc.contains("api://AzureADTokenExchange"));

    let fork_pool = &plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/fork_pool.tf")
        .unwrap()
        .content;
    assert!(fork_pool.contains(r#"resource "azurerm_linux_virtual_machine_scale_set" "fork_pool""#));
    assert!(fork_pool.contains("admin_ssh_key {"));
    assert!(fork_pool.contains("public_key = var.ssh_public_key"));
    assert!(fork_pool.contains("lsblk -no pkname"));
    assert!(fork_pool.contains("mkfs.xfs -f -m reflink=1,crc=1"));
    assert!(fork_pool.contains("mkfs.btrfs"));
    assert!(fork_pool.contains("makefast worker --control-plane"));
    assert!(fork_pool.contains("--worker-id"));
    assert!(!fork_pool.contains("--dial-out"));
    assert!(!fork_pool.contains("public_ip_address {"));
}

#[test]
fn azure_full_plan_includes_aks_cilium_workload_identity_nap_and_flux_oci_sync() {
    let min_plan = generator::generate_cloud_plan(&base_azure_opts()).unwrap();

    let mut full_opts = base_azure_opts();
    full_opts.include_managed_k8s = true;
    full_opts.include_flux_gitops = true;
    let full_plan = generator::generate_cloud_plan(&full_opts).expect("azure full plan");

    assert!(full_plan.files.len() > min_plan.files.len());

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
            "infra/azure/aks.tf",
            "infra/azure/fork_pool.tf",
            "infra/azure/network.tf",
            "infra/azure/oidc_identity.tf",
            "infra/azure/outputs.tf",
            "infra/azure/variables.tf",
            "infra/azure/versions.tf",
        ]
    );

    let aks_tf = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/aks.tf")
        .unwrap()
        .content;
    validate_hcl_syntax_balance(aks_tf).expect("aks.tf valid HCL");
    assert!(
        aks_tf.contains(r#"resource "azurerm_role_assignment" "aks_subnet_network_contributor""#)
    );
    assert!(aks_tf.contains(r#"role_definition_name = "Network Contributor""#));
    assert!(aks_tf.contains(r#"resource "azurerm_kubernetes_cluster" "main""#));
    assert!(aks_tf.contains(r#"network_plugin_mode = "overlay""#));
    assert!(aks_tf.contains(r#"network_data_plane  = "cilium""#));
    assert!(aks_tf.contains("oidc_issuer_enabled       = true"));
    assert!(aks_tf.contains("workload_identity_enabled = true"));
    assert!(aks_tf.contains("node_provisioning_profile {"));
    assert!(aks_tf.contains("auto_scaler_profile {"));

    let flux_yaml = &full_plan
        .files
        .iter()
        .find(|f| f.relative_path == flux::FLUX_OCI_SYNC_REL_PATH)
        .unwrap()
        .content;
    validate_yaml_manifest(flux_yaml).expect("azure flux yaml valid");
    assert!(flux_yaml.contains("provider: generic"));
    assert!(!flux_yaml.contains("makefast-org"));
    assert!(flux_yaml.contains("kind: Namespace"));
    assert!(flux_yaml.contains("kind: ServiceAccount"));
    assert!(flux_yaml.contains("kind: RoleBinding"));
    assert!(flux_yaml.contains("provider: cosign"));
    assert!(flux_yaml.contains("serviceAccountName: ledger-core-tenant-reconciler"));
    assert!(flux_yaml.contains("name: ledger-core-base-stack"));

    // Custom larger Azure L-series SKU propagates into variables.tf
    let mut larger_opts = full_opts.clone();
    larger_opts.fork_instance_type = Some("Standard_L16s_v3".to_string());
    let larger_plan = generator::generate_cloud_plan(&larger_opts).expect("Standard_L16s_v3 plan");
    let larger_vars = &larger_plan
        .files
        .iter()
        .find(|f| f.relative_path == "infra/azure/variables.tf")
        .unwrap()
        .content;
    assert!(larger_vars.contains(r#"default     = "Standard_L16s_v3""#));

    // Safe filesystem write verification
    let dir = tempdir().unwrap();
    let out_dir = dir.path().join("azure-out");
    let written = write_cloud_plan(&full_plan, &out_dir, false).expect("write azure plan");
    assert_eq!(written.len(), full_plan.files.len());
    assert!(fs::read_to_string(out_dir.join("infra/azure/aks.tf"))
        .unwrap()
        .contains("network_data_plane"));
}

#[test]
fn cross_cloud_node_autoscaling_adapter_renders_valid_aws_gcp_and_azure_manifests() {
    let base_spec = NodeAutoscalingSpec {
        pool_name: "fork-burst".to_string(),
        provider: CloudProvider::Aws,
        min_vcpus: 4,
        max_vcpus: 64,
        architectures: vec!["x86_64".to_string(), "arm64".to_string()],
        spot_allowed: true,
        local_nvme_required: true,
        consolidate_idle_after_secs: 45,
    };

    // 1. AWS Karpenter NodePool + EC2NodeClass
    let aws_file = render_node_autoscaling_manifest(&base_spec).expect("aws autoscaling");
    assert_eq!(
        aws_file.relative_path,
        "k8s/autoscaling/fork-burst-aws-karpenter.yaml"
    );
    validate_yaml_manifest(&aws_file.content).expect("aws autoscaling yaml valid");
    assert!(aws_file.content.contains("kind: NodePool"));
    assert!(aws_file.content.contains("kind: EC2NodeClass"));
    assert!(aws_file.content.contains(r#"values: ["amd64", "arm64"]"#));
    assert!(aws_file
        .content
        .contains(r#"values: ["spot", "on-demand"]"#));
    assert!(aws_file.content.contains("instanceStorePolicy: RAID0"));
    assert!(aws_file.content.contains(r#"cpu: "64""#));
    assert!(aws_file.content.contains(r#"consolidateAfter: "45s""#));

    // 2. GCP GKE Custom ComputeClass (`cloud.google.com/v1` schema)
    let gcp_spec = NodeAutoscalingSpec {
        provider: CloudProvider::Gcp,
        spot_allowed: false,
        ..base_spec.clone()
    };
    let gcp_file = render_node_autoscaling_manifest(&gcp_spec).expect("gcp autoscaling");
    assert_eq!(
        gcp_file.relative_path,
        "k8s/autoscaling/fork-burst-gcp-nap.yaml"
    );
    validate_yaml_manifest(&gcp_file.content).expect("gcp autoscaling yaml valid");
    assert!(gcp_file.content.contains("apiVersion: cloud.google.com/v1"));
    assert!(gcp_file.content.contains("kind: ComputeClass"));
    assert!(gcp_file.content.contains("priorities:"));
    assert!(gcp_file.content.contains("nodePoolAutoCreation:"));
    assert!(gcp_file.content.contains("activeMigration:"));
    assert!(gcp_file.content.contains("optimizeRulePriority: true"));
    assert!(gcp_file
        .content
        .contains("whenUnsatisfiable: ScaleUpAnyway"));
    assert!(gcp_file.content.contains("localSSDCount: 1"));
    assert!(!gcp_file.content.contains("autoProvisioningDefaults"));
    assert!(!gcp_file.content.contains("resourceLimits"));
    assert!(!gcp_file.content.contains("architectures:"));
    assert!(!gcp_file.content.contains("consolidateIdleAfterSeconds"));
    assert!(!gcp_file.content.contains("spot: true"));

    // 3. Azure AKS Karpenter / NAP (`AKSNodeClass` + `NodePool`)
    let azure_spec = NodeAutoscalingSpec {
        provider: CloudProvider::Azure,
        ..base_spec.clone()
    };
    let azure_file = render_node_autoscaling_manifest(&azure_spec).expect("azure autoscaling");
    assert_eq!(
        azure_file.relative_path,
        "k8s/autoscaling/fork-burst-azure-karpenter.yaml"
    );
    validate_yaml_manifest(&azure_file.content).expect("azure autoscaling yaml valid");
    assert!(azure_file.content.contains("kind: AKSNodeClass"));
    assert!(azure_file.content.contains("kind: NodePool"));
    assert!(azure_file.content.contains("karpenter.azure.com/v1alpha2"));
    assert!(azure_file.content.contains(r#"values: ["L", "D"]"#));
    assert!(azure_file.content.contains(r#"consolidateAfter: "45s""#));

    // 4. Reject invalid autoscaling specifications
    let bad_vcpu = NodeAutoscalingSpec {
        min_vcpus: 32,
        max_vcpus: 16,
        ..base_spec.clone()
    };
    assert!(matches!(
        render_node_autoscaling_manifest(&bad_vcpu),
        Err(CloudError::InvalidInput {
            field: "max_vcpus",
            ..
        })
    ));

    let bad_arch = NodeAutoscalingSpec {
        architectures: vec!["mips64".to_string()],
        ..base_spec
    };
    assert!(matches!(
        render_node_autoscaling_manifest(&bad_arch),
        Err(CloudError::InvalidInput {
            field: "architectures",
            ..
        })
    ));
}
