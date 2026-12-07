//! Flux v2 signed OCI GitOps manifest renderer (`gitops/flux-oci-sync.yaml`)
//! and pinned base platform stack bundle (`gitops/base-stack.yaml`).
//! Reconciles pre-rendered Cosign-verified OCI artifacts using tenant
//! `serviceAccountName` impersonation (eliminating in-cluster Helm/repo-server RCE).

use mf_protocol::CloudProvider;

use crate::generator::CloudUpOptions;

pub const FLUX_OCI_SYNC_REL_PATH: &str = "gitops/flux-oci-sync.yaml";
pub const BASE_STACK_REL_PATH: &str = "gitops/base-stack.yaml";

pub fn render_flux_oci_sync(opts: &CloudUpOptions) -> (String, String) {
    let cloud = cloud_provider_slug(opts.provider);
    let project_name = &opts.project_name;

    let base_stack_kustomization = if opts.include_managed_k8s {
        format!(
            r#"---
# Reconciles gitops/base-stack.yaml from the Cosign-verified pre-rendered OCI artifact.
apiVersion: kustomize.toolkit.fluxcd.io/v1
kind: Kustomization
metadata:
  name: {project_name}-base-stack
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 5m0s
  path: ./gitops
  prune: true
  wait: true
  timeout: 5m0s
  sourceRef:
    kind: OCIRepository
    name: {project_name}-prerendered-oci
"#,
            project_name = project_name,
            cloud = cloud,
        )
    } else {
        String::new()
    };

    let manifest = format!(
        r#"# Flux v2 signed pre-rendered OCI sync (Cosign keyless OIDC verification + tenant SA impersonation).
# Set GITHUB_ORG (e.g. `GITHUB_ORG=my-org envsubst < gitops/flux-oci-sync.yaml | kubectl apply -f -`)
# before applying so the OCI registry URL and Cosign OIDC identity bind to your own GitHub org.
apiVersion: v1
kind: Namespace
metadata:
  name: {project_name}
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
---
apiVersion: v1
kind: ServiceAccount
metadata:
  name: {project_name}-tenant-reconciler
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: {project_name}-tenant-reconciler
  namespace: {project_name}
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: edit
subjects:
  - kind: ServiceAccount
    name: {project_name}-tenant-reconciler
    namespace: flux-system
---
apiVersion: source.toolkit.fluxcd.io/v1beta2
kind: OCIRepository
metadata:
  name: {project_name}-prerendered-oci
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 5m0s
  provider: generic
  url: "oci://ghcr.io/${{GITHUB_ORG}}/{project_name}-manifests"
  ref:
    tag: main-signed
  verify:
    provider: cosign
    matchOIDCIdentity:
      - issuer: "^https://token\\.actions\\.githubusercontent\\.com$"
        subject: "^https://github\\.com/${{GITHUB_ORG}}/{project_name}/\\.github/workflows/.+@refs/heads/main$"
---
apiVersion: kustomize.toolkit.fluxcd.io/v1
kind: Kustomization
metadata:
  name: {project_name}-reconciler
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 5m0s
  targetNamespace: {project_name}
  serviceAccountName: {project_name}-tenant-reconciler
  path: ./k8s
  prune: true
  wait: true
  timeout: 3m0s
  sourceRef:
    kind: OCIRepository
    name: {project_name}-prerendered-oci
{base_stack_kustomization}"#,
        project_name = project_name,
        cloud = cloud,
        base_stack_kustomization = base_stack_kustomization,
    );

    (FLUX_OCI_SYNC_REL_PATH.to_string(), manifest)
}

/// Renders the pinned Flux v2 base platform stack (`gitops/base-stack.yaml`) declaring
/// `HelmRepository`/`OCIRepository` sources and `HelmRelease` specs for Envoy Gateway,
/// cert-manager, OpenTelemetry Collector (exporting to `makefast-telemetry-gateway`),
/// Altinity ClickHouse Operator + ClickHouseInstallation, and Perses (wired to ClickHouse).
///
/// Cilium is emitted **only** for AWS EKS; GKE Dataplane V2 and AKS Cilium already run
/// managed Cilium eBPF dataplanes and must never have a second Cilium CNI installed on top.
pub fn render_base_stack_manifest(opts: &CloudUpOptions) -> (String, String) {
    let cloud = cloud_provider_slug(opts.provider);
    let project_name = &opts.project_name;

    let cilium_section = if opts.provider == CloudProvider::Aws {
        format!(
            r#"apiVersion: source.toolkit.fluxcd.io/v1
kind: HelmRepository
metadata:
  name: cilium
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  url: https://helm.cilium.io/
---
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: cilium
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 15m0s
  targetNamespace: kube-system
  chart:
    spec:
      chart: cilium
      version: "1.16.5"
      sourceRef:
        kind: HelmRepository
        name: cilium
        namespace: flux-system
  install:
    remediation:
      retries: 3
  values:
    kubeProxyReplacement: true
    hubble:
      enabled: true
      relay:
        enabled: true
---
"#,
            project_name = project_name,
            cloud = cloud,
        )
    } else {
        String::new()
    };

    let envoy_depends_on = if opts.provider == CloudProvider::Aws {
        "  dependsOn:\n    - name: cilium\n"
    } else {
        ""
    };

    let manifest = format!(
        r#"# Makefast pinned base platform stack (`envoy-gateway`, `cert-manager`,
# `opentelemetry-collector`, `altinity-clickhouse-operator`, `perses`; plus `cilium` on AWS EKS)
# managed via Flux v2.
{cilium_section}apiVersion: source.toolkit.fluxcd.io/v1beta2
kind: OCIRepository
metadata:
  name: envoy-gateway-chart
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  provider: generic
  url: oci://docker.io/envoyproxy/gateway-helm
  ref:
    tag: "v1.2.4"
---
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: envoy-gateway
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 15m0s
  targetNamespace: envoy-gateway-system
{envoy_depends_on}  chartRef:
    kind: OCIRepository
    name: envoy-gateway-chart
    namespace: flux-system
  install:
    createNamespace: true
    remediation:
      retries: 3
---
apiVersion: source.toolkit.fluxcd.io/v1
kind: HelmRepository
metadata:
  name: jetstack
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  url: https://charts.jetstack.io
---
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: cert-manager
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 15m0s
  targetNamespace: cert-manager
  chart:
    spec:
      chart: cert-manager
      version: "v1.16.2"
      sourceRef:
        kind: HelmRepository
        name: jetstack
        namespace: flux-system
  install:
    createNamespace: true
    crds: CreateReplace
    remediation:
      retries: 3
  values:
    crds:
      enabled: true
---
apiVersion: source.toolkit.fluxcd.io/v1
kind: HelmRepository
metadata:
  name: open-telemetry
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  url: https://open-telemetry.github.io/opentelemetry-helm-charts
---
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: opentelemetry-collector
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 15m0s
  targetNamespace: observability
  chart:
    spec:
      chart: opentelemetry-collector
      version: "0.111.0"
      sourceRef:
        kind: HelmRepository
        name: open-telemetry
        namespace: flux-system
  install:
    createNamespace: true
    remediation:
      retries: 3
  values:
    mode: daemonset
    presets:
      logsCollection:
        enabled: true
      kubeletMetrics:
        enabled: true
    config:
      exporters:
        otlphttp/makefast:
          endpoint: "http://makefast-telemetry-gateway.observability.svc.cluster.local:4318"
      service:
        pipelines:
          traces:
            exporters:
              - otlphttp/makefast
          metrics:
            exporters:
              - otlphttp/makefast
          logs:
            exporters:
              - otlphttp/makefast
---
apiVersion: source.toolkit.fluxcd.io/v1
kind: HelmRepository
metadata:
  name: altinity
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  url: https://helm.altinity.com
---
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: clickhouse
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 15m0s
  targetNamespace: observability
  chart:
    spec:
      chart: altinity-clickhouse-operator
      version: "0.24.5"
      sourceRef:
        kind: HelmRepository
        name: altinity
        namespace: flux-system
  install:
    createNamespace: true
    crds: CreateReplace
    remediation:
      retries: 3
  values:
    operator:
      watchNamespaces:
        - observability
---
apiVersion: clickhouse.altinity.com/v1
kind: ClickHouseInstallation
metadata:
  name: makefast-telemetry
  namespace: observability
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  configuration:
    clusters:
      - name: observability
        layout:
          shardsCount: 1
          replicasCount: 1
---
apiVersion: source.toolkit.fluxcd.io/v1
kind: HelmRepository
metadata:
  name: perses
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  url: https://perses.github.io/helm-charts
---
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: perses
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 15m0s
  targetNamespace: observability
  dependsOn:
    - name: clickhouse
    - name: opentelemetry-collector
  chart:
    spec:
      chart: perses
      version: "0.12.0"
      sourceRef:
        kind: HelmRepository
        name: perses
        namespace: flux-system
  install:
    createNamespace: true
    remediation:
      retries: 3
  values:
    provisioning:
      datasources:
        - name: clickhouse
          kind: GlobalDatasource
          spec:
            default: true
            plugin:
              kind: ClickHouseDatasource
              spec:
                directUrl: "http://clickhouse-makefast-telemetry.observability.svc.cluster.local:8123"
"#,
        cilium_section = cilium_section,
        envoy_depends_on = envoy_depends_on,
        project_name = project_name,
        cloud = cloud,
    );

    (BASE_STACK_REL_PATH.to_string(), manifest)
}

fn cloud_provider_slug(provider: CloudProvider) -> &'static str {
    match provider {
        CloudProvider::Aws => "aws",
        CloudProvider::Gcp => "gcp",
        CloudProvider::Azure => "azure",
    }
}
