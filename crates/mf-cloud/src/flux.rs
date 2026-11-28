//! Flux v2 signed OCI GitOps manifest renderer (`gitops/flux-oci-sync.yaml`).
//! Reconciles pre-rendered Cosign-verified OCI artifacts using tenant
//! `serviceAccountName` impersonation (eliminating in-cluster Helm/repo-server RCE).

use mf_protocol::CloudProvider;

use crate::generator::CloudUpOptions;

pub const FLUX_OCI_SYNC_REL_PATH: &str = "gitops/flux-oci-sync.yaml";

pub fn render_flux_oci_sync(opts: &CloudUpOptions) -> (String, String) {
    let oidc_provider = match opts.provider {
        CloudProvider::Aws => "aws",
        CloudProvider::Gcp => "gcp",
        CloudProvider::Azure => "azure",
    };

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
