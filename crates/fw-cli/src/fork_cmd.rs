//! `forgeway fork` CLI subcommands (`create`, `list`, `destroy`, `probe-isolation`,
//! `standin-server`, `netns-bridge`, `firecracker-restore`, `neon-branch`, `neon-delete`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use fw_cli::ForgewayEngine;
use fw_fork::{
    allocate_free_loopback_port, clone_directory_cow_with_zfs_meta,
    create_and_verify_sealed_network, create_cluster_fork, destroy_cluster_fork,
    detect_filesystem_type, is_pgdata_dir, launch_fork_service,
    mask_postgres_instance_in_fork_with_password, mask_sqlite_databases_in_fork,
    measure_cow_storage_bytes_with_zfs_meta, normalize_aurora_clone_id, probe_fork_isolation,
    probe_postgres_ready_with_retry, remove_fork_storage_with_zfs_meta, resolve_app_runtime,
    start_detached_postgres, start_standin_server, stop_detached_postgres,
    subset_postgres_database, subset_postgres_to_local_dir, teardown_sealed_network,
    validate_fork_id, wait_for_http_health, AuroraCloneClient, AuroraCloneRequest,
    AwsAuroraCredentials, ClusterForkRequest, ComputeLaunchSpec, FirecrackerDriver,
    NeonBranchClient, PostgresBackupBarrier, ShadowMasker, StandinServerConfig, SubsetConfig,
};
use fw_protocol::{
    now_utc_rfc3339, CloudProvider, ForgewayOperations, ForkCommandRecord, ForkComputeMode,
    ForkDatabaseEndpoint, ForkHandle, ForkRuntimeState, ForkRuntimeStatus, ForkServiceEndpoint,
    ForkStandinRule, StorageBackendKind, StorageBackendPreference,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum BackendArg {
    Auto,
    Apfs,
    Btrfs,
    Zfs,
    Xfs,
    Copy,
}

impl From<BackendArg> for StorageBackendPreference {
    fn from(value: BackendArg) -> Self {
        match value {
            BackendArg::Auto => StorageBackendPreference::Auto,
            BackendArg::Apfs => StorageBackendPreference::Apfs,
            BackendArg::Btrfs => StorageBackendPreference::Btrfs,
            BackendArg::Zfs => StorageBackendPreference::Zfs,
            BackendArg::Xfs => StorageBackendPreference::XfsReflink,
            BackendArg::Copy => StorageBackendPreference::Copy,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ComputeArg {
    Auto,
    Process,
    Criu,
    Firecracker,
}

impl From<ComputeArg> for ForkComputeMode {
    fn from(value: ComputeArg) -> Self {
        match value {
            ComputeArg::Auto => ForkComputeMode::Auto,
            ComputeArg::Process => ForkComputeMode::Process,
            ComputeArg::Criu => ForkComputeMode::Criu,
            ComputeArg::Firecracker => ForkComputeMode::Firecracker,
        }
    }
}

#[derive(Debug, Args)]
pub struct ForkCreateArgs {
    pub fork_id: String,
    /// Source data directory (e.g. PGDATA). Defaults to `[fork].data_dir` or `[fork].golden_parent_path`.
    #[arg(long)]
    pub source: Option<PathBuf>,
    /// Target parent directory for the fork (must be on the same CoW filesystem as `--source`).
    #[arg(long)]
    pub target_root: Option<PathBuf>,
    /// Loopback port for the forked PostgreSQL daemon (auto-allocated if omitted).
    #[arg(long)]
    pub db_port: Option<u16>,
    /// Live source PostgreSQL URI used for `pg_backup_start`/`pg_backup_stop` barriers on non-atomic reflink/APFS copies.
    #[arg(long)]
    pub source_db_url: Option<String>,
    /// Explicit path to `pg_ctl` (auto-discovered otherwise).
    #[arg(long)]
    pub pg_ctl: Option<PathBuf>,
    /// Copy-on-Write storage backend (`auto`, `apfs`, `btrfs`, `zfs`, `xfs`, `copy`). Defaults to `[fork].backend`.
    #[arg(long, value_enum)]
    pub backend: Option<BackendArg>,
    /// Compute strategy for forked services (`auto`, `process`, `criu`, `firecracker`). Defaults to `[fork].compute`.
    #[arg(long, value_enum)]
    pub compute: Option<ComputeArg>,
    /// Live service PID to checkpoint and restore when using `--compute criu`.
    #[arg(long)]
    pub source_pid: Option<u32>,
    /// Command to start the forked application service inside the sealed fork boundary.
    #[arg(long)]
    pub service_cmd: Option<String>,
    /// Loopback port for the forked application service (auto-allocated if omitted).
    #[arg(long)]
    pub service_port: Option<u16>,
    /// HTTP health-check path verified before `fork create` succeeds.
    #[arg(long, default_value = "/healthz")]
    pub health_path: String,
    /// Extra environment variables (`KEY=VALUE`) injected into the forked service.
    #[arg(long = "env")]
    pub env_vars: Vec<String>,
    /// Disable PII/secret masking on text, SQLite, and forked PostgreSQL databases.
    #[arg(long)]
    pub no_mask: bool,
    #[arg(long, default_value = "forgeway-default-salt")]
    pub salt: String,
    #[arg(long, default_value_t = 0)]
    pub virtual_time_offset_sec: i64,
    /// Optional external stand-in URL; when omitted, Forgeway starts a fork-scoped stand-in automatically.
    #[arg(long)]
    pub egress_stub: Option<String>,
    /// JSON file containing custom `ForkStandinRule` entries.
    #[arg(long)]
    pub standin_rules: Option<PathBuf>,
    /// Return HTTP 599 for unmatched outbound calls instead of default stand-in JSON.
    #[arg(long)]
    pub strict_egress: bool,
    /// Also start a fork-scoped local 9-service AWS emulator and inject `AWS_ENDPOINT_URL`.
    #[arg(long)]
    pub with_aws_emulator: bool,
    /// Create the fork inside a Kubernetes cluster instead of locally.
    #[arg(long)]
    pub cluster: bool,
    /// Source Kubernetes namespace when `--cluster` is set.
    #[arg(long, default_value = "default")]
    pub namespace: String,
    /// Optional `kubectl` context name when `--cluster` is set.
    #[arg(long)]
    pub kube_context: Option<String>,
    /// Optional `VolumeSnapshotClass` name when `--cluster` is set.
    #[arg(long)]
    pub snapshot_class: Option<String>,
    /// Optional Kubernetes `RuntimeClass` (e.g. `gvisor`, `kata`) for forked pods.
    #[arg(long)]
    pub runtime_class: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ForkCommands {
    /// Create a network-sealed Copy-on-Write fork of a running system (laptop or Kubernetes cluster).
    Create(Box<ForkCreateArgs>),
    /// List active forks with live probed process/pod status.
    List,
    /// Stop all forked processes/pods and remove storage, namespaces, and metadata.
    Destroy {
        fork_id: String,
        /// Force Kubernetes cluster namespace/snapshot cleanup even if local metadata is absent.
        #[arg(long)]
        cluster: bool,
        #[arg(long)]
        namespace: Option<String>,
        #[arg(long)]
        kube_context: Option<String>,
    },
    /// Actively probe TCP, UDP, and DNS isolation from inside a fork's sealed boundary.
    ProbeIsolation { fork_id: String },
    /// Run a foreground HTTP/HTTPS stand-in server (spawned automatically inside forks).
    StandinServer {
        #[arg(long, default_value = "127.0.0.1:8080")]
        bind: String,
        #[arg(long)]
        log: Option<PathBuf>,
        #[arg(long)]
        ca_cert_out: Option<PathBuf>,
        #[arg(long)]
        rules: Option<PathBuf>,
        #[arg(long)]
        strict: bool,
    },
    /// Internal AF_UNIX <-> TCP loopback bridge connecting host loopback to a sealed Linux netns.
    #[command(hide = true)]
    NetnsBridge {
        #[arg(long)]
        mode: String,
        #[arg(long)]
        unix_socket: PathBuf,
        #[arg(long)]
        tcp_addr: String,
    },
    /// Restore a Firecracker microVM snapshot over its Unix domain API socket (`PUT /snapshot/load`).
    FirecrackerRestore {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        snapshot: PathBuf,
        #[arg(long)]
        mem_file: PathBuf,
        #[arg(long)]
        resume: bool,
    },
    /// Create an instant Copy-on-Write PostgreSQL branch via Neon API v2 (`POST /api/v2/projects/{id}/branches`).
    NeonBranch {
        #[arg(long)]
        project_id: String,
        #[arg(long)]
        parent_id: Option<String>,
        #[arg(long, default_value = "https://console.neon.tech")]
        api_origin: String,
        #[arg(long, env = "NEON_API_KEY")]
        api_key: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Delete a Neon PostgreSQL branch via Neon API v2 (`DELETE /api/v2/projects/{id}/branches/{branch_id}`).
    NeonDelete {
        #[arg(long)]
        project_id: String,
        #[arg(long)]
        branch_id: String,
        #[arg(long, default_value = "https://console.neon.tech")]
        api_origin: String,
        #[arg(long, env = "NEON_API_KEY")]
        api_key: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
    },
    /// Extract an FK-preserving relational subset (default 1%) from a PostgreSQL/Aurora
    /// database into a target DB or a ready-to-fork local PGDATA directory, with automatic
    /// PII/secret scrubbing.
    Subset {
        /// Read-only PostgreSQL / Aurora source connection URL.
        #[arg(long, env = "FORGEWAY_SOURCE_DB_URL")]
        source_url: String,
        /// Existing empty target PostgreSQL URL (mutually exclusive with `--target-dir`).
        #[arg(long)]
        target_url: Option<String>,
        /// New local PGDATA directory to initialize and populate as a CoW golden parent.
        #[arg(long)]
        target_dir: Option<PathBuf>,
        /// Target percentage of rows to keep for large tables (`0.0 < percent <= 100.0`).
        #[arg(long, default_value_t = 1.0)]
        percent: f64,
        /// Tables with at most this many rows are copied in full (keeps lookup tables intact).
        #[arg(long, default_value_t = 100)]
        min_rows: usize,
        /// Optional hard cap on sampled rows per table (before parent FK closure).
        #[arg(long)]
        max_rows: Option<usize>,
        /// Deterministic sampling seed.
        #[arg(long, default_value = "forgeway-subset-v1")]
        seed: String,
        /// Skip automatic PII/secret scrubbing on the subsetted database.
        #[arg(long)]
        no_mask: bool,
        /// Secret salt used for deterministic HMAC PII masking.
        #[arg(long, default_value = "forgeway-default-salt")]
        salt: String,
        /// Optional table allowlist (`table` or `schema.table`). Repeatable.
        #[arg(long = "include-table")]
        include_tables: Vec<String>,
        /// Optional table denylist (`table` or `schema.table`). Repeatable.
        #[arg(long = "exclude-table")]
        exclude_tables: Vec<String>,
    },
    /// Create a native AWS Aurora Copy-on-Write fast clone (`RestoreType=copy-on-write`)
    /// prefixed with `forgeway-fork-` using pure-Rust AWS SigV4.
    AuroraClone {
        /// Existing source Aurora DB cluster identifier.
        #[arg(long)]
        source_cluster: String,
        /// Fork slug (normalized to `forgeway-fork-<slug>`).
        #[arg(long)]
        fork_id: String,
        /// AWS region (defaults to `AWS_REGION` or `us-east-1`).
        #[arg(long, env = "AWS_REGION")]
        region: Option<String>,
        /// Writer DB instance class (`db.serverless` for Aurora Serverless v2, `db.t4g.medium`, etc.).
        #[arg(long, default_value = "db.serverless")]
        instance_class: String,
        /// Clone the Aurora storage volume only without creating a writer DB instance.
        #[arg(long)]
        no_instance: bool,
        /// Aurora Serverless v2 minimum ACU capacity (e.g. `0.5`).
        #[arg(long)]
        min_acu: Option<f64>,
        /// Aurora Serverless v2 maximum ACU capacity (e.g. `2.0`).
        #[arg(long)]
        max_acu: Option<f64>,
        /// Optional DB subnet group name override.
        #[arg(long)]
        subnet_group: Option<String>,
        /// Optional VPC security group IDs. Repeatable.
        #[arg(long = "security-group")]
        security_groups: Vec<String>,
        /// Optional KMS key ID/ARN for encrypted clusters.
        #[arg(long)]
        kms_key: Option<String>,
        /// Optional RFC 3339 point-in-time timestamp (defaults to latest restorable time).
        #[arg(long)]
        restore_to_time: Option<String>,
        /// Wait and poll until the cloned Aurora cluster reports `available`.
        #[arg(long)]
        wait: bool,
        /// Maximum seconds to wait when `--wait` is set.
        #[arg(long, default_value_t = 600)]
        wait_timeout_secs: u64,
        /// Optional custom HTTPS RDS endpoint URL (for VPC endpoints or TLS testing).
        #[arg(long)]
        endpoint_url: Option<String>,
        /// Optional custom root CA certificate PEM.
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long, env = "AWS_ACCESS_KEY_ID")]
        access_key: Option<String>,
        #[arg(long, env = "AWS_SECRET_ACCESS_KEY")]
        secret_key: Option<String>,
        #[arg(long, env = "AWS_SESSION_TOKEN")]
        session_token: Option<String>,
    },
    /// Describe an AWS Aurora DB cluster's live status, endpoints, and member instances.
    AuroraStatus {
        #[arg(long)]
        cluster: String,
        #[arg(long, env = "AWS_REGION")]
        region: Option<String>,
        #[arg(long)]
        endpoint_url: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long, env = "AWS_ACCESS_KEY_ID")]
        access_key: Option<String>,
        #[arg(long, env = "AWS_SECRET_ACCESS_KEY")]
        secret_key: Option<String>,
        #[arg(long, env = "AWS_SESSION_TOKEN")]
        session_token: Option<String>,
    },
    /// Delete a `forgeway-fork-*` AWS Aurora clone and its writer instances (refuses non-fork IDs).
    AuroraDelete {
        /// Fork slug or full `forgeway-fork-*` cluster identifier.
        #[arg(long)]
        fork_id: String,
        #[arg(long, env = "AWS_REGION")]
        region: Option<String>,
        #[arg(long)]
        endpoint_url: Option<String>,
        #[arg(long)]
        ca_cert: Option<PathBuf>,
        #[arg(long, env = "AWS_ACCESS_KEY_ID")]
        access_key: Option<String>,
        #[arg(long, env = "AWS_SECRET_ACCESS_KEY")]
        secret_key: Option<String>,
        #[arg(long, env = "AWS_SESSION_TOKEN")]
        session_token: Option<String>,
    },
}

pub async fn handle_fork_command(
    root: &Path,
    json_output: bool,
    action: ForkCommands,
) -> Result<ExitCode> {
    match action {
        ForkCommands::StandinServer {
            bind,
            log,
            ca_cert_out,
            rules,
            strict,
        } => {
            let bind_addr: SocketAddr = bind
                .parse()
                .with_context(|| format!("invalid --bind address `{bind}`"))?;
            let parsed_rules: Vec<ForkStandinRule> = if let Some(path) = rules {
                let raw = fs::read_to_string(&path)?;
                serde_json::from_str(&raw)?
            } else {
                Vec::new()
            };
            let handle = start_standin_server(StandinServerConfig {
                bind_addr,
                log_path: log,
                ca_cert_out,
                rules: parsed_rules,
                strict_599: strict,
            })
            .await?;
            println!("forgeway stand-in listening on {}", handle.base_url());
            tokio::signal::ctrl_c().await?;
            handle.shutdown().await;
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::NetnsBridge {
            mode,
            unix_socket,
            tcp_addr,
        } => {
            #[cfg(unix)]
            {
                let addr: SocketAddr = tcp_addr
                    .parse()
                    .with_context(|| format!("invalid --tcp-addr `{tcp_addr}`"))?;
                match mode.as_str() {
                    "unix-to-tcp" => {
                        fw_fork::run_unix_to_tcp_bridge(&unix_socket, addr).await?;
                    }
                    "tcp-to-unix" => {
                        fw_fork::run_tcp_to_unix_bridge(addr, &unix_socket).await?;
                    }
                    other => bail!("unsupported netns-bridge mode `{other}`"),
                }
                return Ok(ExitCode::SUCCESS);
            }
            #[cfg(not(unix))]
            {
                let _ = (mode, unix_socket, tcp_addr);
                bail!("netns-bridge is only supported on Unix platforms");
            }
        }

        ForkCommands::FirecrackerRestore {
            socket,
            snapshot,
            mem_file,
            resume,
        } => {
            let drv = FirecrackerDriver::new();
            let rep = drv
                .restore_snapshot(&socket, &snapshot, &mem_file, resume)
                .await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!(
                    "Restored Firecracker snapshot `{}` ({} us, resume={})",
                    rep.snapshot_path, rep.duration_us, rep.resume_vm
                );
            }
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::NeonBranch {
            project_id,
            parent_id,
            api_origin,
            api_key,
            ca_cert,
        } => {
            let key = api_key
                .or_else(|| std::env::var("NEON_API_KEY").ok())
                .ok_or_else(|| anyhow::anyhow!("provide --api-key or NEON_API_KEY"))?;
            let mut client = NeonBranchClient::new(api_origin, key)?;
            if let Some(ca) = ca_cert {
                client = client.with_root_certificate_pem(&fs::read(ca)?)?;
            }
            let handle = client
                .create_branch(&project_id, parent_id.as_deref())
                .await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&handle)?);
            } else {
                println!(
                    "Created Neon branch `{}` -> {} ({} ms)",
                    handle.branch_id, handle.host, handle.duration_ms
                );
            }
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::NeonDelete {
            project_id,
            branch_id,
            api_origin,
            api_key,
            ca_cert,
        } => {
            let key = api_key
                .or_else(|| std::env::var("NEON_API_KEY").ok())
                .ok_or_else(|| anyhow::anyhow!("provide --api-key or NEON_API_KEY"))?;
            let mut client = NeonBranchClient::new(api_origin, key)?;
            if let Some(ca) = ca_cert {
                client = client.with_root_certificate_pem(&fs::read(ca)?)?;
            }
            client.delete_branch(&project_id, &branch_id).await?;
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project_id": project_id,
                        "branch_id": branch_id,
                        "deleted": true
                    }))?
                );
            } else {
                println!("Deleted Neon branch `{branch_id}` in project `{project_id}`.");
            }
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::Subset {
            source_url,
            target_url,
            target_dir,
            percent,
            min_rows,
            max_rows,
            seed,
            no_mask,
            salt,
            include_tables,
            exclude_tables,
        } => {
            if target_url.is_some() == target_dir.is_some() {
                bail!("provide exactly one of --target-url or --target-dir");
            }
            let cfg = SubsetConfig {
                percent,
                min_rows_keep_all: min_rows,
                max_rows_per_table: max_rows,
                seed,
                mask_pii: !no_mask,
                mask_salt: salt,
                include_tables,
                exclude_tables,
                ..SubsetConfig::default()
            };
            if let Some(tdir) = target_dir {
                let abs_dir = if tdir.is_absolute() {
                    tdir
                } else {
                    root.join(tdir)
                };
                let rep = subset_postgres_to_local_dir(&source_url, &abs_dir, &cfg).await?;
                if json_output {
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                } else {
                    println!(
                        "Created {:.2}% local golden PGDATA at `{}` ({} -> {} rows across {} tables, {} FK checks / 0 violations, masked={}, {} ms)",
                        rep.subset.overall_percent,
                        rep.target_dir.display(),
                        rep.subset.total_source_rows,
                        rep.subset.total_subset_rows,
                        rep.subset.tables.len(),
                        rep.subset.fk_constraints_checked,
                        rep.subset.masked,
                        rep.subset.duration_ms
                    );
                }
            } else if let Some(turl) = target_url {
                let rep = subset_postgres_database(&source_url, &turl, &cfg).await?;
                if json_output {
                    println!("{}", serde_json::to_string_pretty(&rep)?);
                } else {
                    println!(
                        "Subsetted database to {:.2}% ({} -> {} rows across {} tables, {} FK checks / 0 violations, masked={}, {} ms)",
                        rep.overall_percent,
                        rep.total_source_rows,
                        rep.total_subset_rows,
                        rep.tables.len(),
                        rep.fk_constraints_checked,
                        rep.masked,
                        rep.duration_ms
                    );
                }
            }
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::AuroraClone {
            source_cluster,
            fork_id,
            region,
            instance_class,
            no_instance,
            min_acu,
            max_acu,
            subnet_group,
            security_groups,
            kms_key,
            restore_to_time,
            wait,
            wait_timeout_secs,
            endpoint_url,
            ca_cert,
            access_key,
            secret_key,
            session_token,
        } => {
            let client = build_aurora_client(
                region,
                endpoint_url,
                ca_cert,
                access_key,
                secret_key,
                session_token,
            )?;
            let req = AuroraCloneRequest {
                source_cluster_id: source_cluster,
                fork_id,
                instance_class: if no_instance {
                    None
                } else {
                    Some(instance_class)
                },
                serverless_min_acu: min_acu,
                serverless_max_acu: max_acu,
                db_subnet_group_name: subnet_group,
                vpc_security_group_ids: security_groups,
                kms_key_id: kms_key,
                restore_to_time,
                wait_until_available: wait,
                wait_timeout_secs,
            };
            let handle = client.create_clone(&req).await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&handle)?);
            } else {
                println!(
                    "Created Aurora CoW clone `{}` from `{}` (status={}, endpoint={}:{}, writer={:?}, {} ms)",
                    handle.cluster_id,
                    handle.source_cluster_id,
                    handle.status,
                    handle.endpoint,
                    handle.port,
                    handle.writer_instance_id,
                    handle.duration_ms
                );
            }
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::AuroraStatus {
            cluster,
            region,
            endpoint_url,
            ca_cert,
            access_key,
            secret_key,
            session_token,
        } => {
            let client = build_aurora_client(
                region,
                endpoint_url,
                ca_cert,
                access_key,
                secret_key,
                session_token,
            )?;
            let info = client.describe_cluster(&cluster).await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&info)?);
            } else {
                println!(
                    "Aurora cluster `{}`: status={}, engine={}, endpoint={}:{}, members={:?}",
                    info.cluster_id,
                    info.status,
                    info.engine,
                    info.endpoint,
                    info.port,
                    info.member_instance_ids
                );
            }
            return Ok(ExitCode::SUCCESS);
        }

        ForkCommands::AuroraDelete {
            fork_id,
            region,
            endpoint_url,
            ca_cert,
            access_key,
            secret_key,
            session_token,
        } => {
            let client = build_aurora_client(
                region,
                endpoint_url,
                ca_cert,
                access_key,
                secret_key,
                session_token,
            )?;
            let normalized = normalize_aurora_clone_id(&fork_id)?;
            let rep = client.delete_clone(&normalized).await?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                println!(
                    "Deleted Aurora clone `{}` (deleted instances: {:?}).",
                    rep.cluster_id, rep.deleted_instances
                );
            }
            return Ok(ExitCode::SUCCESS);
        }

        _ => {}
    }

    let engine = ForgewayEngine::open_or_default(root)?;
    match action {
        ForkCommands::Create(create_args) => {
            let ForkCreateArgs {
                fork_id,
                source,
                target_root,
                db_port,
                source_db_url,
                pg_ctl,
                backend,
                compute,
                source_pid,
                service_cmd,
                service_port,
                health_path,
                env_vars,
                no_mask,
                salt,
                virtual_time_offset_sec,
                egress_stub,
                standin_rules,
                strict_egress,
                with_aws_emulator,
                cluster,
                namespace,
                kube_context,
                snapshot_class,
                runtime_class,
            } = *create_args;
            if cluster {
                let req = ClusterForkRequest {
                    fork_id: fork_id.clone(),
                    source_namespace: namespace,
                    kube_context,
                    snapshot_class,
                    runtime_class,
                };
                let (handle, runtime) = create_cluster_fork(&req)?;
                engine.fork_manager().save_fork_record(&handle, &runtime)?;
                let _ = engine.store().upsert_fork(&handle);
                let record = ForkCommandRecord { handle, runtime };
                if json_output {
                    println!("{}", serde_json::to_string_pretty(&record)?);
                } else {
                    println!(
                        "Created cluster fork `{}` in namespace `{}` ({} ms, sealed={}, standin={})",
                        record.handle.fork_id,
                        record
                            .runtime
                            .cluster_namespace
                            .as_deref()
                            .unwrap_or("unknown"),
                        record.handle.duration_ms,
                        record.handle.network_sealed,
                        record
                            .handle
                            .egress_stub_endpoint
                            .as_deref()
                            .unwrap_or("none")
                    );
                }
                return Ok(ExitCode::SUCCESS);
            }

            let record = create_laptop_fork(
                &engine,
                root,
                LaptopForkArgs {
                    fork_id,
                    source,
                    target_root,
                    db_port,
                    source_db_url,
                    pg_ctl,
                    backend: backend.map(Into::into),
                    compute: compute.map(Into::into),
                    source_pid,
                    service_cmd,
                    service_port,
                    health_path,
                    env_vars,
                    no_mask,
                    salt,
                    virtual_time_offset_sec,
                    egress_stub,
                    standin_rules,
                    strict_egress,
                    with_aws_emulator,
                },
            )
            .await?;

            if json_output {
                println!("{}", serde_json::to_string_pretty(&record)?);
            } else {
                let svc_str = record
                    .runtime
                    .services
                    .first()
                    .map(|s| format!(" service={}", s.url))
                    .unwrap_or_default();
                let db_str = record
                    .handle
                    .db_port
                    .map(|p| format!(" db=127.0.0.1:{p}"))
                    .unwrap_or_default();
                println!(
                    "Created fork `{}` at {} via {:?} in {} ms (delta: {} B, logical: {} B, sealed={}{}{})",
                    record.handle.fork_id,
                    record.handle.fork_dir,
                    record.handle.backend_used,
                    record.handle.duration_ms,
                    record.handle.physical_delta_bytes,
                    record.handle.logical_bytes,
                    record.handle.network_sealed,
                    db_str,
                    svc_str
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        ForkCommands::List => {
            let handles = engine.fork_list()?;
            let records: Vec<ForkCommandRecord> = handles
                .into_iter()
                .map(|handle| {
                    let runtime = engine.fork_manager().probe_runtime_status(&handle);
                    ForkCommandRecord { handle, runtime }
                })
                .collect();

            if json_output {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else if records.is_empty() {
                println!("No active forks.");
            } else {
                for r in records {
                    let svc = r
                        .runtime
                        .services
                        .first()
                        .map(|s| s.url.as_str())
                        .unwrap_or("-");
                    println!(
                        "{}  {:?}  state={:?}  sealed={}  db_port={:?}  svc={}  delta={} B",
                        r.handle.fork_id,
                        r.handle.backend_used,
                        r.runtime.state,
                        r.handle.network_sealed,
                        r.handle.db_port,
                        svc,
                        r.handle.physical_delta_bytes
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }

        ForkCommands::Destroy {
            fork_id,
            cluster,
            namespace,
            kube_context,
        } => {
            let mut removed = engine.fork_destroy(&fork_id)?;
            let run_dir = engine.state_dir().join("fork-run").join(&fork_id);
            if run_dir.exists() {
                let _ = fs::remove_dir_all(&run_dir);
            }
            if !removed && cluster {
                removed = destroy_cluster_fork(
                    &fork_id,
                    namespace.as_deref(),
                    kube_context.as_deref(),
                    &[],
                )?;
            }
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "fork_id": fork_id,
                        "removed": removed
                    }))?
                );
            } else if removed {
                println!("Destroyed fork `{fork_id}`.");
            } else {
                println!("Fork `{fork_id}` did not exist.");
            }
            Ok(ExitCode::SUCCESS)
        }

        ForkCommands::ProbeIsolation { fork_id } => {
            let Some(handle) = engine.fork_manager().get_fork(&fork_id)? else {
                bail!("fork `{fork_id}` not found");
            };
            let runtime = engine.fork_manager().probe_runtime_status(&handle);
            let report = probe_fork_isolation(&fork_id, &runtime)?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Isolation probe `{}` ({}): tcp_blocked={} udp_blocked={} dns_blocked={} positive_control={} ({})",
                    report.fork_id,
                    report.isolation_kind,
                    report.tcp_blocked,
                    report.udp_blocked,
                    report.dns_blocked,
                    report.positive_control_passed,
                    report.details
                );
            }
            Ok(ExitCode::SUCCESS)
        }

        _ => unreachable!(),
    }
}

struct LaptopForkArgs {
    fork_id: String,
    source: Option<PathBuf>,
    target_root: Option<PathBuf>,
    db_port: Option<u16>,
    source_db_url: Option<String>,
    pg_ctl: Option<PathBuf>,
    backend: Option<StorageBackendPreference>,
    compute: Option<ForkComputeMode>,
    source_pid: Option<u32>,
    service_cmd: Option<String>,
    service_port: Option<u16>,
    health_path: String,
    env_vars: Vec<String>,
    no_mask: bool,
    salt: String,
    virtual_time_offset_sec: i64,
    egress_stub: Option<String>,
    standin_rules: Option<PathBuf>,
    strict_egress: bool,
    with_aws_emulator: bool,
}

async fn create_laptop_fork(
    engine: &ForgewayEngine,
    repo_root: &Path,
    args: LaptopForkArgs,
) -> Result<ForkCommandRecord> {
    let started = Instant::now();
    validate_fork_id(&args.fork_id)?;

    if engine.fork_manager().get_fork(&args.fork_id)?.is_some() {
        bail!("fork `{}` already exists", args.fork_id);
    }

    let cfg = engine.config();
    let source_path = if let Some(src) = args.source {
        src
    } else if let Some(data_dir) = cfg.fork.data_dir.as_deref() {
        fw_cli::confine_config_path_within_root(repo_root, data_dir, "[fork].data_dir")?
    } else if let Some(golden) = cfg.fork.golden_parent_path.as_deref() {
        fw_cli::confine_config_path_within_root(repo_root, golden, "[fork].golden_parent_path")?
    } else {
        bail!(
            "no fork source data directory specified: pass `--source <path>` or set `[fork].data_dir` in forgeway.toml"
        );
    };

    if !source_path.exists() || !source_path.is_dir() {
        bail!(
            "fork source directory `{}` does not exist or is not a directory",
            source_path.display()
        );
    }

    let target_root = if let Some(tr) = args.target_root {
        tr
    } else if let Some(cfg_tr) = cfg.fork.target_root.as_deref() {
        fw_cli::confine_config_path_within_root(repo_root, cfg_tr, "[fork].target_root")?
    } else {
        engine.state_dir().join("forks")
    };
    fs::create_dir_all(&target_root)?;

    let fork_dir = target_root.join(&args.fork_id);
    if fork_dir.exists() {
        bail!("fork target path `{}` already exists", fork_dir.display());
    }

    let run_dir = engine.state_dir().join("fork-run").join(&args.fork_id);
    fs::create_dir_all(&run_dir)?;

    let app_runtime = resolve_app_runtime(repo_root, cfg);
    let backend_pref = args.backend.unwrap_or(cfg.fork.backend);
    let compute_mode = args.compute.unwrap_or(cfg.fork.compute);

    // 1. Optional PostgreSQL backup barrier for non-atomic reflink/APFS copies under load.
    let src_fs = detect_filesystem_type(&source_path).unwrap_or_default();
    let needs_backup_barrier =
        args.source_db_url.is_some() && !matches!(src_fs.as_str(), "btrfs" | "zfs");
    let backup_barrier = if needs_backup_barrier {
        if let Some(url) = &args.source_db_url {
            Some(PostgresBackupBarrier::start(url).await?)
        } else {
            None
        }
    } else {
        None
    };

    // 2. Strict Copy-on-Write clone (fails loudly on ext4 / cross-device / unsupported FS).
    let zfs_meta_path = engine.fork_manager().fork_zfs_meta_path(&args.fork_id);
    let clone_res = clone_directory_cow_with_zfs_meta(
        &source_path,
        &fork_dir,
        backend_pref,
        Some(&zfs_meta_path),
    );
    let (backend_used, _, _) = match clone_res {
        Ok(v) => v,
        Err(err) => {
            drop(backup_barrier);
            let _ = fs::remove_dir_all(&run_dir);
            return Err(err.into());
        }
    };

    // Track every resource spawned so any error rolls back completely with zero leftovers.
    let mut runtime = ForkRuntimeStatus {
        state: ForkRuntimeState::FilesOnly,
        network_sealed: false,
        isolation_kind: "unsealed".to_string(),
        ..Default::default()
    };

    let setup_res: Result<(Option<fw_protocol::MaskingReport>, Option<u16>)> = (async {
        // Locate PGDATA inside the fork (either root or `<fork>/pgdata`).
        let pgdata_dir = if is_pgdata_dir(&fork_dir) {
            Some(fork_dir.clone())
        } else {
            let nested = fork_dir.join("pgdata");
            if is_pgdata_dir(&nested) {
                Some(nested)
            } else {
                None
            }
        };

        // Finish PostgreSQL backup barrier and write backup_label into forked PGDATA.
        if let Some(barrier) = backup_barrier {
            if let Some(pgd) = &pgdata_dir {
                let src_pgd = if pgd == &fork_dir {
                    source_path.clone()
                } else {
                    source_path.join("pgdata")
                };
                barrier.stop_and_write_labels(&src_pgd, pgd).await?;
            }
        }

        // Optional PII/secret masking on text/SQLite files (never mutates binary PGDATA pages;
        // live forked PostgreSQL databases are masked cleanly over SQL once started below).
        let do_mask = !args.no_mask && cfg.fork.mask_pii;
        let masker = do_mask.then(|| ShadowMasker::new(&args.salt));
        let mut masking = if let Some(ref m) = masker {
            if !fw_fork::is_linux_postgres_owned(&fork_dir) {
                let mut report = m.mask_directory_in_place(&fork_dir)?;
                let sq = mask_sqlite_databases_in_fork(&fork_dir, m)?;
                report.files_scanned += sq.files_scanned;
                report.fields_masked += sq.fields_masked;
                report.secrets_scrubbed += sq.secrets_scrubbed;
                Some(report)
            } else {
                None
            }
        } else {
            None
        };

        // 3. Fail-closed kernel network sealing (`ip netns + nftables` on Linux; Seatbelt on macOS).
        // Pass `fork_dir` (NOT host `run_dir`) so macOS Seatbelt grants write access only to the
        // cloned fork directory and never lets the sandboxed app tamper with host logs/rules.
        let sealed = create_and_verify_sealed_network(&args.fork_id, &fork_dir)?;
        runtime.network_sealed = sealed.verified;
        runtime.isolation_kind = sealed.isolation_kind.clone();
        runtime.netns_name = sealed.netns_name.clone();
        runtime.nft_table = sealed.nft_table.clone();
        runtime.seatbelt_profile = sealed
            .seatbelt_profile
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());

        let self_exe = std::env::current_exe().context("resolve current forgeway binary")?;

        // 4. Start fork-scoped outbound stand-in server (unless caller supplied an external URL).
        let standin_log = run_dir.join("egress-log.jsonl");
        let standin_ca = run_dir.join("standin-ca.pem");
        let standin_endpoint = if let Some(ext) = args.egress_stub {
            ext
        } else {
            let effective_standin_rules = if let Some(path) = args.standin_rules {
                Some(path)
            } else if !cfg.fork.standin_rules.is_empty() {
                let cfg_rules_path = run_dir.join("config-standin-rules.json");
                fs::write(
                    &cfg_rules_path,
                    serde_json::to_string_pretty(&cfg.fork.standin_rules)?,
                )?;
                Some(cfg_rules_path)
            } else {
                None
            };
            let standin_port = allocate_free_loopback_port()?;
            let standin_bind = format!("127.0.0.1:{standin_port}");
            let standin_pid = spawn_standin_helper(
                &self_exe,
                &standin_bind,
                &standin_log,
                &standin_ca,
                effective_standin_rules.as_deref(),
                args.strict_egress,
                runtime.netns_name.as_deref(),
                &run_dir.join("standin.log"),
            )?;
            runtime.standin_pid = Some(standin_pid);
            runtime.standin_log_path = Some(standin_log.to_string_lossy().into_owned());
            runtime.standin_ca_cert_path = Some(standin_ca.to_string_lossy().into_owned());

            // Wait briefly for stand-in CA file + listener readiness.
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline {
                if standin_ca.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            format!("http://127.0.0.1:{standin_port}")
        };
        runtime.standin_endpoint = Some(standin_endpoint.clone());

        // 5. Optional local AWS emulator stand-in when cloud=aws or --with-aws-emulator.
        let want_aws = args.with_aws_emulator || cfg.project.cloud == Some(CloudProvider::Aws);
        let mut extra_aws_env: BTreeMap<String, String> = BTreeMap::new();
        if want_aws {
            let aws_region = cfg
                .aws
                .region
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("us-east-1")
                .to_string();
            let aws_port = allocate_free_loopback_port()?;
            let aws_bind = format!("127.0.0.1:{aws_port}");
            let aws_pid = spawn_aws_emulator_helper(
                &self_exe,
                repo_root,
                &aws_bind,
                &aws_region,
                runtime.netns_name.as_deref(),
                &run_dir.join("aws-emulator.log"),
            )?;
            runtime.aws_emulator_pid = Some(aws_pid);
            let aws_url = format!("http://127.0.0.1:{aws_port}");
            runtime.aws_emulator_endpoint = Some(aws_url.clone());
            extra_aws_env.insert("AWS_ENDPOINT_URL".to_string(), aws_url);
            extra_aws_env.insert(
                "AWS_ACCESS_KEY_ID".to_string(),
                "AKIAForgewayLocal000".to_string(),
            );
            extra_aws_env.insert(
                "AWS_SECRET_ACCESS_KEY".to_string(),
                "forgeway-local-secret-access-key".to_string(),
            );
            extra_aws_env.insert("AWS_DEFAULT_REGION".to_string(), aws_region.clone());
            extra_aws_env.insert("AWS_REGION".to_string(), aws_region);
            extra_aws_env.insert("AWS_EC2_METADATA_DISABLED".to_string(), "true".to_string());
        }

        // 6. Start detached forked PostgreSQL if PGDATA is present.
        let mut active_db_port = args.db_port;
        let mut active_db_uri: Option<String> = None;
        if let Some(pgd) = &pgdata_dir {
            let port = match active_db_port {
                Some(p) => p,
                None => allocate_free_loopback_port()?,
            };
            active_db_port = Some(port);

            let pg_info = start_detached_postgres(
                pgd,
                &args.fork_id,
                port,
                args.pg_ctl.clone(),
                runtime.netns_name.as_deref(),
            )?;

            // On Linux netns, bridge host loopback `127.0.0.1:<port>` to netns `127.0.0.1:<port>` via AF_UNIX.
            if let Some(ns) = runtime.netns_name.as_deref() {
                let db_sock = run_dir.join(format!("db-{port}.sock"));
                let (p1, p2) =
                    spawn_netns_ingress_bridge(&self_exe, ns, &db_sock, port, &run_dir, "db")?;
                runtime.helper_pids.push(p1);
                runtime.helper_pids.push(p2);
                wait_for_unix_socket(&db_sock, Duration::from_secs(5)).await;
            }

            let pg_uri = if let Some(pass) = &app_runtime.postgres_password {
                format!(
                    "postgres://{}:{}@127.0.0.1:{}/{}",
                    app_runtime.postgres_user, pass, port, app_runtime.postgres_db
                )
            } else {
                format!(
                    "postgres://{}@127.0.0.1:{}/{}",
                    app_runtime.postgres_user, port, app_runtime.postgres_db
                )
            };

            // Wait for PostgreSQL query readiness with post-fork retry.
            let pg_deadline = Instant::now() + Duration::from_secs(15);
            let mut last_pg_err = String::new();
            let mut pg_ready = false;
            while Instant::now() < pg_deadline {
                match probe_postgres_ready_with_retry(&pg_uri).await {
                    Ok(_) => {
                        pg_ready = true;
                        break;
                    }
                    Err(e) => {
                        last_pg_err = e.to_string();
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                }
            }
            if !pg_ready {
                bail!("forked PostgreSQL on port {port} did not become ready: {last_pg_err}");
            }

            runtime.databases.push(ForkDatabaseEndpoint {
                name: app_runtime
                    .database_name
                    .clone()
                    .unwrap_or_else(|| "postgres".to_string()),
                engine: "postgres".to_string(),
                port,
                pid: if pg_info.pid > 0 {
                    Some(pg_info.pid)
                } else {
                    None
                },
                pgdata: Some(pgd.to_string_lossy().into_owned()),
                pg_ctl_bin: Some(pg_info.pg_ctl_bin.to_string_lossy().into_owned()),
                run_as_user: pg_info.run_as_user,
                connection_uri: pg_uri.clone(),
            });
            active_db_uri = Some(pg_uri);

            // Mask PII/secrets inside the live isolated forked PostgreSQL instance over SQL
            // (never touching the original source DB or raw binary PGDATA pages). Fail closed
            // so any error triggers `rollback_laptop_fork` and destroys the fork cleanly.
            if let Some(ref m) = masker {
                let pg_report = mask_postgres_instance_in_fork_with_password(
                    "127.0.0.1",
                    port,
                    &app_runtime.postgres_user,
                    app_runtime.postgres_password.as_deref(),
                    m,
                )
                .await
                .with_context(|| {
                    format!("PostgreSQL PII masking failed on forked instance 127.0.0.1:{port}")
                })?;
                match masking.as_mut() {
                    Some(existing) => {
                        existing.files_scanned += pg_report.files_scanned;
                        existing.fields_masked += pg_report.fields_masked;
                        existing.secrets_scrubbed += pg_report.secrets_scrubbed;
                    }
                    None => {
                        masking = Some(pg_report);
                    }
                }
            }
        }

        // 7. Start forked application service only when `--service-cmd` is explicitly provided.
        let effective_svc_cmd = args.service_cmd;

        if let Some(cmd_str) = effective_svc_cmd {
            let svc_port = match args.service_port {
                Some(p) => p,
                None => allocate_free_loopback_port()?,
            };
            if let Some(sb_path_str) = runtime.seatbelt_profile.as_deref() {
                let mut allowed_ports = vec![svc_port];
                if let Some(port) = active_db_port {
                    allowed_ports.push(port);
                }
                for endpoint in [
                    runtime.standin_endpoint.as_deref(),
                    runtime.aws_emulator_endpoint.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    let without_scheme = endpoint
                        .strip_prefix("http://")
                        .or_else(|| endpoint.strip_prefix("https://"))
                        .unwrap_or(endpoint);
                    let authority = without_scheme.split('/').next().unwrap_or("");
                    if let Some((_, port_str)) = authority.rsplit_once(':') {
                        if let Ok(port) = port_str.parse::<u16>() {
                            allowed_ports.push(port);
                        }
                    }
                }
                fw_fork::update_macos_seatbelt_profile(
                    Path::new(sb_path_str),
                    &fork_dir,
                    &[repo_root.to_path_buf(), run_dir.clone()],
                    &allowed_ports,
                )?;
            }
            let mut svc_env = app_runtime.service_env.clone();
            if let Some(db_uri) = &active_db_uri {
                svc_env.insert("DATABASE_URL".to_string(), db_uri.clone());
            }
            svc_env.insert("PORT".to_string(), svc_port.to_string());
            svc_env.insert("HOST".to_string(), "127.0.0.1".to_string());
            svc_env.insert("HTTP_PROXY".to_string(), standin_endpoint.clone());
            svc_env.insert("HTTPS_PROXY".to_string(), standin_endpoint.clone());
            svc_env.insert("http_proxy".to_string(), standin_endpoint.clone());
            svc_env.insert("https_proxy".to_string(), standin_endpoint.clone());
            svc_env.insert("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string());
            svc_env.insert("no_proxy".to_string(), "127.0.0.1,localhost".to_string());
            svc_env.insert("FORGEWAY_STANDIN_URL".to_string(), standin_endpoint.clone());
            if let Some(ca) = &runtime.standin_ca_cert_path {
                svc_env.insert("NODE_EXTRA_CA_CERTS".to_string(), ca.clone());
                svc_env.insert("SSL_CERT_FILE".to_string(), ca.clone());
                svc_env.insert("REQUESTS_CA_BUNDLE".to_string(), ca.clone());
            }
            for (k, v) in extra_aws_env {
                svc_env.insert(k, v);
            }
            if args.virtual_time_offset_sec != 0 {
                svc_env.insert(
                    "FORGEWAY_VIRTUAL_TIME_OFFSET_SEC".to_string(),
                    args.virtual_time_offset_sec.to_string(),
                );
            }
            for kv in &args.env_vars {
                if let Some((k, v)) = kv.split_once('=') {
                    svc_env.insert(k.to_string(), v.to_string());
                }
            }

            let launched = launch_fork_service(&ComputeLaunchSpec {
                fork_id: args.fork_id.clone(),
                service_name: app_runtime.service_name.clone(),
                compute_mode,
                command: cmd_str,
                working_dir: repo_root.to_path_buf(),
                port: svc_port,
                health_path: args.health_path.clone(),
                env: svc_env,
                netns_name: runtime.netns_name.clone(),
                seatbelt_profile: runtime.seatbelt_profile.as_deref().map(PathBuf::from),
                allow_unsealed: !runtime.network_sealed,
                source_pid: args.source_pid,
                criu_images_dir: Some(run_dir.join("criu-images")),
                log_path: run_dir.join("service.log"),
            })
            .await?;
            if let Some(ident) = fw_fork::capture_pid_identity(launched.pid) {
                runtime.pid_identities.insert(launched.pid, ident);
            }

            // Bridge host loopback `127.0.0.1:<svc_port>` into the sealed Linux netns via AF_UNIX.
            if let Some(ns) = runtime.netns_name.as_deref() {
                let svc_sock = run_dir.join(format!("svc-{svc_port}.sock"));
                let (p1, p2) = spawn_netns_ingress_bridge(
                    &self_exe, ns, &svc_sock, svc_port, &run_dir, "svc",
                )?;
                runtime.helper_pids.push(p1);
                runtime.helper_pids.push(p2);
                wait_for_unix_socket(&svc_sock, Duration::from_secs(5)).await;
            }

            wait_for_http_health(&launched.url, &args.health_path, Duration::from_secs(15)).await?;

            runtime.services.push(ForkServiceEndpoint {
                name: app_runtime.service_name.clone(),
                url: launched.url,
                port: launched.port,
                pid: Some(launched.pid),
                compute_mode: launched.compute_mode,
                healthy: true,
            });
        }

        runtime.state = if !runtime.databases.is_empty() || !runtime.services.is_empty() {
            ForkRuntimeState::Running
        } else {
            ForkRuntimeState::FilesOnly
        };

        Ok((masking, active_db_port))
    })
    .await;

    let (masking, active_db_port) = match setup_res {
        Ok(v) => v,
        Err(err) => {
            rollback_laptop_fork(&fork_dir, backend_used, &zfs_meta_path, &run_dir, &runtime);
            return Err(err);
        }
    };

    let (logical_bytes, computed_delta) = measure_cow_storage_bytes_with_zfs_meta(
        &source_path,
        &fork_dir,
        backend_used,
        Some(&zfs_meta_path),
    )?;
    let physical_delta_bytes = if backend_pref == StorageBackendPreference::Copy {
        logical_bytes
    } else {
        computed_delta
    };

    let handle = ForkHandle {
        fork_id: args.fork_id.clone(),
        created_at_utc: now_utc_rfc3339(),
        source_dir: source_path.to_string_lossy().into_owned(),
        fork_dir: fork_dir.to_string_lossy().into_owned(),
        backend_used,
        duration_ms: started.elapsed().as_millis() as u64,
        physical_delta_bytes,
        logical_bytes,
        db_port: active_db_port,
        virtual_time_offset_sec: args.virtual_time_offset_sec,
        network_sealed: runtime.network_sealed,
        egress_stub_endpoint: runtime.standin_endpoint.clone(),
        masking,
    };

    engine.fork_manager().save_fork_record(&handle, &runtime)?;
    let _ = engine.store().upsert_fork(&handle);

    Ok(ForkCommandRecord { handle, runtime })
}

fn rollback_laptop_fork(
    fork_dir: &Path,
    backend_used: StorageBackendKind,
    zfs_meta_path: &Path,
    run_dir: &Path,
    runtime: &ForkRuntimeStatus,
) {
    for svc in &runtime.services {
        if let Some(pid) = svc.pid {
            fw_fork::stop_pid_gracefully_checked(
                pid,
                runtime.pid_identities.get(&pid).map(String::as_str),
            );
        }
    }
    for pid in &runtime.helper_pids {
        fw_fork::stop_pid_gracefully_checked(
            *pid,
            runtime.pid_identities.get(pid).map(String::as_str),
        );
    }
    if let Some(pid) = runtime.standin_pid {
        fw_fork::stop_pid_gracefully_checked(
            pid,
            runtime.pid_identities.get(&pid).map(String::as_str),
        );
    }
    if let Some(pid) = runtime.aws_emulator_pid {
        fw_fork::stop_pid_gracefully_checked(
            pid,
            runtime.pid_identities.get(&pid).map(String::as_str),
        );
    }
    for db in &runtime.databases {
        if let Some(pgd) = &db.pgdata {
            stop_detached_postgres(
                Path::new(pgd),
                db.pg_ctl_bin.as_deref().map(Path::new),
                db.pid,
                db.run_as_user.as_deref(),
            );
        } else if let Some(pid) = db.pid {
            fw_fork::stop_pid_gracefully_checked(
                pid,
                runtime.pid_identities.get(&pid).map(String::as_str),
            );
        }
    }
    teardown_sealed_network(
        runtime.netns_name.as_deref(),
        runtime.seatbelt_profile.as_deref().map(Path::new),
    );
    let _ = remove_fork_storage_with_zfs_meta(fork_dir, backend_used, Some(zfs_meta_path));
    let _ = fs::remove_dir_all(run_dir);
}

#[allow(clippy::too_many_arguments)]
fn spawn_standin_helper(
    self_exe: &Path,
    bind: &str,
    log_path: &Path,
    ca_cert_out: &Path,
    rules: Option<&Path>,
    strict: bool,
    netns_name: Option<&str>,
    stderr_log: &Path,
) -> Result<u32> {
    let out_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(stderr_log)?;
    let err_file = out_file.try_clone()?;

    #[cfg(target_os = "linux")]
    let mut cmd = if let Some(ns) = netns_name {
        let mut c = fw_fork::privileged_command("ip");
        c.args(["netns", "exec", ns]).arg(self_exe);
        c
    } else {
        Command::new(self_exe)
    };
    #[cfg(not(target_os = "linux"))]
    let mut cmd = {
        let _ = netns_name;
        Command::new(self_exe)
    };

    cmd.args(["fork", "standin-server", "--bind", bind, "--log"])
        .arg(log_path)
        .arg("--ca-cert-out")
        .arg(ca_cert_out);
    if let Some(r) = rules {
        cmd.arg("--rules").arg(r);
    }
    if strict {
        cmd.arg("--strict");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));

    let child = cmd.spawn().context("spawn forgeway fork standin-server")?;
    Ok(child.id())
}

fn spawn_aws_emulator_helper(
    self_exe: &Path,
    repo_root: &Path,
    bind: &str,
    region: &str,
    netns_name: Option<&str>,
    stderr_log: &Path,
) -> Result<u32> {
    let out_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(stderr_log)?;
    let err_file = out_file.try_clone()?;

    #[cfg(target_os = "linux")]
    let mut cmd = if let Some(ns) = netns_name {
        let mut c = fw_fork::privileged_command("ip");
        c.args(["netns", "exec", ns]).arg(self_exe);
        c
    } else {
        Command::new(self_exe)
    };
    #[cfg(not(target_os = "linux"))]
    let mut cmd = {
        let _ = netns_name;
        Command::new(self_exe)
    };

    cmd.arg("--root")
        .arg(repo_root)
        .args([
            "platform",
            "aws-emulator",
            "--bind",
            bind,
            "--region",
            region,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));

    let child = cmd.spawn().context("spawn forgeway aws-emulator")?;
    Ok(child.id())
}

fn spawn_netns_ingress_bridge(
    self_exe: &Path,
    netns: &str,
    unix_sock: &Path,
    port: u16,
    run_dir: &Path,
    label: &str,
) -> Result<(u32, u32)> {
    let tcp_addr = format!("127.0.0.1:{port}");
    let log1 = OpenOptions::new()
        .create(true)
        .append(true)
        .open(run_dir.join(format!("bridge-{label}-in.log")))?;
    let log1_err = log1.try_clone()?;
    let log2 = OpenOptions::new()
        .create(true)
        .append(true)
        .open(run_dir.join(format!("bridge-{label}-out.log")))?;
    let log2_err = log2.try_clone()?;

    #[cfg(target_os = "linux")]
    let mut in_cmd = {
        let mut c = fw_fork::privileged_command("ip");
        c.args(["netns", "exec", netns]).arg(self_exe);
        c
    };
    #[cfg(not(target_os = "linux"))]
    let mut in_cmd = {
        let _ = netns;
        Command::new(self_exe)
    };
    in_cmd
        .args([
            "fork",
            "netns-bridge",
            "--mode",
            "unix-to-tcp",
            "--unix-socket",
        ])
        .arg(unix_sock)
        .args(["--tcp-addr", &tcp_addr])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log1))
        .stderr(Stdio::from(log1_err));
    let c1 = in_cmd
        .spawn()
        .context("spawn in-netns unix-to-tcp bridge")?;

    let mut out_cmd = Command::new(self_exe);
    out_cmd
        .args([
            "fork",
            "netns-bridge",
            "--mode",
            "tcp-to-unix",
            "--unix-socket",
        ])
        .arg(unix_sock)
        .args(["--tcp-addr", &tcp_addr])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log2))
        .stderr(Stdio::from(log2_err));
    let c2 = out_cmd.spawn().context("spawn host tcp-to-unix bridge")?;

    Ok((c1.id(), c2.id()))
}

async fn wait_for_unix_socket(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn build_aurora_client(
    region: Option<String>,
    endpoint_url: Option<String>,
    ca_cert: Option<PathBuf>,
    access_key: Option<String>,
    secret_key: Option<String>,
    session_token: Option<String>,
) -> Result<AuroraCloneClient> {
    let region = region
        .or_else(|| std::env::var("AWS_DEFAULT_REGION").ok())
        .unwrap_or_else(|| "us-east-1".to_string());
    let creds = match (access_key, secret_key) {
        (Some(ak), Some(sk)) => AwsAuroraCredentials {
            access_key_id: ak,
            secret_access_key: sk,
            session_token,
        },
        _ => AwsAuroraCredentials::from_env()?,
    };
    let mut client = if let Some(ep) = endpoint_url {
        AuroraCloneClient::with_endpoint(region, ep, creds)?
    } else {
        AuroraCloneClient::new(region, creds)?
    };
    if let Some(ca) = ca_cert {
        client = client.with_root_certificate_pem(&fs::read(ca)?)?;
    }
    Ok(client)
}
