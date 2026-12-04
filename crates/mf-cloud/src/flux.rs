//! Flux v2 signed OCI GitOps manifest renderer (`gitops/flux-oci-sync.yaml`)
//! and pinned base platform stack bundle (`gitops/base-stack.yaml`).
//! Reconciles pre-rendered Cosign-verified OCI artifacts using tenant
//! `serviceAccountName` impersonation (eliminating in-cluster Helm/repo-server RCE).

use mf_protocol::CloudProvider;

use crate::generator::CloudUpOptions;

pub const FLUX_OCI_SYNC_REL_PATH: &str = "gitops/flux-oci-sync.yaml";
pub const BASE_STACK_REL_PATH: &str = "gitops/base-stack.yaml";

pub fn render_flux_oci_sync(opts: &CloudUpOptions) -> (String, String) {
    let oidc_provider = cloud_provider_slug(opts.provider);

    let manifest = format!(
        r#"# Flux v2 signed pre-rendered OCI sync (Cosign keyless OIDC verification + tenant SA impersonation).
apiVersion: source.toolkit.fluxcd.io/v1beta2
kind: OCIRepository
metadata:
  name: {project_name}-prerendered-oci
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {oidc_provider}
spec:
  interval: 5m0s
  provider: {oidc_provider}
  url: oci://ghcr.io/makefast-org/{project_name}-manifests
  ref:
    tag: main-signed
  verify:
    provider: cosign
    matchOIDCIdentity:
      - issuer: "^https://token\\.actions\\.githubusercontent\\.com$"
        subject: "^https://github\\.com/makefast-org/{project_name}/.+$"
---
apiVersion: kustomize.toolkit.fluxcd.io/v1
kind: Kustomization
metadata:
  name: {project_name}-reconciler
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {oidc_provider}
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
"#,
        project_name = opts.project_name,
        oidc_provider = oidc_provider,
    );

    (FLUX_OCI_SYNC_REL_PATH.to_string(), manifest)
}

/// Renders the pinned Flux v2 base platform stack (`gitops/base-stack.yaml`) declaring
/// `HelmRepository`/`OCIRepository` sources and `HelmRelease` specs for Cilium,
/// Envoy Gateway, cert-manager, OpenTelemetry Collector, ClickHouse, and Perses.
pub fn render_base_stack_manifest(opts: &CloudUpOptions) -> (String, String) {
    let cloud = cloud_provider_slug(opts.provider);
    let project_name = &opts.project_name;

    let manifest = format!(
        r#"# Makefast pinned base platform stack (`cilium`, `envoy-gateway`, `cert-manager`,
# `opentelemetry-collector`, `clickhouse`, `perses`) managed via Flux v2.
apiVersion: source.toolkit.fluxcd.io/v1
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
apiVersion: source.toolkit.fluxcd.io/v1beta2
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
  dependsOn:
    - name: cilium
  chartRef:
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
---
apiVersion: source.toolkit.fluxcd.io/v1beta2
kind: OCIRepository
metadata:
  name: clickhouse-chart
  namespace: flux-system
  labels:
    app.kubernetes.io/part-of: {project_name}
    app.kubernetes.io/managed-by: makefast
    makefast.io/cloud-provider: {cloud}
spec:
  interval: 1h0m0s
  url: oci://registry-1.docker.io/bitnamicharts/clickhouse
  ref:
    tag: "6.2.15"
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
  chartRef:
    kind: OCIRepository
    name: clickhouse-chart
    namespace: flux-system
  install:
    createNamespace: true
    remediation:
      retries: 3
  values:
    shards: 1
    replicaCount: 1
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
"#,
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
