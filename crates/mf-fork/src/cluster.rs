//! Kubernetes cluster fork driver (`makefast fork create --cluster`):
//! creates an isolated namespace `mf-fork-<id>`, clones database PVCs via CSI
//! `VolumeSnapshot` (or consistent local-cluster clone when no `VolumeSnapshotClass`
//! is installed), deploys an in-namespace HTTP stand-in, clones workloads, applies
//! a default-deny egress `NetworkPolicy`, and cleans up all namespace/snapshot
//! resources on destroy.

use std::io::Write;
use std::process::{Command, Stdio};

use base64::Engine as _;
use mf_protocol::{
    now_utc_rfc3339, ForkComputeMode, ForkDatabaseEndpoint, ForkHandle, ForkRuntimeState,
    ForkRuntimeStatus, ForkServiceEndpoint, StorageBackendKind,
};
use serde_json::{json, Value};

use crate::manager::validate_fork_id;
use crate::masker::ShadowMasker;
use crate::ForkError;

/// Parameters for creating an isolated fork inside a Kubernetes cluster.
#[derive(Debug, Clone)]
pub struct ClusterForkRequest {
    pub fork_id: String,
    pub source_namespace: String,
    pub kube_context: Option<String>,
    pub snapshot_class: Option<String>,
    pub runtime_class: Option<String>,
}

/// Creates a live isolated Kubernetes fork in namespace `mf-fork-<fork_id>`.
pub fn create_cluster_fork(
    req: &ClusterForkRequest,
) -> Result<(ForkHandle, ForkRuntimeStatus), ForkError> {
    let started = std::time::Instant::now();
    validate_fork_id(&req.fork_id)?;

    let fork_ns = cluster_fork_namespace(&req.fork_id);
    if kubectl_exists(&req.kube_context, &["get", "namespace", &fork_ns]) {
        return Err(ForkError::ForkAlreadyExists(format!(
            "Kubernetes namespace `{fork_ns}` already exists"
        )));
    }

    // Verify cluster reachability and source namespace.
    kubectl_ok(
        &req.kube_context,
        &["get", "namespace", &req.source_namespace],
    )
    .map_err(|e| ForkError::ClusterFork {
        reason: format!(
            "source namespace `{}` not reachable via kubectl: {e}",
            req.source_namespace
        ),
    })?;

    let deployments_json = kubectl_json(
        &req.kube_context,
        &[
            "-n",
            &req.source_namespace,
            "get",
            "deployments",
            "-o",
            "json",
        ],
    )?;
    let services_json = kubectl_json(
        &req.kube_context,
        &["-n", &req.source_namespace, "get", "services", "-o", "json"],
    )?;
    let pvcs_json = kubectl_json(
        &req.kube_context,
        &["-n", &req.source_namespace, "get", "pvc", "-o", "json"],
    )?;
    let configmaps_json = kubectl_json(
        &req.kube_context,
        &[
            "-n",
            &req.source_namespace,
            "get",
            "configmaps",
            "-o",
            "json",
        ],
    )?;
    let secrets_json = kubectl_json(
        &req.kube_context,
        &["-n", &req.source_namespace, "get", "secrets", "-o", "json"],
    )?;

    let detected_vsc =
        discover_volume_snapshot_class(&req.kube_context, req.snapshot_class.as_deref())?;

    // Create the target namespace with Pod Security Admission `restricted` labels first;
    // on any subsequent failure, roll back completely.
    let ns_manifest = build_fork_namespace_manifest(&fork_ns, &req.fork_id, &req.source_namespace);
    kubectl_apply_json(&req.kube_context, &ns_manifest)?;

    let masker = ShadowMasker::new(&format!("mf-cluster-fork:{}", req.fork_id));
    let mut created_snapshots: Vec<String> = Vec::new();
    let work_res =
        (|| -> Result<(Vec<ForkDatabaseEndpoint>, Vec<ForkServiceEndpoint>), ForkError> {
            // 0. Apply strict default-deny Ingress+Egress NetworkPolicy BEFORE creating
            //    any secret, configmap, PVC, or pod so workloads never run unsealed.
            let netpol = build_fork_network_policy_manifest(&fork_ns, &req.fork_id);
            kubectl_apply_json(&req.kube_context, &netpol)?;

            // 1. Copy non-system ConfigMaps & masked Secrets.
            for cm in items_array(&configmaps_json) {
                let name = cm["metadata"]["name"].as_str().unwrap_or("");
                if name.is_empty() || name == "kube-root-ca.crt" {
                    continue;
                }
                let mut cloned = clean_metadata(cm, &fork_ns, &req.fork_id);
                cloned["apiVersion"] = json!("v1");
                cloned["kind"] = json!("ConfigMap");
                kubectl_apply_json(&req.kube_context, &cloned)?;
            }
            for sec in items_array(&secrets_json) {
                let name = sec["metadata"]["name"].as_str().unwrap_or("");
                let sec_type = sec["type"].as_str().unwrap_or("");
                if name.is_empty() || sec_type == "kubernetes.io/service-account-token" {
                    continue;
                }
                let mut cloned = clean_metadata(sec, &fork_ns, &req.fork_id);
                cloned["apiVersion"] = json!("v1");
                cloned["kind"] = json!("Secret");
                mask_secret_manifest(&mut cloned, &masker);
                kubectl_apply_json(&req.kube_context, &cloned)?;
            }

            // 2. Clone PVCs (CSI VolumeSnapshot when available; otherwise isolated PVC + PG seed).
            let mut needs_pg_seed = false;
            for pvc in items_array(&pvcs_json) {
                let pvc_name = pvc["metadata"]["name"].as_str().unwrap_or("");
                if pvc_name.is_empty() {
                    continue;
                }
                let mut new_pvc = clean_metadata(pvc, &fork_ns, &req.fork_id);
                new_pvc["apiVersion"] = json!("v1");
                new_pvc["kind"] = json!("PersistentVolumeClaim");
                if let Some(spec) = new_pvc.get_mut("spec").and_then(Value::as_object_mut) {
                    spec.remove("volumeName");
                    if let Some(vsc) = &detected_vsc {
                        let snap_name = format!("mf-snap-{}-{}", req.fork_id, pvc_name);
                        let snap = json!({
                            "apiVersion": "snapshot.storage.k8s.io/v1",
                            "kind": "VolumeSnapshot",
                            "metadata": {
                                "name": snap_name,
                                "namespace": req.source_namespace,
                                "labels": {
                                    "makefast.io/managed": "true",
                                    "makefast.io/fork-id": req.fork_id
                                }
                            },
                            "spec": {
                                "volumeSnapshotClassName": vsc,
                                "source": {
                                    "persistentVolumeClaimName": pvc_name
                                }
                            }
                        });
                        kubectl_apply_json(&req.kube_context, &snap)?;
                        created_snapshots.push(snap_name.clone());
                        wait_volume_snapshot_ready(
                            &req.kube_context,
                            &req.source_namespace,
                            &snap_name,
                        )?;
                        spec.insert(
                            "dataSource".to_string(),
                            json!({
                                "apiGroup": "snapshot.storage.k8s.io",
                                "kind": "VolumeSnapshot",
                                "name": snap_name
                            }),
                        );
                    } else {
                        needs_pg_seed = true;
                    }
                }
                kubectl_apply_json(&req.kube_context, &new_pvc)?;
            }

            // 3. Deploy the in-namespace Makefast HTTP stand-in pod + Service.
            deploy_cluster_standin(&req.kube_context, &fork_ns, &req.fork_id)?;

            // 4. Clone Services.
            for svc in items_array(&services_json) {
                let name = svc["metadata"]["name"].as_str().unwrap_or("");
                if name.is_empty() || name == "kubernetes" {
                    continue;
                }
                let mut cloned = clean_metadata(svc, &fork_ns, &req.fork_id);
                cloned["apiVersion"] = json!("v1");
                cloned["kind"] = json!("Service");
                if let Some(spec) = cloned.get_mut("spec").and_then(Value::as_object_mut) {
                    spec.remove("clusterIP");
                    spec.remove("clusterIPs");
                }
                kubectl_apply_json(&req.kube_context, &cloned)?;
            }

            // 5. Clone Deployments (injecting stand-in proxy env into non-database workloads).
            let mut cloned_deploys: Vec<String> = Vec::new();
            let mut db_endpoints: Vec<ForkDatabaseEndpoint> = Vec::new();
            let mut svc_endpoints: Vec<ForkServiceEndpoint> = Vec::new();

            for dep in items_array(&deployments_json) {
                let name = dep["metadata"]["name"].as_str().unwrap_or("").to_string();
                if name.is_empty() {
                    continue;
                }
                let mut cloned = clean_metadata(dep, &fork_ns, &req.fork_id);
                cloned["apiVersion"] = json!("apps/v1");
                cloned["kind"] = json!("Deployment");
                let is_postgres = is_postgres_deployment(&cloned);

                if let Some(rc) = &req.runtime_class {
                    cloned["spec"]["template"]["spec"]["runtimeClassName"] = json!(rc);
                }

                sanitize_deployment_for_fork(&mut cloned);

                if is_postgres && needs_pg_seed {
                    ensure_postgres_subdir_pgdata(&mut cloned);
                }

                if !is_postgres {
                    inject_standin_env(&mut cloned);
                }
                kubectl_apply_json(&req.kube_context, &cloned)?;
                cloned_deploys.push(name.clone());

                if is_postgres {
                    db_endpoints.push(ForkDatabaseEndpoint {
                        name: name.clone(),
                        engine: "postgres".to_string(),
                        port: 5432,
                        pid: None,
                        pgdata: None,
                        pg_ctl_bin: None,
                        run_as_user: None,
                        connection_uri: format!(
                            "postgres://postgres@{name}.{fork_ns}.svc.cluster.local:5432/postgres"
                        ),
                    });
                } else {
                    let port = first_container_port(&cloned).unwrap_or(3000);
                    svc_endpoints.push(ForkServiceEndpoint {
                        name: name.clone(),
                        url: format!("http://{name}.{fork_ns}.svc.cluster.local:{port}"),
                        port,
                        pid: None,
                        compute_mode: ForkComputeMode::Cluster,
                        healthy: true,
                    });
                }
            }

            // 6. Wait for deployments (stand-in + database + apps) to roll out.
            kubectl_ok(
                &req.kube_context,
                &[
                    "-n",
                    &fork_ns,
                    "rollout",
                    "status",
                    "deployment/makefast-standin",
                    "--timeout=120s",
                ],
            )?;
            for dep in &cloned_deploys {
                kubectl_ok(
                    &req.kube_context,
                    &[
                        "-n",
                        &fork_ns,
                        "rollout",
                        "status",
                        &format!("deployment/{dep}"),
                        "--timeout=180s",
                    ],
                )?;
            }

            // 7. When running on a local cluster without CSI VolumeSnapshotClass (e.g. k3s local-path),
            //    synchronize the masked source PostgreSQL state into the fork's isolated PVC.
            if needs_pg_seed && !db_endpoints.is_empty() {
                seed_fork_postgres_from_source(
                    &req.kube_context,
                    &req.source_namespace,
                    &fork_ns,
                    &masker,
                )?;
            }

            Ok((db_endpoints, svc_endpoints))
        })();

    let (databases, services) = match work_res {
        Ok(v) => v,
        Err(err) => {
            let _ = destroy_cluster_fork(
                &req.fork_id,
                Some(&req.source_namespace),
                req.kube_context.as_deref(),
                &created_snapshots,
            );
            return Err(err);
        }
    };

    let created_at_utc = now_utc_rfc3339();
    let standin_url = format!("http://makefast-standin.{fork_ns}.svc.cluster.local:8080");
    let handle = ForkHandle {
        fork_id: req.fork_id.clone(),
        created_at_utc,
        source_dir: format!("k8s://{}", req.source_namespace),
        fork_dir: format!("k8s://{fork_ns}"),
        backend_used: StorageBackendKind::Btrfs,
        duration_ms: started.elapsed().as_millis() as u64,
        physical_delta_bytes: 0,
        logical_bytes: 0,
        db_port: databases.first().map(|d| d.port),
        virtual_time_offset_sec: 0,
        network_sealed: true,
        egress_stub_endpoint: Some(standin_url.clone()),
        masking: None,
    };

    let runtime = ForkRuntimeStatus {
        state: ForkRuntimeState::Running,
        network_sealed: true,
        isolation_kind: if detected_vsc.is_some() {
            "kubernetes_volumesnapshot_networkpolicy".to_string()
        } else {
            "kubernetes_local_pvc_networkpolicy".to_string()
        },
        netns_name: None,
        nft_table: None,
        seatbelt_profile: None,
        standin_endpoint: Some(standin_url),
        standin_pid: None,
        standin_log_path: None,
        standin_ca_cert_path: None,
        aws_emulator_endpoint: None,
        aws_emulator_pid: None,
        helper_pids: Vec::new(),
        pid_identities: std::collections::BTreeMap::new(),
        databases,
        services,
        cluster_namespace: Some(fork_ns),
        source_namespace: Some(req.source_namespace.clone()),
        kube_context: req.kube_context.clone(),
        volume_snapshots: created_snapshots,
    };

    Ok((handle, runtime))
}

/// Probes whether the cluster fork namespace and pods are currently running.
pub fn probe_cluster_fork_state(runtime: &ForkRuntimeStatus) -> ForkRuntimeState {
    let Some(ns) = &runtime.cluster_namespace else {
        return ForkRuntimeState::Stopped;
    };
    if !kubectl_exists(&runtime.kube_context, &["get", "namespace", ns]) {
        return ForkRuntimeState::Stopped;
    }
    let Ok(pods) = kubectl_json(
        &runtime.kube_context,
        &["-n", ns, "get", "pods", "-o", "json"],
    ) else {
        return ForkRuntimeState::Degraded;
    };
    let items = items_array(&pods);
    if items.is_empty() {
        return ForkRuntimeState::Degraded;
    }
    let all_running = items
        .iter()
        .all(|p| p["status"]["phase"].as_str() == Some("Running"));
    if all_running {
        ForkRuntimeState::Running
    } else {
        ForkRuntimeState::Degraded
    }
}

/// Destroys the cluster fork namespace, PVCs, and any associated `VolumeSnapshot`s.
pub fn destroy_cluster_fork(
    fork_id: &str,
    source_namespace: Option<&str>,
    kube_context: Option<&str>,
    snapshots: &[String],
) -> Result<bool, ForkError> {
    validate_fork_id(fork_id)?;
    let ctx = kube_context.map(str::to_string);
    let fork_ns = cluster_fork_namespace(fork_id);
    let existed = kubectl_exists(&ctx, &["get", "namespace", &fork_ns]);

    if existed {
        kubectl_ok(
            &ctx,
            &[
                "delete",
                "namespace",
                &fork_ns,
                "--ignore-not-found=true",
                "--wait=true",
                "--timeout=120s",
            ],
        )?;
    }

    if let Some(src_ns) = source_namespace {
        for snap in snapshots {
            let _ = kubectl_ok(
                &ctx,
                &[
                    "-n",
                    src_ns,
                    "delete",
                    "volumesnapshot",
                    snap,
                    "--ignore-not-found=true",
                ],
            );
        }
    }

    Ok(existed)
}

pub fn cluster_fork_namespace(fork_id: &str) -> String {
    let sanitized: String = fork_id
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("mf-fork-{sanitized}")
}

/// Builds the Kubernetes `Namespace` manifest with Pod Security Admission `restricted`
/// enforcement labels.
pub fn build_fork_namespace_manifest(
    fork_ns: &str,
    fork_id: &str,
    source_namespace: &str,
) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": {
            "name": fork_ns,
            "labels": {
                "makefast.io/managed": "true",
                "makefast.io/fork-id": fork_id,
                "makefast.io/source-namespace": source_namespace,
                "pod-security.kubernetes.io/enforce": "restricted",
                "pod-security.kubernetes.io/audit": "restricted",
                "pod-security.kubernetes.io/warn": "restricted"
            }
        }
    })
}

/// Builds the strict default-deny Ingress + Egress `NetworkPolicy` manifest applied
/// before any pod or secret is created in the fork namespace.
pub fn build_fork_network_policy_manifest(fork_ns: &str, fork_id: &str) -> Value {
    json!({
        "apiVersion": "networking.k8s.io/v1",
        "kind": "NetworkPolicy",
        "metadata": {
            "name": "makefast-fork-egress-seal",
            "namespace": fork_ns,
            "labels": {
                "makefast.io/managed": "true",
                "makefast.io/fork-id": fork_id
            }
        },
        "spec": {
            "podSelector": {},
            "policyTypes": ["Ingress", "Egress"],
            "ingress": [
                {
                    "from": [
                        { "podSelector": {} }
                    ]
                }
            ],
            "egress": [
                {
                    "to": [
                        { "podSelector": {} }
                    ]
                },
                {
                    "to": [
                        {
                            "namespaceSelector": {
                                "matchLabels": {
                                    "kubernetes.io/metadata.name": "kube-system"
                                }
                            },
                            "podSelector": {
                                "matchLabels": {
                                    "k8s-app": "kube-dns"
                                }
                            }
                        }
                    ],
                    "ports": [
                        { "protocol": "UDP", "port": 53 },
                        { "protocol": "TCP", "port": 53 }
                    ]
                }
            ]
        }
    })
}

/// Strips dangerous pod/container privileges (`privileged`, `hostNetwork`, `hostPID`,
/// `hostIPC`, and `hostPath` volumes + mounts) and applies Pod Security Admission
/// `restricted`-compatible defaults.
pub fn sanitize_deployment_for_fork(dep: &mut Value) {
    let Some(pod_spec) = dep
        .pointer_mut("/spec/template/spec")
        .and_then(Value::as_object_mut)
    else {
        return;
    };

    pod_spec.remove("hostNetwork");
    pod_spec.remove("hostPID");
    pod_spec.remove("hostIPC");

    let mut removed_volumes = std::collections::HashSet::new();
    if let Some(volumes) = pod_spec.get_mut("volumes").and_then(Value::as_array_mut) {
        volumes.retain(|v| {
            let is_host_path = v.get("hostPath").is_some();
            if is_host_path {
                if let Some(name) = v.get("name").and_then(Value::as_str) {
                    removed_volumes.insert(name.to_string());
                }
            }
            !is_host_path
        });
    }

    // Infer a non-root UID/GID when containers use images whose default USER is root
    // (e.g., `postgres:16-alpine` -> 70, Debian `postgres` -> 999, generic images -> 1000)
    // so Pod Security Admission `restricted` (`runAsNonRoot: true`) succeeds at kubelet start.
    let mut inferred_pod_uid: Option<u64> = None;
    for container_field in ["containers", "initContainers", "ephemeralContainers"] {
        if let Some(containers) = pod_spec
            .get_mut(container_field)
            .and_then(Value::as_array_mut)
        {
            for container in containers {
                if let Some(c_obj) = container.as_object_mut() {
                    if !removed_volumes.is_empty() {
                        if let Some(mounts) =
                            c_obj.get_mut("volumeMounts").and_then(Value::as_array_mut)
                        {
                            mounts.retain(|m| {
                                m.get("name")
                                    .and_then(Value::as_str)
                                    .is_none_or(|n| !removed_volumes.contains(n))
                            });
                        }
                    }
                    let image = c_obj
                        .get("image")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let default_uid: u64 = if image.contains("postgres") {
                        if image.contains("alpine") {
                            70
                        } else {
                            999
                        }
                    } else {
                        1000
                    };
                    if inferred_pod_uid.is_none() || image.contains("postgres") {
                        inferred_pod_uid = Some(default_uid);
                    }
                    let sc = c_obj
                        .entry("securityContext".to_string())
                        .or_insert_with(|| json!({}));
                    if let Some(sc_obj) = sc.as_object_mut() {
                        sc_obj.remove("privileged");
                        sc_obj.insert("allowPrivilegeEscalation".to_string(), json!(false));
                        sc_obj.insert("runAsNonRoot".to_string(), json!(true));
                        let has_nonzero_uid = sc_obj
                            .get("runAsUser")
                            .and_then(Value::as_u64)
                            .is_some_and(|u| u > 0);
                        if !has_nonzero_uid {
                            sc_obj.insert("runAsUser".to_string(), json!(default_uid));
                            sc_obj
                                .entry("runAsGroup".to_string())
                                .or_insert_with(|| json!(default_uid));
                        }
                        sc_obj.insert("capabilities".to_string(), json!({ "drop": ["ALL"] }));
                        sc_obj.insert(
                            "seccompProfile".to_string(),
                            json!({ "type": "RuntimeDefault" }),
                        );
                    }
                }
            }
        }
    }

    let pod_uid = inferred_pod_uid.unwrap_or(1000);
    let pod_sc = pod_spec
        .entry("securityContext".to_string())
        .or_insert_with(|| json!({}));
    if let Some(sc_map) = pod_sc.as_object_mut() {
        sc_map.insert("runAsNonRoot".to_string(), json!(true));
        let has_nonzero_uid = sc_map
            .get("runAsUser")
            .and_then(Value::as_u64)
            .is_some_and(|u| u > 0);
        if !has_nonzero_uid {
            sc_map.insert("runAsUser".to_string(), json!(pod_uid));
            sc_map
                .entry("runAsGroup".to_string())
                .or_insert_with(|| json!(pod_uid));
        }
        sc_map
            .entry("fsGroup".to_string())
            .or_insert_with(|| json!(pod_uid));
        sc_map
            .entry("seccompProfile".to_string())
            .or_insert_with(|| json!({ "type": "RuntimeDefault" }));
    }
}

/// Ensures PostgreSQL containers bootstrapping onto a fresh local-path PVC under
/// `runAsNonRoot: true` initialize inside a writable subdirectory (`/var/lib/postgresql/data/pgdata`)
/// rather than attempting `chmod 0700` on the root-owned PVC mountpoint itself.
fn ensure_postgres_subdir_pgdata(dep: &mut Value) {
    let Some(containers) = dep
        .pointer_mut("/spec/template/spec/containers")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for c in containers {
        let is_pg = c
            .get("image")
            .and_then(Value::as_str)
            .is_some_and(|img| img.to_ascii_lowercase().contains("postgres"));
        if !is_pg {
            continue;
        }
        let mount_path = c
            .get("volumeMounts")
            .and_then(Value::as_array)
            .and_then(|mounts| {
                mounts
                    .iter()
                    .filter_map(|m| m.get("mountPath").and_then(Value::as_str))
                    .find(|p| p.contains("postgresql"))
            })
            .unwrap_or("/var/lib/postgresql/data")
            .trim_end_matches('/')
            .to_string();
        let subdir = format!("{mount_path}/pgdata");
        if let Some(c_obj) = c.as_object_mut() {
            let env_arr = c_obj.entry("env".to_string()).or_insert_with(|| json!([]));
            if let Some(arr) = env_arr.as_array_mut() {
                let has_pgdata = arr
                    .iter()
                    .any(|e| e.get("name").and_then(Value::as_str) == Some("PGDATA"));
                if !has_pgdata {
                    arr.push(json!({ "name": "PGDATA", "value": subdir }));
                }
            }
        }
    }
}

/// Deterministically masks all copied Kubernetes `Secret` values (`data` and `stringData`)
/// using [`ShadowMasker`] so live production credentials never enter a fork namespace.
pub fn mask_secret_manifest(sec: &mut Value, masker: &ShadowMasker) {
    if let Some(string_data) = sec.get_mut("stringData").and_then(Value::as_object_mut) {
        for (_k, v) in string_data.iter_mut() {
            if let Some(raw) = v.as_str() {
                let masked = mask_secret_scalar(raw, masker);
                *v = Value::String(masked);
            }
        }
    }

    if let Some(data) = sec.get_mut("data").and_then(Value::as_object_mut) {
        for (_k, v) in data.iter_mut() {
            if let Some(b64_val) = v.as_str() {
                if b64_val.trim().is_empty() {
                    continue;
                }
                let masked_bytes =
                    match base64::engine::general_purpose::STANDARD.decode(b64_val.trim()) {
                        Ok(decoded) => match String::from_utf8(decoded) {
                            Ok(utf8_raw) => mask_secret_scalar(&utf8_raw, masker).into_bytes(),
                            Err(_) => masker.scrub_token(b64_val).into_bytes(),
                        },
                        Err(_) => masker.scrub_token(b64_val).into_bytes(),
                    };
                *v = Value::String(base64::engine::general_purpose::STANDARD.encode(masked_bytes));
            }
        }
    }
}

fn mask_secret_scalar(raw: &str, masker: &ShadowMasker) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let (masked, fields, secrets) = masker.mask_str(raw);
    if fields > 0 || secrets > 0 || masked != raw {
        masked
    } else if crate::masker::is_already_scrubbed(raw.trim()) {
        raw.to_string()
    } else {
        masker.scrub_token(raw)
    }
}

/// Masks PII and secrets inside a raw `pg_dump` SQL payload using [`ShadowMasker`].
pub fn mask_pg_dump_sql(dump_bytes: &[u8], masker: &ShadowMasker) -> Vec<u8> {
    let sql = String::from_utf8_lossy(dump_bytes);
    let (masked, _, _) = masker.mask_str(&sql);
    masked.into_bytes()
}

fn discover_volume_snapshot_class(
    kube_context: &Option<String>,
    requested: Option<&str>,
) -> Result<Option<String>, ForkError> {
    let vsc_res = kubectl_json(kube_context, &["get", "volumesnapshotclass", "-o", "json"]);
    match (requested, vsc_res) {
        (Some(name), Ok(json)) => {
            let found = items_array(&json)
                .iter()
                .any(|item| item["metadata"]["name"].as_str() == Some(name));
            if found {
                Ok(Some(name.to_string()))
            } else {
                Err(ForkError::ClusterFork {
                    reason: format!(
                        "requested VolumeSnapshotClass `{name}` was not found in the cluster"
                    ),
                })
            }
        }
        (Some(name), Err(e)) => Err(ForkError::ClusterFork {
            reason: format!(
                "requested VolumeSnapshotClass `{name}` cannot be queried (CSI snapshot CRD missing?): {e}"
            ),
        }),
        (None, Ok(json)) => {
            let first = items_array(&json)
                .first()
                .and_then(|item| item["metadata"]["name"].as_str())
                .map(str::to_string);
            Ok(first)
        }
        (None, Err(_)) => Ok(None),
    }
}

fn wait_volume_snapshot_ready(
    kube_context: &Option<String>,
    ns: &str,
    snap_name: &str,
) -> Result<(), ForkError> {
    for _ in 0..60 {
        if let Ok(v) = kubectl_json(
            kube_context,
            &["-n", ns, "get", "volumesnapshot", snap_name, "-o", "json"],
        ) {
            if v["status"]["readyToUse"].as_bool() == Some(true) {
                return Ok(());
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Err(ForkError::ClusterFork {
        reason: format!("VolumeSnapshot `{ns}/{snap_name}` did not become readyToUse within 60s"),
    })
}

fn deploy_cluster_standin(
    kube_context: &Option<String>,
    fork_ns: &str,
    fork_id: &str,
) -> Result<(), ForkError> {
    let py_standin = r#"
import http.server, json, sys
class H(http.server.BaseHTTPRequestHandler):
    def _reply(self):
        host = self.headers.get('Host', 'unknown')
        body = json.dumps({'standin': True, 'host': host, 'method': self.command, 'path': self.path}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('x-makefast-standin', 'true')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        sys.stdout.write(json.dumps({'method': self.command, 'host': host, 'path': self.path, 'standin': True}) + '\n')
        sys.stdout.flush()
    do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = _reply
http.server.ThreadingHTTPServer(('0.0.0.0', 8080), H).serve_forever()
"#;

    let deploy = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": "makefast-standin",
            "namespace": fork_ns,
            "labels": {
                "app": "makefast-standin",
                "makefast.io/managed": "true",
                "makefast.io/fork-id": fork_id
            }
        },
        "spec": {
            "replicas": 1,
            "selector": { "matchLabels": { "app": "makefast-standin" } },
            "template": {
                "metadata": { "labels": { "app": "makefast-standin" } },
                "spec": {
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 1000,
                        "seccompProfile": { "type": "RuntimeDefault" }
                    },
                    "containers": [{
                        "name": "standin",
                        "image": "python:3.12-alpine",
                        "command": ["python3", "-u", "-c", py_standin],
                        "ports": [{ "containerPort": 8080 }],
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "runAsNonRoot": true,
                            "capabilities": { "drop": ["ALL"] },
                            "seccompProfile": { "type": "RuntimeDefault" }
                        }
                    }]
                }
            }
        }
    });
    let svc = json!({
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": {
            "name": "makefast-standin",
            "namespace": fork_ns,
            "labels": {
                "makefast.io/managed": "true",
                "makefast.io/fork-id": fork_id
            }
        },
        "spec": {
            "selector": { "app": "makefast-standin" },
            "ports": [{ "port": 8080, "targetPort": 8080 }]
        }
    });
    kubectl_apply_json(kube_context, &deploy)?;
    kubectl_apply_json(kube_context, &svc)?;
    Ok(())
}

fn seed_fork_postgres_from_source(
    kube_context: &Option<String>,
    src_ns: &str,
    fork_ns: &str,
    masker: &ShadowMasker,
) -> Result<(), ForkError> {
    let src_pod = find_postgres_pod(kube_context, src_ns)?;
    let dst_pod = find_postgres_pod(kube_context, fork_ns)?;
    wait_postgres_pod_ready(kube_context, src_ns, &src_pod)?;
    wait_postgres_pod_ready(kube_context, fork_ns, &dst_pod)?;
    let dump_bytes = kubectl_ok(
        kube_context,
        &[
            "-n",
            src_ns,
            "exec",
            &src_pod,
            "--",
            "pg_dump",
            "-U",
            "postgres",
            "--clean",
            "--if-exists",
            "postgres",
        ],
    )?;
    let masked_dump = mask_pg_dump_sql(&dump_bytes, masker);
    kubectl_stdin_ok(
        kube_context,
        &[
            "-n",
            fork_ns,
            "exec",
            "-i",
            &dst_pod,
            "--",
            "psql",
            "-U",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
            "postgres",
        ],
        &masked_dump,
    )?;
    Ok(())
}

fn wait_postgres_pod_ready(
    kube_context: &Option<String>,
    ns: &str,
    pod: &str,
) -> Result<(), ForkError> {
    for _ in 0..45 {
        if kubectl_exists(
            kube_context,
            &["-n", ns, "exec", pod, "--", "pg_isready", "-U", "postgres"],
        ) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Err(ForkError::ClusterFork {
        reason: format!("postgres pod `{ns}/{pod}` did not pass pg_isready within 45s"),
    })
}

fn find_postgres_pod(kube_context: &Option<String>, ns: &str) -> Result<String, ForkError> {
    let pods = kubectl_json(kube_context, &["-n", ns, "get", "pods", "-o", "json"])?;
    for pod in items_array(&pods) {
        let name = pod["metadata"]["name"].as_str().unwrap_or("");
        let is_pg = name.contains("postgres")
            || pod["spec"]["containers"].as_array().is_some_and(|cs| {
                cs.iter().any(|c| {
                    c["image"]
                        .as_str()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains("postgres")
                })
            });
        if is_pg && !name.is_empty() {
            return Ok(name.to_string());
        }
    }
    Err(ForkError::ClusterFork {
        reason: format!("no running postgres pod found in namespace `{ns}`"),
    })
}

fn is_postgres_deployment(dep: &Value) -> bool {
    let name = dep["metadata"]["name"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    if name.contains("postgres") {
        return true;
    }
    dep["spec"]["template"]["spec"]["containers"]
        .as_array()
        .is_some_and(|cs| {
            cs.iter().any(|c| {
                c["image"]
                    .as_str()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .contains("postgres")
            })
        })
}

fn first_container_port(dep: &Value) -> Option<u16> {
    dep["spec"]["template"]["spec"]["containers"]
        .as_array()?
        .first()?
        .get("ports")?
        .as_array()?
        .first()?
        .get("containerPort")?
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
}

fn inject_standin_env(dep: &mut Value) {
    let Some(containers) = dep["spec"]["template"]["spec"]["containers"].as_array_mut() else {
        return;
    };
    let extras = [
        ("HTTP_PROXY", "http://makefast-standin:8080"),
        ("HTTPS_PROXY", "http://makefast-standin:8080"),
        ("http_proxy", "http://makefast-standin:8080"),
        ("https_proxy", "http://makefast-standin:8080"),
        (
            "NO_PROXY",
            "localhost,127.0.0.1,postgres,.svc,.cluster.local",
        ),
        ("MAKEFAST_STANDIN_URL", "http://makefast-standin:8080"),
    ];
    for c in containers {
        if c.get("env").is_none() || !c["env"].is_array() {
            c["env"] = json!([]);
        }
        if let Some(env_arr) = c["env"].as_array_mut() {
            for (k, v) in extras {
                env_arr.retain(|e| e["name"].as_str() != Some(k));
                env_arr.push(json!({ "name": k, "value": v }));
            }
        }
    }
}

fn clean_metadata(obj: &Value, new_ns: &str, fork_id: &str) -> Value {
    let mut cloned = obj.clone();
    if let Some(root) = cloned.as_object_mut() {
        root.remove("status");
    }
    if let Some(meta) = cloned.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.insert("namespace".to_string(), json!(new_ns));
        for transient in [
            "uid",
            "resourceVersion",
            "creationTimestamp",
            "generation",
            "managedFields",
            "selfLink",
        ] {
            meta.remove(transient);
        }
        if let Some(ann) = meta.get_mut("annotations").and_then(Value::as_object_mut) {
            ann.remove("kubectl.kubernetes.io/last-applied-configuration");
            ann.remove("deployment.kubernetes.io/revision");
            ann.remove("pv.kubernetes.io/bind-completed");
            ann.remove("pv.kubernetes.io/bound-by-controller");
            ann.remove("volume.beta.kubernetes.io/storage-provisioner");
            ann.remove("volume.kubernetes.io/storage-provisioner");
            ann.remove("volume.kubernetes.io/selected-node");
        }
        let labels = meta.entry("labels").or_insert_with(|| json!({}));
        if let Some(lmap) = labels.as_object_mut() {
            lmap.insert("makefast.io/managed".to_string(), json!("true"));
            lmap.insert("makefast.io/fork-id".to_string(), json!(fork_id));
        }
    }
    cloned
}

fn items_array(v: &Value) -> &[Value] {
    v["items"].as_array().map(Vec::as_slice).unwrap_or(&[])
}

fn kubectl_cmd(kube_context: &Option<String>) -> Command {
    let mut cmd = Command::new("kubectl");
    if let Some(ctx) = kube_context {
        cmd.arg("--context").arg(ctx);
    }
    cmd
}

fn kubectl_exists(kube_context: &Option<String>, args: &[&str]) -> bool {
    kubectl_cmd(kube_context)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn kubectl_ok(kube_context: &Option<String>, args: &[&str]) -> Result<Vec<u8>, ForkError> {
    let out =
        kubectl_cmd(kube_context)
            .args(args)
            .output()
            .map_err(|e| ForkError::ClusterFork {
                reason: format!("failed to run `kubectl {}`: {e}", args.join(" ")),
            })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ForkError::ClusterFork {
            reason: format!(
                "`kubectl {}` exited {:?}: {stderr}",
                args.join(" "),
                out.status.code()
            ),
        });
    }
    Ok(out.stdout)
}

fn kubectl_json(kube_context: &Option<String>, args: &[&str]) -> Result<Value, ForkError> {
    let bytes = kubectl_ok(kube_context, args)?;
    serde_json::from_slice(&bytes).map_err(ForkError::Json)
}

fn kubectl_apply_json(kube_context: &Option<String>, manifest: &Value) -> Result<(), ForkError> {
    let body = serde_json::to_vec(manifest)?;
    kubectl_stdin_ok(kube_context, &["apply", "-f", "-"], &body)?;
    Ok(())
}

fn kubectl_stdin_ok(
    kube_context: &Option<String>,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<Vec<u8>, ForkError> {
    let mut child = kubectl_cmd(kube_context)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ForkError::ClusterFork {
            reason: format!("failed to spawn `kubectl {}`: {e}", args.join(" ")),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_bytes)
            .map_err(|e| ForkError::ClusterFork {
                reason: format!("failed writing stdin to kubectl: {e}"),
            })?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| ForkError::ClusterFork {
            reason: format!("failed waiting on kubectl: {e}"),
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ForkError::ClusterFork {
            reason: format!(
                "`kubectl {}` exited {:?}: {stderr}",
                args.join(" "),
                out.status.code()
            ),
        });
    }
    Ok(out.stdout)
}
