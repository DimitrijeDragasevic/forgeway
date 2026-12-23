//! Slice 2 Fork runtime contracts: compute modes, live endpoint status,
//! outbound stand-in rules, kernel isolation probe reports, and cluster fork records.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ForkHandle;

/// Compute strategy used to start or restore forked application services.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ForkComputeMode {
    /// Select Firecracker when a snapshot bundle is supplied, CRIU when a live PID
    /// and `criu` are available, or an isolated process otherwise.
    #[default]
    Auto,
    /// Launch the service process inside the fork's sealed network/sandbox boundary.
    Process,
    /// Checkpoint and restore a live Linux process with CRIU (`--leave-running`).
    Criu,
    /// Restore a Firecracker microVM snapshot over its API socket.
    Firecracker,
    /// Clone and isolate workloads inside a Kubernetes cluster namespace.
    Cluster,
}

/// Live operational state of a fork reported by `makefast fork list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ForkRuntimeState {
    Running,
    Stopped,
    Degraded,
    #[default]
    FilesOnly,
}

/// User-configured stand-in answer for an outbound HTTP/HTTPS request leaving a fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkStandinRule {
    /// Substring or exact host match (use `"*"` to match any host).
    pub host_pattern: String,
    /// Path prefix match (use `"/"` to match any path).
    #[serde(default = "default_root_path")]
    pub path_prefix: String,
    /// HTTP status code returned by the stand-in.
    #[serde(default = "default_ok_status")]
    pub status: u16,
    /// Response `Content-Type` header.
    #[serde(default = "default_json_content_type")]
    pub content_type: String,
    /// Response body string.
    pub body: String,
}

fn default_root_path() -> String {
    "/".to_string()
}

fn default_ok_status() -> u16 {
    200
}

fn default_json_content_type() -> String {
    "application/json".to_string()
}

/// Live database process and endpoint associated with a fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkDatabaseEndpoint {
    pub name: String,
    pub engine: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgdata: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pg_ctl_bin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_as_user: Option<String>,
    pub connection_uri: String,
}

/// Live service process and HTTP endpoint associated with a fork.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkServiceEndpoint {
    pub name: String,
    pub url: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub compute_mode: ForkComputeMode,
    pub healthy: bool,
}

/// Live runtime state persisted alongside a fork's metadata and re-probed on `fork list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkRuntimeStatus {
    pub state: ForkRuntimeState,
    pub network_sealed: bool,
    pub isolation_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub netns_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nft_table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seatbelt_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standin_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standin_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standin_log_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standin_ca_cert_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_emulator_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_emulator_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub helper_pids: Vec<u32>,
    /// Recorded OS process start-time identities keyed by PID so fork teardown
    /// refuses to signal recycled PIDs (preventing wrong-process kills).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pid_identities: BTreeMap<u32, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub databases: Vec<ForkDatabaseEndpoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ForkServiceEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kube_context: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume_snapshots: Vec<String>,
}

/// Active network isolation probe result (`makefast fork probe-isolation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationProbeReport {
    pub fork_id: String,
    pub isolation_kind: String,
    pub tcp_blocked: bool,
    pub udp_blocked: bool,
    pub dns_blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_after: Option<u64>,
    pub positive_control_passed: bool,
    pub details: String,
}

/// Combined handle + live runtime view emitted by `makefast fork create/list --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkCommandRecord {
    #[serde(flatten)]
    pub handle: ForkHandle,
    pub runtime: ForkRuntimeStatus,
}
