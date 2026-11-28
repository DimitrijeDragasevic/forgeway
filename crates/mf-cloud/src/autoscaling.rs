//! Cross-Cloud Node Autoscaling Adapter (`product-plan.md §3.8`).
//!
//! Translates a single declarative [`NodeAutoscalingSpec`] into validated,
//! cloud-native autoscaling manifests across AWS (Karpenter `NodePool` + `EC2NodeClass`),
//! GCP (GKE Node Auto-Provisioning `autoProvisioningDefaults` + `ComputeClass`),
//! and Azure (AKS Karpenter / NAP `AKSNodeClass` + `NodePool`).

use mf_protocol::{sha256_hex, CloudProvider, GeneratedFile};
use serde::{Deserialize, Serialize};

use crate::validator::{validate_project_name, validate_yaml_with_context};
use crate::CloudError;

/// Unified cross-cloud node autoscaling behaviour specification spanning AWS, GCP, and Azure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeAutoscalingSpec {
    pub pool_name: String,
    pub provider: CloudProvider,
    pub min_vcpus: u32,
    pub max_vcpus: u32,
    pub architectures: Vec<String>,
    pub spot_allowed: bool,
    pub local_nvme_required: bool,
    pub consolidate_idle_after_secs: u64,
}

impl NodeAutoscalingSpec {
    pub fn validate(&self) -> Result<Vec<String>, CloudError> {
        validate_project_name(&self.pool_name).map_err(|e| match e {
            CloudError::InvalidInput { reason, .. } => CloudError::InvalidInput {
                field: "pool_name",
                reason,
            },
            other => other,
        })?;

        if self.max_vcpus == 0 || self.max_vcpus < self.min_vcpus {
            return Err(CloudError::InvalidInput {
                field: "max_vcpus",
                reason: "max_vcpus must be >= 1 and >= min_vcpus".to_string(),
            });
        }

        if self.consolidate_idle_after_secs == 0 {
            return Err(CloudError::InvalidInput {
                field: "consolidate_idle_after_secs",
                reason: "consolidate_idle_after_secs must be >= 1".to_string(),
            });
        }

        if self.architectures.is_empty() {
            return Err(CloudError::InvalidInput {
                field: "architectures",
                reason: "at least one CPU architecture (`amd64` or `arm64`) is required"
                    .to_string(),
            });
        }

        let mut normalized_archs = Vec::with_capacity(self.architectures.len());
        for raw_arch in &self.architectures {
            let norm = match raw_arch.trim().to_ascii_lowercase().as_str() {
                "amd64" | "x86_64" => "amd64",
                "arm64" | "aarch64" => "arm64",
                other => {
                    return Err(CloudError::InvalidInput {
                        field: "architectures",
                        reason: format!(
                            "unsupported CPU architecture `{other}` (expected `amd64` or `arm64`)"
                        ),
                    });
                }
            };
            if !normalized_archs.iter().any(|a| a == norm) {
                normalized_archs.push(norm.to_string());
            }
        }

        Ok(normalized_archs)
    }
}

/// Renders a validated cloud-native Kubernetes node autoscaling manifest from `spec`.
pub fn render_node_autoscaling_manifest(
    spec: &NodeAutoscalingSpec,
) -> Result<GeneratedFile, CloudError> {
    let archs = spec.validate()?;

    let (relative_path, content) = match spec.provider {
        CloudProvider::Aws => (
            format!("k8s/autoscaling/{}-aws-karpenter.yaml", spec.pool_name),
            render_aws_karpenter_manifest(spec, &archs),
        ),
        CloudProvider::Gcp => (
            format!("k8s/autoscaling/{}-gcp-nap.yaml", spec.pool_name),
            render_gcp_nap_manifest(spec, &archs),
        ),
        CloudProvider::Azure => (
            format!("k8s/autoscaling/{}-azure-karpenter.yaml", spec.pool_name),
            render_azure_karpenter_manifest(spec, &archs),
        ),
    };

    validate_yaml_with_context(&content, &relative_path)?;
    let sha256 = sha256_hex(content.as_bytes());

    Ok(GeneratedFile {
        relative_path,
        content,
        sha256,
    })
}

fn format_yaml_string_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("\"{s}\"")).collect();
    format!("[{}]", quoted.join(", "))
}

fn render_aws_karpenter_manifest(spec: &NodeAutoscalingSpec, archs: &[String]) -> String {
    let arch_list = format_yaml_string_list(archs);
    let capacity_types = if spec.spot_allowed {
        r#"["spot", "on-demand"]"#
    } else {
        r#"["on-demand"]"#
    };
    let families = if spec.local_nvme_required {
        r#"["i4i", "c6id", "m6id"]"#
    } else {
        r#"["c7i", "m7i", "r7i"]"#
    };
    let store_policy_line = if spec.local_nvme_required {
        "  instanceStorePolicy: RAID0\n"
    } else {
        ""
    };
    let max_mem_gib = (spec.max_vcpus as u64) * 4;

    format!(
        r#"# Cross-cloud Makefast Node Autoscaling Adapter — AWS Karpenter NodePool + EC2NodeClass
apiVersion: karpenter.sh/v1
kind: NodePool
metadata:
  name: {pool_name}
  labels:
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: aws
spec:
  template:
    metadata:
      labels:
        makefast.io/autoscaling-pool: {pool_name}
    spec:
      nodeClassRef:
        group: karpenter.k8s.aws
        kind: EC2NodeClass
        name: {pool_name}-ec2
      requirements:
        - key: kubernetes.io/arch
          operator: In
          values: {arch_list}
        - key: karpenter.sh/capacity-type
          operator: In
          values: {capacity_types}
        - key: karpenter.k8s.aws/instance-family
          operator: In
          values: {families}
  limits:
    cpu: "{max_vcpus}"
    memory: "{max_mem_gib}Gi"
  disruption:
    consolidationPolicy: WhenEmptyOrUnderutilized
    consolidateAfter: "{consolidate_secs}s"
---
apiVersion: karpenter.k8s.aws/v1
kind: EC2NodeClass
metadata:
  name: {pool_name}-ec2
  labels:
    app.kubernetes.io/managed-by: makefast
spec:
  amiSelectorTerms:
    - alias: bottlerocket@latest
  role: "{pool_name}-karpenter-node"
{store_policy_line}  subnetSelectorTerms:
    - tags:
        Name: "*private*"
  securityGroupSelectorTerms:
    - tags:
        Name: "*egress-only*"
  metadataOptions:
    httpEndpoint: enabled
    httpPutResponseHopLimit: 1
    httpTokens: required
"#,
        pool_name = spec.pool_name,
        arch_list = arch_list,
        capacity_types = capacity_types,
        families = families,
        max_vcpus = spec.max_vcpus,
        max_mem_gib = max_mem_gib,
        consolidate_secs = spec.consolidate_idle_after_secs,
        store_policy_line = store_policy_line,
    )
}

fn render_gcp_nap_manifest(spec: &NodeAutoscalingSpec, archs: &[String]) -> String {
    let arch_list = format_yaml_string_list(archs);
    let machine_family = if spec.local_nvme_required { "c3" } else { "n2" };
    let lssd_block = if spec.local_nvme_required {
        "      storage:\n        localSSDCount: 1\n"
    } else {
        ""
    };
    let priorities = if spec.spot_allowed {
        format!(
            "    - machineFamily: {machine_family}\n      spot: true\n      minCores: {min_cores}\n{lssd_block}    - machineFamily: {machine_family}\n      spot: false\n      minCores: {min_cores}\n{lssd_block}",
            machine_family = machine_family,
            min_cores = spec.min_vcpus.max(1),
            lssd_block = lssd_block,
        )
    } else {
        format!(
            "    - machineFamily: {machine_family}\n      spot: false\n      minCores: {min_cores}\n{lssd_block}",
            machine_family = machine_family,
            min_cores = spec.min_vcpus.max(1),
            lssd_block = lssd_block,
        )
    };
    let max_mem_gb = (spec.max_vcpus as u64) * 4;
    let min_mem_gb = (spec.min_vcpus as u64) * 4;

    format!(
        r#"# Cross-cloud Makefast Node Autoscaling Adapter — GKE Node Auto-Provisioning + ComputeClass
apiVersion: cloud.google.com/v1
kind: ComputeClass
metadata:
  name: {pool_name}
  labels:
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: gcp
spec:
  autoProvisioningDefaults:
    oauthScopes:
      - "https://www.googleapis.com/auth/cloud-platform"
    imageType: COS_CONTAINERD
    shieldedInstanceConfig:
      enableSecureBoot: true
      enableIntegrityMonitoring: true
    management:
      autoUpgrade: true
      autoRepair: true
    consolidateIdleAfterSeconds: {consolidate_secs}
  resourceLimits:
    - resourceType: cpu
      minimum: {min_vcpus}
      maximum: {max_vcpus}
    - resourceType: memory
      minimum: {min_mem_gb}
      maximum: {max_mem_gb}
  architectures: {arch_list}
  priorities:
{priorities}  nodePoolAutoCreation:
    enabled: true
  whenUnsatisfiable: ScaleUpAnyway
"#,
        pool_name = spec.pool_name,
        consolidate_secs = spec.consolidate_idle_after_secs,
        min_vcpus = spec.min_vcpus,
        max_vcpus = spec.max_vcpus,
        min_mem_gb = min_mem_gb,
        max_mem_gb = max_mem_gb,
        arch_list = arch_list,
        priorities = priorities,
    )
}

fn render_azure_karpenter_manifest(spec: &NodeAutoscalingSpec, archs: &[String]) -> String {
    let arch_list = format_yaml_string_list(archs);
    let capacity_types = if spec.spot_allowed {
        r#"["spot", "on-demand"]"#
    } else {
        r#"["on-demand"]"#
    };
    let sku_families = if spec.local_nvme_required {
        r#"["L", "D"]"#
    } else {
        r#"["D", "E", "F"]"#
    };
    let nvme_requirement = if spec.local_nvme_required {
        r#"        - key: karpenter.azure.com/sku-storage-ephemeral-os-maxsize
          operator: Gt
          values: ["100"]
"#
    } else {
        ""
    };
    let max_mem_gib = (spec.max_vcpus as u64) * 4;

    format!(
        r#"# Cross-cloud Makefast Node Autoscaling Adapter — Azure AKS NAP / Karpenter AKSNodeClass + NodePool
apiVersion: karpenter.azure.com/v1alpha2
kind: AKSNodeClass
metadata:
  name: {pool_name}-aks
  labels:
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: azure
spec:
  imageFamily: AzureLinux
  osDiskSizeGB: 64
---
apiVersion: karpenter.sh/v1
kind: NodePool
metadata:
  name: {pool_name}
  labels:
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: azure
spec:
  template:
    metadata:
      labels:
        makefast.io/autoscaling-pool: {pool_name}
    spec:
      nodeClassRef:
        group: karpenter.azure.com
        kind: AKSNodeClass
        name: {pool_name}-aks
      requirements:
        - key: kubernetes.io/arch
          operator: In
          values: {arch_list}
        - key: karpenter.sh/capacity-type
          operator: In
          values: {capacity_types}
        - key: karpenter.azure.com/sku-family
          operator: In
          values: {sku_families}
{nvme_requirement}  limits:
    cpu: "{max_vcpus}"
    memory: "{max_mem_gib}Gi"
  disruption:
    consolidationPolicy: WhenEmptyOrUnderutilized
    consolidateAfter: "{consolidate_secs}s"
"#,
        pool_name = spec.pool_name,
        arch_list = arch_list,
        capacity_types = capacity_types,
        sku_families = sku_families,
        nvme_requirement = nvme_requirement,
        max_vcpus = spec.max_vcpus,
        max_mem_gib = max_mem_gib,
        consolidate_secs = spec.consolidate_idle_after_secs,
    )
}
